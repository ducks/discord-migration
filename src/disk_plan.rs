//! Planning over an indexed archive without whole-guild grouping maps.
use crate::{
    archive::{
        Attachment, AttachmentState, Channel, ChannelKind, Content, Coverage, CoverageState,
        Message,
    },
    disk_archive::DiskArchive,
    plan::{Approval, Category, Identity, Limits},
    planner::Config,
    store::Store,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::{
    ser::{SerializeMap, SerializeSeq, SerializeStruct},
    Serialize,
};
use std::{io::Write, marker::PhantomData, path::Path};

#[derive(Clone, serde::Deserialize, Serialize)]
pub struct Header {
    pub schema_version: u32,
    pub plan_id: String,
    pub revision: u64,
    pub archive_hash: String,
    pub grouping_version: String,
    #[serde(default)]
    pub destination: crate::plan::Destination,
    #[serde(default)]
    pub target_limits: Limits,
    pub approval: Option<Approval>,
}
pub struct DiskPlan {
    pub archive: DiskArchive,
    pub header: Header,
    pub source_hash: Option<String>,
}

impl DiskPlan {
    pub fn build(archive: DiskArchive, config: &Config) -> Result<Self> {
        ensure!(
            config.gap_seconds > 0 && config.gap_seconds <= 31536000,
            "gap_seconds must be between 1 and 31536000"
        );
        ensure!(
            config.max_post_chars > 0 && config.max_topic_posts > 0,
            "target limits must be positive"
        );
        ensure!(
            config.destination.is_topics() || config.overrides.is_empty(),
            "chat retains source channels; conversation overrides do not apply"
        );
        let archive_hash = archive.canonical_hash()?;
        let header = Header {
            destination: config.destination,
            schema_version: 1,
            plan_id: format!("plan-{}", crate::hash(&(archive_hash.clone(), config))?),
            revision: 1,
            archive_hash,
            grouping_version: "deterministic-v1".into(),
            target_limits: Limits {
                post_chars: config.max_post_chars,
                topic_posts: config.max_topic_posts,
            },
            approval: None,
        };
        let plan = Self {
            archive,
            header,
            source_hash: None,
        };
        plan.store().transaction(|| {
            plan.schema()?;
            for (id, mapping) in &config.categories { plan.store().put("plan_category", id, mapping)?; }
            for (id, mapping) in &config.identities { plan.store().put("plan_identity", id, mapping)?; }
            for (id, reason) in &config.exclusions {
                ensure!(plan.store().contains("message", id)? && !reason.trim().is_empty(), "invalid exclusion {id}");
                plan.store().put("plan_exclusion", id, reason)?;
            }
            // Collected first so writes don't interleave with the record scan.
            let mut structural = Vec::new();
            plan.store().for_each::<Message>("message", |id, message| {
                if !config.exclusions.contains_key(&id) && !config.overrides.contains_key(&id) {
                    let thread = plan.store().contains("channel", &id)?;
                    if let Some(reason) = crate::planner::structural_reason(&message, thread, config.exclude_acknowledgements) {
                        structural.push((id, reason));
                    }
                }
                Ok(())
            })?;
            for (id, reason) in &structural {
                plan.store().put("plan_exclusion", id, reason)?;
            }
            if config.identity_policy.is_placeholder() {
                let mut posting = std::collections::BTreeSet::new();
                plan.store().for_each::<Message>("message", |id, message| {
                    if !plan.store().contains("plan_exclusion", &id)? && !config.identities.contains_key(&message.author_id) {
                        posting.insert(message.author_id);
                    }
                    Ok(())
                })?;
                let mut names = Vec::with_capacity(posting.len());
                for id in &posting {
                    let author: crate::archive::Author = plan.store().get("author", id)?.context("author missing")?;
                    names.push((id.clone(), author.name));
                }
                let reserved = config.identities.values().filter_map(|i| match i {
                    crate::plan::Identity::Placeholder { username } => Some(username.clone()),
                    crate::plan::Identity::Existing { .. } => None,
                });
                let derived = crate::plan::placeholder_identities(names.iter().map(|(id, name)| (id.as_str(), name.as_str())), reserved);
                for (id, identity) in &derived { plan.store().put("plan_identity", id, identity)?; }
            }
            if config.category_policy.is_staff() {
                let mut used = std::collections::BTreeSet::new();
                plan.store().for_each::<Message>("message", |id, message| {
                    if !plan.store().contains("plan_exclusion", &id)? {
                        used.insert(message.channel_id);
                    }
                    Ok(())
                })?;
                let mut channels = Vec::with_capacity(used.len());
                for id in &used {
                    channels.push(plan.store().get::<Channel>("channel", id)?.context("channel missing")?);
                }
                let derived = crate::plan::default_categories(&channels, |id| plan.store().get("channel", id), &config.categories)?;
                for (id, category) in &derived { plan.store().put("plan_category", id, category)?; }
            }
            for (id, parts) in &config.message_chunks {
                plan.store().put("plan_chunk", id, &true)?;
                for (index, part) in parts.iter().enumerate() { plan.store().db.execute("INSERT INTO chunks VALUES(?1,?2,?3,?4)", params![id,index as u64,part,part.chars().count() as u64])?; }
            }
            for (id, group) in &config.overrides {
                ensure!(plan.store().contains("message", id)? && !config.exclusions.contains_key(id) && !group.trim().is_empty(), "invalid manual assignment {id}");
            }
            plan.validate_mappings()?;
            plan.index_messages()?;
            plan.assign(config)?;
            plan.refresh_issues()?;
            if config.destination.is_topics() && config.native_only {
                let mut statement = plan.store().db.prepare("SELECT m.id FROM message_order m JOIN members p ON p.message_id=m.id JOIN records c ON c.kind='channel' AND c.id=m.channel WHERE json_extract(c.json,'$.kind')!='thread'")?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    let id: String = row.get(0)?;
                    if !config.overrides.contains_key(&id) { plan.issue(&format!("grouping:{id}: unthreaded conversation requires review"))?; }
                }
            }
            plan.validate_membership()?;
            Ok(())
        })?;
        Ok(plan)
    }

    pub fn store(&self) -> &Store {
        &self.archive.store
    }
    pub(crate) fn schema(&self) -> Result<()> {
        self.store().db.execute_batch("CREATE TABLE message_order(id TEXT PRIMARY KEY,channel TEXT NOT NULL,seconds INTEGER NOT NULL,nanos INTEGER NOT NULL,numeric_id TEXT NOT NULL);
CREATE INDEX message_channel_order ON message_order(channel,seconds,nanos,numeric_id);
CREATE TABLE topics(id TEXT PRIMARY KEY,channel TEXT NOT NULL,title TEXT NOT NULL,origin TEXT NOT NULL,seconds INTEGER NOT NULL,nanos INTEGER NOT NULL,numeric_id TEXT NOT NULL);
CREATE INDEX topic_order ON topics(seconds,nanos,numeric_id,id);
CREATE TABLE members(message_id TEXT PRIMARY KEY,topic TEXT NOT NULL);
CREATE TABLE chunks(message_id TEXT NOT NULL,part INTEGER NOT NULL,body TEXT NOT NULL,chars INTEGER NOT NULL,PRIMARY KEY(message_id,part));
CREATE INDEX topic_members ON members(topic,message_id);")?;
        Ok(())
    }
    pub(crate) fn index_messages(&self) -> Result<()> {
        self.store().for_each::<Message>("message", |id, message| {
            self.store().db.execute(
                "INSERT INTO message_order VALUES(?1,?2,?3,?4,?5)",
                params![
                    id,
                    message.channel_id,
                    message.created_at.timestamp(),
                    message.created_at.timestamp_subsec_nanos(),
                    format!("{:020}", id.parse::<u64>()?)
                ],
            )?;
            Ok(())
        })
    }
    fn assign(&self, config: &Config) -> Result<()> {
        let mut statement = self.store().db.prepare("SELECT m.id FROM message_order m WHERE NOT EXISTS(SELECT 1 FROM records e WHERE e.kind='plan_exclusion' AND e.id=m.id) ORDER BY channel,seconds,nanos,numeric_id")?;
        let mut rows = statement.query([])?;
        let mut previous_channel = String::new();
        let mut channel: Option<Channel> = None;
        let mut recent: Option<(chrono::DateTime<chrono::Utc>, String)> = None;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let message: Message = self
                .store()
                .get("message", &id)?
                .context("message missing")?;
            let channel_id = &message.channel_id;
            if previous_channel != *channel_id {
                channel = self.store().get("channel", channel_id)?;
                previous_channel.clone_from(channel_id);
                recent = None;
            }
            let channel = channel.as_ref().context("channel missing")?;
            let reply: Option<String> = if let Some(reply) = &message.reply_to {
                self.store().db.query_row("SELECT p.topic FROM members p JOIN message_order m ON m.id=p.message_id WHERE p.message_id=?1 AND m.channel=?2", params![reply, channel_id], |row| row.get(0)).optional()?
            } else {
                None
            };
            let (group, reason) = if config.destination == crate::plan::Destination::Chat {
                (format!("channel-{channel_id}"), "chat channel")
            } else if let Some(name) = config.overrides.get(&id) {
                (
                    format!("manual-{channel_id}-{}", crate::digest(name.as_bytes())),
                    "manual assignment",
                )
            } else if channel.kind == ChannelKind::Thread {
                (format!("thread-{channel_id}"), "native thread")
            } else if let Some(group) = reply {
                (group, "explicit same-channel reply")
            } else if !config.native_only
                && recent.as_ref().is_some_and(|(time, _)| {
                    (message.created_at - *time).num_seconds() <= config.gap_seconds as i64
                })
            {
                (recent.as_ref().unwrap().1.clone(), "time-gap baseline")
            } else {
                (format!("message-{channel_id}-{id}"), "new conversation")
            };
            let (title, origin) = if config.destination == crate::plan::Destination::Chat
                || channel.kind == ChannelKind::Thread
            {
                (channel.name.clone(), "source")
            } else {
                (
                    format!(
                        "{} - {}",
                        channel.name,
                        message.created_at.format("%Y-%m-%d %H:%M UTC")
                    ),
                    "deterministic",
                )
            };
            self.store().db.execute(
                "INSERT OR IGNORE INTO topics VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    group,
                    channel_id,
                    title,
                    origin,
                    message.created_at.timestamp(),
                    message.created_at.timestamp_subsec_nanos(),
                    format!("{:020}", id.parse::<u64>()?)
                ],
            )?;
            self.store()
                .db
                .execute("INSERT INTO members VALUES(?1,?2)", params![id, group])?;
            self.store().put("plan_reason", &id, &reason)?;
            recent = Some((message.created_at, group));
        }
        Ok(())
    }

    pub fn validate_mappings(&self) -> Result<()> {
        self.store().db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS category_policies(key TEXT PRIMARY KEY,policy TEXT NOT NULL); DELETE FROM category_policies; CREATE TEMP TABLE IF NOT EXISTS placeholder_names(name TEXT PRIMARY KEY); DELETE FROM placeholder_names;")?;
        self.store()
            .for_each::<Category>("plan_category", |id, category| {
                ensure!(
                    self.store().contains("channel", &id)?,
                    "unknown source category"
                );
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
                let mut groups = category.target_group_ids.clone();
                groups.sort();
                groups.dedup();
                let policy = serde_json::to_string(&(category.public, groups))?;
                self.store().db.execute(
                    "INSERT OR IGNORE INTO category_policies VALUES(?1,?2)",
                    params![category.target_key, policy],
                )?;
                let saved: String = self.store().db.query_row(
                    "SELECT policy FROM category_policies WHERE key=?1",
                    [&category.target_key],
                    |row| row.get(0),
                )?;
                ensure!(
                    saved == policy,
                    "conflicting audiences for shared target category"
                );
                Ok(())
            })?;
        self.store()
            .for_each::<Identity>("plan_identity", |id, identity| {
                ensure!(
                    self.store().contains("author", &id)?,
                    "unknown source identity"
                );
                match identity {
                    Identity::Existing { target_user_id } => {
                        ensure!(target_user_id > 0, "invalid target user ID")
                    }
                    Identity::Placeholder { username } => {
                        ensure!(
                            !username.is_empty()
                                && username.len() <= 60
                                && username
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
                            "invalid placeholder username"
                        );
                        self.store()
                            .db
                            .execute(
                                "INSERT INTO placeholder_names VALUES(?1)",
                                [username.to_lowercase()],
                            )
                            .context("duplicate placeholder identity")?;
                    }
                }
                Ok(())
            })?;
        self.store().for_each::<bool>("plan_chunk", |id, _| {
            let message: Message = self
                .store()
                .get("message", &id)?
                .context("chunked message missing")?;
            let Content::Available(body) = message.content else {
                anyhow::bail!("cannot chunk unavailable content")
            };
            ensure!(
                !self.store().contains("plan_exclusion", &id)?,
                "excluded message cannot have chunks"
            );
            let mut statement = self
                .store()
                .db
                .prepare("SELECT part,body,chars FROM chunks WHERE message_id=?1 ORDER BY part")?;
            let mut rows = statement.query([&id])?;
            let mut count = 0u64;
            let mut offset = 0usize;
            while let Some(row) = rows.next()? {
                let index: u64 = row.get(0)?;
                let part: String = row.get(1)?;
                let chars: u64 = row.get(2)?;
                ensure!(
                    index == count && !part.is_empty() && chars == part.chars().count() as u64,
                    "invalid chunk sequence"
                );
                let end = offset
                    .checked_add(part.len())
                    .context("chunk length overflow")?;
                ensure!(
                    body.get(offset..end) == Some(&part),
                    "chunks must preserve the entire original message in order"
                );
                offset = end;
                count += 1;
            }
            ensure!(
                count > 1 && offset == body.len(),
                "chunks must preserve the entire original message in order"
            );
            Ok(())
        })?;
        Ok(())
    }

    pub fn issue(&self, issue: &str) -> Result<()> {
        self.store().put("plan_issue", issue, &issue)
    }
    pub fn refresh_issues(&self) -> Result<()> {
        self.store()
            .db
            .execute("DELETE FROM records WHERE kind='plan_issue_order'", [])?;
        self.store().db.execute("DELETE FROM records WHERE kind='plan_issue' AND id NOT LIKE 'grouping:%' AND id NOT LIKE 'decision:%'", [])?;
        self.store().for_each::<Coverage>("scope", |id, scope| {
            if scope.state != CoverageState::Complete {
                self.issue(&format!(
                    "scope:{id}: {:?}: {}",
                    scope.state,
                    scope.reason.as_deref().unwrap_or("")
                ))?;
            }
            Ok(())
        })?;
        self.store()
            .for_each::<String>("observation", |_, observation| {
                self.issue(&format!("source-access:{observation}"))
            })?;
        self.store().for_each::<Message>("message", |id, message| {
            if self.store().contains("plan_exclusion", &id)? { return Ok(()) }
            if !self.store().contains("plan_category", &message.channel_id)? { self.issue(&format!("category:{}: explicit target audience mapping required", message.channel_id))?; }
            if !self.store().contains("plan_identity", &message.author_id)? { self.issue(&format!("identity:{}: explicit account mapping required", message.author_id))?; }
            if let Some(reply) = &message.reply_to { if !self.store().contains("message", reply)? { self.issue(&format!("reply:{id}: source reference {reply} unavailable"))?; } }
            if !matches!(message.source_type, 0|19) { self.issue(&format!("message:{id}: unsupported Discord message type {}", message.source_type))?; }
            match &message.content {
                Content::Unavailable(reason) => self.issue(&format!("content:{id}: {reason}"))?,
                Content::Available(body) => {
                    if self.oversized(&id, body)? { self.issue(&format!("size:{id}: exceeds target post character limit; explicit splitting required"))?; }
                }
            }
            for id in &message.attachment_ids {
                let attachment: Attachment = self.store().get("attachment", id)?.context("attachment missing")?;
                if !matches!(attachment.status, AttachmentState::Downloaded{..}) { self.issue(&format!("media:{id}: not downloaded; review required"))?; }
            }
            Ok(())
        })?;
        let mut statement = self.store().db.prepare("SELECT p.topic FROM members p GROUP BY p.topic HAVING sum(max(1,(SELECT count(*) FROM chunks c WHERE c.message_id=p.message_id)))>?1")?;
        let mut rows = statement
            .query([i64::try_from(self.header.target_limits.topic_posts).unwrap_or(i64::MAX)])?;
        while let Some(row) = rows.next()? {
            let topic: String = row.get(0)?;
            if self.header.destination.is_topics() {
                self.issue(&format!(
                    "topic-size:{topic}: exceeds target post count; explicit splitting required"
                ))?;
            }
        }
        self.store().db.execute("DELETE FROM records WHERE kind='plan_issue' AND id IN (SELECT id FROM records WHERE kind='plan_ack')", [])?;
        Ok(())
    }

    pub fn oversized(&self, id: &str, body: &str) -> Result<bool> {
        if !self.store().contains("plan_chunk", id)? {
            return Ok(body.chars().count() > self.header.target_limits.post_chars);
        }
        Ok(self.store().db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chunks WHERE message_id=?1 AND chars>?2)",
            params![
                id,
                i64::try_from(self.header.target_limits.post_chars).unwrap_or(i64::MAX)
            ],
            |row| row.get(0),
        )?)
    }

    pub fn validate_membership(&self) -> Result<()> {
        let bad: bool = self.store().db.query_row("SELECT EXISTS(SELECT 1 FROM members p LEFT JOIN message_order m ON m.id=p.message_id LEFT JOIN topics t ON t.id=p.topic WHERE m.id IS NULL OR t.id IS NULL OR m.channel!=t.channel OR EXISTS(SELECT 1 FROM records e WHERE e.kind='plan_exclusion' AND e.id=p.message_id))", [], |row| row.get(0))?;
        ensure!(!bad, "invalid or cross-channel assignment");
        let count: u64 = self
            .store()
            .db
            .query_row("SELECT count(*) FROM members", [], |row| row.get(0))?;
        ensure!(
            count + self.store().count("plan_exclusion")? == self.store().count("message")?,
            "unaccounted source messages"
        );
        let bad: bool = self.store().db.query_row("SELECT EXISTS(SELECT 1 FROM topics t WHERE trim(t.title)='' OR t.id='' OR NOT EXISTS(SELECT 1 FROM members p WHERE p.topic=t.id))", [], |row| row.get(0))?;
        ensure!(!bad, "empty topic");
        let bad: bool = self.store().db.query_row("SELECT EXISTS(SELECT 1 FROM topics t JOIN records c ON c.kind='channel' AND c.id=t.channel JOIN records m ON m.kind='plan_category' AND m.id=t.channel WHERE json_extract(c.json,'$.audience')!=json_extract(m.json,'$.audience'))", [], |row| row.get(0))?;
        ensure!(!bad, "category audience mismatch");
        Ok(())
    }

    pub fn acknowledged(&self, prefix: &str) -> Result<bool> {
        let mut statement = self
            .store()
            .db
            .prepare("SELECT id,json FROM records WHERE kind='plan_ack' AND id>=?1 ORDER BY id")?;
        let mut rows = statement.query([prefix])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if !id.starts_with(prefix) {
                break;
            }
            let reason: String = serde_json::from_str(&row.get::<_, String>(1)?)?;
            if !reason.trim().is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.header.schema_version == crate::SCHEMA_VERSION,
            "unsupported plan schema"
        );
        ensure!(
            !self.header.plan_id.trim().is_empty() && self.header.revision > 0,
            "invalid plan identity"
        );
        ensure!(
            crate::valid_hash(&self.header.archive_hash)
                && self.header.archive_hash == self.archive.canonical_hash()?,
            "plan bound to different archive"
        );
        ensure!(
            self.header.target_limits.post_chars > 0 && self.header.target_limits.topic_posts > 0,
            "target limits must be positive"
        );
        self.validate_mappings()?;
        self.store()
            .for_each::<String>("plan_exclusion", |id, reason| {
                ensure!(
                    self.store().contains("message", &id)? && !reason.trim().is_empty(),
                    "invalid exclusion {id}"
                );
                Ok(())
            })?;
        self.validate_membership()?;
        let order_count = self.store().count("plan_topic_order")?;
        ensure!(
            order_count == 0 || order_count == self.topic_count()?,
            "topic ordering mismatch"
        );
        if let Some(approval) = &self.header.approval {
            ensure!(
                approval.plan_hash == self.digest()?,
                "approval invalidated by plan changes"
            );
            ensure!(
                !approval.target_id.is_empty() && !approval.reviewer.is_empty(),
                "approval requires target and reviewer"
            );
            ensure!(
                self.store().count("plan_issue")? == 0
                    && self.store().count("plan_issue_order")? == 0,
                "cannot approve unresolved plan"
            );
            self.store().for_each::<Coverage>("scope", |id, scope| {
                ensure!(
                    scope.state == CoverageState::Complete
                        || self.acknowledged(&format!("scope:{id}:"))?,
                    "incomplete source scope requires explicit review"
                );
                Ok(())
            })?;
            self.store().for_each::<String>("observation", |_, value| {
                ensure!(
                    self.acknowledged(&format!("source-access:{value}"))?,
                    "incomplete source scope requires explicit review"
                );
                Ok(())
            })?;
            if !self.header.destination.is_topics() {
                self.store()
                    .for_each::<Category>("plan_category", |id, mapping| {
                        let channel: Channel = self
                            .store()
                            .get("channel", &id)?
                            .context("unknown channel")?;
                        ensure!(
                            mapping.audience == channel.audience,
                            "chat source audience mismatch"
                        );
                        if channel.kind == ChannelKind::Thread {
                            let parent: Channel = self
                                .store()
                                .get(
                                    "channel",
                                    channel.parent_id.as_ref().context("missing parent")?,
                                )?
                                .context("missing parent")?;
                            let parent_mapping: Category = self
                                .store()
                                .get("plan_category", &parent.id)?
                                .context("chat thread needs parent category mapping")?;
                            ensure!(
                                channel.audience == parent.audience
                                    && mapping.target_key == parent_mapping.target_key
                                    && mapping.public == parent_mapping.public
                                    && mapping.target_group_ids == parent_mapping.target_group_ids,
                                "chat thread must share parent audience and category"
                            );
                        }
                        Ok(())
                    })?;
            }
            let bad:bool=self.store().db.query_row("SELECT EXISTS(SELECT 1 FROM topics t WHERE NOT EXISTS(SELECT 1 FROM records r WHERE r.kind='plan_category' AND r.id=t.channel))",[],|row|row.get(0))?;
            ensure!(!bad, "missing category mapping");
            let oversized:bool=self.store().db.query_row("SELECT EXISTS(SELECT 1 FROM members p GROUP BY p.topic HAVING sum(max(1,(SELECT count(*) FROM chunks c WHERE c.message_id=p.message_id)))>?1)",[i64::try_from(self.header.target_limits.topic_posts).unwrap_or(i64::MAX)],|row|row.get(0))?;
            ensure!(
                !self.header.destination.is_topics() || !oversized,
                "topic exceeds approved target limit"
            );
            let mut statement = self
                .store()
                .db
                .prepare("SELECT message_id FROM members ORDER BY message_id")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let message: Message = self
                    .store()
                    .get("message", &id)?
                    .context("unknown message")?;
                ensure!(
                    self.store().contains("plan_identity", &message.author_id)?,
                    "missing identity mapping"
                );
                match &message.content {
                    Content::Available(body) => ensure!(
                        !self.oversized(&id, body)?,
                        "message exceeds approved target limit"
                    ),
                    Content::Unavailable(_) => ensure!(
                        self.acknowledged(&format!("content:{id}:"))?,
                        "unavailable content cannot be approved"
                    ),
                }
                for id in &message.attachment_ids {
                    let attachment: Attachment = self
                        .store()
                        .get("attachment", id)?
                        .context("missing attachment")?;
                    ensure!(
                        matches!(attachment.status, AttachmentState::Downloaded { .. })
                            || self.acknowledged(&format!("media:{id}:"))?,
                        "unavailable media cannot be approved"
                    );
                }
            }
        }
        Ok(())
    }

    pub fn topic_count(&self) -> Result<u64> {
        Ok(self
            .store()
            .db
            .query_row("SELECT count(*) FROM topics", [], |row| row.get(0))?)
    }
    pub fn full_digest(&self) -> Result<String> {
        crate::hash(&PlanView(self, false, true))
    }
    pub fn jsonl_digest(&self) -> Result<String> {
        crate::stream_digest(|writer| self.write_jsonl(writer))
    }
    pub fn digest(&self) -> Result<String> {
        crate::hash(&PlanView(self, false, false))
    }
    pub fn write_json(&self, writer: impl Write) -> Result<()> {
        serde_json::to_writer(writer, &PlanView(self, false, true))?;
        Ok(())
    }
    pub fn write_new(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        self.write_jsonl(std::io::BufWriter::new(&mut file))?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        Ok(())
    }
    pub fn write_jsonl(&self, mut writer: impl Write) -> Result<()> {
        writer.write_all(b"{\"type\":\"plan\",\"value\":")?;
        serde_json::to_writer(&mut writer, &PlanView(self, true, true))?;
        writer.write_all(b"}\n")?;
        self.each_topic(|topic| {
            writer.write_all(b"{\"type\":\"topic\",\"value\":")?;
            serde_json::to_writer(&mut writer, &topic)?;
            writer.write_all(b"}\n")?;
            Ok(())
        })?;
        writer.flush()?;
        Ok(())
    }
    fn each_topic(&self, mut action: impl FnMut(TopicView<'_>) -> Result<()>) -> Result<()> {
        let sql = if self.store().count("plan_topic_order")? > 0 {
            "SELECT t.id,t.channel,t.title,t.origin FROM records o JOIN topics t ON t.id=json_extract(o.json,'$') WHERE o.kind='plan_topic_order' ORDER BY o.id"
        } else {
            "SELECT id,channel,title,origin FROM topics ORDER BY seconds,nanos,numeric_id,id"
        };
        let mut statement = self.store().db.prepare(sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            action(TopicView {
                store: self.store(),
                id: row.get(0)?,
                channel_id: row.get(1)?,
                title: row.get(2)?,
                title_origin: row.get(3)?,
            })?;
        }
        Ok(())
    }
}

