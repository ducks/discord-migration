use discord_migration::{
    archive::{Archive, Content},
    delta,
    plan::{Approval, Category, Identity},
    planner,
};
use std::path::Path;
fn baseline() -> (Archive, discord_migration::plan::Plan) {
    let a = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let mut config = planner::Config::default();
    for (id, ch) in &a.channels {
        config.categories.insert(
            id.clone(),
            Category {
                target_key: id.clone(),
                name: ch.name.clone(),
                audience: ch.audience.clone(),
                target_group_ids: vec![3],
                public: false,
            },
        );
    }
    for id in a.authors.keys() {
        config.identities.insert(
            id.clone(),
            Identity::Placeholder {
                username: format!("fixture_{id}"),
            },
        );
    }
    let mut p = planner::build(&a, &config).unwrap();
    for issue in &p.unresolved {
        p.acknowledgements
            .insert(issue.clone(), "fixture source reviewed".into());
    }
    p.unresolved.clear();
    p.approval = Some(Approval {
        plan_hash: p.digest().unwrap(),
        target_id: "staging".into(),
        reviewer: "fixture".into(),
    });
    (a, p)
}
#[test]
fn observation_transport_changes_do_not_appear_as_message_edits() {
    let (a, p) = baseline();
    let mut b = a.clone();
    for m in b.messages.values_mut() {
        m.observed_at += chrono::Duration::minutes(1);
    }
    for item in b.attachments.values_mut() {
        item.source_url = "https://cdn.discordapp.com/new-expiring-token".into();
    }
    let report = delta::compare(&a, &b, &p).unwrap();
    assert!(report["edited"].as_array().unwrap().is_empty());
    assert!(report["media_changes"].as_array().unwrap().is_empty());
    assert_eq!(
        report["rebase"]["pinned_assignments"]
            .as_object()
            .unwrap()
            .len(),
        4
    );
}
#[test]
fn absence_is_not_deletion_and_existing_manual_assignments_remain_pinned() {
    let (a, p) = baseline();
    let original = p.digest().unwrap();
    let mut b = a.clone();
    let id = "18446744073709551612";
    b.messages.get_mut(id).unwrap().content = Content::Available("observed edit".into());
    let mut added = b.messages[id].clone();
    added.id = "2".into();
    b.messages.insert("2".into(), added);
    b.messages.remove("18446744073709551615");
    let report = delta::compare(&a, &b, &p).unwrap();
    assert_eq!(report["added"], serde_json::json!(["2"]));
    assert_eq!(report["edited"][0]["id"], id);
    assert_eq!(
        report["not_observed"],
        serde_json::json!(["18446744073709551615"])
    );
    assert_eq!(report["confirmed_deletions"], serde_json::json!([]));
    assert!(!report["rebase"]["conflicts"].as_array().unwrap().is_empty());
    assert!(report["rebase"]["approval"].is_null());
    assert_eq!(p.digest().unwrap(), original);
    assert_eq!(report["rebase"]["pinned_assignments"][id], p.topics[0].id);
    b.manifest.guild_id = "2".into();
    assert!(delta::compare(&a, &b, &p).is_err());
}

