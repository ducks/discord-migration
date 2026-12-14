//! Immutable portable archives indexed into a private, bounded SQLite working store.
use crate::{archive::*, store::Store};
use anyhow::{ensure, Context, Result};
use serde::{
    de::{DeserializeOwned, DeserializeSeed, MapAccess, Visitor},
    ser::{SerializeMap, SerializeSeq, SerializeStruct},
    Serialize,
};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fmt,
    io::{BufReader, Read},
    marker::PhantomData,
    path::Path,
    rc::Rc,
};

pub const MAX_RECORD_BYTES: usize = 1024 * 1024;

pub(crate) struct Meter<R> {
    pub reader: R,
    pub consumed: Rc<Cell<usize>>,
    pub hash: Rc<RefCell<Sha256>>,
}
impl<R: Read> Read for Meter<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let remaining = MAX_RECORD_BYTES.saturating_sub(self.consumed.get());
        if remaining == 0 {
            return Err(std::io::Error::other(
                "JSON record exceeds 1 MiB input limit",
            ));
        }
        let limit = remaining.min(buffer.len());
        let n = self.reader.read(&mut buffer[..limit])?;
        self.consumed.set(self.consumed.get() + n);
        self.hash.borrow_mut().update(&buffer[..n]);
        Ok(n)
    }
}

pub(crate) struct RecordsSeed<'a, T> {
    pub store: &'a Store,
    pub kind: &'a str,
    pub consumed: &'a Cell<usize>,
    pub value: PhantomData<T>,
}
impl<'de, T: DeserializeOwned + Serialize> DeserializeSeed<'de> for RecordsSeed<'_, T> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}
impl<'de, T: DeserializeOwned + Serialize> Visitor<'de> for RecordsSeed<'_, T> {
    type Value = ();
    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("record map")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        loop {
            self.consumed.set(0);
            let Some(key) = map.next_key::<String>()? else {
                break;
            };
            self.consumed.set(0);
            let value: T = map.next_value()?;
            let json = serde_json::to_string(&value).map_err(serde::de::Error::custom)?;
            self.store
                .db
                .execute(
                    "INSERT INTO records(kind,id,json) VALUES(?1,?2,?3)",
                    rusqlite::params![self.kind, key, json],
                )
                .map_err(serde::de::Error::custom)?;
        }
        Ok(())
    }
}

struct ObservationsSeed<'a>(&'a Store, &'a Cell<usize>);
impl<'de> DeserializeSeed<'de> for ObservationsSeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for ObservationsSeed<'_> {
    type Value = ();
    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("access observations")
    }
    fn visit_seq<S: serde::de::SeqAccess<'de>>(
        self,
        mut seq: S,
    ) -> std::result::Result<(), S::Error> {
        for index in 0u64.. {
            self.1.set(0);
            let Some(value) = seq.next_element::<String>()? else {
                break;
            };
            self.0
                .put("observation", &format!("{index:020}"), &value)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(())
    }
}

struct ArchiveSeed<'a>(&'a Store, &'a Cell<usize>, bool);
impl<'de> DeserializeSeed<'de> for ArchiveSeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}
impl<'de> Visitor<'de> for ArchiveSeed<'_> {
    type Value = ();
    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("archive or manifest")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<(), M::Error> {
        let mut seen = std::collections::BTreeSet::new();
        let mut metadata = serde_json::Map::new();
        loop {
            self.1.set(0);
            let Some(key) = map.next_key::<String>()? else {
                break;
            };
            if !seen.insert(key.clone()) {
                return Err(serde::de::Error::custom("duplicate archive field"));
            }
            self.1.set(0);
            macro_rules! records {
                ($kind:literal, $ty:ty) => {
                    map.next_value_seed(RecordsSeed::<$ty> {
                        store: self.0,
                        kind: $kind,
                        consumed: self.1,
                        value: PhantomData,
                    })?
                };
            }
            match (self.2, key.as_str()) {
                (false, "manifest") => map.next_value_seed(ArchiveSeed(self.0, self.1, true))?,
                (false, "channels") => records!("channel", Channel),
                (false, "authors") => records!("author", Author),
                (false, "messages") => records!("message", Message),
                (false, "attachments") => records!("attachment", Attachment),
                (false, "raw_pages") => records!("page", RawPage),
                (false, "checkpoints") => records!("checkpoint", Checkpoint),
                (true, "scope") => records!("scope", Coverage),
                (true, "access_observations") => {
                    map.next_value_seed(ObservationsSeed(self.0, self.1))?
                }
                (
                    true,
                    "schema_version" | "archive_id" | "guild_id" | "exporter_version"
                    | "started_at" | "completed_at" | "cutoff",
                ) => {
                    metadata.insert(key, map.next_value::<serde_json::Value>()?);
                }
                _ => {
                    return Err(serde::de::Error::custom(format!(
                        "unknown archive field {key}"
                    )))
                }
            }
        }
        let required: &[&str] = if self.2 {
            &[
                "schema_version",
                "archive_id",
                "guild_id",
                "exporter_version",
                "started_at",
                "completed_at",
                "cutoff",
                "scope",
                "access_observations",
            ]
        } else {
            &[
                "manifest",
                "channels",
                "authors",
                "messages",
                "attachments",
                "raw_pages",
                "checkpoints",
            ]
        };
        if required.iter().any(|key| !seen.contains(*key)) {
            return Err(serde::de::Error::custom("missing archive field"));
        }
        if self.2 {
            metadata.insert("scope".into(), serde_json::json!({}));
            metadata.insert("access_observations".into(), serde_json::json!([]));
            let manifest: Manifest =
                serde_json::from_value(metadata.into()).map_err(serde::de::Error::custom)?;
            self.0
                .put("meta", "manifest", &manifest)
                .map_err(serde::de::Error::custom)?;
            self.0
                .put("meta", "indexed_manifest", &true)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(())
    }
}

