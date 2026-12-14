use discord_migration::{
    archive::Archive,
    bundle,
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    plan::{Approval, Category, Destination, Identity, Plan},
    planner,
};
use std::path::Path;

#[test]
fn chat_destination_is_hash_bound_and_matches_disk_planner() {
    let archive = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let mut config = planner::Config {
        destination: Destination::Chat,
        max_topic_posts: 1,
        native_only: true,
        ..Default::default()
    };
    for (id, ch) in &archive.channels {
        config.categories.insert(
            id.clone(),
            Category {
                target_key: "chat-fixture".into(),
                name: "Chat fixture".into(),
                audience: ch.audience.clone(),
                target_group_ids: vec![3],
                public: false,
            },
        );
    }
    for id in archive.authors.keys() {
        config.identities.insert(
            id.clone(),
            Identity::Placeholder {
                username: format!("discord_chat_{id}"),
            },
        );
    }
    let mut plan = planner::build(&archive, &config).unwrap();
    let disk = DiskPlan::build(
        DiskArchive::open(Path::new("fixtures/archive.json")).unwrap(),
        &config,
    )
    .unwrap();
    assert_eq!(plan.digest().unwrap(), disk.digest().unwrap());
    assert_eq!(plan.topics.len(), 2);
    assert!(!plan
        .unresolved
        .iter()
        .any(|s| s.starts_with("grouping:") || s.starts_with("topic-size:")));
    let temp = tempfile::tempdir().unwrap();
    disk.write_new(&temp.path().join("plan.jsonl")).unwrap();
    let loaded = DiskPlan::read_jsonl(
        DiskArchive::open(Path::new("fixtures/archive.json")).unwrap(),
        &temp.path().join("plan.jsonl"),
    )
    .unwrap();
    assert_eq!(loaded.header.destination, Destination::Chat);
    assert_eq!(loaded.digest().unwrap(), plan.digest().unwrap());
    assert_eq!(
        Plan::read_jsonl(std::io::BufReader::new(
            std::fs::File::open(temp.path().join("plan.jsonl")).unwrap()
        ))
        .unwrap()
        .destination,
        Destination::Chat
    );
    for issue in &plan.unresolved {
        plan.acknowledgements
            .insert(issue.clone(), "fixture".into());
    }
    plan.unresolved.clear();
    plan.approval = Some(Approval {
        plan_hash: plan.digest().unwrap(),
        target_id: "http://test.localhost".into(),
        reviewer: "fixture".into(),
    });
    plan.validate(&archive).unwrap();
    let mut changed = plan.clone();
    changed.destination = Destination::Topics;
    assert!(changed.validate(&archive).is_err());
    let mut invalid = plan.clone();
    invalid.categories.get_mut("11").unwrap().target_key = "private-thread".into();
    invalid.approval.as_mut().unwrap().plan_hash = invalid.digest().unwrap();
    assert!(invalid.validate(&archive).is_err());
    let mut editable = plan.clone();
    editable.approval = None;
    let mut review = discord_migration::review::Review::open(
        archive.clone(),
        editable,
        &temp.path().join("journal"),
    )
    .unwrap();
    assert!(review
        .apply(
            1,
            discord_migration::review::Action::Rename {
                topic_id: plan.topics[0].id.clone(),
                title: "ignored chat title".into()
            }
        )
        .is_err());
    let target = temp.path().join("bundle");
    bundle::build(&archive, &plan, Path::new("fixtures"), &target).unwrap();
    assert_eq!(
        discord_migration::disk_bundle::validate(&target)
            .unwrap()
            .header
            .destination,
        Destination::Chat
    );
    let loaded = DiskPlan::read_json(
        DiskArchive::open(&target.join("archive.json")).unwrap(),
        &target.join("plan.json"),
    )
    .unwrap();
    assert_eq!(loaded.header.destination, Destination::Chat);
    assert_eq!(loaded.digest().unwrap(), plan.digest().unwrap());
    assert_eq!(
        bundle::validate(&target).unwrap().1.destination,
        Destination::Chat
    );
    if let Ok(output) = std::env::var("DISCORD_MIGRATION_CHAT_BUNDLE") {
        bundle::build(&archive, &plan, Path::new("fixtures"), Path::new(&output)).unwrap();
        let mut text = archive.clone();
        text.attachments.clear();
        for message in text.messages.values_mut() {
            message.attachment_ids.clear();
        }
        plan.archive_hash = discord_migration::hash(&text).unwrap();
        plan.approval.as_mut().unwrap().plan_hash = plan.digest().unwrap();
        bundle::build(
            &text,
            &plan,
            Path::new("fixtures"),
            Path::new(&format!("{output}-text")),
        )
        .unwrap();
    }
}
