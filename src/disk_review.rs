//! SQLite review state with streamed, compatible revision files and disk-backed undo.
use crate::{
    archive::{Channel, Content, Message},
    disk_plan::DiskPlan,
    plan::Approval,
    review::Action,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    io::Write,
    path::{Path, PathBuf},
};

pub struct DiskReview {
    pub plan: DiskPlan,
    root: PathBuf,
    baseline_revision: u64,
    pub digest: String,
    poisoned: bool,
}
impl DiskReview {
    pub fn open(mut plan: DiskPlan, root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        let expected = plan.full_digest()?;
        let baseline = root.join("baseline.json");
        if baseline.exists() {
            plan.replace_json(&baseline, false)?;
            ensure!(
                plan.full_digest()? == expected,
                "review journal belongs to another baseline plan"
            );
        } else {
            Self::save(&plan, &baseline, None)?;
        }
        plan.store().db.execute_batch(
            "CREATE TABLE review_undo(revision INTEGER PRIMARY KEY,hash TEXT NOT NULL);",
        )?;
        let mut review = Self {
            baseline_revision: plan.header.revision,
            digest: plan.digest()?,
            plan,
            root: root.into(),
            poisoned: false,
        };
        let mut files = 0u64;
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("revision-") {
                files += 1;
            }
        }
        for _ in 0..files {
            let previous_revision = review.plan.header.revision;
            let previous_hash = review.plan.full_digest()?;
            let next = previous_revision
                .checked_add(1)
                .context("revision overflow")?;
            let path = review.revision_path(next);
            let (previous, action) = review
                .plan
                .replace_json(&path, true)?
                .context("missing journal metadata")?;
            ensure!(
                previous == review.digest && review.plan.header.revision == next,
                "broken review journal chain"
            );
            let recorded: String = review.plan.store().db.query_row(
                "SELECT json FROM records WHERE kind='plan_edit' ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            ensure!(
                serde_json::from_str::<String>(&recorded)? == action,
                "journal action differs from plan history"
            );
            if action == "undo" {
                review.pop_undo()?;
            } else {
                review.plan.store().db.execute(
                    "INSERT INTO review_undo VALUES(?1,?2)",
                    params![previous_revision, previous_hash],
                )?;
            }
            review.digest = review.plan.digest()?;
        }
        Ok(review)
    }
    fn revision_path(&self, revision: u64) -> PathBuf {
        self.root.join(format!("revision-{revision:020}.json"))
    }
    fn save(plan: &DiskPlan, path: &Path, entry: Option<(&str, &str)>) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
        {
            let mut writer = std::io::BufWriter::new(&mut file);
            if let Some((previous, action)) = entry {
                writer.write_all(b"{\"previous_hash\":")?;
                serde_json::to_writer(&mut writer, previous)?;
                writer.write_all(b",\"plan\":")?;
                plan.write_json(&mut writer)?;
                writer.write_all(b",\"action\":")?;
                serde_json::to_writer(&mut writer, action)?;
                writer.write_all(b"}")?;
            } else {
                plan.write_json(&mut writer)?;
            }
            writer.flush()?;
        }
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        std::fs::File::open(path.parent().unwrap())?.sync_all()?;
        Ok(())
    }
    fn pop_undo(&self) -> Result<(u64, String)> {
        let row = self
            .plan
            .store()
            .db
            .query_row(
                "SELECT revision,hash FROM review_undo ORDER BY revision DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .context("nothing to undo")?;
        self.plan
            .store()
            .db
            .execute("DELETE FROM review_undo WHERE revision=?1", [row.0])?;
        Ok(row)
    }
    pub fn apply(&mut self, revision: u64, action: Action) -> Result<()> {
        ensure!(
            !self.poisoned,
            "journal publication interrupted; restart review before editing"
        );
        ensure!(
            revision == self.plan.header.revision,
            "stale revision; reload before editing"
        );
        ensure!(
            serde_json::to_vec(&action)?.len() <= 1024 * 1024,
            "review action exceeds 1 MiB"
        );
        ensure!(
            self.plan.header.destination.is_topics()
                || !matches!(
                    action,
                    Action::Move { .. } | Action::Merge { .. } | Action::Rename { .. }
                ),
            "chat uses source channels and threads; conversation edits do not apply"
        );
        let saved = self.plan.header.clone();
        let previous_full = self.plan.full_digest()?;
        let name = if matches!(action, Action::Undo) {
            "undo".into()
        } else {
            serde_json::to_string(&action)?
        };
        ensure!(
            serde_json::to_vec(&name)?.len() + 256 <= crate::disk_archive::MAX_RECORD_BYTES,
            "encoded review action exceeds journal record limit"
        );
        self.plan.store().db.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| {
            self.plan.header.approval = None;
            if matches!(action, Action::Undo) {
                let (prior, hash) = self.pop_undo()?;
                let path = if prior == self.baseline_revision {
                    self.root.join("baseline.json")
                } else {
                    self.revision_path(prior)
                };
                self.plan
                    .replace_json(&path, prior != self.baseline_revision)?;
                ensure!(
                    self.plan.full_digest()? == hash,
                    "undo history changed on disk"
                );
                self.plan.header.approval = None;
            } else {
                self.edit(&action)?;
            }
            self.plan.header.revision = revision.checked_add(1).context("revision overflow")?;
            self.normalize()?;
            let index = self.plan.store().count("plan_edit")?;
            self.plan
                .store()
                .put("plan_edit", &format!("{index:020}"), &name)?;
            if let Action::Approve {
                target_id,
                reviewer,
            } = &action
            {
                ensure!(
                    !target_id.trim().is_empty() && !reviewer.trim().is_empty(),
                    "target and reviewer required"
                );
                self.plan.header.approval = Some(Approval {
                    plan_hash: self.plan.digest()?,
                    target_id: target_id.clone(),
                    reviewer: reviewer.clone(),
                });
            }
            self.plan.validate()?;
            if !matches!(action, Action::Undo) {
                self.plan.store().db.execute(
                    "INSERT INTO review_undo VALUES(?1,?2)",
                    params![revision, previous_full],
                )?;
            }
            let digest = self.plan.digest()?;
            let path = self.revision_path(self.plan.header.revision);
            ensure!(
                !path.exists(),
                "revision already published; reload before editing"
            );
            // Publication is authoritative even if the directory fsync or ephemeral
            // SQLite commit fails. Never keep editing stale state after that point.
            self.poisoned = true;
            if let Err(error) = Self::save(&self.plan, &path, Some((&self.digest, &name))) {
                self.poisoned = path.exists();
                return Err(error);
            }
            self.plan.store().db.execute_batch("COMMIT")?;
            self.digest = digest;
            self.poisoned = false;
            Ok(())
        })();
        if result.is_err() {
            self.plan.store().db.execute_batch("ROLLBACK")?;
            self.plan.header = saved;
        }
        result
    }
    fn selected(&self, ids: &[String]) -> Result<String> {
        ensure!(
            !ids.is_empty() && ids.len() <= 10000,
            "select 1-10000 messages"
        );
        let mut seen = BTreeSet::new();
        let mut channel = None;
        self.plan.store().db.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS selected(id TEXT PRIMARY KEY); DELETE FROM selected;",
        )?;
        for id in ids {
            ensure!(
                seen.insert(id) && !self.plan.store().contains("plan_exclusion", id)?,
                "duplicate/excluded message selection"
            );
            let message: Message = self
                .plan
                .store()
                .get("message", id)?
                .context("unknown message")?;
            ensure!(
                channel.as_ref().is_none_or(|c| c == &message.channel_id),
                "cannot merge source channels"
            );
            channel = Some(message.channel_id);
            self.plan
                .store()
                .db
                .execute("INSERT INTO selected VALUES(?1)", [id])?;
        }
        Ok(channel.unwrap())
    }
    fn confirm_selected(&self) -> Result<()> {
        self.plan.store().db.execute("DELETE FROM records WHERE kind='plan_issue' AND EXISTS(SELECT 1 FROM selected s WHERE substr(records.id,1,length('decision:'||s.id||':'))='decision:'||s.id||':' OR substr(records.id,1,length('grouping:'||s.id||':'))='grouping:'||s.id||':')",[])?;
        self.plan.store().db.execute("INSERT INTO records SELECT 'plan_reason',s.id,json_quote('reviewed by operator') FROM selected s WHERE NOT EXISTS(SELECT 1 FROM records e WHERE e.kind='plan_exclusion' AND e.id=s.id) ON CONFLICT(kind,id) DO UPDATE SET json=excluded.json",[])?;
        Ok(())
    }
    fn edit(&self, action: &Action) -> Result<()> {
        let db = &self.plan.store().db;
        match action {
            Action::SplitMessage {
                message_id,
                max_chars,
            } => {
                ensure!(
                    *max_chars > 0 && *max_chars <= self.plan.header.target_limits.post_chars,
                    "chunk size must fit target limit"
                );
                ensure!(
                    !self.plan.store().contains("plan_exclusion", message_id)?,
                    "cannot split excluded message"
                );
                let message: Message = self
                    .plan
                    .store()
                    .get("message", message_id)?
                    .context("unknown message")?;
                let Content::Available(body) = message.content else {
                    anyhow::bail!("cannot split unavailable content")
                };
                db.execute("DELETE FROM chunks WHERE message_id=?1", [message_id])?;
                db.execute(
                    "DELETE FROM records WHERE kind='plan_chunk' AND id=?1",
                    [message_id],
                )?;
                if body.chars().count() > *max_chars {
                    self.plan.store().put("plan_chunk", message_id, &true)?;
                    let mut chars = body.chars();
                    let mut part = 0u64;
                    loop {
                        let text: String = chars.by_ref().take(*max_chars).collect();
                        if text.is_empty() {
                            break;
                        }
                        db.execute(
                            "INSERT INTO chunks VALUES(?1,?2,?3,?4)",
                            params![message_id, part, text, text.chars().count() as u64],
                        )?;
                        part += 1;
                    }
                }
            }
            Action::Rename { topic_id, title } => {
                ensure!(
                    !title.trim().is_empty() && title.chars().count() <= 255,
                    "title must contain 1-255 characters"
                );
                ensure!(
                    db.execute(
                        "UPDATE topics SET title=?2,origin='manual' WHERE id=?1",
                        params![topic_id, title]
                    )? == 1,
                    "unknown topic"
                );
            }
            Action::Move {
                message_ids,
                target_topic_id,
            } => {
                let channel = self.selected(message_ids)?;
                let target = target_topic_id.clone().unwrap_or(format!(
                    "review-{}-{}",
                    self.plan.header.revision + 1,
                    crate::hash(message_ids)?
                ));
                let previous: Option<String> = db
                    .query_row("SELECT channel FROM topics WHERE id=?1", [&target], |r| {
                        r.get(0)
                    })
                    .optional()?;
                if let Some(previous) = previous {
                    ensure!(previous == channel, "cannot move messages across channels");
                } else {
                    ensure!(target_topic_id.is_none(), "unknown target topic");
                    let source: Channel = self
                        .plan
                        .store()
                        .get("channel", &channel)?
                        .context("missing channel")?;
                    db.execute(
                        "INSERT INTO topics VALUES(?1,?2,?3,'manual',0,0,'')",
                        params![
                            target,
                            channel,
                            format!("{} - reviewed conversation", source.name)
                        ],
                    )?;
                }
                db.execute(
                    "UPDATE members SET topic=?1 WHERE message_id IN(SELECT id FROM selected)",
                    [target],
                )?;
                self.confirm_selected()?;
            }
            Action::Merge {
                topic_ids,
                target_topic_id,
            } => {
                ensure!(
                    topic_ids.contains(target_topic_id)
                        && topic_ids.len() > 1
                        && topic_ids.len() <= 10000,
                    "select target and at least one other topic"
                );
                db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS selected(id TEXT PRIMARY KEY); DELETE FROM selected;")?;
                let mut channel = None;
                let mut seen = BTreeSet::new();
                for id in topic_ids {
                    ensure!(seen.insert(id), "duplicate topic selection");
                    let current: String = db
                        .query_row("SELECT channel FROM topics WHERE id=?1", [id], |r| r.get(0))
                        .optional()?
                        .context("unknown topic")?;
                    ensure!(
                        channel.as_ref().is_none_or(|c| c == &current),
                        "cannot merge source channels"
                    );
                    channel = Some(current);
                    db.execute(
                        "INSERT INTO selected SELECT message_id FROM members WHERE topic=?1",
                        [id],
                    )?;
                }
                db.execute(
                    "UPDATE members SET topic=?1 WHERE message_id IN(SELECT id FROM selected)",
                    [target_topic_id],
                )?;
                self.confirm_selected()?;
            }
            Action::Exclude {
                message_ids,
                reason,
            } => {
                ensure!(!reason.trim().is_empty(), "exclusion reason required");
                self.selected(message_ids)?;
                for id in message_ids {
                    self.plan.store().put("plan_exclusion", id, reason)?;
                    db.execute("DELETE FROM members WHERE message_id=?1", [id])?;
                    db.execute("DELETE FROM chunks WHERE message_id=?1", [id])?;
                    db.execute(
                        "DELETE FROM records WHERE kind IN('plan_chunk','plan_reason') AND id=?1",
                        [id],
                    )?;
                }
                self.confirm_selected()?;
            }
            Action::ConfirmTopic { topic_id } => {
                ensure!(
                    db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM topics WHERE id=?1)",
                        [topic_id],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "unknown topic"
                );
                db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS selected(id TEXT PRIMARY KEY); DELETE FROM selected;")?;
                db.execute(
                    "INSERT INTO selected SELECT message_id FROM members WHERE topic=?1",
                    [topic_id],
                )?;
                self.confirm_selected()?;
            }
            Action::MapCategory {
                source_id,
                category,
            } => {
                ensure!(
                    self.plan.store().contains("channel", source_id)?,
                    "unknown source channel"
                );
                self.plan
                    .store()
                    .put("plan_category", source_id, category)?;
            }
            Action::MapIdentity {
                source_id,
                identity,
            } => {
                ensure!(
                    self.plan.store().contains("author", source_id)?,
                    "unknown source author"
                );
                self.plan
                    .store()
                    .put("plan_identity", source_id, identity)?;
            }
            Action::Acknowledge { issue, reason } => {
                ensure!(
                    self.plan.store().contains("plan_issue", issue)?,
                    "unknown review issue"
                );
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
                self.plan.store().put("plan_ack", issue, reason)?;
            }
            Action::Approve { .. } => {}
            Action::Undo => unreachable!(),
        }
        Ok(())
    }
    fn normalize(&self) -> Result<()> {
        let db = &self.plan.store().db;
        db.execute_batch("DELETE FROM topics WHERE NOT EXISTS(SELECT 1 FROM members p WHERE p.topic=topics.id);
UPDATE topics SET (seconds,nanos,numeric_id)=(SELECT m.seconds,m.nanos,m.numeric_id FROM members p JOIN message_order m ON m.id=p.message_id WHERE p.topic=topics.id ORDER BY m.seconds,m.nanos,m.numeric_id LIMIT 1);
DELETE FROM records WHERE kind='plan_topic_order';
CREATE TEMP TABLE IF NOT EXISTS review_issues(id TEXT PRIMARY KEY,json TEXT NOT NULL);
DELETE FROM review_issues;
INSERT INTO review_issues SELECT id,json FROM records WHERE kind='plan_issue' AND (substr(id,1,9)='decision:' OR substr(id,1,9)='grouping:');")?;
        self.plan.refresh_issues()?;
        db.execute(
            "INSERT OR IGNORE INTO records SELECT 'plan_issue',id,json FROM review_issues",
            [],
        )?;
        db.execute("DELETE FROM records WHERE kind='plan_issue' AND id IN(SELECT id FROM records WHERE kind='plan_ack')",[])?;
        db.execute(
            "DELETE FROM records WHERE kind='plan_issue' AND substr(id,1,11)='topic-size:'",
            [],
        )?;
        if self.plan.header.destination.is_topics() {
            let mut statement=db.prepare("SELECT p.topic FROM members p GROUP BY p.topic HAVING sum(max(1,(SELECT count(*) FROM chunks c WHERE c.message_id=p.message_id)))>?1")?;
            let mut rows = statement
                .query([
                    i64::try_from(self.plan.header.target_limits.topic_posts).unwrap_or(i64::MAX)
                ])?;
            while let Some(row) = rows.next()? {
                self.plan.issue(&format!(
                    "topic-size:{}: explicit split required",
                    row.get::<_, String>(0)?
                ))?;
            }
        }
        Ok(())
    }
    pub fn export(&self) -> Result<PathBuf> {
        ensure!(!self.poisoned, "restart review before exporting");
        let path = self
            .root
            .join(format!("plan-{}.jsonl", self.plan.header.revision));
        if path.exists() {
            let expected = self.plan.jsonl_digest()?;
            ensure!(
                crate::file_digest(&path)?.0 == expected,
                "existing plan output differs"
            );
        } else {
            self.plan.write_new(&path)?;
        }
        Ok(path)
    }
}

