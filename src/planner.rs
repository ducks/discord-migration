use crate::{
    archive::{Archive, AttachmentState, ChannelKind, Content, CoverageState, Message},
    hash,
    plan::{Category, Identity, Plan, Topic},
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    #[serde(skip_serializing_if = "crate::plan::Destination::is_topics")]
    pub destination: crate::plan::Destination,
    pub gap_seconds: u64,
    pub native_only: bool,
    pub max_post_chars: usize,
    pub max_topic_posts: usize,
    pub message_chunks: BTreeMap<String, Vec<String>>,
    pub exclusions: BTreeMap<String, String>,
    pub overrides: BTreeMap<String, String>,
    pub categories: BTreeMap<String, Category>,
    pub identities: BTreeMap<String, Identity>,
    pub identity_policy: crate::plan::IdentityPolicy,
    pub category_policy: crate::plan::CategoryPolicy,
    pub uncertain_policy: crate::plan::UncertainPolicy,
    /// Exclude messages that only acknowledge ("+1", "thanks", emoji), with a recorded
    /// reason. They carry no content a topic needs.
    pub exclude_acknowledgements: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            destination: crate::plan::Destination::Topics,
            gap_seconds: 1800,
            native_only: false,
            max_post_chars: 32000,
            max_topic_posts: 10000,
            message_chunks: BTreeMap::new(),
            exclusions: BTreeMap::new(),
            overrides: BTreeMap::new(),
            categories: BTreeMap::new(),
            identities: BTreeMap::new(),
            identity_policy: Default::default(),
            category_policy: Default::default(),
            uncertain_policy: Default::default(),
            exclude_acknowledgements: true,
        }
    }
}
// Discord system messages that describe source structure rather than conversation.
// They are excluded with a recorded reason so every message stays accounted for.
pub(crate) fn structural_reason(
    message: &Message,
    thread_archived: bool,
    acknowledgements: bool,
) -> Option<String> {
    if acknowledgements && is_acknowledgement(message) {
        return Some("acknowledgement only".into());
    }
    match message.source_type {
        7 => Some("structural: member join notice".into()),
        18 if thread_archived => Some(format!(
            "structural: thread start notice; thread {} is its own topic",
            message.id
        )),
        18 => Some("structural: thread start notice; thread outside archive scope".into()),
        _ => None,
    }
}

/// A default or reply message whose whole text is a stock acknowledgement or only emoji,
/// with nothing attached. Anything longer or carrying data stays.
pub fn is_acknowledgement(message: &Message) -> bool {
    // Only phrases that cannot answer a question: "yes", "ok" or "same" can.
    const PHRASES: &[&str] = &[
        "+1",
        "thanks",
        "thank you",
        "thx",
        "ty",
        "tysm",
        "lol",
        "lmao",
        "nice",
        "gg",
    ];
    if !matches!(message.source_type, 0 | 19)
        || !message.attachment_ids.is_empty()
        || !message.embeds.is_empty()
    {
        return false;
    }
    let crate::archive::Content::Available(body) = &message.content else {
        return false;
    };
    // Custom emoji tokens count as emoji.
    let mut text = String::new();
    let mut rest = body.as_str();
    while let Some(start) = rest.find('<') {
        text.push_str(&rest[..start]);
        let tail = &rest[start..];
        match tail.find('>') {
            Some(end) if tail[..end].starts_with("<:") || tail[..end].starts_with("<a:") => {
                rest = &tail[end + 1..]
            }
            _ => {
                text.push('<');
                rest = &tail[1..];
            }
        }
    }
    text.push_str(rest);
    let text = text.trim().to_lowercase();
    if text.is_empty() {
        // Only custom emoji, or an empty body with nothing attached.
        return !body.trim().is_empty();
    }
    let words = text.trim_end_matches(['!', '.']).trim();
    PHRASES.contains(&words)
        || PHRASES.contains(&text.as_str())
        || (text.chars().count() <= 16
            && text
                .chars()
                .all(|c| c.is_whitespace() || (!c.is_ascii() && !c.is_alphanumeric())))
}

