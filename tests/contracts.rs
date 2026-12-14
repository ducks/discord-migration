use discord_migration::{
    archive::{Archive, Content},
    hash,
    plan::{Approval, Plan, Topic},
    SCHEMA_VERSION,
};
use std::{collections::BTreeMap, path::Path};
fn fixture() -> Archive {
    Archive::load(Path::new("fixtures/archive.json")).unwrap()
}
fn plan(a: &Archive) -> Plan {
    Plan {
        destination: Default::default(),
        message_chunks: Default::default(),
        schema_version: SCHEMA_VERSION,
        plan_id: "fixture-plan".into(),
        revision: 1,
        archive_hash: hash(a).unwrap(),
        grouping_version: "fixture".into(),
        categories: BTreeMap::new(),
        identities: BTreeMap::new(),
        topics: a
            .messages
            .values()
            .map(|m| Topic {
                id: m.id.clone(),
                channel_id: m.channel_id.clone(),
                title: "Fixture".into(),
                title_origin: "manual".into(),
                message_ids: vec![m.id.clone()],
            })
            .collect(),
        exclusions: BTreeMap::new(),
        unresolved: vec!["identity and category maps required".into()],
        reviewer_edits: vec![],
        assignment_reasons: BTreeMap::new(),
        acknowledgements: BTreeMap::new(),
        target_limits: Default::default(),
        approval: None,
    }
}
#[test]
fn roundtrip_preserves_unicode_large_ids_empty_content_and_archived_threads() {
    let a = fixture();
    a.verify_objects(Path::new("fixtures")).unwrap();
    let decoded: Archive = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert_eq!(hash(&a).unwrap(), hash(&decoded).unwrap());
    assert!(decoded.channels["11"].archived);
    assert!(
        matches!(&decoded.messages["18446744073709551615"].content,Content::Available(s) if s.is_empty())
    );
    assert!(
        matches!(&decoded.messages["18446744073709551612"].content,Content::Available(s) if s.contains('🚨'))
    );
    let mut p = plan(&a);
    p.validate(&a).unwrap();
    let mut out = vec![];
    p.write_jsonl(&mut out).unwrap();
    let roundtrip = Plan::read_jsonl(&out[..]).unwrap();
    assert_eq!(p.digest().unwrap(), roundtrip.digest().unwrap());
    p.approval = Some(Approval {
        plan_hash: p.digest().unwrap(),
        target_id: "staging".into(),
        reviewer: "operator".into(),
    });
    assert!(p
        .validate(&a)
        .unwrap_err()
        .to_string()
        .contains("unresolved"));
}
#[test]
fn invalid_versions_references_times_and_missing_content_fail_explicitly() {
    let a = fixture();
    let mut bad = a.clone();
    bad.manifest.schema_version = 2;
    assert!(bad.validate().is_err());
    let mut bad = a.clone();
    bad.authors.clear();
    assert!(bad
        .validate()
        .unwrap_err()
        .to_string()
        .contains("missing author"));
    let mut bad = a.clone();
    bad.raw_pages.clear();
    assert!(bad.validate().is_err());
    let mut bad = a.clone();
    bad.messages.values_mut().next().unwrap().content = Content::Unavailable("".into());
    assert!(bad.validate().is_err());
    let mut bad = a.clone();
    bad.messages.values_mut().next().unwrap().content =
        Content::Unavailable("message content intent unavailable".into());
    bad.validate().unwrap();
    assert_ne!(hash(&bad).unwrap(), hash(&a).unwrap());
    let mut value = serde_json::to_value(&a).unwrap();
    value["future_optional_metadata"] = serde_json::json!({"x":1});
    serde_json::from_value::<Archive>(value)
        .unwrap()
        .validate()
        .unwrap();
}
#[test]
fn accounting_and_archive_binding_reject_silent_loss_and_duplicates() {
    let a = fixture();
    let p = plan(&a);
    let mut bad = p.clone();
    bad.topics.pop();
    assert!(bad
        .validate(&a)
        .unwrap_err()
        .to_string()
        .contains("unaccounted"));
    let mut bad = p.clone();
    bad.topics.push(p.topics[0].clone());
    assert!(bad.validate(&a).is_err());
    let mut bad = p.clone();
    bad.topics[1].message_ids = p.topics[0].message_ids.clone();
    assert!(bad.validate(&a).is_err());
    let mut bad = p.clone();
    bad.archive_hash = "0".repeat(64);
    assert!(bad.validate(&a).is_err());
    let mut bad = p.clone();
    let removed = bad.topics.pop().unwrap();
    bad.exclusions
        .insert(removed.message_ids[0].clone(), "operator excluded".into());
    bad.validate(&a).unwrap();
    bad.approval = Some(Approval {
        plan_hash: bad.digest().unwrap(),
        target_id: "test".into(),
        reviewer: "operator".into(),
    });
    bad.topics[0].title = "changed".into();
    assert!(bad
        .validate(&a)
        .unwrap_err()
        .to_string()
        .contains("invalidated"));
}
#[test]
fn object_verification_rejects_corruption_missing_files_and_escape() {
    let a = fixture();
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy("fixtures/page.json", dir.path().join("page.json")).unwrap();
    std::fs::copy("fixtures/attachment.txt", dir.path().join("attachment.txt")).unwrap();
    a.verify_objects(dir.path()).unwrap();
    std::fs::write(dir.path().join("attachment.txt"), "corrupt").unwrap();
    assert!(a
        .verify_objects(dir.path())
        .unwrap_err()
        .to_string()
        .contains("integrity"));
    std::fs::remove_file(dir.path().join("attachment.txt")).unwrap();
    assert!(a.verify_objects(dir.path()).is_err());
    assert!(discord_migration::object_path(dir.path(), "../page.json").is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd", dir.path().join("escape")).unwrap();
        assert!(discord_migration::object_path(dir.path(), "escape").is_err());
    }
}
#[test]
fn cli_validates_offline_and_returns_failure_for_bad_input() {
    let bin = env!("CARGO_BIN_EXE_discord-migration");
    let output = std::process::Command::new(bin)
        .args([
            "validate",
            "--archive",
            "fixtures/archive.json",
            "--objects",
            "fixtures",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!std::process::Command::new(bin)
        .args(["validate", "--archive", "fixtures/page.json"])
        .output()
        .unwrap()
        .status
        .success());
}
