use discord_migration::{
    archive::Archive,
    disk_archive::DiskArchive,
    disk_plan::DiskPlan,
    plan::{Category, Identity, Plan},
    planner::{self, Config},
};
use std::path::Path;

fn compare(archive: &Archive, config: &Config) {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("archive.json");
    std::fs::write(&source, serde_json::to_vec(archive).unwrap()).unwrap();
    let expected = planner::build(archive, config);
    let actual = DiskPlan::build(DiskArchive::open(&source).unwrap(), config);
    if expected.is_err() {
        assert!(actual.is_err());
        return;
    }
    let expected = expected.unwrap();
    let actual = actual.unwrap();
    assert_eq!(actual.digest().unwrap(), expected.digest().unwrap());
    let mut bytes = Vec::new();
    actual.write_json(&mut bytes).unwrap();
    assert_eq!(bytes, serde_json::to_vec(&expected).unwrap());
    let output = directory.path().join("plan.jsonl");
    actual.write_new(&output).unwrap();
    assert!(actual.write_new(&output).is_err());
    let restored = Plan::read_jsonl(std::io::BufReader::new(
        std::fs::File::open(&output).unwrap(),
    ))
    .unwrap();
    assert_eq!(restored.digest().unwrap(), expected.digest().unwrap());
    restored.validate(archive).unwrap();
    let indexed = DiskPlan::read_jsonl(DiskArchive::open(&source).unwrap(), &output).unwrap();
    assert_eq!(indexed.digest().unwrap(), expected.digest().unwrap());
    let json = directory.path().join("plan.json");
    std::fs::write(&json, &bytes).unwrap();
    let indexed = DiskPlan::read_json(DiskArchive::open(&source).unwrap(), &json).unwrap();
    assert_eq!(indexed.digest().unwrap(), expected.digest().unwrap());
    assert_eq!(
        indexed.source_hash.unwrap(),
        discord_migration::file_digest(&json).unwrap().0
    );
}