pub struct DiskArchive {
    pub store: Store,
    pub source_hash: String,
    _temporary: tempfile::TempDir,
}
impl DiskArchive {
    pub fn open(path: &Path) -> Result<Self> {
        let temporary = tempfile::tempdir()?;
        let store = Store::open(temporary.path())?;
        let consumed = Rc::new(Cell::new(0));
        let hash = Rc::new(RefCell::new(Sha256::new()));
        let reader = Meter {
            reader: BufReader::new(std::fs::File::open(path)?),
            consumed: consumed.clone(),
            hash: hash.clone(),
        };
        let mut parser = serde_json::Deserializer::from_reader(reader);
        store.transaction(|| {
            ArchiveSeed(&store, &consumed, false).deserialize(&mut parser)?;
            consumed.set(0);
            parser.end()?;
            Ok(())
        })?;
        let source_hash = format!("{:x}", hash.borrow().clone().finalize());
        let archive = Self {
            store,
            source_hash,
            _temporary: temporary,
        };
        archive.validate(None)?;
        Ok(archive)
    }

    pub fn manifest(&self) -> Result<Manifest> {
        self.store
            .get("meta", "manifest")?
            .context("manifest missing")
    }

    pub fn validate(&self, objects: Option<&Path>) -> Result<()> {
        validate_store(&self.store, objects)
    }

    pub fn canonical_hash(&self) -> Result<String> {
        canonical_store_hash(&self.store)
    }
    pub fn inspect(&self, writer: impl std::io::Write) -> Result<()> {
        #[derive(Serialize)]
        struct Inspection<'a> {
            archive_id: String,
            guild_id: String,
            messages: u64,
            channels: u64,
            attachments: u64,
            declared_media_bytes: u64,
            scope: Records<'a, Coverage>,
            sha256: String,
        }
        let mut declared_media_bytes = 0u64;
        self.store.for_each::<Attachment>("attachment", |_, item| {
            declared_media_bytes = declared_media_bytes
                .checked_add(item.declared_bytes)
                .context("media size overflow")?;
            Ok(())
        })?;
        let manifest = self.manifest()?;
        serde_json::to_writer(
            writer,
            &Inspection {
                archive_id: manifest.archive_id,
                guild_id: manifest.guild_id,
                messages: self.store.count("message")?,
                channels: self.store.count("channel")?,
                attachments: self.store.count("attachment")?,
                declared_media_bytes,
                scope: Records(&self.store, "scope", PhantomData),
                sha256: self.canonical_hash()?,
            },
        )?;
        Ok(())
    }
    pub fn write(&self, writer: impl std::io::Write) -> Result<()> {
        write_store(&self.store, writer)
    }
}

struct Records<'a, T>(&'a Store, &'a str, PhantomData<T>);
impl<T: DeserializeOwned + Serialize> Serialize for Records<'_, T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        self.0
            .for_each::<T>(self.1, |id, value| {
                map.serialize_entry(&id, &value)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(())
            })
            .map_err(serde::ser::Error::custom)?;
        map.end()
    }
}
struct Observations<'a>(&'a Store);
impl Serialize for Observations<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        self.0
            .for_each::<String>("observation", |_, value| {
                seq.serialize_element(&value)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok(())
            })
            .map_err(serde::ser::Error::custom)?;
        seq.end()
    }
}
impl Serialize for DiskArchive {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        ArchiveView(
            &self.store,
            self.manifest().map_err(serde::ser::Error::custom)?,
        )
        .serialize(serializer)
    }
}

