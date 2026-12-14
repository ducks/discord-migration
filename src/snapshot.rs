//! Validate and publish the durable export without materializing its messages.
use crate::{archive::*, store::Store};
use anyhow::{Context, Result};
use serde::Serialize;
use std::io::Write;

#[derive(Serialize)]
pub struct Summary {
    pub messages: u64,
    pub attachments: u64,
    pub downloaded: u64,
    pub completed: bool,
}

pub fn summary(store: &Store) -> Result<Summary> {
    crate::disk_archive::index_manifest(store)?;
    let manifest: Manifest = store.get("meta", "manifest")?.context("manifest missing")?;
    let downloaded = store.db.query_row("SELECT count(*) FROM records WHERE kind='attachment' AND json_extract(json,'$.status.state')='downloaded'", [], |row| row.get(0))?;
    Ok(Summary {
        messages: store.count("message")?,
        attachments: store.count("attachment")?,
        downloaded,
        completed: manifest.completed_at.is_some(),
    })
}

pub fn validate(store: &Store, objects: bool) -> Result<()> {
    crate::disk_archive::index_manifest(store)?;
    crate::disk_archive::validate_store(store, objects.then_some(store.root.as_path()))
}

pub fn publish(store: &Store) -> Result<Summary> {
    validate(store, true)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&store.root)?;
    {
        let mut writer = std::io::BufWriter::new(&mut temporary);
        crate::disk_archive::write_store(store, &mut writer)?;
        writer.flush()?;
    }
    temporary.as_file().sync_all()?;
    store.put("meta", "publishing", &true)?;
    temporary.persist(store.root.join("archive.json"))?;
    std::fs::File::open(&store.root)?.sync_all()?;
    store.transaction(|| {
        store.put(
            "meta",
            "published_hash",
            &crate::file_digest(&store.root.join("archive.json"))?.0,
        )?;
        store.put("meta", "publishing", &false)
    })?;
    summary(store)
}

pub fn canonical_hash(store: &Store) -> Result<String> {
    crate::disk_archive::index_manifest(store)?;
    crate::disk_archive::canonical_store_hash(store)
}