pub fn build(archive: &Archive, config: &Config) -> Result<Plan> {
    archive.validate()?;
    ensure!(
        config.gap_seconds > 0 && config.gap_seconds <= 31536000,
        "gap_seconds must be between 1 and 31536000"
    );
    ensure!(
        config.max_post_chars > 0 && config.max_topic_posts > 0,
        "target limits must be positive"
    );
    for (id, reason) in &config.exclusions {
        ensure!(
            archive.messages.contains_key(id) && !reason.trim().is_empty(),
            "invalid exclusion {id}"
        );
    }
    for (id, group) in &config.overrides {
        ensure!(
            archive.messages.contains_key(id)
                && !config.exclusions.contains_key(id)
                && !group.trim().is_empty(),
            "invalid manual assignment {id}"
        );
    }
    for id in config.categories.keys() {
        ensure!(
            archive.channels.contains_key(id),
            "unknown category source {id}"
        );
    }
    for id in config.identities.keys() {
        ensure!(
            archive.authors.contains_key(id),
            "unknown author mapping {id}"
        );
    }
    ensure!(
        config.destination.is_topics() || config.overrides.is_empty(),
        "chat retains source channels; conversation overrides do not apply"
    );
    let mut exclusions = config.exclusions.clone();
    for message in archive.messages.values() {
        if exclusions.contains_key(&message.id) || config.overrides.contains_key(&message.id) {
            continue;
        }
        if let Some(reason) = structural_reason(
            message,
            archive.channels.contains_key(&message.id),
            config.exclude_acknowledgements,
        ) {
            exclusions.insert(message.id.clone(), reason);
        }
    }
    let mut identities = config.identities.clone();
    if config.identity_policy.is_placeholder() {
        let posting: BTreeSet<&str> = archive
            .messages
            .values()
            .filter(|m| !exclusions.contains_key(&m.id))
            .map(|m| m.author_id.as_str())
            .filter(|id| !identities.contains_key(*id))
            .collect();
        let derived = crate::plan::placeholder_identities(
            posting
                .iter()
                .map(|id| (*id, archive.authors[*id].name.as_str())),
            identities.values().filter_map(|i| match i {
                Identity::Placeholder { username } => Some(username.clone()),
                Identity::Existing { .. } => None,
            }),
        );
        identities.extend(derived);
    }
    let mut categories = config.categories.clone();
    if config.category_policy.is_staff() {
        let used: BTreeSet<&str> = archive
            .messages
            .values()
            .filter(|m| !exclusions.contains_key(&m.id))
            .map(|m| m.channel_id.as_str())
            .collect();
        categories.extend(crate::plan::default_categories(
            used.iter().filter_map(|id| archive.channels.get(*id)),
            |id| Ok(archive.channels.get(id).cloned()),
            &config.categories,
        )?);
    }
    let archive_hash = hash(archive)?;
    let mut plan = Plan {
        destination: config.destination,
        message_chunks: config.message_chunks.clone(),
        schema_version: 1,
        plan_id: format!("plan-{}", hash(&(archive_hash.clone(), config))?),
        revision: 1,
        archive_hash,
        grouping_version: "deterministic-v1".into(),
        categories,
        identities,
        topics: vec![],
        exclusions: exclusions.clone(),
        unresolved: vec![],
        reviewer_edits: vec![],
        assignment_reasons: BTreeMap::new(),
        acknowledgements: BTreeMap::new(),
        target_limits: crate::plan::Limits {
            post_chars: config.max_post_chars,
            topic_posts: config.max_topic_posts,
        },
        approval: None,
    };
    plan.unresolved = source_issues(archive, &plan);
    let mut groups: BTreeMap<String, Topic> = BTreeMap::new();
    let mut assignment: BTreeMap<String, String> = BTreeMap::new();
    for (channel_id, channel) in &archive.channels {
        let mut messages: Vec<_> = archive
            .messages
            .values()
            .filter(|m| &m.channel_id == channel_id && !exclusions.contains_key(&m.id))
            .collect();
        messages.sort_by_key(|m| (m.created_at, m.id.parse::<u64>().expect("validated ID")));
        if messages.is_empty() {
            continue;
        }
        let mut recent: Option<(chrono::DateTime<chrono::Utc>, String)> = None;
        for message in messages {
            let (group, reason) = if config.destination == crate::plan::Destination::Chat {
                (format!("channel-{channel_id}"), "chat channel")
            } else if let Some(name) = config.overrides.get(&message.id) {
                (
                    format!("manual-{channel_id}-{}", crate::digest(name.as_bytes())),
                    "manual assignment",
                )
            } else if channel.kind == ChannelKind::Thread {
                (format!("thread-{channel_id}"), "native thread")
            } else if let Some(group) = message
                .reply_to
                .as_ref()
                .and_then(|id| archive.messages.get(id))
                .filter(|m| m.channel_id == *channel_id)
                .and_then(|m| assignment.get(&m.id))
            {
                (group.clone(), "explicit same-channel reply")
            } else if !config.native_only
                && recent.as_ref().is_some_and(|(time, _)| {
                    (message.created_at - *time).num_seconds() <= config.gap_seconds as i64
                })
            {
                (recent.as_ref().unwrap().1.clone(), "time-gap baseline")
            } else {
                (
                    format!("message-{}-{}", channel_id, message.id),
                    "new conversation",
                )
            };
            if config.destination.is_topics()
                && config.native_only
                && channel.kind != ChannelKind::Thread
                && !config.overrides.contains_key(&message.id)
            {
                plan.unresolved.push(format!(
                    "grouping:{}: unthreaded conversation requires review",
                    message.id
                ));
            }
            let title = if config.destination == crate::plan::Destination::Chat
                || channel.kind == ChannelKind::Thread
            {
                channel.name.clone()
            } else {
                format!(
                    "{} - {}",
                    channel.name,
                    message.created_at.format("%Y-%m-%d %H:%M UTC")
                )
            };
            groups
                .entry(group.clone())
                .or_insert_with(|| Topic {
                    id: group.clone(),
                    channel_id: channel_id.clone(),
                    title,
                    title_origin: if config.destination == crate::plan::Destination::Chat
                        || channel.kind == ChannelKind::Thread
                    {
                        "source"
                    } else {
                        "deterministic"
                    }
                    .into(),
                    message_ids: vec![],
                })
                .message_ids
                .push(message.id.clone());
            plan.assignment_reasons
                .insert(message.id.clone(), reason.into());
            assignment.insert(message.id.clone(), group.clone());
            recent = Some((message.created_at, group));
        }
    }
    plan.topics = groups.into_values().collect();
    plan.topics.sort_by_key(|t| {
        let m = &archive.messages[&t.message_ids[0]];
        (
            m.created_at,
            m.id.parse::<u64>().expect("validated ID"),
            t.id.clone(),
        )
    });
    for topic in &plan.topics {
        if config.destination.is_topics() && plan.post_count(topic) > config.max_topic_posts {
            plan.unresolved.push(format!(
                "topic-size:{}: exceeds target post count; explicit splitting required",
                topic.id
            ));
        }
    }
    plan.unresolved.sort();
    plan.unresolved.dedup();
    plan.validate(archive)?;
    Ok(plan)
}