const PAGE_BYTES: usize = 8 * 1024 * 1024;
fn append_page(
    items: &mut Vec<Value>,
    item: Value,
    bytes: &mut usize,
    budget: usize,
) -> Result<bool> {
    let size = serde_json::to_vec(&item)?.len();
    ensure!(
        size <= budget,
        "individual review item exceeds response limit"
    );
    if *bytes + size > budget {
        return Ok(false);
    }
    *bytes += size;
    items.push(item);
    Ok(true)
}
impl DiskReview {
    fn records(&self, kind: &str, offset: usize, budget: usize) -> Result<Vec<Value>> {
        let mut statement = self
            .plan
            .store()
            .db
            .prepare("SELECT json FROM records WHERE kind=?1 ORDER BY id LIMIT 50 OFFSET ?2")?;
        let mut rows = statement.query(params![kind, i64::try_from(offset)?])?;
        let mut items = vec![];
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let item = serde_json::from_str(&row.get::<_, String>(0)?)?;
            if !append_page(&mut items, item, &mut bytes, budget)? {
                break;
            }
        }
        Ok(items)
    }
    pub fn state(&self, offset: usize) -> Result<Value> {
        let sql = if self.plan.store().count("plan_topic_order")? > 0 {
            "SELECT t.id,t.title,t.channel,(SELECT count(*) FROM members p WHERE p.topic=t.id) FROM records o JOIN topics t ON t.id=json_extract(o.json,'$') WHERE o.kind='plan_topic_order' ORDER BY o.id LIMIT 50 OFFSET ?1"
        } else {
            "SELECT t.id,t.title,t.channel,(SELECT count(*) FROM members p WHERE p.topic=t.id) FROM topics t ORDER BY t.seconds,t.nanos,t.numeric_id,t.id LIMIT 50 OFFSET ?1"
        };
        let mut statement = self.plan.store().db.prepare(sql)?;
        let mut rows = statement.query([i64::try_from(offset)?])?;
        let mut topics = vec![];
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let topic = json!({"id":row.get::<_,String>(0)?,"title":row.get::<_,String>(1)?,"channel_id":row.get::<_,String>(2)?,"count":row.get::<_,u64>(3)?});
            if !append_page(&mut topics, topic, &mut bytes, PAGE_BYTES / 2)? {
                break;
            }
        }
        let kind = if self.plan.store().count("plan_issue_order")? > 0 {
            "plan_issue_order"
        } else {
            "plan_issue"
        };
        Ok(
            json!({"destination":self.plan.header.destination,"revision":self.plan.header.revision,"hash":self.digest,"approval":self.plan.header.approval,"topics":topics,"total":self.plan.topic_count()?,"issues":self.records(kind,offset,PAGE_BYTES/2)?,"issue_count":self.plan.store().count(kind)?,"excluded":self.plan.store().count("plan_exclusion")?}),
        )
    }
    fn mapping_page(&self, source: &str, mapping: &str, offset: usize) -> Result<Vec<Value>> {
        let mut statement=self.plan.store().db.prepare("SELECT r.json,m.json FROM records r LEFT JOIN records m ON m.kind=?2 AND m.id=r.id WHERE r.kind=?1 ORDER BY r.id LIMIT 50 OFFSET ?3")?;
        let mut rows = statement.query(params![source, mapping, i64::try_from(offset)?])?;
        let mut items = vec![];
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let item = json!({"source":serde_json::from_str::<Value>(&row.get::<_,String>(0)?)?,"mapping":row.get::<_,Option<String>>(1)?.map(|v|serde_json::from_str::<Value>(&v)).transpose()?});
            if !append_page(&mut items, item, &mut bytes, PAGE_BYTES / 2)? {
                break;
            }
        }
        Ok(items)
    }
    pub fn mappings(&self, offset: usize) -> Result<Value> {
        Ok(
            json!({"channels":self.mapping_page("channel","plan_category",offset)?,"authors":self.mapping_page("author","plan_identity",offset)?,"total":self.plan.store().count("channel")?.max(self.plan.store().count("author")?)}),
        )
    }
    fn chunk_page(&self, id: &str, offset: usize, limit: usize) -> Result<Vec<Value>> {
        let mut statement = self.plan.store().db.prepare(
            "SELECT body FROM chunks WHERE message_id=?1 ORDER BY part LIMIT ?2 OFFSET ?3",
        )?;
        let mut rows = statement.query(params![id, limit as u64, i64::try_from(offset)?])?;
        let mut items = vec![];
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            if !append_page(
                &mut items,
                json!(row.get::<_, String>(0)?),
                &mut bytes,
                PAGE_BYTES / 2,
            )? {
                break;
            }
        }
        Ok(items)
    }
    fn attachment_page(
        &self,
        message: &Message,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let mut items = vec![];
        let mut bytes = 0;
        for id in message.attachment_ids.iter().skip(offset).take(limit) {
            let value: Value = self
                .plan
                .store()
                .get("attachment", id)?
                .context("missing attachment")?;
            if !append_page(&mut items, value, &mut bytes, PAGE_BYTES / 2)? {
                break;
            }
        }
        Ok(items)
    }
    pub fn messages(&self, topic: &str, offset: usize) -> Result<Value> {
        let channel: String = self
            .plan
            .store()
            .db
            .query_row("SELECT channel FROM topics WHERE id=?1", [topic], |r| {
                r.get(0)
            })
            .optional()?
            .context("unknown topic")?;
        let total: u64 = self.plan.store().db.query_row(
            "SELECT count(*) FROM members WHERE topic=?1",
            [topic],
            |r| r.get(0),
        )?;
        let mut statement=self.plan.store().db.prepare("SELECT p.message_id FROM members p JOIN message_order m ON m.id=p.message_id WHERE p.topic=?1 ORDER BY m.seconds,m.nanos,m.numeric_id LIMIT 50 OFFSET ?2")?;
        let mut rows = statement.query(params![topic, i64::try_from(offset)?])?;
        let mut items = vec![];
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let message: Message = self
                .plan
                .store()
                .get("message", &id)?
                .context("missing message")?;
            let chunks = self.chunk_page(&id, 0, 50)?;
            let chunk_count: u64 = self.plan.store().db.query_row(
                "SELECT count(*) FROM chunks WHERE message_id=?1",
                [&id],
                |r| r.get(0),
            )?;
            let item = json!({"message":message,"author":self.plan.store().get::<Value>("author",&message.author_id)?,"reason":self.plan.store().get::<String>("plan_reason",&id)?,"chunks":chunks,"chunk_count":chunk_count,"attachments":self.attachment_page(&message,0,2)?,"attachment_count":message.attachment_ids.len()});
            if !append_page(&mut items, item, &mut bytes, PAGE_BYTES)? {
                break;
            }
        }
        Ok(
            json!({"revision":self.plan.header.revision,"items":items,"total":total,"channel":self.plan.store().get::<Value>("channel",&channel)?}),
        )
    }
    pub fn details(&self, id: &str, kind: &str, offset: usize) -> Result<Value> {
        let message: Message = self
            .plan
            .store()
            .get("message", id)?
            .context("unknown message")?;
        let (items, total) = match kind {
            "attachments" => (
                self.attachment_page(&message, offset, 50)?,
                message.attachment_ids.len() as u64,
            ),
            "chunks" => (
                self.chunk_page(id, offset, 50)?,
                self.plan.store().db.query_row(
                    "SELECT count(*) FROM chunks WHERE message_id=?1",
                    [id],
                    |r| r.get::<_, u64>(0),
                )?,
            ),
            _ => anyhow::bail!("unknown message detail kind"),
        };
        Ok(json!({"revision":self.plan.header.revision,"items":items,"total":total}))
    }
}