struct ManifestView<'a>(&'a Store, &'a Manifest);
impl Serialize for ManifestView<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_struct("Manifest", 9)?;
        let m = self.1;
        out.serialize_field("schema_version", &m.schema_version)?;
        out.serialize_field("archive_id", &m.archive_id)?;
        out.serialize_field("guild_id", &m.guild_id)?;
        out.serialize_field("exporter_version", &m.exporter_version)?;
        out.serialize_field("started_at", &m.started_at)?;
        out.serialize_field("completed_at", &m.completed_at)?;
        out.serialize_field("cutoff", &m.cutoff)?;
        out.serialize_field("scope", &Records::<Coverage>(self.0, "scope", PhantomData))?;
        out.serialize_field("access_observations", &Observations(self.0))?;
        out.end()
    }
}
struct ArchiveView<'a>(&'a Store, Manifest);
impl Serialize for ArchiveView<'_> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let store = self.0;
        let mut out = serializer.serialize_struct("Archive", 7)?;
        out.serialize_field("manifest", &ManifestView(store, &self.1))?;
        out.serialize_field(
            "channels",
            &Records::<Channel>(store, "channel", PhantomData),
        )?;
        out.serialize_field("authors", &Records::<Author>(store, "author", PhantomData))?;
        out.serialize_field(
            "messages",
            &Records::<Message>(store, "message", PhantomData),
        )?;
        out.serialize_field(
            "attachments",
            &Records::<Attachment>(store, "attachment", PhantomData),
        )?;
        out.serialize_field("raw_pages", &Records::<RawPage>(store, "page", PhantomData))?;
        out.serialize_field(
            "checkpoints",
            &Records::<Checkpoint>(store, "checkpoint", PhantomData),
        )?;
        out.end()
    }
}

pub fn validate_store(store: &Store, objects: Option<&Path>) -> Result<()> {
    let mut base = Archive {
        manifest: store.get("meta", "manifest")?.context("manifest missing")?,
        channels: BTreeMap::new(),
        authors: BTreeMap::new(),
        messages: BTreeMap::new(),
        attachments: BTreeMap::new(),
        raw_pages: BTreeMap::new(),
        checkpoints: BTreeMap::new(),
    };
    base.validate()?;
    store.for_each::<Coverage>("scope", |id, coverage| {
        base.manifest.scope.insert(id, coverage);
        base.validate()?;
        base.manifest.scope.clear();
        Ok(())
    })?;
    store.for_each::<Channel>("channel", |id, channel| {
        if channel.kind == ChannelKind::Thread {
            let parent_id = channel
                .parent_id
                .as_ref()
                .context("thread requires a parent")?;
            let parent: Channel = store
                .get("channel", parent_id)?
                .context("thread parent unavailable")?;
            ensure!(parent.kind != ChannelKind::Thread, "nested thread parent");
            base.channels.insert(parent_id.clone(), parent);
        }
        base.channels.insert(id, channel);
        base.validate()?;
        base.channels.clear();
        Ok(())
    })?;
    store.for_each::<Author>("author", |id, author| {
        crate::validate_id(&id)?;
        ensure!(id == author.id, "author key mismatch");
        Ok(())
    })?;
    store.for_each::<Attachment>("attachment", |id, value| {
        base.attachments.insert(id, value);
        base.validate()?;
        if let Some(root) = objects {
            base.verify_objects(root)?;
        }
        base.attachments.clear();
        Ok(())
    })?;
    store.for_each::<RawPage>("page", |id, value| {
        base.raw_pages.insert(id, value);
        base.validate()?;
        if let Some(root) = objects {
            base.verify_objects(root)?;
        }
        base.raw_pages.clear();
        Ok(())
    })?;
    store.for_each::<Message>("message", |id, message| {
        crate::archive::validate_message(&id, &message, base.manifest.cutoff, |kind, key| {
            store.contains(kind, key)
        })
    })?;
    store.for_each::<Checkpoint>("checkpoint", |_, checkpoint| {
        ensure!(
            store.contains("page", &checkpoint.page_hash)?,
            "checkpoint references missing page"
        );
        Ok(())
    })?;
    Ok(())
}

pub fn write_store(store: &Store, writer: impl std::io::Write) -> Result<()> {
    serde_json::to_writer(
        writer,
        &ArchiveView(
            store,
            store.get("meta", "manifest")?.context("manifest missing")?,
        ),
    )?;
    Ok(())
}
pub fn canonical_store_hash(store: &Store) -> Result<String> {
    crate::hash(&ArchiveView(
        store,
        store.get("meta", "manifest")?.context("manifest missing")?,
    ))
}

/// Upgrade an old checkpoint's aggregate manifest through a bounded temporary stream.
pub fn index_manifest(store: &Store) -> Result<()> {
    if store
        .get::<bool>("meta", "indexed_manifest")?
        .unwrap_or(false)
    {
        return Ok(());
    }
    let row = store.db.query_row(
        "SELECT rowid FROM records WHERE kind='meta' AND id='manifest'",
        [],
        |row| row.get(0),
    )?;
    let mut temporary = tempfile::NamedTempFile::new()?;
    {
        let mut input =
            store
                .db
                .blob_open(rusqlite::DatabaseName::Main, "records", "json", row, true)?;
        std::io::copy(&mut input, &mut temporary)?;
    }
    let consumed = Rc::new(Cell::new(0));
    let reader = Meter {
        reader: BufReader::new(temporary.reopen()?),
        consumed: consumed.clone(),
        hash: Rc::new(RefCell::new(Sha256::new())),
    };
    let mut parser = serde_json::Deserializer::from_reader(reader);
    store.transaction(|| {
        store.db.execute(
            "DELETE FROM records WHERE kind IN ('scope','observation')",
            [],
        )?;
        ArchiveSeed(store, &consumed, true).deserialize(&mut parser)?;
        consumed.set(0);
        parser.end()?;
        Ok(())
    })
}
