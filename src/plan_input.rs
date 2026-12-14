//! Streaming readers for portable plan JSON and JSONL, including large headers/topics.
use crate::{
    disk_archive::{DiskArchive, Meter, RecordsSeed},
    disk_plan::{DiskPlan, Header},
    plan::{Category, Identity, Limits, Topic},
    store::Store,
};
use anyhow::{ensure, Context, Result};
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    fmt,
    io::{BufRead, BufReader, Read},
    marker::PhantomData,
    path::Path,
    rc::Rc,
};

struct Line<'a, R> {
    reader: &'a mut R,
    finished: bool,
    remaining: usize,
    newline: bool,
}
impl<R: BufRead> Read for Line<'_, R> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if self.finished || output.is_empty() {
            return Ok(0);
        }
        let bytes = self.reader.fill_buf()?;
        if self.remaining == 0 {
            let newline = bytes.iter().position(|b| *b == b'\n');
            self.remaining = newline.unwrap_or(bytes.len());
            self.newline = newline.is_some();
        }
        let count = self.remaining.min(output.len());
        output[..count].copy_from_slice(&bytes[..count]);
        self.reader.consume(count);
        self.remaining -= count;
        if self.remaining == 0 && self.newline {
            self.reader.consume(1);
            self.finished = true;
        }
        Ok(count)
    }
}

struct Strings<'a> {
    store: &'a Store,
    kind: &'a str,
    meter: &'a Cell<usize>,
}
impl<'de> DeserializeSeed<'de> for Strings<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Strings<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("string array")
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<(), S::Error> {
        for index in 0u64.. {
            self.meter.set(0);
            let Some(value) = seq.next_element::<String>()? else {
                break;
            };
            self.store
                .put(self.kind, &format!("{index:020}"), &value)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(())
    }
}

struct Members<'a> {
    store: &'a Store,
    topic: u64,
    meter: &'a Cell<usize>,
}
impl<'de> DeserializeSeed<'de> for Members<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Members<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("topic member IDs")
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<(), S::Error> {
        for index in 0u64.. {
            self.meter.set(0);
            let Some(id) = seq.next_element::<String>()? else {
                break;
            };
            self.store
                .db
                .execute(
                    "INSERT INTO incoming_members VALUES(?1,?2,?3)",
                    rusqlite::params![self.topic, index, id],
                )
                .map_err(serde::de::Error::custom)?;
        }
        Ok(())
    }
}

struct Parts<'a> {
    store: &'a Store,
    id: &'a str,
    meter: &'a Cell<usize>,
}
impl<'de> DeserializeSeed<'de> for Parts<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Parts<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("message chunks")
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<(), S::Error> {
        for index in 0u64.. {
            self.meter.set(0);
            let Some(body) = seq.next_element::<String>()? else {
                break;
            };
            self.store
                .db
                .execute(
                    "INSERT INTO chunks VALUES(?1,?2,?3,?4)",
                    rusqlite::params![self.id, index, body, body.chars().count() as u64],
                )
                .map_err(serde::de::Error::custom)?;
        }
        Ok(())
    }
}
struct ChunkMap<'a>(&'a Store, &'a Cell<usize>);
impl<'de> DeserializeSeed<'de> for ChunkMap<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for ChunkMap<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("chunk map")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        loop {
            self.1.set(0);
            let Some(id) = map.next_key::<String>()? else {
                break;
            };
            self.0
                .db
                .execute("INSERT INTO records VALUES('plan_chunk',?1,'true')", [&id])
                .map_err(serde::de::Error::custom)?;
            map.next_value_seed(Parts {
                store: self.0,
                id: &id,
                meter: self.1,
            })?;
        }
        Ok(())
    }
}

