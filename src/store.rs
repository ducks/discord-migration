use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};
use std::path::{Path, PathBuf};

pub struct Store {
    pub db: Connection,
    pub root: PathBuf,
}
impl Store {
    pub fn contains(&self, kind: &str, id: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM records WHERE kind=?1 AND id=?2)",
            params![kind, id],
            |row| row.get(0),
        )?)
    }
    pub fn count(&self, kind: &str) -> Result<u64> {
        Ok(self
            .db
            .query_row("SELECT count(*) FROM records WHERE kind=?", [kind], |row| {
                row.get(0)
            })?)
    }
    pub fn for_each<T: DeserializeOwned>(
        &self,
        kind: &str,
        mut visit: impl FnMut(String, T) -> Result<()>,
    ) -> Result<()> {
        let mut after = String::new();
        let mut first = true;
        loop {
            let mut statement = self.db.prepare(if first {
                "SELECT id,json FROM records WHERE kind=?1 AND id>=?2 ORDER BY id LIMIT 16"
            } else {
                "SELECT id,json FROM records WHERE kind=?1 AND id>?2 ORDER BY id LIMIT 16"
            })?;
            let batch = statement
                .query_map(params![kind, after], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if batch.is_empty() {
                break;
            }
            first = false;
            for (id, json) in batch {
                after.clone_from(&id);
                visit(id, serde_json::from_str(&json)?)?;
            }
        }
        Ok(())
    }
    pub fn open(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        let budget = crate::resources::SqliteBudget::from_env()?;
        let db = Connection::open(root.join("archive.sqlite"))?;
        budget.apply(&db)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS records(kind TEXT NOT NULL,id TEXT NOT NULL,json TEXT NOT NULL,PRIMARY KEY(kind,id)); CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY,cursor TEXT,done INTEGER NOT NULL DEFAULT 0,error TEXT);")?;
        Ok(Self {
            db,
            root: root.to_owned(),
        })
    }
    pub fn put<T: Serialize>(&self, kind: &str, id: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value)?;
        ensure!(
            kind == "meta" || json.len() <= crate::disk_archive::MAX_RECORD_BYTES,
            "stored record exceeds 1 MiB"
        );
        self.db.execute("INSERT INTO records VALUES(?1,?2,?3) ON CONFLICT(kind,id) DO UPDATE SET json=excluded.json",params![kind,id,json])?;
        Ok(())
    }
    pub fn get<T: DeserializeOwned>(&self, kind: &str, id: &str) -> Result<Option<T>> {
        let value: Option<String> = self
            .db
            .query_row(
                "SELECT json FROM records WHERE kind=?1 AND id=?2",
                params![kind, id],
                |r| r.get(0),
            )
            .optional()?;
        value
            .map(|s| serde_json::from_str(&s).map_err(Into::into))
            .transpose()
    }
    pub fn all<T: DeserializeOwned>(
        &self,
        kind: &str,
    ) -> Result<std::collections::BTreeMap<String, T>> {
        let mut statement = self
            .db
            .prepare("SELECT id,json FROM records WHERE kind=?1 ORDER BY id")?;
        let rows = statement.query_map([kind], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut result = std::collections::BTreeMap::new();
        for row in rows {
            let (id, json) = row?;
            result.insert(id, serde_json::from_str(&json)?);
        }
        Ok(result)
    }
    pub fn page(&self, value: &serde_json::Value) -> Result<crate::archive::RawPage> {
        let bytes = serde_json::to_vec(value)?;
        let hash = crate::digest(&bytes);
        let path = format!("pages/{hash}.json");
        std::fs::create_dir_all(self.root.join("pages"))?;
        let destination = self.root.join(&path);
        if destination.exists() {
            ensure!(
                crate::file_digest(&destination)? == (hash.clone(), bytes.len() as u64),
                "existing page corrupted"
            );
        } else {
            let mut temp = tempfile::NamedTempFile::new_in(self.root.join("pages"))?;
            use std::io::Write;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&destination)?;
        }
        Ok(crate::archive::RawPage {
            path,
            sha256: hash,
            bytes: bytes.len() as u64,
        })
    }
    pub fn job(&self, id: &str) -> Result<(Option<String>, bool)> {
        self.db
            .execute("INSERT OR IGNORE INTO jobs(id) VALUES(?1)", [id])?;
        Ok(self
            .db
            .query_row("SELECT cursor,done FROM jobs WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?)
    }
    pub fn progress(&self, id: &str, cursor: Option<&str>, done: bool) -> Result<()> {
        self.db.execute(
            "UPDATE jobs SET cursor=?2,done=?3,error=NULL WHERE id=?1",
            params![id, cursor, done],
        )?;
        Ok(())
    }
    pub fn failure(&self, id: &str, error: &str) -> Result<()> {
        self.db
            .execute("UPDATE jobs SET error=?2 WHERE id=?1", params![id, error])?;
        Ok(())
    }
    pub fn transaction<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        let transaction = self.db.unchecked_transaction()?;
        let result = action()?;
        transaction.commit()?;
        Ok(result)
    }
}
