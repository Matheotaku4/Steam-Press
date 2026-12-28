//! Proves that game files match the depot manifests published by Steam.

use crate::depot_manifest::{self, Entry};
use crate::events::CancellationToken;
use crate::platform::Platform;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// How many paths an error or a log line lists before summarizing.
const LISTED: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    Cancelled,
    Failed(String),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("cancelled"),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for VerifyError {}

impl From<String> for VerifyError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// One depot build whose manifest was found and parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDepot {
    pub depot_id: String,
    pub manifest_id: String,
    pub size: u64,
    /// Manifest file the entries were read from.
    pub source: PathBuf,
}

/// Every file that official manifests expect in one game directory.
#[derive(Debug, Clone, Default)]
pub struct Inventory {
    pub entries: BTreeMap<String, Entry>,
    pub depots: Vec<VerifiedDepot>,
}

pub fn manifest_file_name(depot_id: &str, manifest_id: &str) -> String {
    format!("{depot_id}_{manifest_id}.manifest")
}

/// Splits `<depot>_<manifest>.manifest`.
pub fn parse_manifest_file_name(name: &str) -> Option<(String, String)> {
    let (depot, manifest) = name.strip_suffix(".manifest")?.split_once('_')?;
    let numeric = |id: &str| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
    (numeric(depot) && numeric(manifest)).then(|| (depot.to_string(), manifest.to_string()))
}

/// Depot and manifest IDs of the manifests stored in a directory.
pub fn manifests_in(directory: &Path) -> io::Result<Vec<(String, String)>> {
    let mut found = Vec::new();
    if directory.is_dir() {
        for entry in fs::read_dir(directory)? {
            found.extend(parse_manifest_file_name(
                &entry?.file_name().to_string_lossy(),
            ));
        }
    }
    found.sort();
    Ok(found)
}

/// `depotcache` directories of the usual Steam installations.
pub fn steam_depotcaches() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for relative in [
            ".steam/steam",
            ".local/share/Steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            "snap/steam/common/.local/share/Steam",
            "Library/Application Support/Steam",
        ] {
            roots.push(home.join(relative));
        }
    }
    if let Some(programs) = std::env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(programs).join("Steam"));
    }
    roots
        .into_iter()
        .map(|root| root.join("depotcache"))
        .filter(|cache| cache.is_dir())
        .collect()
}

impl Inventory {
    /// Reads the manifests of the given `(depot, manifest)` pairs, looking in
    /// each cache in order. A missing manifest is an error: without it, the
    /// files of that depot cannot be proven clean.
    pub fn load(depots: &[(String, String)], caches: &[PathBuf]) -> Result<Self, String> {
        if depots.is_empty() {
            return Err("no depot manifest to verify the files against".to_string());
        }
        let mut inventory = Self::default();
        let mut seen = HashSet::new();
        for (depot_id, manifest_id) in depots {
            if !seen.insert(depot_id) {
                return Err(format!(
                    "several manifests for depot {depot_id}; start again with --fresh"
                ));
            }
            let id = |value: &str| {
                value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid depot or manifest ID: {value}"))
            };
            let (depot, manifest) = (id(depot_id)?, id(manifest_id)?);
            let name = manifest_file_name(depot_id, manifest_id);
            let source = caches
                .iter()
                .map(|cache| cache.join(&name))
                .find(|path| path.is_file())
                .ok_or_else(|| {
                    format!("manifest {name} not found; the files cannot be verified without it")
                })?;
            let raw = fs::read(&source).map_err(|error| format!("{name}: {error}"))?;
            let entries = depot_manifest::parse(&raw, depot, manifest)
                .map_err(|error| format!("{name}: {error}"))?;
            let mut size = 0u64;
            for (path, entry) in entries {
                if let Entry::File { size: bytes, .. } = &entry {
                    size = size.saturating_add(*bytes);
                }
                if let Some(other) = inventory.entries.get(&path) {
                    if *other != entry {
                        return Err(format!("depots disagree about the content of {path}"));
                    }
                }
                inventory.entries.insert(path, entry);
            }
            inventory.depots.push(VerifiedDepot {
                depot_id: depot_id.clone(),
                manifest_id: manifest_id.clone(),
                size,
                source,
            });
        }
        if inventory.entries.is_empty() {
            return Err("the depot manifests do not list any file".to_string());
        }
        Ok(inventory)
    }