struct TopicSeed<'a> {
    store: &'a Store,
    position: u64,
    meter: &'a Cell<usize>,
}
impl<'de> DeserializeSeed<'de> for TopicSeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for TopicSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("topic")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let mut fields = serde_json::Map::new();
        let mut seen = BTreeSet::new();
        loop {
            self.meter.set(0);
            let Some(key) = map.next_key::<String>()? else {
                break;
            };
            if !seen.insert(key.clone()) {
                return Err(serde::de::Error::custom("duplicate topic field"));
            }
            self.meter.set(0);
            match key.as_str() {
                "message_ids" => map.next_value_seed(Members {
                    store: self.store,
                    topic: self.position,
                    meter: self.meter,
                })?,
                "id" | "channel_id" | "title" | "title_origin" => {
                    fields.insert(key, map.next_value::<serde_json::Value>()?);
                }
                _ => return Err(serde::de::Error::custom("unknown topic field")),
            }
        }
        if !seen.contains("message_ids") {
            return Err(serde::de::Error::custom("missing topic membership"));
        }
        fields.insert("message_ids".into(), serde_json::json!([]));
        let topic: Topic =
            serde_json::from_value(fields.into()).map_err(serde::de::Error::custom)?;
        self.store
            .db
            .execute(
                "INSERT INTO topics VALUES(?1,?2,?3,?4,0,0,'')",
                rusqlite::params![topic.id, topic.channel_id, topic.title, topic.title_origin],
            )
            .map_err(serde::de::Error::custom)?;
        self.store
            .put(
                "plan_topic_order",
                &format!("{:020}", self.position),
                &topic.id,
            )
            .map_err(serde::de::Error::custom)?;
        Ok(())
    }
}
struct Topics<'a>(&'a Store, &'a Cell<usize>, bool);
impl<'de> DeserializeSeed<'de> for Topics<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Topics<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("topics")
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<(), S::Error> {
        for position in 0u64.. {
            self.1.set(0);
            if seq
                .next_element_seed(TopicSeed {
                    store: self.0,
                    position,
                    meter: self.1,
                })?
                .is_none()
            {
                break;
            }
            if self.2 {
                return Err(serde::de::Error::custom("topics must be separate records"));
            }
        }
        Ok(())
    }
}

struct PlanSeed<'a>(&'a Store, &'a Cell<usize>, bool);
impl<'de> DeserializeSeed<'de> for PlanSeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for PlanSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("plan")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let mut fields = serde_json::Map::new();
        let mut seen = BTreeSet::new();
        loop {
            self.1.set(0);
            let Some(key) = map.next_key::<String>()? else {
                break;
            };
            if !seen.insert(key.clone()) {
                return Err(serde::de::Error::custom("duplicate plan field"));
            }
            self.1.set(0);
            macro_rules! records {
                ($kind:literal,$ty:ty) => {
                    map.next_value_seed(RecordsSeed::<$ty> {
                        store: self.0,
                        kind: $kind,
                        consumed: self.1,
                        value: PhantomData,
                    })?
                };
            }
            match key.as_str() {
                "categories" => records!("plan_category", Category),
                "identities" => records!("plan_identity", Identity),
                "exclusions" => records!("plan_exclusion", String),
                "assignment_reasons" => records!("plan_reason", String),
                "acknowledgements" => records!("plan_ack", String),
                "message_chunks" => map.next_value_seed(ChunkMap(self.0, self.1))?,
                "unresolved" => map.next_value_seed(Strings {
                    store: self.0,
                    kind: "plan_issue_order",
                    meter: self.1,
                })?,
                "reviewer_edits" => map.next_value_seed(Strings {
                    store: self.0,
                    kind: "plan_edit",
                    meter: self.1,
                })?,
                "topics" => map.next_value_seed(Topics(self.0, self.1, self.2))?,
                "schema_version" | "plan_id" | "revision" | "archive_hash" | "grouping_version"
                | "destination" | "target_limits" | "approval" => {
                    fields.insert(key, map.next_value::<serde_json::Value>()?);
                }
                _ => return Err(serde::de::Error::custom("unknown plan field")),
            }
        }
        for key in [
            "categories",
            "identities",
            "exclusions",
            "unresolved",
            "reviewer_edits",
            "topics",
        ] {
            if !seen.contains(key) {
                return Err(serde::de::Error::custom(format!(
                    "missing plan field {key}"
                )));
            }
        }
        let header: Header =
            serde_json::from_value(fields.into()).map_err(serde::de::Error::custom)?;
        self.0
            .put("meta", "plan_header", &header)
            .map_err(serde::de::Error::custom)?;
        Ok(())
    }
}

