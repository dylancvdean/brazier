//! The Brazier knowledge pack: one SQLite file holding documents, tables and
//! a knowledge graph, with the provenance needed to cite it.
//!
//! The format is specified in `docs/knowledge/pack-spec.md`. [`PackWriter`]
//! produces a pack and [`PackProvider`] reads one; the builder CLI and the
//! local import both go through the writer, so every pack has the same shape.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provider::{
    Capabilities, Claim, ColumnInfo, Document, Entity, KnowledgeProvider, Link, QueryResult,
    SearchHit, SourceInfo, TableInfo,
};
use crate::title_index::words;

/// Version of the pack layout this crate reads and writes.
pub const SPEC_VERSION: u32 = 1;
/// File extension of an installed pack.
pub const EXTENSION: &str = "bkp";

const QUERY_TIME_LIMIT: Duration = Duration::from_secs(10);
const MAX_CELL_CHARS: usize = 2_000;
const MAX_CLAIMS: usize = 200;
const MAX_INCOMING: usize = 50;

/// Names a pack's own tables may not take.
const RESERVED_TABLES: &[&str] = &[
    "documents",
    "documents_fts",
    "entities",
    "entities_fts",
    "claims",
    "properties",
];

/// Provenance stored inside the pack, so a pack file is self-describing even
/// away from the registry that listed it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackMeta {
    pub id: String,
    /// Version of this build of the pack, such as `2026.10`.
    pub version: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub category: String,
    /// Collection this pack is one partition of, such as `us-case-law`.
    #[serde(default)]
    pub group: String,
    /// What the collection is split by: `discipline`, `jurisdiction` or `court`.
    #[serde(default)]
    pub partition_kind: String,
    /// This pack's value on that axis, such as `ca9`.
    #[serde(default)]
    pub partition: String,
    #[serde(default)]
    pub language: String,
    /// Date of the upstream data.
    #[serde(default)]
    pub snapshot: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub license_url: String,
    #[serde(default)]
    pub attribution: String,
    #[serde(default)]
    pub homepage: String,
    /// Tool that built the pack, such as `brazier-pack 0.3.9 rfc`.
    #[serde(default)]
    pub builder: String,
}

impl PackMeta {
    fn fields(&self) -> [(&'static str, &str); 15] {
        [
            ("id", &self.id),
            ("version", &self.version),
            ("title", &self.title),
            ("summary", &self.summary),
            ("category", &self.category),
            ("group", &self.group),
            ("partition_kind", &self.partition_kind),
            ("partition", &self.partition),
            ("language", &self.language),
            ("snapshot", &self.snapshot),
            ("license", &self.license),
            ("license_url", &self.license_url),
            ("attribution", &self.attribution),
            ("homepage", &self.homepage),
            ("builder", &self.builder),
        ]
    }
}

/// `true` for ids safe to use as a file name and in a URL path.
pub fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && id.len() <= 96
        && id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
        && !id.contains("..")
}

/// Ids with this prefix belong to collections built on the user's machine;
/// a registry may not list one.
pub const LOCAL_ID_PREFIX: &str = "import-";

/// A version is part of file names, so it is held to letters, digits and
/// `.`, `_`, `-`, `+`.
pub fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && !version.contains("..")
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+'))
}

fn valid_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnSpec {
    pub name: String,
    /// `text`, `integer` or `real`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub unit: String,
}

impl ColumnSpec {
    pub fn new(name: &str, kind: &str, description: &str) -> Self {
        Self {
            name: name.to_owned(),
            kind: kind.to_owned(),
            description: description.to_owned(),
            unit: String::new(),
        }
    }

