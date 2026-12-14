//! Runtime budgets apply to SQLite allocations, not the entire process RSS.
use anyhow::{ensure, Context, Result};

#[derive(Debug, PartialEq)]
pub struct SqliteBudget {
    pub cache_mib: u64,
    pub soft_mib: u64,
    pub hard_mib: u64,
}
impl SqliteBudget {
    pub fn from_env() -> Result<Self> {
        Self::parse(|key| match std::env::var(key) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(error.into()),
        })
    }
    fn parse(mut lookup: impl FnMut(&str) -> Result<Option<String>>) -> Result<Self> {
        let mut read = |name: &str, default: u64| -> Result<u64> {
            let key = format!("DISCORD_MIGRATION_SQLITE_{name}_MIB");
            let Some(value) = lookup(&key)? else {
                return Ok(default);
            };
            ensure!(
                !value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit()),
                "{key} must be a positive integer MiB value"
            );
            let number: u64 = value.parse().with_context(|| format!("invalid {key}"))?;
            ensure!(
                (1..=2_097_151).contains(&number),
                "{key} must be between 1 and 2097151 MiB"
            );
            Ok(number)
        };
        let budget = Self {
            cache_mib: read("CACHE", 8)?,
            soft_mib: read("SOFT_LIMIT", 16)?,
            hard_mib: read("HARD_LIMIT", 64)?,
        };
        ensure!(
            budget.cache_mib <= budget.soft_mib && budget.soft_mib <= budget.hard_mib,
            "SQLite budgets require CACHE <= SOFT_LIMIT <= HARD_LIMIT"
        );
        Ok(budget)
    }
    pub fn apply(&self, db: &rusqlite::Connection) -> Result<()> {
        db.execute_batch(&format!("PRAGMA cache_size=-{}; PRAGMA temp_store=FILE; PRAGMA mmap_size=0; PRAGMA soft_heap_limit={}; PRAGMA hard_heap_limit={};",self.cache_mib*1024,self.soft_mib*1024*1024,self.hard_mib*1024*1024))?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budgets_validate_explicit_values() {
        assert_eq!(
            SqliteBudget::parse(|_| Ok(None)).unwrap(),
            SqliteBudget {
                cache_mib: 8,
                soft_mib: 16,
                hard_mib: 64
            }
        );
        for bad in [
            "",
            "0",
            "-1",
            "1.5",
            " 4",
            "+4",
            "2097152",
            "999999999999999999999",
        ] {
            assert!(SqliteBudget::parse(|_| Ok(Some(bad.into()))).is_err());
        }
        assert!(SqliteBudget::parse(|key| Ok(Some(
            if key.contains("CACHE") { "32" } else { "16" }.into()
        )))
        .is_err());
    }
    #[test]
    fn configured_budget_is_applied() {
        if std::env::var_os("DISCORD_BUDGET_TEST_CHILD").is_some() {
            let db = rusqlite::Connection::open_in_memory().unwrap();
            SqliteBudget::from_env().unwrap().apply(&db).unwrap();
            for (name, expected) in [
                ("cache_size", -4096i64),
                ("soft_heap_limit", 33554432),
                ("hard_heap_limit", 134217728),
            ] {
                let actual: i64 = db
                    .query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
                    .unwrap();
                assert_eq!(actual, expected);
            }
            return;
        }
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "resources::tests::configured_budget_is_applied"])
            .env("DISCORD_BUDGET_TEST_CHILD", "1")
            .env("DISCORD_MIGRATION_SQLITE_CACHE_MIB", "4")
            .env("DISCORD_MIGRATION_SQLITE_SOFT_LIMIT_MIB", "32")
            .env("DISCORD_MIGRATION_SQLITE_HARD_LIMIT_MIB", "128")
            .status()
            .unwrap()
            .success());
    }
}
