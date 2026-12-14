use crate::{
    archive::{Archive, AttachmentState, Content, CoverageState},
    hash, valid_hash, SCHEMA_VERSION,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Category {
    pub target_key: String,
    pub name: String,
    pub audience: String,
    pub target_group_ids: Vec<u64>,
    pub public: bool,
}
/// How authors without an explicit mapping are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityPolicy {
    /// Each unmapped author gets a placeholder account named after their Discord name.
    #[default]
    Placeholder,
    /// Every author needs an explicit mapping before approval.
    Explicit,
}
impl IdentityPolicy {
    pub fn is_placeholder(&self) -> bool {
        matches!(self, Self::Placeholder)
    }
}
/// Longest generated placeholder username; Discourse's default maximum is 20.
pub const PLACEHOLDER_USERNAME_MAX: usize = 20;
/// Derive placeholder identities for `authors` (source ID, display name), in source-ID
/// order, never reusing a username in `reserved` (compared case-insensitively). Names
/// are never matched to existing accounts; they only make the placeholder readable.
pub fn placeholder_identities<'a>(
    authors: impl IntoIterator<Item = (&'a str, &'a str)>,
    reserved: impl IntoIterator<Item = String>,
) -> BTreeMap<String, Identity> {
    let mut taken: BTreeSet<String> = reserved.into_iter().map(|u| u.to_lowercase()).collect();
    let mut authors: Vec<_> = authors.into_iter().collect();
    authors.sort_by_key(|(id, _)| (id.len(), *id));
    let mut out = BTreeMap::new();
    for (id, name) in authors {
        let base = username_base(name);
        let mut username = base.clone();
        let mut n = 2;
        while taken.contains(&username) {
            let suffix = format!("-{n}");
            let stem =
                trim_separators(&base[..base.len().min(PLACEHOLDER_USERNAME_MAX - suffix.len())]);
            username = format!("{stem}{suffix}");
            n += 1;
        }
        taken.insert(username.clone());
        out.insert(id.to_owned(), Identity::Placeholder { username });
    }
    out
}
fn trim_separators(s: &str) -> &str {
    s.trim_matches(|c| c == '-' || c == '_')
}
fn username_base(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        let c = if c.is_ascii_alphanumeric() || c == '_' {
            c
        } else {
            '-'
        };
        // Collapse runs of separators so the name stays valid for Discourse.
        if (c == '-' || c == '_') && out.ends_with(['-', '_']) {
            continue;
        }
        out.push(c);
    }
    let mut base = trim_separators(&out).to_owned();
    base.truncate(PLACEHOLDER_USERNAME_MAX);
    let mut base = trim_separators(&base).to_owned();
    if base.is_empty() {
        base = "discord-user".into();
    } else if base.len() < 3 {
        base.push_str("-user");
    }
    base
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Identity {
    Existing { target_user_id: u64 },
    Placeholder { username: String },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Topic {
    pub id: String,
    pub channel_id: String,
    pub title: String,
    pub title_origin: String,
    pub message_ids: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub plan_hash: String,
    pub target_id: String,
    pub reviewer: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Limits {
    pub post_chars: usize,
    pub topic_posts: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            post_chars: 32000,
            topic_posts: 10000,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    #[default]
    Topics,
    Chat,
}
impl Destination {
    pub fn is_topics(&self) -> bool {
        *self == Self::Topics
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub schema_version: u32,
    pub plan_id: String,
    pub revision: u64,
    pub archive_hash: String,
    pub grouping_version: String,
    #[serde(default, skip_serializing_if = "Destination::is_topics")]
    pub destination: Destination,
    pub categories: BTreeMap<String, Category>,
    pub identities: BTreeMap<String, Identity>,
    pub topics: Vec<Topic>,
    pub exclusions: BTreeMap<String, String>,
    pub unresolved: Vec<String>,
    pub reviewer_edits: Vec<String>,
    #[serde(default)]
    pub assignment_reasons: BTreeMap<String, String>,
    #[serde(default)]
    pub acknowledgements: BTreeMap<String, String>,
    #[serde(default)]
    pub target_limits: Limits,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub message_chunks: BTreeMap<String, Vec<String>>,
    pub approval: Option<Approval>,
}
impl Plan {
    pub fn post_count(&self, topic: &Topic) -> usize {
        topic
            .message_ids
            .iter()
            .map(|id| self.message_chunks.get(id).map_or(1, Vec::len))
            .sum()
    }

    pub fn acknowledged(&self, prefix: &str) -> bool {
        self.acknowledgements
            .iter()
            .any(|(key, reason)| key.starts_with(prefix) && !reason.trim().is_empty())
    }

    pub fn digest(&self) -> Result<String> {
        let mut plan = self.clone();
        plan.approval = None;
        hash(&plan)
    }
    pub fn validate(&self, archive: &Archive) -> Result<()> {
        archive.validate()?;
        ensure!(
            self.schema_version == SCHEMA_VERSION,
            "unsupported plan schema"
        );
        ensure!(
            !self.plan_id.trim().is_empty() && self.revision > 0,
            "invalid plan identity"
        );
        ensure!(
            valid_hash(&self.archive_hash) && self.archive_hash == hash(archive)?,
            "plan bound to different archive"
        );
        let mut target_categories: BTreeMap<&str, (bool, Vec<u64>)> = BTreeMap::new();
        for (source, category) in &self.categories {
            ensure!(
                archive.channels.contains_key(source),
                "unknown source category"
            );
            let mut groups = category.target_group_ids.clone();
            groups.sort();
            groups.dedup();
            let policy = (category.public, groups);
            if let Some(previous) = target_categories.insert(&category.target_key, policy.clone()) {
                ensure!(
                    previous == policy,
                    "conflicting audiences for shared target category"
                );
            }
            ensure!(
                !category.target_key.trim().is_empty() && !category.name.trim().is_empty(),
                "empty target category"
            );
            ensure!(
                category.public || !category.target_group_ids.is_empty(),
                "restricted category requires target groups"
            );
            ensure!(
                category.target_group_ids.iter().all(|id| *id > 0),
                "invalid target group ID"
            );
        }
        let mut placeholders = BTreeSet::new();
        for (source, identity) in &self.identities {
            ensure!(
                archive.authors.contains_key(source),
                "unknown source identity"
            );
            if let Identity::Placeholder { username } = identity {
                ensure!(
                    placeholders.insert(username.to_lowercase()),
                    "duplicate placeholder identity"
                );
            }
            match identity {
                Identity::Existing { target_user_id } => {
                    ensure!(*target_user_id > 0, "invalid target user ID")
                }
                Identity::Placeholder { username } => ensure!(
                    !username.is_empty()
                        && username.len() <= 60
                        && username
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                    "invalid placeholder username"
                ),
            }
        }
        for (id, chunks) in &self.message_chunks {
            let message = archive
                .messages
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("chunked message missing"))?;
            let Content::Available(body) = &message.content else {
                anyhow::bail!("cannot chunk unavailable content")
            };
            ensure!(
                !self.exclusions.contains_key(id)
                    && chunks.len() > 1
                    && chunks.iter().all(|s| !s.is_empty())
                    && chunks.concat() == *body,
                "chunks must preserve the entire original message in order"
            );
        }
        let mut assigned = BTreeSet::new();
        let mut topics = BTreeSet::new();
        for topic in &self.topics {
            ensure!(
                !topic.id.is_empty() && topics.insert(&topic.id),
                "duplicate/empty topic ID"
            );
            ensure!(
                !topic.title.trim().is_empty() && !topic.message_ids.is_empty(),
                "empty topic"
            );
            let channel = archive
                .channels
                .get(&topic.channel_id)
                .ok_or_else(|| anyhow::anyhow!("topic channel missing"))?;
            if let Some(category) = self.categories.get(&topic.channel_id) {
                ensure!(
                    category.audience == channel.audience,
                    "category audience mismatch"
                );
            }
            let mut previous = None;
            for id in &topic.message_ids {
                let msg = archive
                    .messages
                    .get(id)
                    .ok_or_else(|| anyhow::anyhow!("unknown message {id}"))?;
                ensure!(
                    assigned.insert(id.clone()),
                    "duplicate message assignment: {id}"
                );
                ensure!(
                    msg.channel_id == topic.channel_id,
                    "cross-channel assignment: {id}"
                );
                let order = (msg.created_at, id.parse::<u64>()?);
                ensure!(
                    previous.is_none_or(|p| p <= order),
                    "topic messages out of order"
                );
                previous = Some(order);
            }
        }
        for (id, reason) in &self.exclusions {
            ensure!(
                archive.messages.contains_key(id)
                    && assigned.insert(id.clone())
                    && !reason.trim().is_empty(),
                "invalid exclusion {id}"
            );
        }
        ensure!(
            assigned.len() == archive.messages.len(),
            "unaccounted source messages"
        );
        if let Some(approval) = &self.approval {
            ensure!(
                approval.plan_hash == self.digest()?,
                "approval invalidated by plan changes"
            );
            ensure!(
                !approval.target_id.is_empty() && !approval.reviewer.is_empty(),
                "approval requires target and reviewer"
            );
            ensure!(self.unresolved.is_empty(), "cannot approve unresolved plan");
            ensure!(
                archive
                    .manifest
                    .scope
                    .iter()
                    .all(|(id, s)| s.state == CoverageState::Complete
                        || self.acknowledged(&format!("scope:{id}:")))
                    && archive
                        .manifest
                        .access_observations
                        .iter()
                        .all(|o| self.acknowledged(&format!("source-access:{o}"))),
                "incomplete source scope requires explicit review"
            );
            if self.destination == Destination::Chat {
                for (id, mapping) in &self.categories {
                    let channel = &archive.channels[id];
                    ensure!(
                        mapping.audience == channel.audience,
                        "chat source audience mismatch"
                    );
                    if channel.kind == crate::archive::ChannelKind::Thread {
                        let parent = &archive.channels[channel.parent_id.as_ref().unwrap()];
                        let parent_mapping = self.categories.get(&parent.id).ok_or_else(|| {
                            anyhow::anyhow!("chat thread needs parent category mapping")
                        })?;
                        ensure!(
                            channel.audience == parent.audience
                                && mapping.target_key == parent_mapping.target_key
                                && mapping.public == parent_mapping.public
                                && mapping.target_group_ids == parent_mapping.target_group_ids,
                            "chat thread must share parent audience and category"
                        );
                    }
                }
            }
            for topic in &self.topics {
                ensure!(
                    self.destination == Destination::Chat
                        || self.post_count(topic) <= self.target_limits.topic_posts,
                    "topic exceeds approved target limit"
                );
                ensure!(
                    self.categories.contains_key(&topic.channel_id),
                    "missing category mapping"
                );
                for id in &topic.message_ids {
                    let msg = &archive.messages[id];
                    if let Content::Available(body) = &msg.content {
                        ensure!(
                            self.message_chunks.get(id).map_or_else(
                                || body.chars().count() <= self.target_limits.post_chars,
                                |chunks| chunks
                                    .iter()
                                    .all(|part| part.chars().count()
                                        <= self.target_limits.post_chars)
                            ),
                            "message exceeds approved target limit"
                        );
                    }
                    ensure!(
                        msg.attachment_ids.iter().all(|a| matches!(
                            archive.attachments[a].status,
                            AttachmentState::Downloaded { .. }
                        ) || self
                            .acknowledged(&format!("media:{a}:"))),
                        "unavailable media cannot be approved"
                    );
                    ensure!(
                        self.identities.contains_key(&msg.author_id),
                        "missing identity mapping"
                    );
                    ensure!(
                        matches!(msg.content, Content::Available(_))
                            || self.acknowledged(&format!("content:{id}:")),
                        "unavailable content cannot be approved"
                    );
                }
            }
        }
        Ok(())
    }
    pub fn write_jsonl(&self, mut writer: impl Write) -> Result<()> {
        let mut header = self.clone();
        header.topics.clear();
        serde_json::to_writer(
            &mut writer,
            &serde_json::json!({"type":"plan","value":header}),
        )?;
        writeln!(writer)?;
        for topic in &self.topics {
            serde_json::to_writer(
                &mut writer,
                &serde_json::json!({"type":"topic","value":topic}),
            )?;
            writeln!(writer)?;
        }
        Ok(())
    }
    pub fn read_jsonl(reader: impl BufRead) -> Result<Self> {
        let mut lines = reader.lines();
        let first = lines
            .next()
            .ok_or_else(|| anyhow::anyhow!("empty plan"))??;
        let first: serde_json::Value = serde_json::from_str(&first)?;
        ensure!(first["type"] == "plan", "missing plan header");
        let mut plan: Self = serde_json::from_value(first["value"].clone())?;
        ensure!(plan.topics.is_empty(), "topics must be separate records");
        ensure!(
            plan.schema_version == SCHEMA_VERSION,
            "unsupported plan schema"
        );
        for line in lines {
            let record: serde_json::Value = serde_json::from_str(&line?)?;
            ensure!(record["type"] == "topic", "unknown plan record");
            plan.topics
                .push(serde_json::from_value(record["value"].clone())?);
        }
        Ok(plan)
    }
}
#[cfg(test)]
mod placeholder_tests {
    use super::*;

    fn names(authors: &[(&str, &str)], reserved: &[&str]) -> Vec<String> {
        let out = placeholder_identities(
            authors.iter().copied(),
            reserved.iter().map(|s| s.to_string()),
        );
        authors
            .iter()
            .map(|(id, _)| match &out[*id] {
                Identity::Placeholder { username } => username.clone(),
                Identity::Existing { .. } => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn usernames_are_readable_valid_and_unique() {
        assert_eq!(
            names(
                &[
                    ("1", "Priya"),
                    ("2", "Marco Rossi"),
                    ("3", "jo"),
                    ("4", "!!!"),
                    ("5", "Ünï Cödé"),
                    ("6", "a__very--long...display name here"),
                    ("7", "_lead_"),
                ],
                &[]
            ),
            [
                "priya",
                "marco-rossi",
                "jo-user",
                "discord-user",
                "n-c-d",
                "a_very-long-display",
                "lead"
            ]
        );
    }

    #[test]
    fn collisions_number_in_source_id_order_and_respect_reserved_names() {
        // Numeric order: 9 comes before 10, so 9 keeps the plain name.
        assert_eq!(names(&[("10", "Sam"), ("9", "sam")], &[]), ["sam-2", "sam"]);
        assert_eq!(names(&[("1", "Priya")], &["PRIYA"]), ["priya-2"]);
        let long = "abcdefghijklmnopqrstuvwxyz";
        assert_eq!(
            names(&[("1", long), ("2", long)], &[]),
            ["abcdefghijklmnopqrst", "abcdefghijklmnopqr-2"]
        );
        for name in names(&[("1", long), ("2", long), ("3", "x")], &[]) {
            assert!(
                name.len() >= 3 && name.len() <= PLACEHOLDER_USERNAME_MAX,
                "{name}"
            );
        }
    }
}
/// Discourse's built-in staff group.
pub const STAFF_GROUP_ID: u64 = 3;
/// How channels without an explicit category mapping are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CategoryPolicy {
    /// Each unmapped channel gets its own staff-only category named after it.
    #[default]
    Staff,
    /// Every channel needs an explicit mapping before approval.
    Explicit,
}
impl CategoryPolicy {
    pub fn is_staff(&self) -> bool {
        matches!(self, Self::Staff)
    }
}
/// Default mappings for channels that carry imported messages and have no explicit
/// mapping. A channel gets its own staff-only category; admins open categories up in
/// Discourse after import. A thread follows its parent's mapping, unless its audience
/// differs (a private thread), which still needs a decision so it cannot become
/// visible when the parent category is opened.
pub fn default_categories<'a>(
    used: impl IntoIterator<Item = &'a crate::archive::Channel>,
    channel: impl Fn(&str) -> anyhow::Result<Option<crate::archive::Channel>>,
    explicit: &BTreeMap<String, Category>,
) -> anyhow::Result<BTreeMap<String, Category>> {
    let own = |c: &crate::archive::Channel| Category {
        target_key: format!("discord-channel-{}", c.id),
        name: c.name.clone(),
        audience: c.audience.clone(),
        target_group_ids: vec![STAFF_GROUP_ID],
        public: false,
    };
    let mut out = BTreeMap::new();
    for c in used {
        if explicit.contains_key(&c.id) {
            continue;
        }
        if c.kind != crate::archive::ChannelKind::Thread {
            out.insert(c.id.clone(), own(c));
            continue;
        }
        let parent_id = c.parent_id.as_deref().context("thread requires a parent")?;
        let parent = channel(parent_id)?.context("thread parent unavailable")?;
        if parent.audience != c.audience {
            continue;
        }
        let base = explicit
            .get(&parent.id)
            .cloned()
            .unwrap_or_else(|| own(&parent));
        out.insert(
            c.id.clone(),
            Category {
                audience: c.audience.clone(),
                ..base
            },
        );
    }
    Ok(out)
}
/// How grouping decisions the model was unsure about are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UncertainPolicy {
    /// The message stays in its own provisional topic, which the importer tags
    /// `uncertain-grouping` for staff to move or merge in Discourse.
    #[default]
    Tag,
    /// Every uncertain message blocks approval until a reviewer confirms it.
    Review,
}
impl UncertainPolicy {
    pub fn blocks(&self) -> bool {
        matches!(self, Self::Review)
    }
}
/// Assignment reason prefix the importer uses to find topics to tag.
pub const UNCERTAIN_REASON: &str = "uncertain";