    pub fn unit(mut self, unit: &str) -> Self {
        self.unit = unit.to_owned();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub columns: Vec<ColumnSpec>,
    /// Columns to index for lookups.
    #[serde(default)]
    pub indexes: Vec<String>,
}

/// Writes a pack. Nothing appears at the destination until [`finish`].
///
/// [`finish`]: PackWriter::finish
pub struct PackWriter {
    conn: Connection,
    building: PathBuf,
    destination: PathBuf,
    tables: Vec<(String, usize)>,
    finished: bool,
}

impl PackWriter {
    pub fn create(destination: &Path, meta: &PackMeta) -> anyhow::Result<Self> {
        ensure!(
            valid_id(&meta.id),
            "pack id `{}` must be lowercase letters, digits, `.`, `_` or `-`",
            meta.id
        );
        ensure!(
            valid_version(&meta.version),
            "pack version `{}` must be letters, digits, `.`, `_`, `-` or `+`",
            meta.version
        );
        ensure!(!meta.title.trim().is_empty(), "a pack needs a title");
        let building = destination.with_extension("building");
        let _ = std::fs::remove_file(&building);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).context("create pack directory")?;
        }
        let conn = Connection::open(&building).context("create pack")?;
        // A fixed page size and no journal keep the output byte-identical for
        // identical input.
        conn.execute_batch(
            "PRAGMA page_size = 4096;
             PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             PRAGMA auto_vacuum = NONE;
             BEGIN;
             CREATE TABLE pack_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE pack_tables(name TEXT PRIMARY KEY, description TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE pack_columns(
                 table_name TEXT NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL,
                 type TEXT NOT NULL, unit TEXT NOT NULL, description TEXT NOT NULL,
                 PRIMARY KEY(table_name, position)) WITHOUT ROWID;
             CREATE TABLE documents(
                 id TEXT PRIMARY KEY, title TEXT NOT NULL, url TEXT NOT NULL, body TEXT NOT NULL);
             CREATE TABLE entities(
                 id TEXT PRIMARY KEY, label TEXT NOT NULL, description TEXT NOT NULL,
                 aliases TEXT NOT NULL, claim_count INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE properties(id TEXT PRIMARY KEY, label TEXT NOT NULL) WITHOUT ROWID;
             CREATE TABLE claims(
                 entity TEXT NOT NULL, property TEXT NOT NULL, value TEXT NOT NULL,
                 value_entity INTEGER NOT NULL, unit TEXT NOT NULL, qualifier TEXT NOT NULL);",
        )?;
        conn.execute(
            "INSERT INTO pack_meta(key, value) VALUES ('spec_version', ?1)",
            [SPEC_VERSION.to_string()],
        )?;
        for (key, value) in meta.fields() {
            conn.execute(
                "INSERT INTO pack_meta(key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
        }
        Ok(Self {
            conn,
            building,
            destination: destination.to_path_buf(),
            tables: Vec::new(),
            finished: false,
        })
    }

    /// `body` is Markdown; links to other documents in the pack are written
    /// `[label](document-id)`.
    pub fn add_document(
        &mut self,
        id: &str,
        title: &str,
        url: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        ensure!(!id.trim().is_empty(), "a document needs an id");
        self.conn
            .prepare_cached("INSERT INTO documents(id, title, url, body) VALUES (?1, ?2, ?3, ?4)")?
            .execute(params![id, title, url, body])
            .with_context(|| format!("add document `{id}`"))?;
        Ok(())
    }

    pub fn create_table(&mut self, spec: &TableSpec) -> anyhow::Result<()> {
        ensure!(
            valid_identifier(&spec.name)
                && !RESERVED_TABLES.contains(&spec.name.as_str())
                && !spec.name.starts_with("pack_")
                && !spec.name.starts_with("sqlite_"),
            "table name `{}` is not allowed",
            spec.name
        );
        ensure!(
            !spec.columns.is_empty(),
            "table `{}` has no columns",
            spec.name
        );
        let mut columns = Vec::new();
        for column in &spec.columns {
            ensure!(
                valid_identifier(&column.name),
                "column name `{}` is not allowed",
                column.name
            );
            let kind = match column.kind.as_str() {
                "text" => "TEXT",
                "integer" => "INTEGER",
                "real" => "REAL",
                other => bail!("column type `{other}` must be text, integer or real"),
            };
            columns.push(format!("\"{}\" {kind}", column.name));
        }
        self.conn.execute_batch(&format!(
            "CREATE TABLE \"{}\"({})",
            spec.name,
            columns.join(", ")
        ))?;
        for index in &spec.indexes {
            ensure!(
                spec.columns.iter().any(|column| &column.name == index),
                "index column `{index}` is not in table `{}`",
                spec.name
            );
            self.conn.execute_batch(&format!(
                "CREATE INDEX \"{0}_{1}\" ON \"{0}\"(\"{1}\")",
                spec.name, index
            ))?;
        }
        self.conn.execute(
            "INSERT INTO pack_tables(name, description) VALUES (?1, ?2)",
            params![spec.name, spec.description],
        )?;
        for (position, column) in spec.columns.iter().enumerate() {
            self.conn.execute(
                "INSERT INTO pack_columns(table_name, position, name, type, unit, description)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    spec.name,
                    position as i64,
                    column.name,
                    column.kind,
                    column.unit,
                    column.description
                ],
            )?;
        }
        self.tables.push((spec.name.clone(), spec.columns.len()));
        Ok(())
    }

    /// One row, in the column order given to [`create_table`]. Strings,
    /// numbers and null are stored as such.
    ///
    /// [`create_table`]: PackWriter::create_table
    pub fn insert_row(&mut self, table: &str, row: &[Value]) -> anyhow::Result<()> {
        let width = self
            .tables
            .iter()
            .find(|(name, _)| name == table)
            .map(|(_, width)| *width)
            .with_context(|| format!("table `{table}` was not created"))?;
        ensure!(
            row.len() == width,
            "table `{table}` has {width} columns, got a row of {}",
            row.len()
        );
        let placeholders = vec!["?"; width].join(", ");
        let mut statement = self
            .conn
            .prepare_cached(&format!("INSERT INTO \"{table}\" VALUES ({placeholders})"))?;
        let values = row.iter().map(|value| match value {
            Value::Null => rusqlite::types::Value::Null,
            Value::Bool(flag) => rusqlite::types::Value::Integer(i64::from(*flag)),
            Value::Number(number) => match number.as_i64() {
                Some(integer) => rusqlite::types::Value::Integer(integer),
                None => rusqlite::types::Value::Real(number.as_f64().unwrap_or(f64::NAN)),
            },
            Value::String(text) => rusqlite::types::Value::Text(text.clone()),
            other => rusqlite::types::Value::Text(other.to_string()),
        });
        statement.execute(rusqlite::params_from_iter(values))?;
        Ok(())
    }

    pub fn add_entity(
        &mut self,
        id: &str,
        label: &str,
        description: &str,
        aliases: &[String],
    ) -> anyhow::Result<()> {
        ensure!(!id.trim().is_empty(), "an entity needs an id");
        self.conn
            .prepare_cached(
                "INSERT INTO entities(id, label, description, aliases) VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![id, label, description, aliases.join("\n")])
            .with_context(|| format!("add entity `{id}`"))?;
        Ok(())
    }

    pub fn add_property(&mut self, id: &str, label: &str) -> anyhow::Result<()> {
        self.conn
            .prepare_cached("INSERT OR REPLACE INTO properties(id, label) VALUES (?1, ?2)")?
            .execute(params![id, label])?;
        Ok(())
    }

    /// `entity property value`. When `value_is_entity`, `value` is an entity id.
    pub fn add_claim(
        &mut self,
        entity: &str,
        property: &str,
        value: &str,
        value_is_entity: bool,
        unit: &str,
        qualifier: &str,
    ) -> anyhow::Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO claims(entity, property, value, value_entity, unit, qualifier)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                entity,
                property,
                value,
                value_is_entity,
                unit,
                qualifier
            ])?;
        Ok(())
    }

    /// Replace units given as an entity id with that entity's label, for
    /// sources such as Wikidata that name units by reference.
    pub fn resolve_claim_units(&mut self) -> anyhow::Result<()> {
        self.conn.execute_batch(
            "CREATE INDEX entity_units ON claims(unit) WHERE unit != '';
             UPDATE claims SET unit = (SELECT label FROM entities WHERE id = claims.unit)
                 WHERE unit != '' AND unit IN (SELECT id FROM entities);
             DROP INDEX entity_units;",
        )?;
        Ok(())
    }

    /// Build the search indexes and move the pack into place.
    pub fn finish(mut self) -> anyhow::Result<PathBuf> {
        self.conn.flush_prepared_statement_cache();
        self.conn.execute_batch(
            "CREATE INDEX claims_entity ON claims(entity, property);
             CREATE INDEX claims_value ON claims(value) WHERE value_entity = 1;
             UPDATE entities SET claim_count =
                 (SELECT count(*) FROM claims WHERE claims.entity = entities.id);
             CREATE VIRTUAL TABLE documents_fts USING fts5(
                 title, body, content='documents', content_rowid='rowid',
                 tokenize = 'unicode61 remove_diacritics 2');
             INSERT INTO documents_fts(rowid, title, body)
                 SELECT rowid, title, body FROM documents;
             INSERT INTO documents_fts(documents_fts) VALUES ('optimize');
             CREATE VIRTUAL TABLE entities_fts USING fts5(
                 label, aliases, content='entities', content_rowid='rowid',
                 tokenize = 'unicode61 remove_diacritics 2');
             INSERT INTO entities_fts(rowid, label, aliases)
                 SELECT rowid, label, aliases FROM entities;
             INSERT INTO entities_fts(entities_fts) VALUES ('optimize');
             COMMIT;
             VACUUM;",
        )?;
        self.finished = true;
        let conn = std::mem::replace(&mut self.conn, Connection::open_in_memory()?);
        conn.close().map_err(|(_, error)| error)?;
        std::fs::rename(&self.building, &self.destination).context("move pack into place")?;
        Ok(self.destination.clone())
    }
}

