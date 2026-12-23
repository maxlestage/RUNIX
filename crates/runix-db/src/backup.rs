//! Backups of a RUNIX database: every table, row by row, in JSON, with what was
//! migrated; and their restoration into an empty database, at the same schema or a
//! later one. Generic: a table added by a migration is backed up with no change here.
//!
//! A backup is a folder: `manifest.json` (the format, the migrations applied, the rows
//! of each table) and one `TABLE.jsonl` per table, a row a line.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::Db;

/// What a backup holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The format of the backup.
    pub format: u32,
    /// The migrations the database had.
    pub migrations: Vec<i64>,
    /// Each table, in the order it is restored, and its rows.
    pub tables: Vec<(String, u64)>,
    /// The backup it is part of has the SHA-256 of its files beside it: without them, it
    /// is not whole. A backup made by an older RUNIX does not say.
    #[serde(default)]
    pub sums: bool,
}

/// Rows read at a time.
const PAGE: i64 = 5_000;

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl Db {
    /// The tables of RUNIX, parents before children (by their foreign keys).
    async fn tables(&self) -> Result<Vec<String>, String> {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT table_name::text FROM information_schema.tables
             WHERE table_schema = 'public' AND table_type = 'BASE TABLE'
               AND table_name <> '_sqlx_migrations'
             ORDER BY table_name",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?;
        let edges: Vec<(String, String)> = sqlx::query(
            "SELECT conrelid::regclass::text AS child, confrelid::regclass::text AS parent
             FROM pg_constraint WHERE contype = 'f'",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|r| Ok((r.try_get("child")?, r.try_get("parent")?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(|e| e.to_string())?;
        let mut order = Vec::new();
        let mut placed: BTreeSet<String> = BTreeSet::new();
        while order.len() < names.len() {
            let before = order.len();
            for name in &names {
                if placed.contains(name) {
                    continue;
                }
                let ready = edges
                    .iter()
                    .filter(|(child, parent)| child == name && parent != name)
                    .all(|(_, parent)| placed.contains(parent) || !names.contains(parent));
                if ready {
                    placed.insert(name.clone());
                    order.push(name.clone());
                }
            }
            if order.len() == before {
                return Err("the foreign keys of the tables make a cycle".into());
            }
        }
        Ok(order)
    }

    /// The columns of the primary key of a table: the order its rows are read in (a row
    /// that points at another of its table, such as a replay, comes after it).
    async fn key(&self, table: &str) -> Result<Vec<String>, String> {
        sqlx::query_scalar(
            "SELECT a.attname::text FROM pg_index i
             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey)
             WHERE i.indrelid = $1::regclass AND i.indisprimary
             ORDER BY array_position(i.indkey, a.attnum)",
        )
        .bind(quoted(table))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    async fn columns(&self, table: &str) -> Result<Vec<String>, String> {
        sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns
             WHERE table_schema = 'public' AND table_name = $1 ORDER BY ordinal_position",
        )
        .bind(table)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| e.to_string())
    }

    async fn migrations(&self) -> Result<Vec<i64>, String> {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success ORDER BY version")
            .fetch_all(&self.pool)
            .await
            .map_err(|e| e.to_string())
    }

    /// Writes a backup of the database into `dir` (created, and empty).
    pub async fn backup(&self, dir: &Path) -> Result<Manifest, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if std::fs::read_dir(dir)
            .map_err(|e| e.to_string())?
            .next()
            .is_some()
        {
            return Err(format!("{} is not empty", dir.display()));
        }
        // One snapshot of every table. The names in the queries below come from the
        // catalog of the database, quoted.
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        let mut tables = Vec::new();
        for table in self.tables().await? {
            let key = self.key(&table).await?;
            let order = if key.is_empty() {
                String::new()
            } else {
                format!(
                    " ORDER BY {}",
                    key.iter().map(|c| quoted(c)).collect::<Vec<_>>().join(", ")
                )
            };
            let path = dir.join(format!("{table}.jsonl"));
            let mut out = std::io::BufWriter::new(
                std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?,
            );
            let mut rows = 0u64;
            loop {
                let page: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT row_to_json(t)::text FROM {} t{order} LIMIT {PAGE} OFFSET {}",
                    quoted(&table),
                    rows
                )))
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| format!("{table}: {e}"))?;
                for row in &page {
                    writeln!(out, "{row}").map_err(|e| e.to_string())?;
                }
                rows += page.len() as u64;
                if (page.len() as i64) < PAGE {
                    break;
                }
            }
            out.flush().map_err(|e| e.to_string())?;
            tables.push((table, rows));
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        let manifest = Manifest {
            format: 1,
            migrations: self.migrations().await?,
            tables,
            sums: true,
        };
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Ok(manifest)
    }

    /// Restores a backup into this database, which must be empty; its schema is the one
    /// of this version of RUNIX, at least as recent as the backup's.
    pub async fn restore(&self, dir: &Path) -> Result<Manifest, String> {
        let text = std::fs::read_to_string(dir.join("manifest.json"))
            .map_err(|e| format!("{}: {e}", dir.join("manifest.json").display()))?;
        let manifest: Manifest = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if manifest.format != 1 {
            return Err(format!("unknown backup format {}", manifest.format));
        }
        let applied: BTreeSet<i64> = self.migrations().await?.into_iter().collect();
        if let Some(missing) = manifest.migrations.iter().find(|m| !applied.contains(m)) {
            return Err(format!(
                "the backup has migration {missing}, which this version of RUNIX does not: restore it with the version that made it, or a later one"
            ));
        }
        let tables = self.tables().await?;
        for table in &tables {
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {}",
                quoted(table)
            )))
            .fetch_one(&self.pool)
            .await
            .map_err(|e| e.to_string())?;
            if count > 0 {
                return Err(format!(
                    "the database is not empty ({table} has {count} rows): restore into a new one"
                ));
            }
        }
        let rows: BTreeMap<&str, u64> = manifest
            .tables
            .iter()
            .map(|(t, n)| (t.as_str(), *n))
            .collect();
        let mut tx = self.pool.begin().await.map_err(|e| e.to_string())?;
        // The parents first; a table the backup does not have (a later migration) stays
        // empty.
        for table in tables.iter().filter(|t| rows.contains_key(t.as_str())) {
            let path = dir.join(format!("{table}.jsonl"));
            let file =
                std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let mut insert = String::new();
            let mut count = 0u64;
            for line in std::io::BufReader::new(file).lines() {
                let line = line.map_err(|e| e.to_string())?;
                if line.trim().is_empty() {
                    continue;
                }
                if insert.is_empty() {
                    // Only the columns the backup has: those of a later migration get what
                    // it gives to the rows already there.
                    let row: BTreeMap<String, serde::de::IgnoredAny> =
                        serde_json::from_str(&line).map_err(|e| format!("{table}: {e}"))?;
                    let columns: Vec<String> = self
                        .columns(table)
                        .await?
                        .iter()
                        .filter(|c| row.contains_key(*c))
                        .map(|c| quoted(c))
                        .collect();
                    insert = format!(
                        "INSERT INTO {t} ({c}) SELECT {c} FROM json_populate_record(NULL::{t}, $1::json)",
                        t = quoted(table),
                        c = columns.join(", ")
                    );
                }
                sqlx::query(sqlx::AssertSqlSafe(insert.as_str()))
                    .bind(&line)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| format!("{table}: {e}"))?;
                count += 1;
            }
            if count != rows[table.as_str()] {
                return Err(format!(
                    "{table}: {count} rows in the backup, {} announced",
                    rows[table.as_str()]
                ));
            }
        }
        // The sequences go on after the rows restored.
        let sequences: Vec<(String, String, String)> = sqlx::query(
            "SELECT table_name::text AS t, column_name::text AS c,
                    pg_get_serial_sequence(quote_ident(table_name), column_name)::text AS s
             FROM information_schema.columns
             WHERE table_schema = 'public' AND column_default LIKE 'nextval(%'",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|r| {
            Some((
                r.try_get("t").ok()?,
                r.try_get("c").ok()?,
                r.try_get("s").ok()?,
            ))
        })
        .collect();
        for (table, column, sequence) in sequences {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT setval($1, coalesce((SELECT max({}) FROM {}), 0) + 1, false)",
                quoted(&column),
                quoted(&table)
            )))
            .bind(&sequence)
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("{sequence}: {e}"))?;
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(manifest)
    }
}