struct Map<'a, T>(&'a Store, &'a str, PhantomData<T>);
impl<T: serde::de::DeserializeOwned + Serialize> Serialize for Map<'_, T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_map(None)?;
        self.0
            .for_each::<T>(self.1, |id, value| {
                out.serialize_entry(&id, &value)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(())
            })
            .map_err(serde::ser::Error::custom)?;
        out.end()
    }
}
struct List<'a>(&'a Store, &'a str);
impl Serialize for List<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_seq(None)?;
        self.0
            .for_each::<String>(self.1, |_, value| {
                out.serialize_element(&value)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(())
            })
            .map_err(serde::ser::Error::custom)?;
        out.end()
    }
}
struct Members<'a>(&'a Store, &'a str);
impl Serialize for Members<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_seq(None)?;
        let mut statement=self.0.db.prepare("SELECT p.message_id FROM members p JOIN message_order m ON m.id=p.message_id WHERE p.topic=?1 ORDER BY m.seconds,m.nanos,m.numeric_id").map_err(serde::ser::Error::custom)?;
        let mut rows = statement
            .query([self.1])
            .map_err(serde::ser::Error::custom)?;
        while let Some(row) = rows.next().map_err(serde::ser::Error::custom)? {
            out.serialize_element(&row.get::<_, String>(0).map_err(serde::ser::Error::custom)?)?;
        }
        out.end()
    }
}
struct TopicView<'a> {
    store: &'a Store,
    id: String,
    channel_id: String,
    title: String,
    title_origin: String,
}
impl Serialize for TopicView<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_struct("Topic", 5)?;
        out.serialize_field("id", &self.id)?;
        out.serialize_field("channel_id", &self.channel_id)?;
        out.serialize_field("title", &self.title)?;
        out.serialize_field("title_origin", &self.title_origin)?;
        out.serialize_field("message_ids", &Members(self.store, &self.id))?;
        out.end()
    }
}
pub(crate) struct Topics<'a>(pub &'a DiskPlan, pub bool);
impl Serialize for Topics<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_seq(None)?;
        if !self.1 {
            self.0
                .each_topic(|topic| {
                    out.serialize_element(&topic)
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    Ok(())
                })
                .map_err(serde::ser::Error::custom)?;
        }
        out.end()
    }
}
struct PlanView<'a>(&'a DiskPlan, bool, bool);
pub(crate) struct Chunks<'a>(pub &'a Store);
struct Parts<'a>(&'a Store, &'a str);
impl Serialize for Chunks<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_map(None)?;
        self.0
            .for_each::<bool>("plan_chunk", |id, _| {
                out.serialize_entry(&id, &Parts(self.0, &id))
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(())
            })
            .map_err(serde::ser::Error::custom)?;
        out.end()
    }
}
impl Serialize for Parts<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_seq(None)?;
        let mut statement = self
            .0
            .db
            .prepare("SELECT body FROM chunks WHERE message_id=?1 ORDER BY part")
            .map_err(serde::ser::Error::custom)?;
        let mut rows = statement
            .query([self.1])
            .map_err(serde::ser::Error::custom)?;
        while let Some(row) = rows.next().map_err(serde::ser::Error::custom)? {
            out.serialize_element(&row.get::<_, String>(0).map_err(serde::ser::Error::custom)?)?;
        }
        out.end()
    }
}
impl Serialize for PlanView<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let p = self.0;
        let h = &p.header;
        let s = p.store();
        let chunks = s.count("plan_chunk").map_err(serde::ser::Error::custom)? > 0;
        let mut out = serializer.serialize_struct(
            "Plan",
            (if chunks { 16 } else { 15 }) + usize::from(!h.destination.is_topics()),
        )?;
        out.serialize_field("schema_version", &h.schema_version)?;
        out.serialize_field("plan_id", &h.plan_id)?;
        out.serialize_field("revision", &h.revision)?;
        out.serialize_field("archive_hash", &h.archive_hash)?;
        out.serialize_field("grouping_version", &h.grouping_version)?;
        if !h.destination.is_topics() {
            out.serialize_field("destination", &h.destination)?;
        }
        out.serialize_field(
            "categories",
            &Map::<Category>(s, "plan_category", PhantomData),
        )?;
        out.serialize_field(
            "identities",
            &Map::<Identity>(s, "plan_identity", PhantomData),
        )?;
        out.serialize_field("topics", &Topics(p, self.1))?;
        out.serialize_field(
            "exclusions",
            &Map::<String>(s, "plan_exclusion", PhantomData),
        )?;
        out.serialize_field(
            "unresolved",
            &List(
                s,
                if s.count("plan_issue_order")
                    .map_err(serde::ser::Error::custom)?
                    > 0
                {
                    "plan_issue_order"
                } else {
                    "plan_issue"
                },
            ),
        )?;
        out.serialize_field("reviewer_edits", &List(s, "plan_edit"))?;
        out.serialize_field(
            "assignment_reasons",
            &Map::<String>(s, "plan_reason", PhantomData),
        )?;
        out.serialize_field(
            "acknowledgements",
            &Map::<String>(s, "plan_ack", PhantomData),
        )?;
        out.serialize_field("target_limits", &h.target_limits)?;
        if chunks {
            out.serialize_field("message_chunks", &Chunks(s))?;
        }
        out.serialize_field("approval", &if self.2 { h.approval.as_ref() } else { None })?;
        out.end()
    }
}