impl Drop for PackWriter {
    fn drop(&mut self) {
        if !self.finished {
            // Close the file first: Windows will not delete one that is open.
            if let Ok(closed) = Connection::open_in_memory() {
                drop(std::mem::replace(&mut self.conn, closed));
            }
            let _ = std::fs::remove_file(&self.building);
        }
    }
}

/// Open a pack for reading only, with everything that could change it or
/// reach outside it switched off.
fn open_read_only(path: &Path) -> anyhow::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open pack {}", path.display()))?;
    conn.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
        false,
    )?;
    conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_ATTACHED, 0);
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

/// Read the provenance stored in a pack file.
pub fn read_meta(path: &Path) -> anyhow::Result<PackMeta> {
    let conn = open_read_only(path)?;
    meta_from(&conn)
}

fn meta_from(conn: &Connection) -> anyhow::Result<PackMeta> {
    let mut statement = conn
        .prepare("SELECT key, value FROM pack_meta")
        .context("this file is not a Brazier knowledge pack")?;
    let pairs: Vec<(String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let get = |key: &str| {
        pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    };
    let spec: u32 = get("spec_version").parse().unwrap_or(0);
    ensure!(
        spec == SPEC_VERSION,
        "this pack uses spec version {spec}; this Brazier reads version {SPEC_VERSION}"
    );
    let meta = PackMeta {
        id: get("id"),
        version: get("version"),
        title: get("title"),
        summary: get("summary"),
        category: get("category"),
        group: get("group"),
        partition_kind: get("partition_kind"),
        partition: get("partition"),
        language: get("language"),
        snapshot: get("snapshot"),
        license: get("license"),
        license_url: get("license_url"),
        attribution: get("attribution"),
        homepage: get("homepage"),
        builder: get("builder"),
    };
    ensure!(valid_id(&meta.id), "the pack has no valid id");
    Ok(meta)
}

/// How many documents, tables and entities a pack holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackCounts {
    pub documents: u64,
    pub tables: u64,
    pub entities: u64,
}

