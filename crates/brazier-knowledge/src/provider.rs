//! The interface every knowledge backend implements.

use anyhow::bail;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a source can answer. A backend only implements the methods it
/// advertises here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Keyword search over documents.
    pub search: bool,
    /// Reading one document with its links.
    pub documents: bool,
    /// Read-only SQL over the source's tables.
    pub sql: bool,
    /// Entity lookup in a knowledge graph.
    pub graph: bool,
}

/// Provenance of one installed source. Shown to the user and repeated in every
/// tool result so an answer can cite where and when a fact comes from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceInfo {
    /// Stable identifier used in tool calls, such as `wiktionary_en_all`.
    pub id: String,
    pub title: String,
    pub summary: String,
    /// Backend that serves it: `kiwix`, `pack` or `import`.
    pub backend: String,
    /// Roadmap category, such as `general` or `scientific`.
    pub category: String,
    pub language: String,
    /// Date of the upstream data, `YYYY-MM-DD` or `YYYY-MM`.
    pub snapshot: String,
    /// Licence as stated by the publisher. Empty when it is not known.
    pub license: String,
    pub license_url: String,
    /// Who to credit.
    pub attribution: String,
    /// Where the original lives on the web. Empty when there is none.
    pub homepage: String,
    pub documents: u64,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub source: String,
    /// Pass this to [`KnowledgeProvider::read`].
    pub document: String,
    pub title: String,
    /// Matching text, when the backend indexes bodies.
    pub snippet: String,
    /// The whole title equals the query.
    pub exact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub label: String,
    /// A document id in the same source, or an absolute URL when `external`.
    pub target: String,
    pub external: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Document {
    pub document: String,
    pub title: String,
    /// Canonical web address of this document. Empty when there is none.
    pub url: String,
    /// Text with links written as `[label](target)`.
    pub text: String,
    pub links: Vec<Link>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub description: String,
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableInfo {
    pub name: String,
    pub description: String,
    pub rows: u64,
    pub columns: Vec<ColumnInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    /// More rows matched than were returned.
    pub truncated: bool,
}

/// One statement about an entity: `subject property value`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claim {
    pub property: String,
    pub property_label: String,
    /// Entity id when `value_is_entity`, otherwise a literal.
    pub value: String,
    pub value_label: String,
    pub value_is_entity: bool,
    pub unit: String,
    /// Point in time or other qualifier, when the source records one.
    pub qualifier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entity {
    pub id: String,
    pub label: String,
    pub description: String,
    pub aliases: Vec<String>,
    pub claims: Vec<Claim>,
    /// Claims in which this entity is the value.
    pub incoming: Vec<Claim>,
}

/// One installed knowledge source.
///
/// Calls are synchronous and may read from disk; async callers run them on a
/// blocking thread.
pub trait KnowledgeProvider: Send + Sync {
    fn info(&self) -> &SourceInfo;

    fn search(&self, _query: &str, _limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        bail!("{} cannot be searched by keyword", self.info().id)
    }

    fn read(&self, _document: &str) -> anyhow::Result<Option<Document>> {
        bail!("{} has no documents", self.info().id)
    }

    fn tables(&self) -> anyhow::Result<Vec<TableInfo>> {
        Ok(Vec::new())
    }

    fn query(&self, _sql: &str, _max_rows: usize) -> anyhow::Result<QueryResult> {
        bail!("{} has no tables to query", self.info().id)
    }

    /// Entities whose label or alias matches `text`.
    fn find_entities(&self, _text: &str, _limit: usize) -> anyhow::Result<Vec<Entity>> {
        bail!("{} has no knowledge graph", self.info().id)
    }

    /// One entity with its claims. `property` narrows the claims returned.
    fn entity(&self, _id: &str, _property: Option<&str>) -> anyhow::Result<Option<Entity>> {
        bail!("{} has no knowledge graph", self.info().id)
    }
}
