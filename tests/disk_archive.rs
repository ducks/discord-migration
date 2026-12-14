use discord_migration::{
    archive::Archive,
    disk_archive::{DiskArchive, MAX_RECORD_BYTES},
};
use std::path::Path;

#[test]
fn disk_archive_preserves_canonical_bytes_and_verifies_objects() {
    let source = Path::new("fixtures/archive.json");
    let memory = Archive::load(source).unwrap();
    let disk = DiskArchive::open(source).unwrap();
    assert_eq!(
        disk.canonical_hash().unwrap(),
        discord_migration::hash(&memory).unwrap()
    );
    assert_eq!(
        disk.source_hash,
        discord_migration::file_digest(source).unwrap().0
    );
    let mut output = Vec::new();
    disk.write(&mut output).unwrap();
    assert_eq!(output, serde_json::to_vec(&memory).unwrap());
    disk.validate(Some(Path::new("fixtures"))).unwrap();
    let mut inspection = Vec::new();
    disk.inspect(&mut inspection).unwrap();
    let inspection: serde_json::Value = serde_json::from_slice(&inspection).unwrap();
    assert_eq!(inspection["messages"], memory.messages.len());
    assert_eq!(
        inspection["scope"],
        serde_json::to_value(memory.manifest.scope).unwrap()
    );
    assert_eq!(
        disk.store
            .db
            .query_row("PRAGMA cache_size", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        -8192
    );
    assert_eq!(
        disk.store
            .db
            .query_row("PRAGMA temp_store", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn disk_archive_rejects_duplicate_records_oversized_records_and_dangling_references() {
    let source = std::fs::read_to_string("fixtures/archive.json").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("archive.json");
    let duplicate = source.replace("\"authors\": {", "\"authors\": {\"20\":{\"id\":\"20\",\"name\":\"duplicate\",\"kind\":\"user\",\"avatar\":null},");
    std::fs::write(&path, duplicate).unwrap();
    assert!(DiskArchive::open(&path).is_err());
    let mut data: serde_json::Value = serde_json::from_str(&source).unwrap();
    data["authors"]["20"]["name"] = "x".repeat(MAX_RECORD_BYTES).into();
    std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(DiskArchive::open(&path)
        .err()
        .unwrap()
        .to_string()
        .contains("input limit"));
    let mut data: serde_json::Value = serde_json::from_str(&source).unwrap();
    data["authors"].as_object_mut().unwrap().remove("20");
    std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(DiskArchive::open(&path)
        .err()
        .unwrap()
        .to_string()
        .contains("missing author"));
    std::fs::write(
        &path,
        source.replace("\"manifest\":", "\"manifest\":{},\"manifest\":"),
    )
    .unwrap();
    assert!(DiskArchive::open(&path).is_err());
}

#[test]
fn record_budget_resets_without_limiting_archive_size() {
    let mut archive: serde_json::Value =
        serde_json::from_slice(&std::fs::read("fixtures/archive.json").unwrap()).unwrap();
    for id in ["20", "21"] {
        archive["authors"][id]["name"] = "x".repeat(600_000).into();
    }
    archive["manifest"]["access_observations"] =
        serde_json::json!(["y".repeat(600_000), "z".repeat(600_000)]);
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("archive.json");
    std::fs::write(&source, serde_json::to_vec(&archive).unwrap()).unwrap();
    assert!(std::fs::metadata(&source).unwrap().len() > MAX_RECORD_BYTES as u64);
    let disk = DiskArchive::open(&source).unwrap();
    assert_eq!(disk.store.count("observation").unwrap(), 2);
    assert_eq!(
        disk.canonical_hash().unwrap(),
        discord_migration::hash(&Archive::load(&source).unwrap()).unwrap()
    );
    assert_eq!(
        disk.store
            .db
            .query_row("PRAGMA hard_heap_limit", [], |row| row.get::<_, u64>(0))
            .unwrap(),
        64 * 1024 * 1024
    );
}

#[test]
fn empty_checkpoint_keys_are_not_lost_during_indexed_iteration() {
    let mut archive = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let checkpoint = discord_migration::archive::Checkpoint {
        endpoint: "/channels/10/messages".into(),
        cursor: None,
        page_hash: archive.raw_pages.keys().next().unwrap().clone(),
        retries: 0,
        last_error: None,
    };
    archive.checkpoints.insert(String::new(), checkpoint);
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("archive.json");
    std::fs::write(&source, serde_json::to_vec(&archive).unwrap()).unwrap();
    let disk = DiskArchive::open(&source).unwrap();
    assert_eq!(
        disk.canonical_hash().unwrap(),
        discord_migration::hash(&archive).unwrap()
    );
}