pub fn read_counts(path: &Path) -> anyhow::Result<PackCounts> {
    counts_from(&open_read_only(path)?)
}

fn counts_from(conn: &Connection) -> anyhow::Result<PackCounts> {
    let count = |sql: &str| -> anyhow::Result<u64> {
        Ok(conn.query_row(sql, [], |row| row.get::<_, i64>(0))? as u64)
    };
    Ok(PackCounts {
        documents: count("SELECT count(*) FROM documents")?,
        tables: count("SELECT count(*) FROM pack_tables")?,
        entities: count("SELECT count(*) FROM entities")?,
    })
}

/// An installed pack behind the provider interface.
pub struct PackProvider {
    info: SourceInfo,
    meta: PackMeta,
    path: PathBuf,
}

impl PackProvider {
    /// `backend` is `pack` for a registry pack and `import` for a local one.
    pub fn open(path: &Path, backend: &str) -> anyhow::Result<Self> {
        let conn = open_read_only(path)?;
        let meta = meta_from(&conn)?;
        let counts = counts_from(&conn)?;
        Ok(Self {
            info: SourceInfo {
                id: meta.id.clone(),
                title: meta.title.clone(),
                summary: meta.summary.clone(),
                backend: backend.to_owned(),
                category: meta.category.clone(),
                language: meta.language.clone(),
                snapshot: meta.snapshot.clone(),
                license: meta.license.clone(),
                license_url: meta.license_url.clone(),
                attribution: meta.attribution.clone(),
                homepage: meta.homepage.clone(),
                documents: counts.documents,
                capabilities: Capabilities {
                    search: counts.documents > 0,
                    documents: counts.documents > 0,
                    sql: counts.tables > 0,
                    graph: counts.entities > 0,
                },
            },
            meta,
            path: path.to_path_buf(),
        })
    }

    pub fn meta(&self) -> &PackMeta {
        &self.meta
    }

    fn conn(&self) -> anyhow::Result<Connection> {
        open_read_only(&self.path)
    }

