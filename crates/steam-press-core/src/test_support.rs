//! Small helpers shared by unit tests.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Creates a unique temporary directory so parallel tests never collide.
pub fn temp_dir(name: &str) -> PathBuf {
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "steam-press-test-{}-{}-{}",
        name,
        std::process::id(),
        counter
    ));
    std::fs::create_dir_all(&dir).expect("create temporary test directory");
    dir
}

/// Entry of a synthetic depot manifest.
pub enum ManifestFile<'a> {
    File(&'a str, &'a [u8]),
    Directory(&'a str),
    Link(&'a str, &'a str),
}

fn put_varint(output: &mut Vec<u8>, mut value: u64) {
    while value >= 128 {
        output.push(value as u8 | 128);
        value >>= 7;
    }
    output.push(value as u8);
}

fn put_number(output: &mut Vec<u8>, field: u64, value: u64) {
    put_varint(output, field << 3);
    put_varint(output, value);
}

fn put_bytes(output: &mut Vec<u8>, field: u64, value: &[u8]) {
    put_varint(output, field << 3 | 2);
    put_varint(output, value.len() as u64);
    output.extend_from_slice(value);
}

/// Builds a depot manifest in Steam's binary format.
pub fn manifest_bytes(depot_id: u64, manifest_id: u64, files: &[ManifestFile<'_>]) -> Vec<u8> {
    use sha1::{Digest, Sha1};

    let mut payload = Vec::new();
    for file in files {
        let mut entry = Vec::new();
        match file {
            ManifestFile::File(name, content) => {
                put_bytes(&mut entry, 1, name.as_bytes());
                put_number(&mut entry, 2, content.len() as u64);
                let digest = if content.is_empty() {
                    vec![0; 20]
                } else {
                    Sha1::digest(content).to_vec()
                };
                put_bytes(&mut entry, 5, &digest);
            }
            ManifestFile::Directory(name) => {
                put_bytes(&mut entry, 1, name.as_bytes());
                put_number(&mut entry, 3, 64);
            }
            ManifestFile::Link(name, target) => {
                put_bytes(&mut entry, 1, name.as_bytes());
                put_number(&mut entry, 3, 512);
                put_bytes(&mut entry, 7, target.as_bytes());
            }
        }
        put_bytes(&mut payload, 1, &entry);
    }
    let mut metadata = Vec::new();
    put_number(&mut metadata, 1, depot_id);
    put_number(&mut metadata, 2, manifest_id);

    let mut output = Vec::new();
    for (magic, section) in [
        (0x71F6_17D0u32, payload),
        (0x1F48_12BE, metadata),
        (0x1B81_B817, Vec::new()),
    ] {
        output.extend_from_slice(&magic.to_le_bytes());
        output.extend_from_slice(&(section.len() as u32).to_le_bytes());
        output.extend_from_slice(&section);
    }
    output.extend_from_slice(&0x32C4_15ABu32.to_le_bytes());
    output
}

/// Writes a synthetic manifest under its usual file name.
pub fn write_manifest(
    directory: &std::path::Path,
    depot_id: u64,
    manifest_id: u64,
    files: &[ManifestFile<'_>],
) -> PathBuf {
    std::fs::create_dir_all(directory).expect("create manifest directory");
    let path = directory.join(format!("{depot_id}_{manifest_id}.manifest"));
    std::fs::write(&path, manifest_bytes(depot_id, manifest_id, files)).expect("write manifest");
    path
}
