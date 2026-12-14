use crate::{file_digest, object_path, valid_hash, validate_id, SCHEMA_VERSION};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CoverageState {
    Complete,
    Partial,
    Inaccessible,
    Failed,
    Excluded,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Coverage {
    pub state: CoverageState,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub archive_id: String,
    pub guild_id: String,
    pub exporter_version: String,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub cutoff: DateTime<Utc>,
    pub scope: BTreeMap<String, Coverage>,
    pub access_observations: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthorKind {
    User,
    Bot,
    Webhook,
    Deleted,
    Unknown,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Author {
    pub id: String,
    pub name: String,
    pub kind: AuthorKind,
    pub avatar: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Text,
    Announcement,
    Forum,
    Thread,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub kind: ChannelKind,
    pub parent_id: Option<String>,
    pub archived: bool,
    pub locked: bool,
    pub tags: Vec<String>,
    pub audience: String,
    pub permission_evidence: serde_json::Value,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", content = "value", rename_all = "snake_case")]
pub enum Content {
    Available(String),
    Unavailable(String),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub channel_id: String,
    pub author_id: String,
    pub source_type: u32,
    pub content: Content,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub reply_to: Option<String>,
    pub flags: u64,
    pub attachment_ids: Vec<String>,
    pub embeds: Vec<serde_json::Value>,
    pub observed_at: DateTime<Utc>,
    pub raw_page: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AttachmentState {
    Pending,
    Downloaded {
        path: String,
        sha256: String,
        bytes: u64,
    },
    Missing {
        reason: String,
    },
    Excluded {
        reason: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    pub filename: String,
    pub mime_type: Option<String>,
    pub declared_bytes: u64,
    pub source_url: String,
    pub status: AttachmentState,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawPage {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub endpoint: String,
    pub cursor: Option<String>,
    pub page_hash: String,
    pub retries: u32,
    pub last_error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Archive {
    pub manifest: Manifest,
    pub channels: BTreeMap<String, Channel>,
    pub authors: BTreeMap<String, Author>,
    pub messages: BTreeMap<String, Message>,
    pub attachments: BTreeMap<String, Attachment>,
    pub raw_pages: BTreeMap<String, RawPage>,
    pub checkpoints: BTreeMap<String, Checkpoint>,
}
impl Archive {
    pub fn load(path: &Path) -> Result<Self> {
        let archive: Self =
            serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(path)?))?;
        archive.validate()?;
        Ok(archive)
    }
    pub fn validate(&self) -> Result<()> {
        let m = &self.manifest;
        ensure!(
            m.schema_version == SCHEMA_VERSION,
            "unsupported archive schema {}",
            m.schema_version
        );
        ensure!(!m.archive_id.trim().is_empty(), "missing archive ID");
        validate_id(&m.guild_id)?;
        ensure!(
            m.completed_at.is_none_or(|t| t >= m.started_at),
            "completion predates export"
        );
        for (id, coverage) in &m.scope {
            validate_id(id)?;
            if coverage.state != CoverageState::Complete {
                ensure!(
                    coverage
                        .reason
                        .as_ref()
                        .is_some_and(|s| !s.trim().is_empty()),
                    "scope {id} requires a reason"
                );
            }
        }
        for (id, c) in &self.channels {
            validate_id(id)?;
            ensure!(*id == c.id, "channel key mismatch");
            ensure!(
                !c.audience.trim().is_empty(),
                "channel {id} missing audience"
            );
            if c.kind == ChannelKind::Thread {
                let parent = c.parent_id.as_ref().context("thread requires a parent")?;
                let parent = self
                    .channels
                    .get(parent)
                    .context("thread parent unavailable")?;
                ensure!(parent.kind != ChannelKind::Thread, "nested thread parent");
            }
        }
        for (id, a) in &self.authors {
            validate_id(id)?;
            ensure!(*id == a.id, "author key mismatch");
        }
        for (id, msg) in &self.messages {
            self.validate_message(id, msg)?;
        }
        for (id, a) in &self.attachments {
            validate_id(id)?;
            ensure!(*id == a.id, "attachment key mismatch");
            match &a.status {
                AttachmentState::Downloaded { sha256, bytes, .. } => {
                    ensure!(valid_hash(sha256), "invalid attachment hash");
                    ensure!(
                        *bytes == a.declared_bytes,
                        "attachment size differs from declaration"
                    );
                }
                AttachmentState::Missing { reason } | AttachmentState::Excluded { reason } => {
                    ensure!(!reason.trim().is_empty(), "missing attachment reason")
                }
                AttachmentState::Pending => {}
            }
        }
        for (id, p) in &self.raw_pages {
            ensure!(
                valid_hash(&p.sha256) && *id == p.sha256,
                "raw page hash mismatch"
            );
        }
        for c in self.checkpoints.values() {
            ensure!(
                self.raw_pages.contains_key(&c.page_hash),
                "checkpoint references missing page"
            );
        }
        Ok(())
    }
    pub(crate) fn validate_message(&self, id: &str, msg: &Message) -> Result<()> {
        validate_message(id, msg, self.manifest.cutoff, |kind, key| {
            Ok(match kind {
                "channel" => self.channels.contains_key(key),
                "author" => self.authors.contains_key(key),
                "scope" => self.manifest.scope.contains_key(key),
                "page" => self.raw_pages.contains_key(key),
                "attachment" => self.attachments.contains_key(key),
                _ => unreachable!("unknown message reference kind"),
            })
        })
    }
    pub fn verify_objects(&self, root: &Path) -> Result<()> {
        self.validate()?;
        for p in self.raw_pages.values() {
            check_object(root, &p.path, &p.sha256, p.bytes)?;
        }
        for a in self.attachments.values() {
            if let AttachmentState::Downloaded {
                path,
                sha256,
                bytes,
            } = &a.status
            {
                check_object(root, path, sha256, *bytes)?;
            }
        }
        Ok(())
    }
}
pub(crate) fn validate_message(
    id: &str,
    msg: &Message,
    cutoff: DateTime<Utc>,
    exists: impl Fn(&str, &str) -> Result<bool>,
) -> Result<()> {
    validate_id(id)?;
    ensure!(id == msg.id, "message key mismatch");
    ensure!(
        exists("channel", &msg.channel_id)?,
        "message {id}: missing channel"
    );
    ensure!(
        exists("author", &msg.author_id)?,
        "message {id}: missing author"
    );
    ensure!(
        exists("scope", &msg.channel_id)?,
        "message {id}: channel outside declared scope"
    );
    ensure!(msg.created_at <= cutoff, "message {id} exceeds cutoff");
    ensure!(
        msg.edited_at.is_none_or(|t| t >= msg.created_at),
        "message {id}: invalid edit time"
    );
    if let Some(reply) = &msg.reply_to {
        validate_id(reply)?;
    }
    if let Content::Unavailable(reason) = &msg.content {
        ensure!(!reason.trim().is_empty(), "missing content reason");
    }
    ensure!(
        exists("page", &msg.raw_page)?,
        "message {id}: missing raw provenance"
    );
    let mut seen = BTreeSet::new();
    for a in &msg.attachment_ids {
        ensure!(
            seen.insert(a) && exists("attachment", a)?,
            "message {id}: invalid attachment {a}"
        );
    }
    Ok(())
}
fn check_object(root: &Path, path: &str, hash: &str, bytes: u64) -> Result<()> {
    let actual = file_digest(&object_path(root, path)?)?;
    ensure!(
        actual == (hash.to_owned(), bytes),
        "object integrity mismatch: {path}"
    );
    Ok(())
}