// Recheck source losses and mappings without rebuilding conversation assignments.
pub(crate) fn source_issues(archive: &Archive, plan: &Plan) -> Vec<String> {
    let mut issues = Vec::new();
    let mut channels = std::collections::BTreeSet::new();
    let mut authors = std::collections::BTreeSet::new();
    for (id, scope) in &archive.manifest.scope {
        if scope.state != CoverageState::Complete {
            issues.push(format!(
                "scope:{id}: {:?}: {}",
                scope.state,
                scope.reason.as_deref().unwrap_or("")
            ));
        }
    }
    for observation in &archive.manifest.access_observations {
        issues.push(format!("source-access:{observation}"));
    }

    for message in archive
        .messages
        .values()
        .filter(|m| !plan.exclusions.contains_key(&m.id))
    {
        if channels.insert(&message.channel_id)
            && !plan.categories.contains_key(&message.channel_id)
        {
            issues.push(format!(
                "category:{}: explicit target audience mapping required",
                message.channel_id
            ));
        }
        if let Some(reply) = &message.reply_to {
            if !archive.messages.contains_key(reply) {
                issues.push(format!(
                    "reply:{}: source reference {reply} unavailable",
                    message.id
                ));
            }
        }
        if authors.insert(&message.author_id) && !plan.identities.contains_key(&message.author_id) {
            issues.push(format!(
                "identity:{}: explicit account mapping required",
                message.author_id
            ));
        }
        if !matches!(message.source_type, 0 | 19) {
            issues.push(format!(
                "message:{}: unsupported Discord message type {}",
                message.id, message.source_type
            ));
        }
        match &message.content {
            Content::Unavailable(reason) => {
                issues.push(format!("content:{}: {reason}", message.id))
            }
            Content::Available(body)
                if plan.message_chunks.get(&message.id).map_or_else(
                    || body.chars().count() > plan.target_limits.post_chars,
                    |chunks| {
                        chunks
                            .iter()
                            .any(|part| part.chars().count() > plan.target_limits.post_chars)
                    },
                ) =>
            {
                issues.push(format!(
                    "size:{}: exceeds target post character limit; explicit splitting required",
                    message.id
                ))
            }
            _ => {}
        }
        for id in &message.attachment_ids {
            if !matches!(
                archive.attachments[id].status,
                AttachmentState::Downloaded { .. }
            ) {
                issues.push(format!("media:{id}: not downloaded; review required"));
            }
        }
    }
    issues.sort();
    issues.dedup();
    issues
}

pub fn write_new(plan: &Plan, path: &std::path::Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    {
        use std::io::Write;
        let mut writer = std::io::BufWriter::new(&mut file);
        plan.write_jsonl(&mut writer)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}
