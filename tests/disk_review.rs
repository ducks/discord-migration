use discord_migration::{
    archive::Archive,
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    disk_review::DiskReview,
    plan::{Category, Identity, Plan},
    planner,
    review::{Action, Review},
};
use std::path::Path;
fn compare(old: &Review, new: &DiskReview) {
    assert_eq!(old.plan.digest().unwrap(), new.plan.digest().unwrap());
    assert_eq!(
        discord_migration::hash(&old.plan).unwrap(),
        new.plan.full_digest().unwrap()
    );
}
fn apply(old: &mut Review, new: &mut DiskReview, action: Action) {
    let again = serde_json::from_value(serde_json::to_value(&action).unwrap()).unwrap();
    old.apply(old.plan.revision, action).unwrap();
    new.apply(new.plan.header.revision, again).unwrap();
    compare(old, new);
}
#[test]
fn disk_review_matches_actions_approval_undo_restart_and_legacy_journals() {
    let root = tempfile::tempdir().unwrap();
    let archive = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let config = planner::Config {
        native_only: true,
        max_topic_posts: 2,
        ..Default::default()
    };
    let plan = planner::build(&archive, &config).unwrap();
    let initial = root.path().join("initial.jsonl");
    planner::write_new(&plan, &initial).unwrap();
    let mut old = Review::open(archive.clone(), plan.clone(), &root.path().join("old")).unwrap();
    let mut disk = DiskReview::open(
        DiskPlan::read_jsonl(
            DiskArchive::open(Path::new("fixtures/archive.json")).unwrap(),
            &initial,
        )
        .unwrap(),
        &root.path().join("disk"),
    )
    .unwrap();
    compare(&old, &disk);
    let first = old.plan.topics[0].id.clone();
    apply(
        &mut old,
        &mut disk,
        Action::Rename {
            topic_id: first.clone(),
            title: "Renamed".into(),
        },
    );
    let before = disk.digest.clone();
    assert!(disk.apply(1, Action::Undo).is_err());
    assert_eq!(disk.digest, before);
    assert!(disk
        .apply(
            disk.plan.header.revision,
            Action::Acknowledge {
                issue: "unknown".into(),
                reason: "test".into()
            }
        )
        .is_err());
    compare(&old, &disk);
    apply(
        &mut old,
        &mut disk,
        Action::Move {
            message_ids: vec!["18446744073709551612".into()],
            target_topic_id: None,
        },
    );
    apply(&mut old, &mut disk, Action::Undo);
    apply(
        &mut old,
        &mut disk,
        Action::ConfirmTopic { topic_id: first },
    );
    apply(
        &mut old,
        &mut disk,
        Action::SplitMessage {
            message_id: "18446744073709551612".into(),
            max_chars: 10,
        },
    );
    apply(&mut old, &mut disk, Action::Undo);
    apply(
        &mut old,
        &mut disk,
        Action::Exclude {
            message_ids: vec!["18446744073709551613".into()],
            reason: "test".into(),
        },
    );
    apply(&mut old, &mut disk, Action::Undo);
    let ids: Vec<_> = old
        .plan
        .topics
        .iter()
        .filter(|t| t.channel_id == "10")
        .map(|t| t.id.clone())
        .collect();
    if ids.len() > 1 {
        apply(
            &mut old,
            &mut disk,
            Action::Merge {
                target_topic_id: ids[0].clone(),
                topic_ids: ids,
            },
        );
    }
    apply(&mut old, &mut disk, Action::Undo);
    for (id, channel) in &archive.channels {
        apply(
            &mut old,
            &mut disk,
            Action::MapCategory {
                source_id: id.clone(),
                category: Category {
                    target_key: id.clone(),
                    name: channel.name.clone(),
                    audience: channel.audience.clone(),
                    public: false,
                    target_group_ids: vec![3],
                },
            },
        );
    }
    for id in archive.authors.keys() {
        apply(
            &mut old,
            &mut disk,
            Action::MapIdentity {
                source_id: id.clone(),
                identity: Identity::Placeholder {
                    username: format!("fixture_{id}"),
                },
            },
        );
    }
    for topic in old.plan.topics.clone() {
        apply(
            &mut old,
            &mut disk,
            Action::ConfirmTopic { topic_id: topic.id },
        );
    }
    for issue in old.plan.unresolved.clone() {
        apply(
            &mut old,
            &mut disk,
            Action::Acknowledge {
                issue,
                reason: "fixture".into(),
            },
        );
    }
    apply(
        &mut old,
        &mut disk,
        Action::Approve {
            target_id: "http://test.localhost".into(),
            reviewer: "fixture".into(),
        },
    );
    let exported = disk.export().unwrap();
    assert_eq!(disk.export().unwrap(), exported);
    let roundtrip = Plan::read_jsonl(std::io::BufReader::new(
        std::fs::File::open(exported).unwrap(),
    ))
    .unwrap();
    assert_eq!(roundtrip.digest().unwrap(), old.plan.digest().unwrap());
    drop(disk);
    let mut disk = DiskReview::open(
        DiskPlan::read_jsonl(
            DiskArchive::open(Path::new("fixtures/archive.json")).unwrap(),
            &initial,
        )
        .unwrap(),
        &root.path().join("disk"),
    )
    .unwrap();
    compare(&old, &disk);
    let legacy = DiskReview::open(
        DiskPlan::read_jsonl(
            DiskArchive::open(Path::new("fixtures/archive.json")).unwrap(),
            &initial,
        )
        .unwrap(),
        &root.path().join("old"),
    )
    .unwrap();
    compare(&old, &legacy);
    apply(&mut old, &mut disk, Action::Undo);
    apply(&mut old, &mut disk, Action::Undo);
    assert_eq!(disk.state(999).unwrap()["topics"], serde_json::json!([]));
}

