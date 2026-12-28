//! Binary depot manifests, as cached by Steam, SteamCMD and DepotDownloader.
//!
//! A manifest lists every file of one depot build with its size and SHA-1. It
//! is the reference used to prove that files on disk are unmodified.

const PAYLOAD_MAGIC: u32 = 0x71F6_17D0;
const METADATA_MAGIC: u32 = 0x1F48_12BE;
const SIGNATURE_MAGIC: u32 = 0x1B81_B817;
const END_MAGIC: u32 = 0x32C4_15AB;

const FLAG_DIRECTORY: u64 = 64;
const FLAG_SYMLINK: u64 = 512;

/// SHA-1 of an empty file. Steam may leave the hash of such a file blank.
const EMPTY_SHA1: [u8; 20] = [
    0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60, 0x18, 0x90,
    0xaf, 0xd8, 0x07, 0x09,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File {
        size: u64,
        sha1: [u8; 20],
    },
    /// Symbolic link with a target relative to its own directory.
    Link(String),
}

enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

fn varint(input: &mut &[u8]) -> Result<u64, String> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let (&byte, rest) = input.split_first().ok_or("truncated varint")?;
        *input = rest;
        value |= u64::from(byte & 127).checked_shl(shift).unwrap_or(0);
        if byte < 128 {
            return Ok(value);
        }
    }
    Err("invalid varint".to_string())
}

fn take<'a>(input: &mut &'a [u8], length: u64) -> Result<&'a [u8], String> {
    let length = usize::try_from(length).map_err(|_| "oversized field".to_string())?;
    if length > input.len() {
        return Err("truncated data".to_string());
    }
    let (head, rest) = input.split_at(length);
    *input = rest;
    Ok(head)
}

fn take_u32(input: &mut &[u8]) -> Result<u32, String> {
    let bytes = take(input, 4)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn next_field<'a>(input: &mut &'a [u8]) -> Result<Option<(u64, Field<'a>)>, String> {
    if input.is_empty() {
        return Ok(None);
    }
    let tag = varint(input)?;
    let field = match tag & 7 {
        0 => Field::Number(varint(input)?),
        1 => Field::Bytes(take(input, 8)?),
        2 => {
            let length = varint(input)?;
            Field::Bytes(take(input, length)?)
        }
        5 => Field::Bytes(take(input, 4)?),
        _ => return Err("unsupported protobuf wire type".to_string()),
    };
    if tag >> 3 == 0 {
        return Err("invalid protobuf field".to_string());
    }
    Ok(Some((tag >> 3, field)))
}

/// Normalizes a manifest path and rejects anything that could leave the game
/// directory.
fn safe_path(raw: &[u8]) -> Result<String, String> {
    let name = std::str::from_utf8(raw)
        .map_err(|_| "file name is not UTF-8".to_string())?
        .replace('\\', "/");
    let parts: Vec<&str> = name
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if name.starts_with('/')
        || name.contains('\0')
        || parts.is_empty()
        || parts.contains(&"..")
        || parts[0].contains(':')
    {
        return Err(format!("unsafe path in manifest: {name:?}"));
    }
    Ok(parts.join("/"))
}

fn link_target(path: &str, raw: &[u8]) -> Result<String, String> {
    // Older DepotDownloader builds save the target still encrypted, as
    // line-wrapped base64 of AES blocks.
    let compact: Vec<u8> = raw.iter().copied().filter(|byte| *byte != b'\n').collect();
    if raw.ends_with(b"\n")
        && compact.len() >= 44
        && compact.len().is_multiple_of(4)
        && compact
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(byte))
    {
        return Err(format!(
            "the target of symlink {path} is still encrypted; update DepotDownloader"
        ));
    }
    let end = raw
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |last| last + 1);
    let target = std::str::from_utf8(&raw[..end])
        .map_err(|_| format!("the target of symlink {path} is not UTF-8"))?
        .replace('\\', "/");
    if target.is_empty() || target.starts_with('/') || target.chars().any(char::is_control) {
        return Err(format!("missing or unsafe target for symlink {path}"));
    }
    let mut depth = path.split('/').count() as i64 - 1;
    for part in target.split('/') {
        depth += match part {
            ".." => -1,
            "" | "." => 0,
            _ => 1,
        };
        if depth < 0 {
            return Err(format!("symlink {path} leaves the game directory"));
        }
    }
    Ok(target)
}

