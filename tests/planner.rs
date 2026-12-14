use discord_migration::{
    archive::{Archive, Content},
    planner::{self, Config},
};
use std::path::Path;
fn archive() -> Archive {
    Archive::load(Path::new("fixtures/archive.json")).unwrap()
}
#[test]
fn deterministic_baseline_keeps_native_threads_and_original_bodies() {
    let a = archive();
    let original = discord_migration::hash(&a).unwrap();
    let p = planner::build(&a, &Config::default()).unwrap();
    let again = planner::build(&a, &Config::default()).unwrap();
    assert_eq!(p.digest().unwrap(), again.digest().unwrap());
    assert_eq!(p.topics.len(), 2);
    assert_eq!(
        p.assignment_reasons["18446744073709551614"],
        "explicit same-channel reply"
    );
    assert!(p
        .topics
        .iter()
        .any(|t| t.title == a.channels["11"].name && t.title_origin == "source"));
    assert_eq!(discord_migration::hash(&a).unwrap(), original);
    assert!(!p.unresolved.is_empty());
}
#[test]
fn manual_interleaving_and_exclusions_account_for_every_message() {
    let a = archive();
    let mut config = Config::default();
    config
        .overrides
        .insert("18446744073709551613".into(), "release".into());
    let p = planner::build(&a, &config).unwrap();
    assert_eq!(p.topics.len(), 3);
    let topic = p
        .topics
        .iter()
        .find(|t| t.message_ids.contains(&"18446744073709551612".into()))
        .unwrap();
    assert_eq!(
        topic.message_ids,
        vec!["18446744073709551612", "18446744073709551614"]
    );
    config.exclusions.insert(
        "18446744073709551615".into(),
        "operator excluded native thread".into(),
    );
    let p = planner::build(&a, &config).unwrap();
    p.validate(&a).unwrap();
    assert_eq!(p.topics.len(), 2);
    config.overrides.insert("999".into(), "bad".into());
    assert!(planner::build(&a, &config).is_err());
}
#[test]
fn old_replies_rejoin_groups_but_cross_channel_replies_never_merge() {
    let mut a = archive();
    let m = a.messages.get_mut("18446744073709551614").unwrap();
    m.created_at += chrono::Duration::hours(3);
    a.manifest.cutoff = m.created_at;
    let p = planner::build(&a, &Config::default()).unwrap();
    assert_eq!(p.topics.len(), 2);
    a.messages.get_mut("18446744073709551614").unwrap().reply_to =
        Some("18446744073709551615".into());
    let p = planner::build(&a, &Config::default()).unwrap();
    assert_eq!(p.topics.len(), 3);
    p.validate(&a).unwrap();
}
#[test]
fn unavailable_content_oversized_posts_and_pending_media_are_review_items() {
    let mut a = archive();
    a.messages.get_mut("18446744073709551612").unwrap().content =
        Content::Unavailable("lost access".into());
    let config = Config {
        max_post_chars: 5,
        native_only: true,
        ..Default::default()
    };
    let p = planner::build(&a, &config).unwrap();
    assert!(p.unresolved.iter().any(|s| s.starts_with("content:")));
    assert!(p.unresolved.iter().any(|s| s.starts_with("size:")));
    assert!(p.unresolved.iter().any(|s| s.starts_with("grouping:")));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plan.jsonl");
    planner::write_new(&p, &path).unwrap();
    assert!(planner::write_new(&p, &path).is_err());
}
// Live Discord posts a thread start notice (type 18, sharing the thread's ID) in the
// parent channel and member join notices (type 7). Both are structure, not posts.
fn with_structural_notices(mut a: Archive) -> Archive {
    let mut notice = a.messages["18446744073709551612"].clone();
    notice.id = "11".into();
    notice.source_type = 18;
    notice.content = Content::Available("fixture-11".into());
    notice.reply_to = None;
    a.messages.insert(notice.id.clone(), notice.clone());
    let mut orphan = notice.clone();
    orphan.id = "12".into();
    a.messages.insert(orphan.id.clone(), orphan);
    let mut join = notice;
    join.id = "13".into();
    join.source_type = 7;
    join.content = Content::Available(String::new());
    a.messages.insert(join.id.clone(), join);
    a
}
#[test]
fn thread_start_and_join_notices_are_structural_exclusions() {
    let a = with_structural_notices(archive());
    let p = planner::build(&a, &Config::default()).unwrap();
    p.validate(&a).unwrap();
    assert_eq!(
        p.exclusions["11"],
        "structural: thread start notice; thread 11 is its own topic"
    );
    assert_eq!(
        p.exclusions["12"],
        "structural: thread start notice; thread outside archive scope"
    );
    assert_eq!(p.exclusions["13"], "structural: member join notice");
    assert!(p.topics.iter().all(|t| t
        .message_ids
        .iter()
        .all(|id| !["11", "12", "13"].contains(&id.as_str()))));
    assert!(!p.unresolved.iter().any(|i| i.starts_with("message:")));
    assert_eq!(p.topics.len(), 2);

    let mut config = Config::default();
    config
        .exclusions
        .insert("13".into(), "operator reason".into());
    config.overrides.insert("12".into(), "kept".into());
    let p = planner::build(&a, &config).unwrap();
    assert_eq!(p.exclusions["13"], "operator reason");
    assert!(!p.exclusions.contains_key("12"));
    assert!(p
        .unresolved
        .contains(&"message:12: unsupported Discord message type 18".to_string()));
}