#[test]
fn undo_tampering_and_failed_publication_roll_back_live_state() {
    let root = tempfile::tempdir().unwrap();
    let plan = DiskPlan::build(
        DiskArchive::open(Path::new("fixtures/archive.json")).unwrap(),
        &Default::default(),
    )
    .unwrap();
    let mut review = DiskReview::open(plan, root.path()).unwrap();
    let topic = review.state(0).unwrap()["topics"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    review
        .apply(
            1,
            Action::Rename {
                topic_id: topic.clone(),
                title: "changed".into(),
            },
        )
        .unwrap();
    let before = review.plan.full_digest().unwrap();
    let baseline = root.path().join("baseline.json");
    let original = std::fs::read(&baseline).unwrap();
    let mut data: serde_json::Value = serde_json::from_slice(&original).unwrap();
    data["plan_id"] = serde_json::json!("tampered");
    std::fs::write(&baseline, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(review.apply(2, Action::Undo).is_err());
    assert_eq!(review.plan.full_digest().unwrap(), before);
    std::fs::write(&baseline, original).unwrap();
    let collision = root.path().join("revision-00000000000000000003.json");
    std::fs::write(&collision, b"{}").unwrap();
    assert!(review
        .apply(
            2,
            Action::Rename {
                topic_id: topic,
                title: "will not publish".into()
            }
        )
        .is_err());
    assert_eq!(review.plan.full_digest().unwrap(), before);
    std::fs::remove_file(collision).unwrap();
    review.apply(2, Action::Undo).unwrap();
}

#[test]
fn large_records_and_many_chunks_are_paged_without_skipping_items() {
    let root = tempfile::tempdir().unwrap();
    let mut archive = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    for author in archive.authors.values_mut() {
        author.name = "a".repeat(900_000);
    }
    let attachment = archive.attachments.keys().next().unwrap().clone();
    archive.attachments.get_mut(&attachment).unwrap().filename = "f".repeat(900_000);
    for message in archive.messages.values_mut() {
        message.channel_id = "10".into();
        message.content = discord_migration::archive::Content::Available("x".repeat(900_000));
        message.attachment_ids = vec![attachment.clone()];
    }
    let source = root.path().join("archive.json");
    std::fs::write(&source, serde_json::to_vec(&archive).unwrap()).unwrap();
    let plan = DiskPlan::build(DiskArchive::open(&source).unwrap(), &Default::default()).unwrap();
    let mut review = DiskReview::open(plan, &root.path().join("journal")).unwrap();
    let topic = review.state(0).unwrap()["topics"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = review.messages(&topic, 0).unwrap();
    let count = first["items"].as_array().unwrap().len();
    assert!(count > 0 && count < 4);
    let second = review.messages(&topic, count).unwrap();
    assert_eq!(count + second["items"].as_array().unwrap().len(), 4);
    let id = archive.messages.keys().next().unwrap().clone();
    review
        .apply(
            1,
            Action::SplitMessage {
                message_id: id.clone(),
                max_chars: 1000,
            },
        )
        .unwrap();
    let page = review.messages(&topic, 0).unwrap();
    assert_eq!(page["items"][0]["chunks"].as_array().unwrap().len(), 50);
    assert_eq!(page["items"][0]["chunk_count"], 900);
    let details = review.details(&id, "chunks", 850).unwrap();
    assert_eq!(details["items"].as_array().unwrap().len(), 50);
    assert_eq!(details["total"], 900);
}