struct Wrapped<'a> {
    store: &'a Store,
    meter: &'a Cell<usize>,
    header: bool,
    position: u64,
}
impl<'de> DeserializeSeed<'de> for Wrapped<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for Wrapped<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("plan JSONL record")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let mut seen = BTreeSet::new();
        let mut kind = None;
        loop {
            self.meter.set(0);
            let Some(key) = map.next_key::<String>()? else {
                break;
            };
            if !seen.insert(key.clone()) {
                return Err(serde::de::Error::custom("duplicate plan record field"));
            }
            self.meter.set(0);
            match key.as_str() {
                "type" => kind = Some(map.next_value::<String>()?),
                "value" => {
                    if self.header {
                        map.next_value_seed(PlanSeed(self.store, self.meter, true))?
                    } else {
                        map.next_value_seed(TopicSeed {
                            store: self.store,
                            position: self.position,
                            meter: self.meter,
                        })?
                    }
                }
                _ => return Err(serde::de::Error::custom("unknown plan record field")),
            }
        }
        if !seen.contains("value")
            || kind.as_deref() != Some(if self.header { "plan" } else { "topic" })
        {
            return Err(serde::de::Error::custom("unexpected plan record type"));
        }
        Ok(())
    }
}

impl DiskPlan {
    pub fn read_jsonl(archive: DiskArchive, path: &Path) -> Result<Self> {
        Self::read_input(archive, path, true)
    }
    pub fn read_json(archive: DiskArchive, path: &Path) -> Result<Self> {
        Self::read_input(archive, path, false)
    }
    fn read_input(archive: DiskArchive, path: &Path, jsonl: bool) -> Result<Self> {
        let mut plan = Self {
            archive,
            header: Header {
                schema_version: 1,
                plan_id: String::new(),
                revision: 0,
                archive_hash: String::new(),
                grouping_version: String::new(),
                destination: Default::default(),
                target_limits: Limits::default(),
                approval: None,
            },
            source_hash: None,
        };
        plan.store().transaction(|| {
            plan.schema()?;
            plan.index_messages()?;
            Ok(())
        })?;
        plan.store().db.execute_batch("BEGIN IMMEDIATE")?;
        plan.load_records(path, jsonl, false)?;
        plan.store().db.execute_batch("COMMIT")?;
        plan.header = plan
            .store()
            .get("meta", "plan_header")?
            .context("missing plan header")?;
        plan.validate()?;
        Ok(plan)
    }
    fn load_records(&mut self, path: &Path, jsonl: bool, journal: bool) -> Result<()> {
        let meter = Rc::new(Cell::new(0));
        let hash = Rc::new(RefCell::new(Sha256::new()));

        self.store().db.execute_batch("CREATE TEMP TABLE incoming_members(topic_position INTEGER NOT NULL,position INTEGER NOT NULL,message_id TEXT PRIMARY KEY); CREATE INDEX incoming_order ON incoming_members(topic_position,position);")?;
        let mut reader = BufReader::new(std::fs::File::open(path)?);
        if jsonl {
            let mut index = 0u64;
            while !reader.fill_buf()?.is_empty() {
                meter.set(0);
                let input = Meter {
                    reader: Line {
                        reader: &mut reader,
                        finished: false,
                        remaining: 0,
                        newline: false,
                    },
                    consumed: meter.clone(),
                    hash: hash.clone(),
                };
                let mut parser = serde_json::Deserializer::from_reader(input);
                Wrapped {
                    store: self.store(),
                    meter: &meter,
                    header: index == 0,
                    position: index.saturating_sub(1),
                }
                .deserialize(&mut parser)?;
                meter.set(0);
                parser.end()?;
                index = index.checked_add(1).context("too many plan records")?;
            }
            ensure!(index > 0, "empty plan");
        } else {
            let input = Meter {
                reader,
                consumed: meter.clone(),
                hash: hash.clone(),
            };
            let mut parser = serde_json::Deserializer::from_reader(input);
            if journal {
                Journal(self.store(), &meter).deserialize(&mut parser)?;
            } else {
                PlanSeed(self.store(), &meter, false).deserialize(&mut parser)?;
            }
            meter.set(0);
            parser.end()?;
        }
        self.store().db.execute("INSERT INTO members SELECT i.message_id,json_extract(o.json,'$') FROM incoming_members i JOIN records o ON o.kind='plan_topic_order' AND o.id=printf('%020d',i.topic_position)",[])?;
        self.store().db.execute("INSERT OR IGNORE INTO records SELECT 'plan_issue',json_extract(json,'$'),json FROM records WHERE kind='plan_issue_order'",[])?;
        let mut statement=self.store().db.prepare("SELECT i.topic_position,m.seconds,m.nanos,m.numeric_id FROM incoming_members i LEFT JOIN message_order m ON m.id=i.message_id ORDER BY i.topic_position,i.position")?;
        let mut rows = statement.query([])?;
        let mut previous: Option<(u64, i64, u32, String)> = None;
        while let Some(row) = rows.next()? {
            let current = (
                row.get::<_, u64>(0)?,
                row.get::<_, i64>(1).context("unknown message")?,
                row.get::<_, u32>(2)?,
                row.get::<_, String>(3)?,
            );
            ensure!(
                previous.as_ref().is_none_or(|last| last <= &current),
                "topic messages out of order"
            );
            previous = Some(current);
        }
        drop(rows);
        drop(statement);
        self.store()
            .db
            .execute_batch("DROP TABLE incoming_members;")?;

        if !jsonl {
            self.source_hash = Some(format!("{:x}", hash.borrow().clone().finalize()));
        }
        Ok(())
    }
    pub(crate) fn replace_json(
        &mut self,
        path: &Path,
        journal: bool,
    ) -> Result<Option<(String, String)>> {
        let own = self.store().db.is_autocommit();
        if own {
            self.store().db.execute_batch("BEGIN IMMEDIATE")?;
        }
        let header = self.header.clone();
        let result = (|| {
            self.store().db.execute_batch("DELETE FROM records WHERE kind>='plan_' AND kind<'plan`'; DELETE FROM records WHERE kind='meta' AND id IN('plan_header','review_entry'); DELETE FROM topics; DELETE FROM members; DELETE FROM chunks;")?;
            self.load_records(path, false, journal)?;
            self.header = self
                .store()
                .get("meta", "plan_header")?
                .context("missing plan header")?;
            self.validate()?;
            let metadata = self.store().get("meta", "review_entry")?;
            if own {
                self.store().db.execute_batch("COMMIT")?;
            }
            Ok(metadata)
        })();
        if result.is_err() {
            self.header = header;
            if own {
                self.store().db.execute_batch("ROLLBACK")?;
            }
        }
        result
    }
}

struct Journal<'a>(&'a Store, &'a Cell<usize>);
impl<'de> DeserializeSeed<'de> for Journal<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for Journal<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("review journal entry")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let mut seen = BTreeSet::new();
        let mut previous = None;
        let mut action = None;
        loop {
            self.1.set(0);
            let Some(key) = map.next_key::<String>()? else {
                break;
            };
            if !seen.insert(key.clone()) {
                return Err(serde::de::Error::custom("duplicate journal field"));
            }
            self.1.set(0);
            match key.as_str() {
                "previous_hash" => previous = Some(map.next_value::<String>()?),
                "action" => action = Some(map.next_value::<String>()?),
                "plan" => map.next_value_seed(PlanSeed(self.0, self.1, false))?,
                _ => return Err(serde::de::Error::custom("unknown journal field")),
            }
        }
        if !seen.contains("plan") {
            return Err(serde::de::Error::custom("missing journal plan"));
        }
        let previous = previous.ok_or_else(|| serde::de::Error::custom("missing previous hash"))?;
        let action = action.ok_or_else(|| serde::de::Error::custom("missing action"))?;
        self.0
            .put("meta", "review_entry", &(previous, action))
            .map_err(serde::de::Error::custom)
    }
}
