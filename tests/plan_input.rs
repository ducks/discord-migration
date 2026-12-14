use discord_migration::{
    archive::{Archive, AttachmentState, Content},
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    plan::{Approval, Category, Identity, Plan},
    planner::{self, Config},
};
use std::path::Path;

fn fixture() -> Archive {
    Archive::load(Path::new("fixtures/archive.json")).unwrap()
}
fn indexed(archive: &Archive, plan: &Plan, jsonl: bool) -> anyhow::Result<DiskPlan> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("archive.json");
    let input = directory.path().join("plan");
    std::fs::write(&source, serde_json::to_vec(archive)?)?;
    if jsonl {
        plan.write_jsonl(std::fs::File::create(&input)?)?;
    } else {
        std::fs::write(&input, serde_json::to_vec(plan)?)?;
    }
    let archive = DiskArchive::open(&source)?;
    if jsonl {
        DiskPlan::read_jsonl(archive, &input)
    } else {
        DiskPlan::read_json(archive, &input)
    }
}
fn approved(archive: &Archive) -> Plan {
    let mut config = Config::default();
    for (id, channel) in &archive.channels {
        config.categories.insert(
            id.clone(),
            Category {
                target_key: id.clone(),
                name: channel.name.clone(),
                audience: channel.audience.clone(),
                target_group_ids: vec![42],
                public: false,
            },
        );
    }
    for id in archive.authors.keys() {
        config.identities.insert(
            id.clone(),
            Identity::Placeholder {
                username: format!("source_{id}"),
            },
        );
    }
    let mut plan = planner::build(archive, &config).unwrap();
    for issue in std::mem::take(&mut plan.unresolved) {
        plan.acknowledgements
            .insert(issue, "Reviewed source loss".into());
    }
    reapprove(&mut plan);
    plan.validate(archive).unwrap();
    plan
}
fn reapprove(plan: &mut Plan) {
    plan.approval = Some(Approval {
        plan_hash: plan.digest().unwrap(),
        target_id: "https://target.example".into(),
        reviewer: "operator".into(),
    });
}

#[test]
fn input_preserves_arbitrary_topic_and_warning_order_and_duplicate_warnings() {
    let archive = fixture();
    let mut plan = planner::build(&archive, &Config::default()).unwrap();
    plan.topics.reverse();
    plan.unresolved.reverse();
    plan.unresolved.push(plan.unresolved[0].clone());
    plan.unresolved.push(String::new());
    plan.assignment_reasons
        .insert(String::new(), "Empty metadata key".into());
    plan.acknowledgements
        .insert(String::new(), "Unused acknowledgement".into());
    for jsonl in [false, true] {
        let disk = indexed(&archive, &plan, jsonl).unwrap();
        assert_eq!(disk.digest().unwrap(), plan.digest().unwrap());
        let mut bytes = Vec::new();
        disk.write_json(&mut bytes).unwrap();
        assert_eq!(bytes, serde_json::to_vec(&plan).unwrap());
    }
}

#[test]
fn approved_input_checks_accounting_mappings_and_limits_even_when_rehashed() {
    let archive = fixture();
    let baseline = approved(&archive);
    for jsonl in [false, true] {
        assert_eq!(
            indexed(&archive, &baseline, jsonl)
                .unwrap()
                .digest()
                .unwrap(),
            baseline.digest().unwrap()
        );
    }
    let mut invalid = baseline.clone();
    let duplicate = invalid.topics[0].message_ids[0].clone();
    invalid.topics[0].message_ids.push(duplicate);
    reapprove(&mut invalid);
    assert!(indexed(&archive, &invalid, false).is_err());
    let mut invalid = baseline.clone();
    invalid.identities.remove("20");
    reapprove(&mut invalid);
    assert!(indexed(&archive, &invalid, false)
        .err()
        .unwrap()
        .to_string()
        .contains("identity mapping"));
    let mut invalid = baseline.clone();
    invalid.acknowledgements.clear();
    reapprove(&mut invalid);
    assert!(indexed(&archive, &invalid, false)
        .err()
        .unwrap()
        .to_string()
        .contains("source scope"));
    let mut invalid = baseline.clone();
    invalid.target_limits.post_chars = 1;
    reapprove(&mut invalid);
    assert!(indexed(&archive, &invalid, false)
        .err()
        .unwrap()
        .to_string()
        .contains("target limit"));
    let mut invalid = baseline.clone();
    invalid.target_limits.topic_posts = 1;
    reapprove(&mut invalid);
    assert!(indexed(&archive, &invalid, false)
        .err()
        .unwrap()
        .to_string()
        .contains("topic exceeds"));
    let mut invalid = baseline.clone();
    invalid.categories.get_mut("10").unwrap().audience = "different".into();
    reapprove(&mut invalid);
    assert!(indexed(&archive, &invalid, false)
        .err()
        .unwrap()
        .to_string()
        .contains("audience mismatch"));
    let mut invalid = baseline;
    invalid.topics[0].title = "Changed after approval".into();
    assert!(indexed(&archive, &invalid, false)
        .err()
        .unwrap()
        .to_string()
        .contains("approval invalidated"));
}

#[test]
fn unavailable_media_and_content_still_need_explicit_acknowledgements() {
    let mut archive = fixture();
    let mut plan = approved(&archive);
    archive.attachments.values_mut().next().unwrap().status = AttachmentState::Pending;
    plan.archive_hash = discord_migration::hash(&archive).unwrap();
    reapprove(&mut plan);
    assert!(indexed(&archive, &plan, false)
        .err()
        .unwrap()
        .to_string()
        .contains("unavailable media"));
    let mut archive = fixture();
    let mut plan = approved(&archive);
    archive
        .messages
        .get_mut("18446744073709551612")
        .unwrap()
        .content = Content::Unavailable("lost access".into());
    plan.archive_hash = discord_migration::hash(&archive).unwrap();
    reapprove(&mut plan);
    assert!(indexed(&archive, &plan, false)
        .err()
        .unwrap()
        .to_string()
        .contains("unavailable content"));
}

#[test]
fn acknowledgement_prefixes_preserve_unicode_and_reject_whitespace_reasons() {
    let mut archive = fixture();
    archive.manifest.access_observations = vec!["Permission evidence: café\0suffix".into()];
    let mut plan = approved(&archive);
    assert_eq!(
        indexed(&archive, &plan, false).unwrap().digest().unwrap(),
        plan.digest().unwrap()
    );
    for reason in plan.acknowledgements.values_mut() {
        *reason = "\u{a0}".into();
    }
    reapprove(&mut plan);
    assert!(indexed(&archive, &plan, false)
        .err()
        .unwrap()
        .to_string()
        .contains("source scope"));
}

#[test]
fn jsonl_headers_and_chunk_arrays_can_exceed_the_individual_record_limit() {
    let mut archive = fixture();
    let id = "18446744073709551612";
    archive.messages.get_mut(id).unwrap().content = Content::Available("a".repeat(270_000));
    let mut plan = planner::build(&archive, &Config::default()).unwrap();
    plan.message_chunks
        .insert(id.into(), vec!["a".into(); 270_000]);
    plan.reviewer_edits = vec!["Synthetic review event across buffer boundaries".into(); 1000];
    let disk = indexed(&archive, &plan, true).unwrap();
    assert_eq!(disk.digest().unwrap(), plan.digest().unwrap());
    let parts: u64 = disk
        .store()
        .db
        .query_row("SELECT count(*) FROM chunks", [], |row| row.get(0))
        .unwrap();
    assert_eq!(parts, 270_000);
}