fn parse_entry(mut input: &[u8]) -> Result<Option<(String, Entry)>, String> {
    let (mut name, mut size, mut flags) = (None, 0, 0);
    let (mut digest, mut link): (&[u8], &[u8]) = (&[], &[]);
    while let Some((number, field)) = next_field(&mut input)? {
        match (number, field) {
            (1, Field::Bytes(value)) => name = Some(value),
            (2, Field::Number(value)) => size = value,
            (3, Field::Number(value)) => flags = value,
            (5, Field::Bytes(value)) => digest = value,
            (7, Field::Bytes(value)) => link = value,
            _ => {}
        }
    }
    let path = safe_path(name.ok_or("manifest entry without a name")?)?;
    if !link.is_empty() || flags & FLAG_SYMLINK != 0 {
        let target = link_target(&path, link)?;
        return Ok(Some((path, Entry::Link(target))));
    }
    if flags & FLAG_DIRECTORY != 0 {
        return Ok(None);
    }
    let mut sha1: [u8; 20] = digest
        .try_into()
        .map_err(|_| format!("missing SHA-1 for {path}"))?;
    if size == 0 && sha1 == [0; 20] {
        sha1 = EMPTY_SHA1;
    }
    Ok(Some((path, Entry::File { size, sha1 })))
}

/// Parses a manifest and checks that it really is the expected one.
/// Directories are omitted.
pub fn parse(raw: &[u8], depot_id: u64, manifest_id: u64) -> Result<Vec<(String, Entry)>, String> {
    let mut input = raw;
    let (mut payload, mut metadata, mut signature) = (None, None, None);
    loop {
        let magic = take_u32(&mut input)?;
        if magic == END_MAGIC {
            break;
        }
        let section = match magic {
            PAYLOAD_MAGIC => &mut payload,
            METADATA_MAGIC => &mut metadata,
            SIGNATURE_MAGIC => &mut signature,
            _ => return Err("unsupported manifest format".to_string()),
        };
        let length = take_u32(&mut input)?;
        if section.replace(take(&mut input, length.into())?).is_some() {
            return Err("duplicate manifest section".to_string());
        }
    }
    let (Some(mut payload), Some(mut metadata), Some(_), true) =
        (payload, metadata, signature, input.is_empty())
    else {
        return Err("incomplete manifest".to_string());
    };

    let (mut found_depot, mut found_manifest, mut encrypted) = (None, None, false);
    while let Some((number, field)) = next_field(&mut metadata)? {
        if let Field::Number(value) = field {
            match number {
                1 => found_depot = Some(value),
                2 => found_manifest = Some(value),
                4 => encrypted = value != 0,
                _ => {}
            }
        }
    }
    if (found_depot, found_manifest) != (Some(depot_id), Some(manifest_id)) {
        return Err("the manifest describes another depot or build".to_string());
    }
    if encrypted {
        return Err("file names are encrypted".to_string());
    }

    let mut entries = Vec::new();
    while let Some((number, field)) = next_field(&mut payload)? {
        if let (1, Field::Bytes(entry)) = (number, field) {
            entries.extend(parse_entry(entry)?);
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{manifest_bytes, ManifestFile};

    #[test]
    fn parses_files_links_and_directories() {
        let raw = manifest_bytes(
            10,
            20,
            &[
                ManifestFile::File("bin\\game.exe", b"game"),
                ManifestFile::File("empty", b""),
                ManifestFile::Directory("bin"),
                ManifestFile::Link("lib/current", "../bin"),
            ],
        );
        let entries = parse(&raw, 10, 20).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].0, "bin/game.exe");
        assert!(matches!(entries[0].1, Entry::File { size: 4, .. }));
        assert_eq!(
            entries[1].1,
            Entry::File {
                size: 0,
                sha1: EMPTY_SHA1
            }
        );
        assert_eq!(
            entries[2],
            ("lib/current".into(), Entry::Link("../bin".into()))
        );
    }

    #[test]
    fn rejects_a_manifest_for_another_build() {
        let raw = manifest_bytes(10, 20, &[ManifestFile::File("a", b"a")]);
        assert!(parse(&raw, 10, 21).is_err());
        assert!(parse(&raw, 11, 20).is_err());
    }

    #[test]
    fn rejects_every_truncation_without_panicking() {
        let raw = manifest_bytes(10, 20, &[ManifestFile::File("a/b", b"content")]);
        for length in 0..raw.len() {
            assert!(parse(&raw[..length], 10, 20).is_err(), "length {length}");
        }
    }

    #[test]
    fn rejects_paths_and_links_leaving_the_game() {
        for name in ["../evil", "/etc/passwd", "a/../../b", "C:\\x", ""] {
            let raw = manifest_bytes(10, 20, &[ManifestFile::File(name, b"x")]);
            assert!(parse(&raw, 10, 20).is_err(), "{name}");
        }
        for target in ["../outside", "/etc", ""] {
            let raw = manifest_bytes(10, 20, &[ManifestFile::Link("link", target)]);
            assert!(parse(&raw, 10, 20).is_err(), "{target}");
        }
    }
}
