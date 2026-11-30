//! Offline knowledge for Brazier.
//!
//! Every knowledge backend (a Kiwix ZIM archive, a Brazier knowledge pack, a
//! folder the user imported) implements [`KnowledgeProvider`]. Chat and the
//! agent only talk to that trait, so a backend can be replaced or added without
//! touching the tools.
//!
//! Nothing here needs a network connection or an embedding model: search is
//! keyword search over a local SQLite FTS5 index.

pub mod pack;
pub mod provider;
pub mod registry;
pub mod title_index;

pub use provider::{
    Capabilities, Claim, ColumnInfo, Document, Entity, KnowledgeProvider, Link, QueryResult,
    SearchHit, SourceInfo, TableInfo,
};
