use discord_migration::{
    archive::Archive,
    plan::{Category, Identity},
    planner,
    review::{Action, Review},
};
use std::path::Path;
fn fixture() -> (Archive, discord_migration::plan::Plan) {
    let a = Archive::load(Path::new("fixtures/archive.json")).unwrap();
    let p = planner::build(&a, &Default::default()).unwrap();
    (a, p)
}
fn apply(r: &mut Review, a: Action) {
    r.apply(r.plan.revision, a).unwrap();
}

#[test]
fn refreshing_warnings_preserves_losses_and_clears_excluded_message_issues() {
    let (mut a, _) = fixture();
    let missing = "18446744073709551612";
    let message = a.messages.get_mut(missing).unwrap();
    message.content = discord_migration::archive::Content::Unavailable("lost content".into());
    message.source_type = 6;
    message.reply_to = Some("123".into());
    let p = planner::build(
        &a,
        &planner::Config {
            native_only: true,
            identity_policy: discord_migration::plan::IdentityPolicy::Explicit,
            category_policy: discord_migration::plan::CategoryPolicy::Explicit,
            ..Default::default()
        },
    )
    .unwrap();
    let original = p.unresolved.clone();
    for prefix in [
        "content:",
        "reply:",
        "message:",
        "identity:",
        "category:",
        "grouping:",
        "source-access:",
    ] {
        assert!(
            original.iter().any(|issue| issue.starts_with(prefix)),
            "{prefix}"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let mut r = Review::open(a, p, dir.path()).unwrap();
    let topic_id = r.plan.topics[0].id.clone();
    apply(
        &mut r,
        Action::Rename {
            topic_id,
            title: "Reviewed title".into(),
        },
    );
    assert_eq!(r.plan.unresolved, original);
    apply(
        &mut r,
        Action::Exclude {
            message_ids: vec![missing.into()],
            reason: "Exclude unavailable service message".into(),
        },
    );
    for prefix in ["content:", "reply:", "message:"] {
        assert!(!r
            .plan
            .unresolved
            .iter()
            .any(|issue| issue.starts_with(&format!("{prefix}{missing}:"))));
    }
    assert!(r
        .plan
        .unresolved
        .iter()
        .any(|issue| issue.starts_with("source-access:")));
    apply(&mut r, Action::Undo);
    assert_eq!(r.plan.unresolved, original);
}
#[test]
fn interleaved_edits_preserve_accounting_and_recover_undo() {
    let (a, p) = fixture();
    let dir = tempfile::tempdir().unwrap();
    let mut r = Review::open(a.clone(), p.clone(), dir.path()).unwrap();
    let ids = vec!["18446744073709551614".into(), "18446744073709551612".into()];
    apply(
        &mut r,
        Action::Move {
            message_ids: ids,
            target_topic_id: None,
        },
    );
    let target = r
        .plan
        .topics
        .iter()
        .find(|t| t.message_ids.len() == 2)
        .unwrap()
        .id
        .clone();
    assert_eq!(
        r.plan
            .topics
            .iter()
            .find(|t| t.id == target)
            .unwrap()
            .message_ids,
        vec!["18446744073709551612", "18446744073709551614"]
    );
    let rev = r.plan.revision;
    assert!(r.apply(rev - 1, Action::Undo).is_err());
    assert!(r
        .apply(
            rev,
            Action::Move {
                message_ids: vec!["18446744073709551615".into()],
                target_topic_id: Some(target.clone())
            }
        )
        .is_err());
    let topics = r
        .plan
        .topics
        .iter()
        .filter(|t| t.channel_id == "10")
        .map(|t| t.id.clone())
        .collect();
    apply(
        &mut r,
        Action::Merge {
            topic_ids: topics,
            target_topic_id: target,
        },
    );
    assert_eq!(r.plan.topics.len(), 2);
    drop(r);
    let mut r = Review::open(a.clone(), p, dir.path()).unwrap();
    apply(&mut r, Action::Undo);
    assert_eq!(r.plan.topics.len(), 3);
    r.plan.validate(&a).unwrap();
    assert_eq!(r.export().unwrap(), r.export().unwrap());
}
#[test]
fn approval_binds_mappings_target_and_invalidates_on_edit() {
    let (a, _) = fixture();
    // Exercise explicit category mappings rather than the staff default.
    let p = planner::build(
        &a,
        &planner::Config {
            category_policy: discord_migration::plan::CategoryPolicy::Explicit,
            ..Default::default()
        },
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut r = Review::open(a.clone(), p.clone(), dir.path()).unwrap();
    assert!(r
        .apply(
            r.plan.revision,
            Action::Approve {
                target_id: "staging".into(),
                reviewer: "Jake".into()
            }
        )
        .is_err());
    let issue = r.plan.unresolved[0].clone();
    assert!(r
        .apply(
            r.plan.revision,
            Action::Acknowledge {
                issue,
                reason: "skip mapping".into()
            }
        )
        .is_err());
    for (id, ch) in &a.channels {
        apply(
            &mut r,
            Action::MapCategory {
                source_id: id.clone(),
                category: Category {
                    target_key: id.clone(),
                    name: ch.name.clone(),
                    audience: ch.audience.clone(),
                    target_group_ids: vec![42],
                    public: false,
                },
            },
        );
    }
    for id in a.authors.keys() {
        apply(
            &mut r,
            Action::MapIdentity {
                source_id: id.clone(),
                identity: Identity::Placeholder {
                    username: format!("discord_{id}"),
                },
            },
        );
    }
    for issue in r.plan.unresolved.clone() {
        apply(
            &mut r,
            Action::Acknowledge {
                issue,
                reason: "Reviewed source access".into(),
            },
        );
    }
    assert!(r.plan.unresolved.is_empty(), "{:?}", r.plan.unresolved);
    apply(
        &mut r,
        Action::Approve {
            target_id: "staging".into(),
            reviewer: "Jake".into(),
        },
    );
    assert_eq!(
        r.plan.approval.as_ref().unwrap().plan_hash,
        r.plan.digest().unwrap()
    );
    let topic = r.plan.topics[0].id.clone();
    apply(
        &mut r,
        Action::Rename {
            topic_id: topic,
            title: "Reviewed".into(),
        },
    );
    assert!(r.plan.approval.is_none());
    apply(&mut r, Action::Undo);
    assert!(r.plan.approval.is_none());
    let restored = Review::open(a, p, dir.path()).unwrap();
    assert_eq!(restored.plan.digest().unwrap(), r.plan.digest().unwrap());
}
#[test]
fn media_loss_requires_explicit_reason_and_does_not_relax_size_limits() {
    let (mut a, _) = fixture();
    for item in a.attachments.values_mut() {
        item.status = discord_migration::archive::AttachmentState::Missing {
            reason: "404".into(),
        };
    }
    let p = planner::build(&a, &Default::default()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut r = Review::open(a, p, dir.path()).unwrap();
    let issue = r
        .plan
        .unresolved
        .iter()
        .find(|s| s.starts_with("media:"))
        .unwrap()
        .clone();
    assert!(r
        .apply(
            r.plan.revision,
            Action::Acknowledge {
                issue: issue.clone(),
                reason: " ".into()
            }
        )
        .is_err());
    apply(
        &mut r,
        Action::Acknowledge {
            issue: issue.clone(),
            reason: "source no longer has attachment".into(),
        },
    );
    assert!(!r.plan.unresolved.contains(&issue));
    assert_eq!(r.plan.acknowledgements.len(), 1);
}

#[test]
fn edits_cannot_acknowledge_oversize_or_confirm_unselected_uncertainty() {
    let (a, _) = fixture();
    let config = planner::Config {
        max_post_chars: 5,
        native_only: true,
        ..Default::default()
    };
    let p = planner::build(&a, &config).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut r = Review::open(a, p, dir.path()).unwrap();
    let size = r
        .plan
        .unresolved
        .iter()
        .find(|s| s.starts_with("size:"))
        .unwrap()
        .clone();
    assert!(r
        .apply(
            r.plan.revision,
            Action::Acknowledge {
                issue: size.clone(),
                reason: "ignore".into()
            }
        )
        .is_err());
    let original = r
        .plan
        .unresolved
        .iter()
        .filter(|s| s.starts_with("grouping:"))
        .count();
    let topic = r
        .plan
        .topics
        .iter()
        .find(|t| t.channel_id == "10")
        .unwrap()
        .clone();
    apply(&mut r, Action::ConfirmTopic { topic_id: topic.id });
    assert!(r.plan.unresolved.contains(&size));
    assert!(
        r.plan
            .unresolved
            .iter()
            .filter(|s| s.starts_with("grouping:"))
            .count()
            < original
    );
    assert_eq!(r.plan.target_limits.post_chars, 5);
}

#[test]
fn reviewed_unicode_chunks_preserve_source_and_count_target_parts() {
    let (mut a, _) = fixture();
    let id = "18446744073709551612";
    a.messages.get_mut(id).unwrap().content =
        discord_migration::archive::Content::Available("日本語 café repeated".into());
    let config = planner::Config {
        max_post_chars: 8,
        max_topic_posts: 4,
        ..Default::default()
    };
    let p = planner::build(&a, &config).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut r = Review::open(a, p, dir.path()).unwrap();
    apply(
        &mut r,
        Action::SplitMessage {
            message_id: id.into(),
            max_chars: 6,
        },
    );
    assert_eq!(r.plan.message_chunks[id].concat(), "日本語 café repeated");
    assert!(r.plan.message_chunks[id]
        .iter()
        .all(|part| part.chars().count() <= 6));
    assert!(!r
        .plan
        .unresolved
        .iter()
        .any(|issue| issue.starts_with(&format!("size:{id}:"))));
    assert!(r
        .plan
        .unresolved
        .iter()
        .any(|issue| issue.starts_with("topic-size:")));
    let mut bad = r.plan.clone();
    bad.message_chunks.get_mut(id).unwrap().remove(0);
    assert!(bad.validate(&r.archive).is_err());
    apply(&mut r, Action::Undo);
    assert!(r.plan.message_chunks.is_empty());
}

#[test]
fn disk_backed_undo_survives_restart_and_rejects_tampering() {
    let (archive, baseline) = fixture();
    let directory = tempfile::tempdir().unwrap();
    let mut review = Review::open(archive.clone(), baseline.clone(), directory.path()).unwrap();
    let topic = review.plan.topics[0].id.clone();
    let original = review.plan.topics[0].title.clone();
    for index in 0..12 {
        apply(
            &mut review,
            Action::Rename {
                topic_id: topic.clone(),
                title: format!("Title {index}"),
            },
        );
    }
    drop(review);
    let mut review = Review::open(archive.clone(), baseline.clone(), directory.path()).unwrap();
    for _ in 0..12 {
        apply(&mut review, Action::Undo);
    }
    assert_eq!(
        review
            .plan
            .topics
            .iter()
            .find(|t| t.id == topic)
            .unwrap()
            .title,
        original
    );
    assert!(review.apply(review.plan.revision, Action::Undo).is_err());
    apply(
        &mut review,
        Action::Rename {
            topic_id: topic.clone(),
            title: "First".into(),
        },
    );
    apply(
        &mut review,
        Action::Rename {
            topic_id: topic,
            title: "Second".into(),
        },
    );
    let previous = directory
        .path()
        .join(format!("revision-{:020}.json", review.plan.revision - 1));
    let mut entry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&previous).unwrap()).unwrap();
    entry["plan"]["topics"][0]["title"] = "tampered".into();
    std::fs::write(previous, serde_json::to_vec(&entry).unwrap()).unwrap();
    assert!(review
        .apply(review.plan.revision, Action::Undo)
        .unwrap_err()
        .to_string()
        .contains("history changed"));
}