#[test]
fn raw_interaction_changes_and_missing_evidence_require_review() {
    use discord_migration::{archive::RawPage, digest};
    let (mut a, _) = baseline();
    let old_root = tempfile::tempdir().unwrap();
    let new_root = tempfile::tempdir().unwrap();
    let raw: Vec<_> = a
        .messages
        .keys()
        .map(|id| serde_json::json!({"id":id,"reactions":[]}))
        .collect();
    let mut changed = raw.clone();
    changed[0]["reactions"] = serde_json::json!([{"count":2,"emoji":{"name":"yes"}}]);
    let write = |archive: &mut Archive, root: &Path, raw: &[serde_json::Value]| {
        let bytes = serde_json::to_vec(raw).unwrap();
        std::fs::write(root.join("messages.json"), &bytes).unwrap();
        archive.raw_pages.clear();
        archive.raw_pages.insert(
            digest(&bytes),
            RawPage {
                path: "messages.json".into(),
                sha256: digest(&bytes),
                bytes: bytes.len() as u64,
            },
        );
        archive.checkpoints.clear();
        archive.attachments.clear();
        for m in archive.messages.values_mut() {
            m.raw_page = digest(&bytes);
            m.attachment_ids.clear();
        }
    };
    write(&mut a, old_root.path(), &raw);
    let mut b = a.clone();
    write(&mut b, new_root.path(), &changed);
    let (_, original) = baseline();
    let config = planner::Config {
        categories: original.categories,
        identities: original.identities,
        ..Default::default()
    };
    let mut p = planner::build(&a, &config).unwrap();
    for issue in &p.unresolved {
        p.acknowledgements
            .insert(issue.clone(), "fixture reviewed".into());
    }
    p.unresolved.clear();
    p.approval = Some(Approval {
        plan_hash: p.digest().unwrap(),
        target_id: "staging".into(),
        reviewer: "fixture".into(),
    });
    let result = delta::compare_objects(&a, &b, &p, old_root.path(), new_root.path()).unwrap();
    assert_disk_parity(&a, &b, &p, old_root.path(), new_root.path(), &result);
    assert_eq!(result["edited"], serde_json::json!([]));
    assert_eq!(result["raw_feature_changes"].as_array().unwrap().len(), 1);
    assert_eq!(result["raw_feature_coverage"]["after"], 4);
    let mut edited = b.clone();
    let first = edited.messages.keys().next().unwrap().clone();
    edited.messages.get_mut(&first).unwrap().content = Content::Available("changed body".into());
    let mut added = edited.messages[&first].clone();
    added.id = "2".into();
    edited.messages.insert("2".into(), added);
    edited.messages.remove("18446744073709551615");
    edited.channels.values_mut().next().unwrap().name = "changed channel".into();
    let changed_report =
        delta::compare_objects(&a, &edited, &p, old_root.path(), new_root.path()).unwrap();
    assert_disk_parity(
        &a,
        &edited,
        &p,
        old_root.path(),
        new_root.path(),
        &changed_report,
    );
    write(&mut b, new_root.path(), &changed[1..]);
    let result = delta::compare_objects(&a, &b, &p, old_root.path(), new_root.path()).unwrap();
    assert_disk_parity(&a, &b, &p, old_root.path(), new_root.path(), &result);
    assert!(result["rebase"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str().unwrap().contains("raw message unavailable")));
    std::fs::write(new_root.path().join("messages.json"), "corrupt").unwrap();
    assert!(delta::compare_objects(&a, &b, &p, old_root.path(), new_root.path()).is_err());
    let inputs = tempfile::tempdir().unwrap();
    let before = inputs.path().join("before.json");
    let after = inputs.path().join("after.json");
    let plan = inputs.path().join("plan.jsonl");
    let output = inputs.path().join("report.json");
    std::fs::write(&before, serde_json::to_vec(&a).unwrap()).unwrap();
    std::fs::write(&after, serde_json::to_vec(&b).unwrap()).unwrap();
    planner::write_new(&p, &plan).unwrap();
    let baseline = discord_migration::disk_plan::DiskPlan::read_jsonl(
        discord_migration::disk_archive::DiskArchive::open(&before).unwrap(),
        &plan,
    )
    .unwrap();
    let current = discord_migration::disk_archive::DiskArchive::open(&after).unwrap();
    assert!(discord_migration::disk_delta::compare_objects(
        &baseline,
        &current,
        old_root.path(),
        new_root.path(),
        &output,
    )
    .is_err());
    assert!(!output.exists());
}

fn assert_disk_parity(
    a: &Archive,
    b: &Archive,
    p: &discord_migration::plan::Plan,
    old: &Path,
    new: &Path,
    expected: &serde_json::Value,
) {
    use discord_migration::{disk_archive::DiskArchive, disk_delta, disk_plan::DiskPlan};
    let temp = tempfile::tempdir().unwrap();
    let before = temp.path().join("before.json");
    let after = temp.path().join("after.json");
    let plan = temp.path().join("plan.jsonl");
    let output = temp.path().join("report.json");
    std::fs::write(&before, serde_json::to_vec(a).unwrap()).unwrap();
    std::fs::write(&after, serde_json::to_vec(b).unwrap()).unwrap();
    discord_migration::planner::write_new(p, &plan).unwrap();
    let baseline = DiskPlan::read_jsonl(DiskArchive::open(&before).unwrap(), &plan).unwrap();
    let current = DiskArchive::open(&after).unwrap();
    disk_delta::compare_objects(&baseline, &current, old, new, &output).unwrap();
    let actual: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
    assert_eq!(&actual, expected);
    assert!(disk_delta::compare_objects(&baseline, &current, old, new, &output).is_err());
}