    pub fn total_size(&self) -> u64 {
        self.entries
            .values()
            .map(|entry| match entry {
                Entry::File { size, .. } => *size,
                Entry::Link(_) => 0,
            })
            .sum()
    }

    /// Copies the manifests that were used next to the game.
    pub fn save_manifests(&self, directory: &Path) -> io::Result<()> {
        fs::create_dir_all(directory)?;
        for depot in &self.depots {
            let target = directory.join(manifest_file_name(&depot.depot_id, &depot.manifest_id));
            if target != depot.source {
                fs::copy(&depot.source, target)?;
            }
        }
        Ok(())
    }

    /// DepotDownloader writes links as ordinary placeholder files. Replaces
    /// them with the links described by the manifest.
    pub fn restore_links(&self, root: &Path) -> io::Result<()> {
        for (path, entry) in &self.entries {
            let Entry::Link(target) = entry else { continue };
            check_parents(root, path)?;
            let link = root.join(path);
            match fs::symlink_metadata(&link) {
                Ok(metadata) if metadata.file_type().is_symlink() => continue,
                Ok(metadata) if metadata.is_dir() => {
                    return Err(io::Error::other(format!("{path} should be a link")))
                }
                Ok(_) => fs::remove_file(&link)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if let Some(parent) = link.parent() {
                fs::create_dir_all(parent)?;
            }
            make_link(target, &link)?;
        }
        Ok(())
    }

    /// Checks the size and SHA-1 of every expected file.
    pub fn verify(&self, root: &Path, cancel: &CancellationToken) -> Result<(), VerifyError> {
        self.check(root, None, cancel)
    }

    /// Copies the expected files, and only those. The bytes written are the
    /// ones that were hashed, so a file changing meanwhile cannot slip in.
    pub fn copy_verified(
        &self,
        root: &Path,
        destination: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), VerifyError> {
        self.check(root, Some(destination), cancel)
    }

    fn check(
        &self,
        root: &Path,
        destination: Option<&Path>,
        cancel: &CancellationToken,
    ) -> Result<(), VerifyError> {
        let root = fs::canonicalize(root)
            .map_err(|error| VerifyError::Failed(format!("{}: {error}", root.display())))?;
        let mut problems = Vec::new();
        for (path, entry) in &self.entries {
            if cancel.is_cancelled() {
                return Err(VerifyError::Cancelled);
            }
            let target = destination.map(|destination| destination.join(path));
            if let Some(parent) = target.as_deref().and_then(Path::parent) {
                fs::create_dir_all(parent)
                    .map_err(|error| VerifyError::Failed(format!("copy of {path}: {error}")))?;
            }
            let problem = match entry {
                Entry::File { size, sha1 } => {
                    check_file(&root, path, *size, sha1, target.as_deref(), cancel)?
                }
                Entry::Link(expected) => check_link(&root, path, expected, target.as_deref()).err(),
            };
            problems.extend(problem.map(|problem| format!("{path}: {problem}")));
        }
        if problems.is_empty() {
            return Ok(());
        }
        Err(VerifyError::Failed(format!(
            "{} of {} files do not match the Steam manifests:\n{}",
            problems.len(),
            self.entries.len(),
            summarize(&problems)
        )))
    }

    /// Files present on disk that no manifest mentions: saves, mods, logs.
    pub fn unexpected_files(&self, root: &Path) -> io::Result<Vec<String>> {
        let mut unexpected = Vec::new();
        let mut directories = vec![(root.to_path_buf(), String::new())];
        while let Some((directory, prefix)) = directories.pop() {
            for entry in fs::read_dir(directory)? {
                let entry = entry?;
                let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
                // `file_type` does not follow links.
                if entry.file_type()?.is_dir() {
                    directories.push((entry.path(), format!("{path}/")));
                } else if !self.entries.contains_key(&path) {
                    unexpected.push(path);
                }
            }
        }
        unexpected.sort();
        Ok(unexpected)
    }

    /// Platforms with at least one official game executable.
    pub fn platforms(&self, root: &Path) -> Vec<Platform> {
        let mut found = Vec::new();
        for (path, entry) in &self.entries {
            if matches!(entry, Entry::File { .. }) && !is_support_file(path) {
                if let Ok(Some(platform)) = executable_platform(&root.join(path), path) {
                    if !found.contains(&platform) {
                        found.push(platform);
                    }
                }
            }
        }
        found
    }
}

/// Joins the first paths of a list and counts the others.
pub fn summarize(lines: &[String]) -> String {
    let mut text = lines
        .iter()
        .take(LISTED)
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > LISTED {
        text.push_str(&format!("\n  ... and {} more", lines.len() - LISTED));
    }
    text
}

/// Rejects a path that goes through a link: the manifest lists real
/// directories, so such a file would come from somewhere else.
fn check_parents(root: &Path, path: &str) -> io::Result<()> {
    let mut current = root.to_path_buf();
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    for part in parts {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::other("its directory is a symbolic link"))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Returns a description of the mismatch, if any. Failures of the copy itself
/// are errors, since they say nothing about the source file.
fn check_file(
    root: &Path,
    path: &str,
    size: u64,
    sha1: &[u8; 20],
    target: Option<&Path>,
    cancel: &CancellationToken,
) -> Result<Option<String>, VerifyError> {
    let source = root.join(path);
    let opened = check_parents(root, path)
        .and_then(|()| fs::symlink_metadata(&source))
        .and_then(|metadata| {
            if !metadata.is_file() {
                return Err(io::Error::other("not a regular file"));
            }
            if metadata.len() != size {
                return Err(io::Error::other(format!(
                    "size is {} instead of {size}",
                    metadata.len()
                )));
            }
            Ok((File::open(&source)?, metadata.permissions()))
        });
    let (mut input, permissions) = match opened {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Some("missing".to_string()))
        }
        Err(error) => return Ok(Some(error.to_string())),
    };