#[test]
fn disk_planning_matches_existing_groups_warnings_mappings_and_chunks() {
    let mut archive = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    compare(&archive, &Config::default());
    compare(
        &with_structural_notices(archive.clone()),
        &Config::default(),
    );
    compare(
        &archive,
        &Config {
            native_only: true,
            max_post_chars: 5,
            max_topic_posts: 1,
            ..Default::default()
        },
    );
    let mut config = Config::default();
    config
        .overrides
        .insert("18446744073709551613".into(), "release".into());
    config
        .exclusions
        .insert("18446744073709551615".into(), "excluded".into());
    config
        .identities
        .insert("20".into(), Identity::Existing { target_user_id: 42 });
    config.categories.insert(
        "10".into(),
        Category {
            target_key: "one".into(),
            name: "One".into(),
            audience: archive.channels["10"].audience.clone(),
            target_group_ids: vec![42],
            public: false,
        },
    );
    compare(&archive, &config);
    let id = "18446744073709551612";
    let discord_migration::archive::Content::Available(body) = &archive.messages[id].content else {
        panic!()
    };
    config.message_chunks.insert(
        id.into(),
        vec![
            body.chars().take(3).collect(),
            body.chars().skip(3).collect(),
        ],
    );
    compare(&archive, &config);
    archive
        .messages
        .get_mut("18446744073709551614")
        .unwrap()
        .created_at += chrono::Duration::hours(3);
    archive.manifest.cutoff = archive.messages["18446744073709551614"].created_at;
    compare(&archive, &config);
    config.identities.insert(
        "21".into(),
        Identity::Placeholder {
            username: "reserved".into(),
        },
    );
    config.identities.insert(
        "20".into(),
        Identity::Placeholder {
            username: "RESERVED".into(),
        },
    );
    compare(&archive, &config);
}
fn with_structural_notices(mut a: Archive) -> Archive {
    let mut notice = a.messages["18446744073709551612"].clone();
    notice.id = "11".into();
    notice.source_type = 18;
    notice.reply_to = None;
    a.messages.insert(notice.id.clone(), notice.clone());
    let mut join = notice;
    join.id = "13".into();
    join.source_type = 7;
    a.messages.insert(join.id.clone(), join);
    a
}
#[test]
fn unmapped_posting_authors_get_placeholders_by_default() {
    let mut a = with_structural_notices(Archive::load(Path::new("fixtures/archive.json")).unwrap());
    // An author whose only message is an excluded join notice gets no account.
    let mut lurker = a.authors["20"].clone();
    lurker.id = "22".into();
    a.authors.insert("22".into(), lurker);
    a.messages.get_mut("13").unwrap().author_id = "22".into();
    let plan = planner::build(&a, &Config::default()).unwrap();
    assert!(!plan.unresolved.iter().any(|i| i.starts_with("identity:")));
    assert!(!plan.identities.contains_key("22"));
    for (id, identity) in &plan.identities {
        assert!(matches!(identity, Identity::Placeholder { .. }), "{id}");
    }
    // Explicit mappings win and their usernames are reserved.
    let mut config = Config::default();
    config.identities.insert(
        "20".into(),
        Identity::Placeholder {
            username: "reader-21".into(),
        },
    );
    let plan = planner::build(&a, &config).unwrap();
    assert!(
        matches!(&plan.identities["20"], Identity::Placeholder { username } if username == "reader-21")
    );
    if let Some(Identity::Placeholder { username }) = plan.identities.get("21") {
        assert_ne!(username, "reader-21");
    }
    compare(&a, &config);
    compare(&a, &Config::default());
    // The explicit policy still requires a decision per author.
    let explicit = Config {
        identity_policy: discord_migration::plan::IdentityPolicy::Explicit,
        ..Default::default()
    };
    let plan = planner::build(&a, &explicit).unwrap();
    assert!(plan.unresolved.iter().any(|i| i.starts_with("identity:")));
    compare(&a, &explicit);
}
#[test]
fn unmapped_channels_get_staff_categories_by_default() {
    use discord_migration::plan::{CategoryPolicy, STAFF_GROUP_ID};
    let a = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let plan = planner::build(&a, &Config::default()).unwrap();
    assert!(!plan.unresolved.iter().any(|i| i.starts_with("category:")));
    let channel = &plan.categories["10"];
    assert_eq!(channel.target_key, "discord-channel-10");
    assert_eq!(channel.name, a.channels["10"].name);
    assert_eq!(channel.target_group_ids, [STAFF_GROUP_ID]);
    assert!(!channel.public);
    plan.validate(&a).unwrap();
    compare(&a, &Config::default());

    // A thread follows its parent's explicit mapping.
    let mut config = Config::default();
    config.categories.insert(
        "10".into(),
        Category {
            target_key: "general".into(),
            name: "General".into(),
            audience: a.channels["10"].audience.clone(),
            target_group_ids: vec![41],
            public: false,
        },
    );
    let plan = planner::build(&a, &config).unwrap();
    let thread = &plan.categories["11"];
    assert_eq!(
        (
            thread.target_key.as_str(),
            thread.target_group_ids.as_slice()
        ),
        ("general", [41].as_slice())
    );
    compare(&a, &config);

    // A private thread with its own audience still needs a decision.
    let mut private = a.clone();
    private.channels.get_mut("11").unwrap().audience = "source-channel:11".into();
    let plan = planner::build(&private, &Config::default()).unwrap();
    assert!(!plan.categories.contains_key("11"));
    assert!(plan
        .unresolved
        .iter()
        .any(|i| i.starts_with("category:11:")));
    compare(&private, &Config::default());

    let explicit = Config {
        category_policy: CategoryPolicy::Explicit,
        ..Default::default()
    };
    let plan = planner::build(&a, &explicit).unwrap();
    assert!(plan.unresolved.iter().any(|i| i.starts_with("category:")));
    compare(&a, &explicit);
}
#[test]
fn pure_acknowledgements_are_excluded_with_a_reason() {
    use discord_migration::{archive::Content, planner::is_acknowledgement};
    let a = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let base = a.messages["18446744073709551613"].clone();
    let with = |text: &str| {
        let mut m = base.clone();
        m.content = Content::Available(text.into());
        m
    };
    for text in [
        "+1",
        "Thanks!",
        "thank you.",
        "ty",
        "lol",
        "👍",
        "🎉 🙏",
        "<:wave:123>",
        "<a:party:9> 👍",
    ] {
        assert!(is_acknowledgement(&with(text)), "{text}");
    }
    // Short answers can carry meaning; anything else, empty bodies and data stay.
    for text in [
        "yes",
        "ok",
        "same here",
        "+1, ship it",
        "thanks, that fixed it",
        "",
        "?",
        "<@20>",
    ] {
        assert!(!is_acknowledgement(&with(text)), "{text}");
    }
    let mut attached = with("+1");
    attached.attachment_ids = vec!["1".into()];
    assert!(!is_acknowledgement(&attached));

    let mut acked = a.clone();
    acked.messages.insert(base.id.clone(), with("thanks!"));
    let plan = planner::build(&acked, &Config::default()).unwrap();
    assert_eq!(plan.exclusions[&base.id], "acknowledgement only");
    compare(&acked, &Config::default());
    // An explicit assignment keeps it, and the policy can be turned off.
    let mut kept = Config::default();
    kept.overrides.insert(base.id.clone(), "keep".into());
    assert!(!planner::build(&acked, &kept)
        .unwrap()
        .exclusions
        .contains_key(&base.id));
    let off = Config {
        exclude_acknowledgements: false,
        ..Default::default()
    };
    assert!(!planner::build(&acked, &off)
        .unwrap()
        .exclusions
        .contains_key(&base.id));
    compare(&acked, &off);
}
