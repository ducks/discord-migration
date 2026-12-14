pub mod archive;
pub mod decision;
pub mod discord;
pub mod disk_archive;
pub mod disk_bundle;
pub mod disk_delta;
pub mod disk_grouping;
pub mod disk_merge;
pub mod disk_plan;
pub mod disk_review;
pub mod evaluation;
pub mod export;
pub mod grouping;
pub mod media;
pub mod plan;
mod plan_input;
pub mod planner;
pub mod resources;
pub mod review;
pub mod snapshot;
pub mod store;
pub mod titles;

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path},
};

pub const SCHEMA_VERSION: u32 = 1;
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn hash<T: Serialize>(value: &T) -> Result<String> {
    struct HashWriter(Sha256);
    impl std::io::Write for HashWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = HashWriter(Sha256::new());
    serde_json::to_writer(&mut writer, value)?;
    Ok(format!("{:x}", writer.0.finalize()))
}
pub fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub fn validate_id(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
        "invalid source ID: {value}"
    );
    let n: u64 = value.parse().context("source ID overflows u64")?;
    ensure!(
        n > 0 && n.to_string() == value,
        "noncanonical source ID: {value}"
    );
    Ok(())
}
pub fn object_path(root: &Path, relative: &str) -> Result<std::path::PathBuf> {
    let path = Path::new(relative);
    ensure!(
        !relative.is_empty() && path.components().all(|c| matches!(c, Component::Normal(_))),
        "unsafe object path: {relative}"
    );
    let root = root.canonicalize()?;
    let resolved = root
        .join(path)
        .canonicalize()
        .with_context(|| format!("missing object: {relative}"))?;
    ensure!(
        resolved.starts_with(&root),
        "object escapes archive: {relative}"
    );
    ensure!(resolved.is_file(), "object is not a file: {relative}");
    Ok(resolved)
}
pub fn file_digest(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    Ok((format!("{:x}", hash.finalize()), size))
}

pub mod workbench;

pub mod bundle;

pub mod delta;

pub fn stream_digest(write: impl FnOnce(&mut dyn std::io::Write) -> Result<()>) -> Result<String> {
    struct Sink(Sha256);
    impl std::io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink(Sha256::new());
    write(&mut sink)?;
    Ok(format!("{:x}", sink.0.finalize()))
}