    fn claims(
        &self,
        conn: &Connection,
        id: &str,
        property: Option<&str>,
        incoming: bool,
    ) -> anyhow::Result<Vec<Claim>> {
        let (anchor, limit) = if incoming {
            ("c.value_entity = 1 AND c.value", MAX_INCOMING)
        } else {
            ("c.entity", MAX_CLAIMS)
        };
        // For an incoming claim the "value" reported is the entity that points here.
        let other = if incoming { "c.entity" } else { "c.value" };
        let sql = format!(
            "SELECT c.property, coalesce(p.label, c.property), {other},
                    coalesce(e.label, ''), {entity_flag}, c.unit, c.qualifier
             FROM claims c
             LEFT JOIN properties p ON p.id = c.property
             LEFT JOIN entities e ON e.id = {other} AND {entity_flag} = 1
             WHERE {anchor} = ?1
               AND (?2 IS NULL OR c.property = ?2 OR p.label = ?2 COLLATE NOCASE)
             ORDER BY c.rowid LIMIT {limit}",
            entity_flag = if incoming { "1" } else { "c.value_entity" },
        );
        let mut statement = conn.prepare(&sql)?;
        let claims = statement
            .query_map(params![id, property], |row| {
                Ok(Claim {
                    property: row.get(0)?,
                    property_label: row.get(1)?,
                    value: row.get(2)?,
                    value_label: row.get(3)?,
                    value_is_entity: row.get(4)?,
                    unit: row.get(5)?,
                    qualifier: row.get(6)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(claims)
    }
}

/// Quote every word so user text cannot be read as FTS5 syntax.
fn fts_query(text: &str, joiner: &str) -> Option<String> {
    let terms: Vec<String> = words(text)
        .into_iter()
        .map(|word| format!("\"{}\"", word.replace('"', "")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(joiner))
}

/// True when anything but whitespace, comments or `;` follows the first
/// statement's terminating `;`.
fn has_second_statement(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut index = 0;
    let mut ended = false;
    while index < bytes.len() {
        let byte = bytes[index];
        let next = bytes.get(index + 1).copied();
        match byte {
            b'-' if next == Some(b'-') => {
                index = sql[index..].find('\n').map_or(bytes.len(), |at| index + at);
                continue;
            }
            b'/' if next == Some(b'*') => {
                index = sql[index + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |at| index + 2 + at + 2);
                continue;
            }
            _ if byte.is_ascii_whitespace() => {}
            b';' => ended = true,
            _ if ended => return true,
            b'\'' | b'"' | b'`' | b'[' => {
                let close = if byte == b'[' { b']' } else { byte };
                index += 1;
                while index < bytes.len() && bytes[index] != close {
                    index += 1;
                }
            }
            _ => {}
        }
        index += 1;
    }
    false
}

/// Links written `[label](target)` in a Markdown body.
pub fn links_in(body: &str) -> Vec<Link> {
    let mut links = Vec::new();
    let bytes = body.as_bytes();
    let mut index = 0;
    while let Some(open) = body[index..].find('[').map(|offset| index + offset) {
        index = open + 1;
        let Some(close) = body[index..].find(']').map(|offset| index + offset) else {
            break;
        };
        if bytes.get(close + 1) != Some(&b'(') || body[index..close].contains('\n') {
            continue;
        }
        let rest = &body[close + 2..];
        let (target, consumed) = if let Some(angled) = rest.strip_prefix('<') {
            match angled.find(">)") {
                Some(end) => (&angled[..end], end + 3),
                None => continue,
            }
        } else {
            match rest.find(')') {
                Some(end) => (&rest[..end], end + 1),
                None => continue,
            }
        };
        let label = body[index..close].trim();
        let target = target.trim();
        if !label.is_empty() && !target.is_empty() && !target.contains('\n') {
            let link = Link {
                label: label.to_owned(),
                external: target.starts_with("http://") || target.starts_with("https://"),
                target: target.to_owned(),
            };
            if !links.contains(&link) {
                links.push(link);
            }
        }
        index = close + 2 + consumed;
    }
    links
}

impl KnowledgeProvider for PackProvider {
    fn info(&self) -> &SourceInfo {
        &self.info
    }

    fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        let conn = self.conn()?;
        let folded = query.trim().to_lowercase();
        let mut hits: Vec<SearchHit> = Vec::new();
        // Titles holding every word come first: a long document's body
        // otherwise outranks the document the query names.
        for (column, joiner) in [("title : ", " "), ("", " "), ("", " OR ")] {
            let Some(expression) = fts_query(query, joiner) else {
                break;
            };
            let expression = format!("{column}({expression})");
            // Among titles holding every word the shortest is the closest
            // to the query; bm25 alone would let body length decide.
            let order = if column.is_empty() {
                "bm25(documents_fts, 8.0, 1.0), d.id"
            } else {
                "length(d.title), bm25(documents_fts, 8.0, 1.0), d.id"
            };
            let mut statement = conn.prepare_cached(&format!(
                "SELECT d.id, d.title, snippet(documents_fts, 1, '', '', ' … ', 24)
                 FROM documents_fts JOIN documents d ON d.rowid = documents_fts.rowid
                 WHERE documents_fts MATCH ?1
                 ORDER BY {order} LIMIT ?2"
            ))?;
            let rows = statement.query_map(params![expression, limit as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (document, title, snippet) = row?;
                if hits.iter().any(|hit| hit.document == document) {
                    continue;
                }
                hits.push(SearchHit {
                    source: self.info.id.clone(),
                    exact: title.to_lowercase() == folded,
                    snippet: snippet.split_whitespace().collect::<Vec<_>>().join(" "),
                    document,
                    title,
                });
            }
            if hits.len() >= limit {
                break;
            }
        }
        hits.sort_by_key(|hit| !hit.exact);
        hits.truncate(limit);
        Ok(hits)
    }

    fn read(&self, document: &str) -> anyhow::Result<Option<Document>> {
        let conn = self.conn()?;
        let wanted = document.trim();
        let found = conn
            .query_row(
                "SELECT id, title, url, body FROM documents
                 WHERE id = ?1 OR title = ?1 COLLATE NOCASE
                 ORDER BY id = ?1 DESC LIMIT 1",
                [wanted],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(found.map(|(id, title, url, body)| Document {
            links: links_in(&body),
            document: id,
            title,
            url,
            text: body,
        }))
    }

    fn tables(&self) -> anyhow::Result<Vec<TableInfo>> {
        let conn = self.conn()?;
        let mut statement =
            conn.prepare("SELECT name, description FROM pack_tables ORDER BY name")?;
        let listed: Vec<(String, String)> = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut tables = Vec::new();
        for (name, description) in listed {
            if !valid_identifier(&name) {
                continue;
            }
            let rows: i64 =
                conn.query_row(&format!("SELECT count(*) FROM \"{name}\""), [], |row| {
                    row.get(0)
                })?;
            let mut statement = conn.prepare(
                "SELECT name, type, description, unit FROM pack_columns
                 WHERE table_name = ?1 ORDER BY position",
            )?;
            let columns = statement
                .query_map([&name], |row| {
                    Ok(ColumnInfo {
                        name: row.get(0)?,
                        kind: row.get(1)?,
                        description: row.get(2)?,
                        unit: row.get(3)?,
                    })
                })?
                .collect::<Result<_, _>>()?;
            tables.push(TableInfo {
                name,
                description,
                rows: rows as u64,
                columns,
            });
        }
        Ok(tables)
    }

    fn query(&self, sql: &str, max_rows: usize) -> anyhow::Result<QueryResult> {
        let sql = sql.trim().trim_end_matches(';').trim();
        ensure!(!sql.is_empty(), "the query is empty");
        let conn = self.conn()?;
        // Reading is all a query may do: no writes, pragmas, attached files or
        // extension loading, whatever the SQL says.
        conn.authorizer(Some(|context: AuthContext<'_>| match context.action {
            AuthAction::Select | AuthAction::Read { .. } | AuthAction::Recursive => {
                Authorization::Allow
            }
            AuthAction::Function { function_name }
                if !function_name.eq_ignore_ascii_case("load_extension") =>
            {
                Authorization::Allow
            }
            _ => Authorization::Deny,
        }));
        let started = Instant::now();
        conn.progress_handler(10_000, Some(move || started.elapsed() > QUERY_TIME_LIMIT));
        // SQLite prepares the first statement and ignores the rest, which
        // would drop part of what was asked without saying so.
        ensure!(
            !has_second_statement(sql),
            "only a single SELECT statement is allowed"
        );
        let mut statement = conn
            .prepare(sql)
            .map_err(|error| anyhow::anyhow!("{}", query_error(&error)))?;
        ensure!(
            statement.readonly() && statement.column_count() > 0,
            "only a single SELECT statement is allowed"
        );
        let columns: Vec<String> = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let width = columns.len();
        let mut rows = statement
            .query([])
            .map_err(|error| anyhow::anyhow!("{}", query_error(&error)))?;
        let mut out = Vec::new();
        let mut truncated = false;
        loop {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(error) => bail!("{}", query_error(&error)),
            };
            if out.len() >= max_rows {
                truncated = true;
                break;
            }
            let mut cells = Vec::with_capacity(width);
            for index in 0..width {
                cells.push(match row.get_ref(index)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(integer) => Value::from(integer),
                    ValueRef::Real(real) => Value::from(real),
                    ValueRef::Text(text) => {
                        let text = String::from_utf8_lossy(text);
                        if text.chars().count() > MAX_CELL_CHARS {
                            let cut: String = text.chars().take(MAX_CELL_CHARS).collect();
                            Value::from(format!("{cut}…"))
                        } else {
                            Value::from(text.into_owned())
                        }
                    }
                    ValueRef::Blob(blob) => Value::from(format!("<{} bytes>", blob.len())),
                });
            }
            out.push(cells);
        }
        Ok(QueryResult {
            columns,
            rows: out,
            truncated,
        })
    }

    fn find_entities(&self, text: &str, limit: usize) -> anyhow::Result<Vec<Entity>> {
        let conn = self.conn()?;
        let Some(expression) = fts_query(text, " ") else {
            return Ok(Vec::new());
        };
        // Exact label first, then the better-described entity: for "Paris"
        // that puts the city ahead of things merely named after it.
        let mut statement = conn.prepare(
            "SELECT e.id, e.label, e.description, e.aliases
             FROM entities_fts JOIN entities e ON e.rowid = entities_fts.rowid
             WHERE entities_fts MATCH ?1
             ORDER BY e.label = ?2 COLLATE NOCASE DESC, e.claim_count DESC, e.id LIMIT ?3",
        )?;
        let entities = statement
            .query_map(params![expression, text.trim(), limit as i64], |row| {
                Ok(Entity {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    description: row.get(2)?,
                    aliases: split_aliases(&row.get::<_, String>(3)?),
                    claims: Vec::new(),
                    incoming: Vec::new(),
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(entities)
    }

    fn entity(&self, id: &str, property: Option<&str>) -> anyhow::Result<Option<Entity>> {
        let conn = self.conn()?;
        let id = id.trim();
        let property = property.map(str::trim).filter(|value| !value.is_empty());
        let found = conn
            .query_row(
                "SELECT id, label, description, aliases FROM entities WHERE id = ?1",
                [id],
                |row| {
                    Ok(Entity {
                        id: row.get(0)?,
                        label: row.get(1)?,
                        description: row.get(2)?,
                        aliases: split_aliases(&row.get::<_, String>(3)?),
                        claims: Vec::new(),
                        incoming: Vec::new(),
                    })
                },
            )
            .optional()?;
        let Some(mut entity) = found else {
            return Ok(None);
        };
        entity.claims = self.claims(&conn, &entity.id, property, false)?;
        entity.incoming = self.claims(&conn, &entity.id, property, true)?;
        Ok(Some(entity))
    }
}

fn split_aliases(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|alias| !alias.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Say what went wrong in terms a model can act on.
fn query_error(error: &rusqlite::Error) -> String {
    let text = error.to_string();
    if text.contains("not authorized") || text.contains("readonly") {
        "only SELECT statements over this source's tables are allowed".to_owned()
    } else if text.contains("interrupted") {
        format!(
            "the query ran longer than {} seconds; add a WHERE clause or a LIMIT",
            QUERY_TIME_LIMIT.as_secs()
        )
    } else {
        text
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn sample_meta() -> PackMeta {
        PackMeta {
            id: "sample-geo".to_owned(),
            version: "2026.10".to_owned(),
            title: "Sample geography".to_owned(),
            summary: "Cities and countries for tests.".to_owned(),
            category: "geography".to_owned(),
            language: "en".to_owned(),
            snapshot: "2026-10-01".to_owned(),
            license: "CC0 1.0".to_owned(),
            license_url: "https://creativecommons.org/publicdomain/zero/1.0/".to_owned(),
            attribution: "Test fixture".to_owned(),
            builder: "test".to_owned(),
            ..PackMeta::default()
        }
    }

    pub(crate) fn write_sample(path: &Path) -> PathBuf {
        let mut writer = PackWriter::create(path, &sample_meta()).unwrap();
        writer
            .add_document(
                "paris",
                "Paris",
                "https://example.org/paris",
                "Paris is the capital of [France](france). See [the city site](https://paris.example).",
            )
            .unwrap();
        writer
            .add_document(
                "france",
                "France",
                "",
                "France is a country in Europe. Its capital is [Paris](paris).",
            )
            .unwrap();
        writer
            .create_table(&TableSpec {
                name: "cities".to_owned(),
                description: "Cities with population.".to_owned(),
                columns: vec![
                    ColumnSpec::new("name", "text", "City name"),
                    ColumnSpec::new("country", "text", "ISO country code"),
                    ColumnSpec::new("population", "integer", "Residents").unit("people"),
                ],
                indexes: vec!["name".to_owned()],
            })
            .unwrap();
        for (name, country, population) in [
            ("Paris", "FR", 2_102_650),
            ("Lyon", "FR", 522_969),
            ("Berlin", "DE", 3_677_472),
        ] {
            writer
                .insert_row("cities", &[json!(name), json!(country), json!(population)])
                .unwrap();
        }
        writer
            .add_entity(
                "Q90",
                "Paris",
                "capital of France",
                &["City of Light".to_owned()],
            )
            .unwrap();
        writer
            .add_entity("Q142", "France", "country in Western Europe", &[])
            .unwrap();
        writer
            .add_entity("Q167646", "Paris", "city in Texas", &[])
            .unwrap();
        writer.add_property("P17", "country").unwrap();
        writer.add_property("P1082", "population").unwrap();
        writer.add_property("P36", "capital").unwrap();
        writer
            .add_claim("Q90", "P17", "Q142", true, "", "")
            .unwrap();
        writer
            .add_claim("Q90", "P1082", "2102650", false, "people", "2023")
            .unwrap();
        writer
            .add_claim("Q142", "P36", "Q90", true, "", "")
            .unwrap();
        writer.finish().unwrap()
    }

    #[test]
    fn a_pack_round_trips_documents_tables_and_graph() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_sample(&dir.path().join("sample-geo.bkp"));
        assert_eq!(read_meta(&path).unwrap(), sample_meta());
        let pack = PackProvider::open(&path, "pack").unwrap();
        let info = pack.info();
        assert_eq!(
            (info.snapshot.as_str(), info.license.as_str()),
            ("2026-10-01", "CC0 1.0")
        );
        assert!(info.capabilities.search && info.capabilities.sql && info.capabilities.graph);

        // Body text is searched, and a title match ranks first.
        let hits = pack.search("capital", 5).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits[0].snippet.contains("capital"));
        let hits = pack.search("paris", 5).unwrap();
        assert_eq!(hits[0].document, "paris");
        assert!(hits[0].exact);

        let page = pack.read("Paris").unwrap().unwrap();
        assert_eq!(page.document, "paris");
        assert_eq!(
            page.links,
            vec![
                Link {
                    label: "France".into(),
                    target: "france".into(),
                    external: false
                },
                Link {
                    label: "the city site".into(),
                    target: "https://paris.example".into(),
                    external: true
                },
            ]
        );
        assert!(pack.read("nowhere").unwrap().is_none());

        let tables = pack.tables().unwrap();
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].rows, 3);
        assert_eq!(tables[0].columns[2].unit, "people");

        let found = pack.find_entities("paris", 5).unwrap();
        assert_eq!(
            found[0].id, "Q90",
            "the entity with more claims comes first"
        );
        let paris = pack.entity("Q90", None).unwrap().unwrap();
        assert_eq!(paris.aliases, vec!["City of Light"]);
        assert_eq!(paris.claims[0].value_label, "France");
        assert_eq!(paris.claims[1].qualifier, "2023");
        assert_eq!(paris.incoming[0].property_label, "capital");
        assert_eq!(paris.incoming[0].value_label, "France");
        let only = pack.entity("Q90", Some("Population")).unwrap().unwrap();
        assert_eq!(only.claims.len(), 1);
        assert_eq!(only.claims[0].value, "2102650");
    }

    #[test]
    fn a_title_match_outranks_a_long_body() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("docs.bkp");
        let meta = PackMeta {
            id: "docs".to_owned(),
            version: "1".to_owned(),
            title: "Docs".to_owned(),
            ..PackMeta::default()
        };
        let mut writer = PackWriter::create(&path, &meta).unwrap();
        writer
            .add_document(
                "old",
                "HTTP/1.1 Semantics and Content",
                "",
                "HTTP semantics.",
            )
            .unwrap();
        let long = "Filler text about other things. ".repeat(4000);
        writer
            .add_document("new", "HTTP Semantics", "", &format!("{long} protocol"))
            .unwrap();
        writer
            .add_document("other", "QUIC", "", "Maps HTTP semantics over QUIC.")
            .unwrap();
        writer.finish().unwrap();
        let provider = PackProvider::open(&path, "pack").unwrap();
        let hits = provider.search("http semantics", 2).unwrap();
        assert_eq!(hits[0].document, "new");
        assert_eq!(hits[1].document, "old");
        // With room for one result, it is the exact title.
        let hits = provider.search("http semantics", 1).unwrap();
        assert!(hits[0].exact && hits[0].document == "new");
    }

    #[test]
    fn a_second_statement_is_refused_not_dropped() {
        assert!(!has_second_statement("SELECT 1"));
        assert!(!has_second_statement(
            "SELECT ';' AS a, \"b;\" FROM t; -- done\n ; /* x; */"
        ));
        assert!(has_second_statement("SELECT 1; SELECT 2"));
        assert!(has_second_statement("SELECT 'it''s'; SELECT 2"));
        assert!(has_second_statement("SELECT 1 /* a */; DROP TABLE t"));
    }

    #[test]
    fn queries_can_read_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_sample(&dir.path().join("sample-geo.bkp"));
        let pack = PackProvider::open(&path, "pack").unwrap();
        let result = pack
            .query(
                "SELECT country, sum(population) AS people FROM cities GROUP BY country ORDER BY country;",
                10,
            )
            .unwrap();
        assert_eq!(result.columns, vec!["country", "people"]);
        assert_eq!(
            result.rows,
            vec![
                vec![json!("DE"), json!(3_677_472)],
                vec![json!("FR"), json!(2_625_619)]
            ]
        );
        let capped = pack.query("SELECT name FROM cities", 2).unwrap();
        assert!(capped.truncated);
        assert_eq!(capped.rows.len(), 2);

        let before = std::fs::read(&path).unwrap();
        for sql in [
            "DELETE FROM cities",
            "UPDATE cities SET population = 0",
            "DROP TABLE cities",
            "INSERT INTO cities VALUES ('x', 'y', 1)",
            "CREATE TABLE extra(a)",
            "ATTACH DATABASE '/tmp/brazier-attach-test.db' AS other",
            "PRAGMA journal_mode = WAL",
            "SELECT load_extension('x')",
            "VACUUM",
            "",
        ] {
            assert!(pack.query(sql, 10).is_err(), "{sql} must be refused");
        }
        // A second statement after the SELECT never runs.
        let _ = pack.query("SELECT 1; DELETE FROM cities", 10);
        assert_eq!(
            pack.query("SELECT count(*) FROM cities", 10).unwrap().rows[0][0],
            json!(3)
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!Path::new("/tmp/brazier-attach-test.db").exists());

        let slow = pack
            .query(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n",
                10,
            )
            .unwrap_err()
            .to_string();
        assert!(slow.contains("ran longer than"), "{slow}");
    }

    #[test]
    fn identical_input_builds_an_identical_pack() {
        let dir = tempfile::tempdir().unwrap();
        let first = std::fs::read(write_sample(&dir.path().join("a.bkp"))).unwrap();
        let second = std::fs::read(write_sample(&dir.path().join("b.bkp"))).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn bad_names_and_unfinished_packs_leave_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.bkp");
        let bad = PackMeta {
            id: "../x".to_owned(),
            ..sample_meta()
        };
        assert!(PackWriter::create(&path, &bad).is_err());
        let mut writer = PackWriter::create(&path, &sample_meta()).unwrap();
        for name in ["documents", "pack_meta", "sqlite_x", "Bad Name", "a\"b"] {
            let spec = TableSpec {
                name: name.to_owned(),
                description: String::new(),
                columns: vec![ColumnSpec::new("a", "text", "")],
                indexes: Vec::new(),
            };
            assert!(writer.create_table(&spec).is_err(), "{name}");
        }
        drop(writer);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        std::fs::write(&path, b"not a database").unwrap();
        assert!(PackProvider::open(&path, "pack").is_err());
    }
}
