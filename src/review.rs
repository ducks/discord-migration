use crate::{
    archive::Archive,
    plan::{Approval, Category, Identity, Plan, Topic},
    planner,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    SplitMessage {
        message_id: String,
        max_chars: usize,
    },
    Rename {
        topic_id: String,
        title: String,
    },
    Move {
        message_ids: Vec<String>,
        target_topic_id: Option<String>,
    },
    Merge {
        topic_ids: Vec<String>,
        target_topic_id: String,
    },
    Exclude {
        message_ids: Vec<String>,
        reason: String,
    },
    ConfirmTopic {
        topic_id: String,
    },
    MapCategory {
        source_id: String,
        category: Category,
    },
    MapIdentity {
        source_id: String,
        identity: Identity,
    },
    Acknowledge {
        issue: String,
        reason: String,
    },
    Approve {
        target_id: String,
        reviewer: String,
    },
    Undo,
}
#[derive(Serialize, Deserialize)]
struct Entry<P = Plan> {
    previous_hash: String,
    plan: P,
    action: String,
}
pub struct Review {
    pub archive: Archive,
    pub plan: Plan,
    root: PathBuf,
    undo: Vec<(u64, String)>,
}
impl Review {
    pub fn open(archive: Archive, plan: Plan, root: &Path) -> Result<Self> {
        plan.validate(&archive)?;
        std::fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        let baseline = root.join("baseline.json");
        if baseline.exists() {
            let saved: Plan =
                serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(&baseline)?))?;
            ensure!(
                crate::hash(&saved)? == crate::hash(&plan)?,
                "review journal belongs to another baseline plan"
            );
        } else {
            crate::evaluation::write_report(&plan, &baseline)?;
        }
        let mut review = Self {
            archive,
            plan,
            root: root.into(),
            undo: vec![],
        };
        let mut entries = std::fs::read_dir(root)?
            .filter_map(|e| match e {
                Ok(e) if e.file_name().to_string_lossy().starts_with("revision-") => {
                    Some(Ok(e.path()))
                }
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort();
        for path in entries {
            let entry: Entry =
                serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(path)?))?;
            ensure!(
                entry.previous_hash == review.plan.digest()?
                    && entry.plan.revision == review.plan.revision + 1,
                "broken review journal chain"
            );
            entry.plan.validate(&review.archive)?;
            if entry.action == "undo" {
                ensure!(review.undo.pop().is_some(), "invalid undo journal");
            } else {
                review
                    .undo
                    .push((review.plan.revision, crate::hash(&review.plan)?));
            }
            review.plan = entry.plan;
        }
        Ok(review)
    }
    pub fn apply(&mut self, expected_revision: u64, action: Action) -> Result<()> {
        ensure!(
            expected_revision == self.plan.revision,
            "stale revision; reload before editing"
        );
        ensure!(
            self.plan.destination.is_topics()
                || !matches!(
                    action,
                    Action::Rename { .. } | Action::Move { .. } | Action::Merge { .. }
                ),
            "chat uses source channels and threads; conversation edits do not apply"
        );
        let mut next = self.plan.clone();
        next.approval = None;
        match &action {
            Action::SplitMessage {
                message_id,
                max_chars,
            } => {
                ensure!(
                    *max_chars > 0 && *max_chars <= next.target_limits.post_chars,
                    "chunk size must fit target limit"
                );
                ensure!(
                    !next.exclusions.contains_key(message_id),
                    "cannot split excluded message"
                );
                let message = self
                    .archive
                    .messages
                    .get(message_id)
                    .context("unknown message")?;
                let crate::archive::Content::Available(body) = &message.content else {
                    anyhow::bail!("cannot split unavailable content")
                };
                let chars: Vec<_> = body.chars().collect();
                let chunks: Vec<String> = chars
                    .chunks(*max_chars)
                    .map(|s| s.iter().collect())
                    .collect();
                if chunks.len() > 1 {
                    next.message_chunks.insert(message_id.clone(), chunks);
                } else {
                    next.message_chunks.remove(message_id);
                }
            }

            Action::Rename { topic_id, title } => {
                ensure!(
                    !title.trim().is_empty() && title.chars().count() <= 255,
                    "title must contain 1-255 characters"
                );
                let topic = next
                    .topics
                    .iter_mut()
                    .find(|t| t.id == *topic_id)
                    .context("unknown topic")?;
                topic.title = title.clone();
                topic.title_origin = "manual".into();
            }
            Action::Move {
                message_ids,
                target_topic_id,
            } => {
                let channel = self.selected_channel(&next, message_ids)?;
                let target = target_topic_id.clone().unwrap_or_else(|| {
                    format!(
                        "review-{}-{}",
                        next.revision + 1,
                        crate::hash(message_ids).unwrap()
                    )
                });
                if let Some(topic) = next.topics.iter().find(|t| t.id == target) {
                    ensure!(
                        topic.channel_id == channel,
                        "cannot move messages across channels"
                    );
                } else {
                    ensure!(target_topic_id.is_none(), "unknown target topic");
                    next.topics.push(Topic {
                        id: target.clone(),
                        channel_id: channel.clone(),
                        title: format!(
                            "{} - reviewed conversation",
                            self.archive.channels[&channel].name
                        ),
                        title_origin: "manual".into(),
                        message_ids: vec![],
                    });
                }
                for topic in &mut next.topics {
                    topic.message_ids.retain(|id| !message_ids.contains(id));
                }
                next.topics
                    .iter_mut()
                    .find(|t| t.id == target)
                    .unwrap()
                    .message_ids
                    .extend(message_ids.clone());
                confirm(&mut next, message_ids);
            }
            Action::Merge {
                topic_ids,
                target_topic_id,
            } => {
                ensure!(
                    topic_ids.contains(target_topic_id) && topic_ids.len() > 1,
                    "select target and at least one other topic"
                );
                let mut ids = vec![];
                for id in topic_ids {
                    ids.extend(
                        next.topics
                            .iter()
                            .find(|t| t.id == *id)
                            .context("unknown topic")?
                            .message_ids
                            .clone(),
                    );
                }
                self.selected_channel(&next, &ids)?;
                for topic in &mut next.topics {
                    if topic_ids.contains(&topic.id) {
                        topic.message_ids.clear();
                    }
                }
                next.topics
                    .iter_mut()
                    .find(|t| t.id == *target_topic_id)
                    .unwrap()
                    .message_ids = ids.clone();
                confirm(&mut next, &ids);
            }
            Action::Exclude {
                message_ids,
                reason,
            } => {
                ensure!(!reason.trim().is_empty(), "exclusion reason required");
                self.selected_channel(&next, message_ids)?;
                for id in message_ids {
                    next.exclusions.insert(id.clone(), reason.clone());
                    next.message_chunks.remove(id);
                    next.assignment_reasons.remove(id);
                }
                for topic in &mut next.topics {
                    topic.message_ids.retain(|id| !message_ids.contains(id));
                }
                confirm(&mut next, message_ids);
            }
            Action::ConfirmTopic { topic_id } => {
                let ids = next
                    .topics
                    .iter()
                    .find(|t| t.id == *topic_id)
                    .context("unknown topic")?
                    .message_ids
                    .clone();
                confirm(&mut next, &ids);
            }
            Action::MapCategory {
                source_id,
                category,
            } => {
                ensure!(
                    self.archive.channels.contains_key(source_id),
                    "unknown source channel"
                );
                next.categories.insert(source_id.clone(), category.clone());
            }
            Action::MapIdentity {
                source_id,
                identity,
            } => {
                ensure!(
                    self.archive.authors.contains_key(source_id),
                    "unknown source author"
                );
                next.identities.insert(source_id.clone(), identity.clone());
            }
            Action::Acknowledge { issue, reason } => {
                ensure!(next.unresolved.contains(issue), "unknown review issue");
                ensure!(!reason.trim().is_empty(), "acknowledgement reason required");
                ensure!(
                    [
                        "media:",
                        "scope:",
                        "source-access:",
                        "reply:",
                        "content:",
                        "message:"
                    ]
                    .iter()
                    .any(|p| issue.starts_with(p)),
                    "this issue requires a mapping or edit, not acknowledgement"
                );
                next.acknowledgements.insert(issue.clone(), reason.clone());
            }
            Action::Approve {
                target_id,
                reviewer,
            } => {
                ensure!(
                    !target_id.trim().is_empty() && !reviewer.trim().is_empty(),
                    "target and reviewer required"
                );
            }
            Action::Undo => {
                let (revision, expected) = self.undo.last().context("nothing to undo")?;
                let baseline: Plan = serde_json::from_reader(std::io::BufReader::new(
                    std::fs::File::open(self.root.join("baseline.json"))?,
                ))?;
                next = if *revision == baseline.revision {
                    baseline
                } else {
                    let entry: Entry =
                        serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(
                            self.root.join(format!("revision-{revision:020}.json")),
                        )?))?;
                    entry.plan
                };
                ensure!(
                    crate::hash(&next)? == *expected,
                    "undo history changed on disk"
                );
                next.approval = None;
            }
        }
        next.revision = self
            .plan
            .revision
            .checked_add(1)
            .context("revision overflow")?;
        next.topics.retain(|t| !t.message_ids.is_empty());
        for topic in &mut next.topics {
            topic.message_ids.sort_by_key(|id| {
                let m = &self.archive.messages[id];
                (m.created_at, id.parse::<u64>().unwrap())
            });
        }
        next.topics.sort_by_key(|t| {
            let id = &t.message_ids[0];
            (
                self.archive.messages[id].created_at,
                id.parse::<u64>().unwrap(),
            )
        });
        refresh(&mut next, &self.archive);
        let action_name = if matches!(action, Action::Undo) {
            "undo".to_owned()
        } else {
            serde_json::to_string(&action)?
        };
        next.reviewer_edits.push(action_name.clone());
        if let Action::Approve {
            target_id,
            reviewer,
        } = action
        {
            next.approval = Some(Approval {
                plan_hash: next.digest()?,
                target_id,
                reviewer,
            });
        }
        next.validate(&self.archive)?;
        let entry = Entry {
            previous_hash: self.plan.digest()?,
            plan: &next,
            action: action_name.clone(),
        };
        crate::evaluation::write_report(
            &entry,
            &self
                .root
                .join(format!("revision-{:020}.json", next.revision)),
        )?;
        if action_name == "undo" {
            self.undo.pop();
        } else {
            self.undo
                .push((self.plan.revision, crate::hash(&self.plan)?));
        }
        self.plan = next;
        Ok(())
    }
    fn selected_channel(&self, plan: &Plan, ids: &[String]) -> Result<String> {
        ensure!(
            !ids.is_empty() && ids.len() <= 10000,
            "select 1-10000 messages"
        );
        let mut seen = BTreeSet::new();
        let mut channel = None;
        for id in ids {
            ensure!(
                seen.insert(id) && !plan.exclusions.contains_key(id),
                "duplicate/excluded message selection"
            );
            let message = self.archive.messages.get(id).context("unknown message")?;
            if let Some(previous) = &channel {
                ensure!(
                    *previous == message.channel_id,
                    "cannot merge source channels"
                );
            } else {
                channel = Some(message.channel_id.clone());
            }
        }
        Ok(channel.unwrap())
    }
    pub fn export(&self) -> Result<PathBuf> {
        let path = self.root.join(format!("plan-{}.jsonl", self.plan.revision));
        if path.exists() {
            let saved = Plan::read_jsonl(std::io::BufReader::new(std::fs::File::open(&path)?))?;
            ensure!(
                crate::hash(&saved)? == crate::hash(&self.plan)?,
                "existing plan output differs"
            );
        } else {
            planner::write_new(&self.plan, &path)?;
        }
        Ok(path)
    }
}
fn confirm(plan: &mut Plan, ids: &[String]) {
    plan.unresolved.retain(|issue| {
        !ids.iter().any(|id| {
            issue.starts_with(&format!("decision:{id}:"))
                || issue.starts_with(&format!("grouping:{id}:"))
        })
    });
    for id in ids {
        if !plan.exclusions.contains_key(id) {
            plan.assignment_reasons
                .insert(id.clone(), "reviewed by operator".into());
        }
    }
}
fn refresh(plan: &mut Plan, archive: &Archive) {
    let issues = planner::source_issues(archive, plan);
    plan.unresolved
        .retain(|s| s.starts_with("decision:") || s.starts_with("grouping:"));
    plan.unresolved.extend(issues);
    for topic in &plan.topics {
        if plan.destination.is_topics() && plan.post_count(topic) > plan.target_limits.topic_posts {
            plan.unresolved
                .push(format!("topic-size:{}: explicit split required", topic.id));
        }
    }
    plan.unresolved
        .retain(|issue| !plan.acknowledgements.contains_key(issue));
    plan.unresolved.sort();
    plan.unresolved.dedup();
}
