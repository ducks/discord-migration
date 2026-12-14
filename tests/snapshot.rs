use discord_migration::{archive::*, store::Store};
use std::path::Path;

#[test]
fn streamed_snapshot_preserves_canonical_hashes_and_validates_references() {
    let archive = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.put("meta", "manifest", &archive.manifest).unwrap();
    for (id, value) in &archive.channels {
        store.put("channel", id, value).unwrap();
    }
    for (id, value) in &archive.authors {
        store.put("author", id, value).unwrap();
    }
    for (id, value) in &archive.messages {
        store.put("message", id, value).unwrap();
    }
    for (id, value) in &archive.attachments {
        store.put("attachment", id, value).unwrap();
    }
    for (id, value) in &archive.raw_pages {
        store.put("page", id, value).unwrap();
    }
    for (id, value) in &archive.checkpoints {
        store.put("checkpoint", id, value).unwrap();
    }
    discord_migration::snapshot::validate(&store, false).unwrap();
    assert_eq!(
        discord_migration::snapshot::canonical_hash(&store).unwrap(),
        discord_migration::hash(&archive).unwrap()
    );
    assert_eq!(
        discord_migration::hash(&archive).unwrap(),
        discord_migration::digest(&serde_json::to_vec(&archive).unwrap())
    );
    let mut message = archive.messages.values().next().unwrap().clone();
    message.author_id = "999".into();
    store.put("message", &message.id, &message).unwrap();
    assert!(discord_migration::snapshot::validate(&store, false).is_err());
}

#[test]
fn keyset_batches_can_update_without_skipping_records() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    for index in 0..300 {
        store.put("test", &format!("{index:04}"), &index).unwrap();
    }
    let mut seen = 0;
    store
        .for_each::<usize>("test", |id, value| {
            seen += 1;
            store.put("test", &id, &(value + 1))
        })
        .unwrap();
    assert_eq!(seen, 300);
    assert_eq!(store.get::<usize>("test", "0299").unwrap(), Some(300));
}

#[test]
fn checkpoint_manifest_upgrade_streams_large_collections_and_is_idempotent() {
    let archive = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let mut manifest = archive.manifest;
    manifest.access_observations = (0..100_000)
        .map(|i| format!("Synthetic long observation {i}"))
        .collect();
    let bytes = serde_json::to_vec(&manifest).unwrap();
    assert!(bytes.len() > discord_migration::disk_archive::MAX_RECORD_BYTES);
    store.put("meta", "manifest", &manifest).unwrap();
    discord_migration::disk_archive::index_manifest(&store).unwrap();
    assert_eq!(store.count("observation").unwrap(), 100_000);
    assert_eq!(store.count("scope").unwrap(), manifest.scope.len() as u64);
    let metadata: Manifest = store.get("meta", "manifest").unwrap().unwrap();
    assert!(metadata.scope.is_empty() && metadata.access_observations.is_empty());
    assert_eq!(
        store
            .get::<String>("observation", "00000000000000099999")
            .unwrap()
            .unwrap(),
        "Synthetic long observation 99999"
    );
    discord_migration::disk_archive::index_manifest(&store).unwrap();
    assert_eq!(store.count("observation").unwrap(), 100_000);
}

#[test]
fn oversized_checkpoint_record_does_not_replace_prior_value() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.put("observation", "same", &"prior").unwrap();
    let large = "x".repeat(discord_migration::disk_archive::MAX_RECORD_BYTES);
    assert!(store.put("observation", "same", &large).is_err());
    assert_eq!(
        store.get::<String>("observation", "same").unwrap().unwrap(),
        "prior"
    );
}
