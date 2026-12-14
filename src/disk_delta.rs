//! Indexed, report-only comparison of immutable snapshots.
use crate::{
    archive::{Attachment, AttachmentState, Coverage, CoverageState, Message, RawPage},
    disk_archive::DiskArchive,
    disk_plan::{Chunks, DiskPlan, Topics},
    store::Store,
};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde::{
    ser::{SerializeMap, SerializeSeq},
    Serialize,
};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::Path,
};

struct Collection<'a>(&'a Store, &'a str, bool);
impl Serialize for Collection<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        if self.2 {
            let mut out = serializer.serialize_map(None)?;
            self.0
                .for_each::<Value>(self.1, |id, value| {
                    out.serialize_entry(&id, &value)
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    Ok(())
                })
                .map_err(serde::ser::Error::custom)?;
            out.end()
        } else {
            let mut out = serializer.serialize_seq(None)?;
            self.0
                .for_each::<Value>(self.1, |_, value| {
                    out.serialize_element(&value)
                        .map_err(|e| anyhow::anyhow!("{e}"))?;
                    Ok(())
                })
                .map_err(serde::ser::Error::custom)?;
            out.end()
        }
    }
}
struct Rows<'a>(&'a Store, &'a str);
impl Serialize for Rows<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_seq(None)?;
        let mut stmt = self
            .0
            .db
            .prepare("SELECT json FROM delta_rows WHERE kind=? ORDER BY seq")
            .map_err(serde::ser::Error::custom)?;
        let mut rows = stmt.query([self.1]).map_err(serde::ser::Error::custom)?;
        while let Some(row) = rows.next().map_err(serde::ser::Error::custom)? {
            let value: Value =
                serde_json::from_str(&row.get::<_, String>(0).map_err(serde::ser::Error::custom)?)
                    .map_err(serde::ser::Error::custom)?;
            out.serialize_element(&value)?;
        }
        out.end()
    }
}
fn append(store: &Store, kind: &str, value: impl Serialize) -> Result<()> {
    let encoded = serde_json::to_string(&value)?;
    // A change contains two independently bounded source records plus its envelope.
    ensure!(
        encoded.len() <= 3 * crate::disk_archive::MAX_RECORD_BYTES,
        "delta change exceeds 3 MiB"
    );
    store.db.execute(
        "INSERT INTO delta_rows(kind,json) VALUES(?1,?2)",
        params![kind, encoded],
    )?;
    Ok(())
}
fn conflict(store: &Store, value: String) -> Result<()> {
    append(store, "conflicts", value)
}
fn view(kind: &str, mut value: Value) -> Result<Value> {
    if kind == "message" {
        let object = value.as_object_mut().context("invalid message")?;
        object.remove("observed_at");
        object.remove("raw_page");
    } else if kind == "attachment" {
        let attachment: Attachment = serde_json::from_value(value)?;
        let checksum = match &attachment.status {
            AttachmentState::Downloaded { sha256, .. } => Some(sha256),
            _ => None,
        };
        value = json!({"filename":attachment.filename,"mime_type":attachment.mime_type,"declared_bytes":attachment.declared_bytes,"sha256":checksum});
    }
    Ok(value)
}
fn changes(before: &Store, after: &Store, kind: &str, output: &str) -> Result<()> {
    before.for_each::<Value>(kind, |id, old| {
        let old = view(kind, old)?;
        let change = match after.get::<Value>(kind, &id)? {
            Some(new) => {
                let new = view(kind, new)?;
                if old == new {
                    return Ok(());
                }
                json!({"id":id,"before":old,"after":new})
            }
            None => json!({"id":id,"state":"not_observed","before":old}),
        };
        append(before, output, change)
    })?;
    after.for_each::<Value>(kind, |id, new| {
        if !before.contains(kind, &id)? {
            append(
                before,
                output,
                json!({"id":id,"state":"added","after":view(kind,new)?}),
            )?;
        }
        Ok(())
    })
}
fn features(archive: &DiskArchive, root: &Path) -> Result<()> {
    let store = &archive.store;
    store
        .db
        .execute("DELETE FROM records WHERE kind='delta_features'", [])?;
    store.db.execute_batch("CREATE INDEX IF NOT EXISTS delta_raw_page ON records(json_extract(json,'$.raw_page')) WHERE kind='message';")?;
    store.for_each::<RawPage>("page",|page_id,page|{
        let used:bool=store.db.query_row("SELECT EXISTS(SELECT 1 FROM records WHERE kind='message' AND json_extract(json,'$.raw_page')=?1)",[&page_id],|r|r.get(0))?;
        if !used{return Ok(())}
        let mut bytes=Vec::new();
        std::fs::File::open(crate::object_path(root,&page.path)?)?.take(16*1024*1024+1).read_to_end(&mut bytes)?;
        ensure!(bytes.len()<=16*1024*1024,"raw API page exceeds 16 MiB");
        ensure!(crate::digest(&bytes)==page.sha256 && bytes.len() as u64==page.bytes,"raw page changed during comparison");
        let value:Value=serde_json::from_slice(&bytes)?;
        let messages=value.as_array().or_else(||value.get("messages").and_then(Value::as_array));
        for message in messages.into_iter().flatten(){
            let Some(id)=message.get("id").and_then(Value::as_str) else {continue};
            if store.get::<Message>("message",id)?.is_none_or(|m|m.raw_page!=page_id){continue}
            let mut fields=serde_json::Map::new();
            for key in ["reactions","poll","sticker_items","components"] {
                if let Some(v)=message.get(key).filter(|v|!v.is_null() && **v!=json!([])){fields.insert(key.into(),v.clone());}
            }
            ensure!(!store.contains("delta_features",id)?,"duplicate raw message: {id}");
            let value=Value::Object(fields);
            ensure!(serde_json::to_vec(&value)?.len()<=crate::disk_archive::MAX_RECORD_BYTES,"interaction record exceeds 1 MiB");
            store.put("delta_features",id,&value)?;
        }
        Ok(())
    })
}
struct CountBytes(u64);
impl Write for CountBytes {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
struct Report<'a> {
    plan: &'a DiskPlan,
    after: &'a DiskArchive,
    metadata: Value,
}
struct Rebase<'a>(&'a DiskPlan);
impl Serialize for Rebase<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let p = self.0;
        let b = p.store();
        let mut out = s.serialize_map(None)?;
        out.serialize_entry("pinned_assignments", &Collection(b, "delta_pin", true))?;
        out.serialize_entry("prior_topics", &Topics(p, false))?;
        out.serialize_entry("prior_exclusions", &Collection(b, "plan_exclusion", true))?;
        out.serialize_entry("prior_message_chunks", &Chunks(b))?;
        out.serialize_entry("new_unassigned", &Rows(b, "added"))?;
        out.serialize_entry("conflicts", &Rows(b, "conflicts"))?;
        out.serialize_entry("approval", &Value::Null)?;
        out.end()
    }
}
impl Serialize for Report<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut out = s.serialize_map(None)?;
        for (key, value) in self.metadata.as_object().expect("report metadata") {
            out.serialize_entry(key, value)?;
        }
        for kind in [
            "added",
            "edited",
            "not_observed",
            "channel_changes",
            "author_changes",
            "media_changes",
            "raw_feature_changes",
        ] {
            out.serialize_entry(kind, &Rows(self.plan.store(), kind))?;
        }
        out.serialize_entry(
            "coverage_after",
            &Collection(&self.after.store, "scope", true),
        )?;
        out.serialize_entry(
            "access_observations_after",
            &Collection(&self.after.store, "observation", false),
        )?;
        out.serialize_entry("rebase", &Rebase(self.plan))?;
        out.end()
    }
}
fn prepare(
    plan: &DiskPlan,
    after: &DiskArchive,
    before_root: &Path,
    after_root: &Path,
) -> Result<Value> {
    eprintln!("delta phase=validation");
    plan.validate()?;
    after.validate(Some(after_root))?;
    plan.archive.validate(Some(before_root))?;
    let approval = plan
        .header
        .approval
        .as_ref()
        .context("delta baseline must be approved")?;
    let old = plan.archive.manifest()?;
    let new = after.manifest()?;
    ensure!(
        old.guild_id == new.guild_id,
        "cannot compare different guilds"
    );
    ensure!(new.cutoff >= old.cutoff, "new observation has older cutoff");
    let b = plan.store();
    let a = &after.store;
    b.db.execute_batch("DROP TABLE IF EXISTS delta_rows; CREATE TABLE delta_rows(seq INTEGER PRIMARY KEY,kind TEXT NOT NULL,json TEXT NOT NULL); CREATE INDEX delta_kind ON delta_rows(kind,seq); DELETE FROM records WHERE kind='delta_pin';")?;
    eprintln!("delta phase=messages");
    b.for_each::<Message>("message",|id,old|{
        match a.get::<Message>("message",&id)? {
            Some(new)=>{let old=view("message",serde_json::to_value(old)?)?;let new=view("message",serde_json::to_value(new)?)?;
                if old!=new {append(b,"edited",json!({"id":id,"before":old,"after":new}))?;conflict(b,format!("message:{id}: review observed changes; existing target content is not overwritten"))?;}
            },
            None=>{append(b,"not_observed",&id)?;conflict(b,format!("absence:{id}: not observed is not deletion; retain prior source until disposition is explicit"))?;}
        }Ok(())
    })?;
    a.for_each::<Message>("message", |id, _| {
        if !b.contains("message", &id)? {
            append(b, "added", id)?
        }
        Ok(())
    })?;
    eprintln!("delta phase=assignments");
    // Respect portable plan ordering without scanning the order records per topic.
    b.db.execute_batch("DROP TABLE IF EXISTS delta_topic_order; CREATE TEMP TABLE delta_topic_order(topic TEXT PRIMARY KEY,ordinal TEXT NOT NULL); INSERT INTO delta_topic_order SELECT json_extract(json,'$'),id FROM records WHERE kind='plan_topic_order';")?;
    let order = if b.count("plan_topic_order")? > 0 {
        "o.ordinal"
    } else {
        "t.seconds,t.nanos,t.numeric_id,t.id"
    };
    let sql=format!("SELECT m.id,m.channel,p.topic FROM topics t LEFT JOIN delta_topic_order o ON o.topic=t.id JOIN members p ON p.topic=t.id JOIN message_order m ON m.id=p.message_id ORDER BY {order},m.seconds,m.nanos,m.numeric_id");
    let mut stmt = b.db.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let channel: String = row.get(1)?;
        let topic: String = row.get(2)?;
        if let Some(message) = a.get::<Message>("message", &id)? {
            if message.channel_id == channel {
                b.put("delta_pin", &id, &topic)?;
            } else {
                conflict(
                    b,
                    format!("channel:{id}: source channel changed; cannot reuse prior assignment"),
                )?;
            }
        }
    }
    eprintln!("delta phase=metadata");
    for (kind, label) in [
        ("channel", "channel"),
        ("author", "author"),
        ("attachment", "media"),
    ] {
        let name = format!("{label}_changes");
        changes(b, a, kind, &name)?;
        let mut stmt = b.db.prepare(
            "SELECT json_extract(json,'$.id') FROM delta_rows WHERE kind=? ORDER BY seq",
        )?;
        let mut rows = stmt.query([name])?;
        while let Some(row) = rows.next()? {
            conflict(
                b,
                format!(
                    "{label}:{}: review changed source metadata",
                    row.get::<_, String>(0)?
                ),
            )?;
        }
    }
    let coverage_changed = crate::hash(&Collection(b, "scope", true))?
        != crate::hash(&Collection(a, "scope", true))?
        || crate::hash(&Collection(b, "observation", false))?
            != crate::hash(&Collection(a, "observation", false))?;
    if coverage_changed {
        conflict(b, "scope: review changed coverage and permissions".into())?;
    }
    eprintln!("delta phase=interactions");
    features(&plan.archive, before_root)?;
    features(after, after_root)?;
    changes(b, a, "delta_features", "raw_feature_changes")?;
    let mut stmt=b.db.prepare("SELECT json_extract(json,'$.id') FROM delta_rows WHERE kind='raw_feature_changes' ORDER BY seq")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        conflict(
            b,
            format!(
                "features:{}: review preserved raw interaction changes",
                row.get::<_, String>(0)?
            ),
        )?;
    }
    for (label, store) in [("before", b), ("after", a)] {
        store.for_each::<Message>("message", |id, _| {
            if !store.contains("delta_features", &id)? {
                conflict(
                    b,
                    format!(
                        "features:{label}:{id}: raw message unavailable for interaction comparison"
                    ),
                )?;
            }
            Ok(())
        })?;
    }
    a.db.execute_batch("CREATE INDEX IF NOT EXISTS delta_channel ON records(json_extract(json,'$.channel_id')) WHERE kind='message';")?;
    eprintln!("delta phase=estimates");
    let mut minimum = 0u64;
    a.for_each::<Coverage>("scope",|id,scope|{
        if a.contains("channel",&id)? && matches!(scope.state,CoverageState::Complete|CoverageState::Partial){
            let count:u64=a.db.query_row("SELECT count(*) FROM records WHERE kind='message' AND json_extract(json,'$.channel_id')=?",[id],|r|r.get(0))?;
            minimum=minimum.checked_add(count.div_ceil(100)+u64::from(scope.state==CoverageState::Complete)).context("request estimate overflow")?;
        }Ok(())
    })?;
    let mut media = 0u64;
    let mut raw = 0u64;
    a.for_each::<Attachment>("attachment", |_, v| {
        media = media
            .checked_add(v.declared_bytes)
            .context("media size overflow")?;
        Ok(())
    })?;
    a.for_each::<RawPage>("page", |_, v| {
        raw = raw.checked_add(v.bytes).context("raw page size overflow")?;
        Ok(())
    })?;
    let mut bytes = CountBytes(0);
    after.write(&mut bytes)?;
    let metadata = json!({"schema_version":1,"before_archive_hash":plan.archive.canonical_hash()?,"after_archive_hash":after.canonical_hash()?,"baseline_plan_hash":plan.digest()?,"target":approval.target_id,"cutoff_before":old.cutoff,"cutoff_after":new.cutoff,"confirmed_deletions":[],"coverage_changed":coverage_changed,"raw_feature_coverage":{"before":b.count("delta_features")?,"after":a.count("delta_features")?},"estimates":{"metadata_bytes":bytes.0,"raw_page_bytes":raw,"declared_media_bytes":media,"message_page_request_lower_bound":minimum,"assumptions":"Full rescan at API page size 100 plus terminal pages. Discovery, retries, database overhead, review revisions and backups are additional; no bandwidth or completion-time guarantee."},"policy":"Report only. Never infer deletion, modify approved grouping, overwrite target edits or apply a delta automatically. Re-import the final reviewed snapshot into restored staging in v1."});
    Ok(metadata)
}

pub fn compare_objects(
    plan: &DiskPlan,
    after: &DiskArchive,
    before_root: &Path,
    after_root: &Path,
    output: &Path,
) -> Result<Value> {
    ensure!(!output.exists(), "report already exists");
    let b = plan.store();
    let metadata = b.transaction(|| {
        after
            .store
            .transaction(|| prepare(plan, after, before_root, after_root))
    })?;
    eprintln!("delta phase=report");
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = std::io::BufWriter::new(&mut file);
        serde_json::to_writer(
            &mut writer,
            &Report {
                plan,
                after,
                metadata,
            },
        )?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist_noclobber(output)?;
    std::fs::File::open(parent)?.sync_all()?;
    let count = |kind: &str| -> Result<u64> {
        Ok(b.db.query_row(
            "SELECT count(*) FROM delta_rows WHERE kind=?",
            [kind],
            |r| r.get(0),
        )?)
    };
    Ok(
        json!({"added":count("added")?,"edited":count("edited")?,"not_observed":count("not_observed")?,"report":output}),
    )
}