    let copy_error = |error: io::Error| VerifyError::Failed(format!("copy of {path}: {error}"));
    let mut output = target.map(File::create).transpose().map_err(copy_error)?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(VerifyError::Cancelled);
        }
        let read = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Ok(Some(error.to_string())),
        };
        hasher.update(&buffer[..read]);
        if let Some(output) = &mut output {
            output.write_all(&buffer[..read]).map_err(copy_error)?;
        }
    }
    if hasher.finalize().as_slice() != sha1 {
        return Ok(Some("content differs".to_string()));
    }
    if let Some(output) = output {
        output.set_permissions(permissions).map_err(copy_error)?;
    }
    Ok(None)
}

fn check_link(
    root: &Path,
    path: &str,
    expected: &str,
    target: Option<&Path>,
) -> Result<(), String> {
    let link = root.join(path);
    check_parents(root, path).map_err(|error| error.to_string())?;
    let actual = fs::read_link(&link).map_err(|_| "missing symbolic link".to_string())?;
    if actual.to_string_lossy().replace('\\', "/") != expected {
        return Err("the link has another target".to_string());
    }
    // Links can chain through other links, so check the real destination too.
    if fs::canonicalize(&link).is_ok_and(|real| !real.starts_with(root)) {
        return Err("the link leaves the game directory".to_string());
    }
    if let Some(target) = target {
        make_link(expected, target).map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn make_link(target: &str, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
pub(crate) fn make_link(_target: &str, link: &Path) -> io::Result<()> {
    Err(io::Error::other(format!(
        "{}: this build contains symbolic links, which need Linux or macOS",
        link.display()
    )))
}

/// Installers, crash reporters and libraries do not tell which platform a
/// build is for.
fn is_support_file(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let (directory, name) = path.rsplit_once('/').unwrap_or(("", &path));
    [".dll", ".dylib", ".so", ".msi"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
        || [
            ".so.",
            "crashreport",
            "crashpad",
            "unitycrash",
            "unins",
            "vc_redist",
            "vcredist",
            "dxsetup",
        ]
        .iter()
        .any(|part| name.contains(part))
        || directory.split('/').any(|part| {
            [
                "_commonredist",
                "redist",
                "redistributables",
                "prerequisites",
            ]
            .contains(&part)
        })
}

fn executable_platform(file: &Path, path: &str) -> io::Result<Option<Platform>> {
    let mut input = File::open(file)?;
    let mut header = [0u8; 64];
    if input.read_exact(&mut header).is_err() {
        return Ok(None);
    }
    let mut at = |offset: u64, length: usize| -> io::Result<Vec<u8>> {
        input.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0u8; length];
        input.read_exact(&mut bytes)?;
        Ok(bytes)
    };
    let u32_le = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);

    if header.starts_with(b"MZ") && path.to_ascii_lowercase().ends_with(".exe") {
        let pe = at(u32_le(&header[60..64]).into(), 24)?;
        let flags = u16::from_le_bytes([pe[22], pe[23]]);
        if !pe.starts_with(b"PE\0\0") || flags & 0x2 == 0 || flags & 0x2000 != 0 {
            return Ok(None);
        }
        return Ok(Some(match u16::from_le_bytes([pe[4], pe[5]]) {
            0x14c => Platform::Win32,
            _ => Platform::Win64,
        }));
    }

    // Little-endian ELF: every Linux platform supported by Steam.
    if header.starts_with(b"\x7fELF") && header[5] == 1 {
        let wide = header[4] == 2;
        let platform = if wide {
            Platform::Linux64
        } else {
            Platform::Linux32
        };
        let executable = match header[16] {
            2 => true,
            3 => {
                // A position-independent executable names an interpreter.
                let (table, sizes) = if wide {
                    let mut raw = [0u8; 8];
                    raw.copy_from_slice(&header[32..40]);
                    (u64::from_le_bytes(raw), &header[54..58])
                } else {
                    (u32_le(&header[28..32]).into(), &header[42..46])
                };
                let entry = u64::from(u16::from_le_bytes([sizes[0], sizes[1]]));
                let count = u64::from(u16::from_le_bytes([sizes[2], sizes[3]]));
                let mut found = false;
                for index in 0..count.min(4096) {
                    let offset = table.saturating_add(index * entry);
                    if u32_le(&at(offset, 4)?) == 3 {
                        found = true;
                        break;
                    }
                }
                found
            }
            _ => false,
        };
        return Ok(executable.then_some(platform));
    }

    let magic = u32_le(&header[..4]);
    if matches!(magic, 0xfeed_face | 0xfeed_facf) {
        return Ok((u32_le(&header[12..16]) == 2).then_some(Platform::Mac));
    }
    // Universal macOS binary. Java classes share the magic number, but their
    // version field is larger than any plausible architecture count.
    let u32_be = |bytes: &[u8]| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    if u32_be(&header[..4]) == 0xcafe_babe && (1..=16).contains(&u32_be(&header[4..8])) {
        let inner = at(u32_be(&header[16..20]).into(), 16)?;
        let matches =
            matches!(u32_le(&inner[..4]), 0xfeed_face | 0xfeed_facf) && u32_le(&inner[12..16]) == 2;
        return Ok(matches.then_some(Platform::Mac));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{temp_dir, write_manifest, ManifestFile};

    fn load(cache: &Path, files: &[ManifestFile<'_>]) -> Inventory {
        write_manifest(cache, 10, 20, files);
        Inventory::load(&[("10".into(), "20".into())], &[cache.to_path_buf()]).unwrap()
    }

    fn verify(inventory: &Inventory, root: &Path) -> Result<(), VerifyError> {
        inventory.verify(root, &CancellationToken::new())
    }

    #[test]
    fn detects_modified_resized_and_missing_files() {
        let dir = temp_dir("verify-mismatch");
        let root = dir.join("game");
        fs::create_dir_all(root.join("data")).unwrap();
        fs::write(root.join("data/a"), b"aaaa").unwrap();
        fs::write(root.join("b"), b"bbbb").unwrap();
        fs::write(root.join("c"), b"cccc").unwrap();
        let inventory = load(
            &dir.join("cache"),
            &[
                ManifestFile::File("data/a", b"aaaa"),
                ManifestFile::File("b", b"bbbb"),
                ManifestFile::File("c", b"cccc"),
            ],
        );
        verify(&inventory, &root).unwrap();

        fs::write(root.join("data/a"), b"aaaX").unwrap();
        fs::write(root.join("b"), b"bb").unwrap();
        fs::remove_file(root.join("c")).unwrap();
        let message = verify(&inventory, &root).unwrap_err().to_string();
        assert!(message.contains("3 of 3 files"), "{message}");
        assert!(message.contains("data/a: content differs"), "{message}");
        assert!(message.contains("b: size is 2 instead of 4"), "{message}");
        assert!(message.contains("c: missing"), "{message}");
    }

    #[test]
    fn copies_only_official_files() {
        let dir = temp_dir("verify-copy");
        let root = dir.join("game");
        fs::create_dir_all(root.join("mods")).unwrap();
        fs::write(root.join("game.bin"), b"game").unwrap();
        fs::write(root.join("mods/mod.dll"), b"mod").unwrap();
        let inventory = load(
            &dir.join("cache"),
            &[ManifestFile::File("game.bin", b"game")],
        );
        assert_eq!(
            inventory.unexpected_files(&root).unwrap(),
            ["mods/mod.dll".to_string()]
        );
        let copy = dir.join("copy");
        inventory
            .copy_verified(&root, &copy, &CancellationToken::new())
            .unwrap();
        assert_eq!(fs::read(copy.join("game.bin")).unwrap(), b"game");
        assert!(!copy.join("mods").exists());
    }

    #[test]
    fn requires_every_manifest_and_rejects_conflicts() {
        let dir = temp_dir("verify-load");
        write_manifest(&dir, 10, 20, &[ManifestFile::File("a", b"one")]);
        write_manifest(&dir, 11, 21, &[ManifestFile::File("a", b"two")]);
        let pair = |depot: &str, manifest: &str| (depot.to_string(), manifest.to_string());
        let caches = [dir];
        let error = Inventory::load(&[pair("10", "20"), pair("12", "22")], &caches).unwrap_err();
        assert!(error.contains("12_22.manifest not found"), "{error}");
        let error = Inventory::load(&[pair("10", "20"), pair("11", "21")], &caches).unwrap_err();
        assert!(error.contains("disagree"), "{error}");
        assert!(Inventory::load(&[], &caches).is_err());
    }

    #[test]
    fn stops_when_cancelled() {
        let dir = temp_dir("verify-cancel");
        fs::write(dir.join("a"), b"a").unwrap();
        let inventory = load(&dir.join("cache"), &[ManifestFile::File("a", b"a")]);
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(inventory.verify(&dir, &cancel), Err(VerifyError::Cancelled));
    }

    #[cfg(unix)]
    #[test]
    fn restores_link_placeholders_and_rejects_linked_directories() {
        let dir = temp_dir("verify-links");
        let root = dir.join("game");
        fs::create_dir_all(root.join("real")).unwrap();
        fs::write(root.join("real/file"), b"x").unwrap();
        fs::write(root.join("current"), b"placeholder").unwrap();
        let inventory = load(
            &dir.join("cache"),
            &[
                ManifestFile::File("real/file", b"x"),
                ManifestFile::Link("current", "real"),
            ],
        );
        assert!(verify(&inventory, &root).is_err());
        inventory.restore_links(&root).unwrap();
        verify(&inventory, &root).unwrap();

        let copy = dir.join("copy");
        inventory
            .copy_verified(&root, &copy, &CancellationToken::new())
            .unwrap();
        assert_eq!(
            fs::read_link(copy.join("current")).unwrap(),
            Path::new("real")
        );

        fs::rename(root.join("real"), dir.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(dir.join("elsewhere"), root.join("real")).unwrap();
        let message = verify(&inventory, &root).unwrap_err().to_string();
        assert!(message.contains("symbolic link"), "{message}");
    }

    #[test]
    fn recognizes_game_executables() {
        let mut pe = vec![0u8; 128];
        pe[..2].copy_from_slice(b"MZ");
        pe[60] = 64;
        pe[64..68].copy_from_slice(b"PE\0\0");
        pe[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        pe[86] = 2;
        let mut elf = vec![0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x01\x01");
        elf[16] = 2;
        let dir = temp_dir("verify-platform");
        fs::write(dir.join("Game.exe"), &pe).unwrap();
        fs::write(dir.join("UnityCrashHandler64.exe"), &pe).unwrap();
        fs::write(dir.join("game.x86"), &elf).unwrap();
        fs::write(dir.join("readme"), b"text").unwrap();
        let platforms =
            |files: &[ManifestFile<'_>]| load(&dir.join("cache"), files).platforms(&dir);
        assert_eq!(
            platforms(&[
                ManifestFile::File("Game.exe", &pe),
                ManifestFile::File("readme", b"text"),
            ]),
            [Platform::Win64]
        );
        assert_eq!(
            platforms(&[ManifestFile::File("game.x86", &elf)]),
            [Platform::Linux32]
        );
        assert!(platforms(&[ManifestFile::File("UnityCrashHandler64.exe", &pe)]).is_empty());
    }
}
