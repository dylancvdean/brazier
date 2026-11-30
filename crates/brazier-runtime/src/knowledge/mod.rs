//! Offline knowledge sources and the tools chat and the agent use to read them.
//!
//! Every installed source is a [`KnowledgeProvider`]. The tools here never
//! reach the network: they search and read what is on disk, and every result
//! names its source, snapshot date and licence so an answer can be cited.

pub mod kiwix;
pub mod packs;
pub mod render;
pub mod zim_provider;

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, bail};
use brazier_knowledge::{KnowledgeProvider, SearchHit, SourceInfo};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::active_downloads::StopFlag;
use crate::db::Database;
use crate::wikipedia::slice_chars;

const DEFAULT_CHARS: u64 = 8_000;
const MAX_CHARS: u64 = 50_000;
const DEFAULT_HITS: u64 = 8;
const MAX_HITS: u64 = 25;

/// Queue payload for one knowledge install.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "kebab-case")]
pub enum InstallRequest {
    Kiwix(kiwix::KiwixRequest),
    Pack(packs::PackRequest),
}

impl InstallRequest {
    pub fn id(&self) -> String {
        match self {
            Self::Kiwix(request) => request.id.clone(),
            Self::Pack(request) => request.id.clone(),
        }
    }

    pub fn filename(&self) -> String {
        match self {
            Self::Kiwix(request) => request.filename.clone(),
            Self::Pack(request) => request.filename(),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Kiwix(request) => request.label(),
            Self::Pack(request) => request.label(),
        }
    }

    pub fn snapshot(&self) -> String {
        match self {
            Self::Kiwix(request) => request.snapshot(),
            Self::Pack(request) => request.snapshot.clone(),
        }
    }
}

pub async fn install(
    http: &reqwest::Client,
    data_dir: &Path,
    db: &Database,
    request: &InstallRequest,
    job_id: &str,
    cancel: &Arc<StopFlag>,
) -> anyhow::Result<()> {
    match request {
        InstallRequest::Kiwix(request) => {
            kiwix::download_archive(http, data_dir, db, request, job_id, cancel).await
        }
        InstallRequest::Pack(request) => {
            packs::download(
                data_dir,
                request,
                Some((db.clone(), job_id.to_owned())),
                Some(Arc::clone(cancel)),
            )
            .await
        }
    }
}

/// Every installed source, whatever backend serves it.
pub fn providers(data_dir: &Path) -> Vec<Box<dyn KnowledgeProvider>> {
    let mut providers: Vec<Box<dyn KnowledgeProvider>> = Vec::new();
    for source in crate::wikipedia::installed_sources(data_dir) {
        providers.push(Box::new(zim_provider::ZimProvider::wikipedia(
            data_dir, &source,
        )));
    }
    for record in kiwix::installed_records(data_dir) {
        if let Some(provider) = zim_provider::ZimProvider::kiwix(data_dir, &record) {
            providers.push(Box::new(provider));
        }
    }
    providers.extend(packs::providers(data_dir));
    providers
}

pub fn sources(data_dir: &Path) -> Vec<SourceInfo> {
    providers(data_dir)
        .iter()
        .map(|provider| provider.info().clone())
        .collect()
}

/// How many sources the tool description lists before pointing at the tool.
const LISTED_SOURCES: usize = 20;

/// Which tools a source answers, in the words the model calls them by.
fn tools_for(source: &SourceInfo) -> String {
    let capabilities = source.capabilities;
    let packs = packs::PackFlag::current().enabled();
    let mut tools = Vec::new();
    if capabilities.search {
        tools.push("knowledge_search");
    }
    if capabilities.documents {
        tools.push("knowledge_read");
    }
    if capabilities.sql && packs {
        tools.push("knowledge_query");
    }
    if capabilities.graph && packs {
        tools.push("knowledge_entity");
    }
    tools.join(", ")
}

/// One source on one line: its id, what it covers and which tools answer from it.
fn source_line(source: &SourceInfo, summary_chars: usize) -> String {
    let mut line = format!("- {}: {}", source.id, source.title);
    let summary: String = source
        .summary
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // An import's summary is the host path it came from, which a remote model has no business seeing.
    if !summary.is_empty() && summary != source.title && source.backend != "import" {
        let cut: String = summary.chars().take(summary_chars).collect();
        let ellipsis = if cut.len() < summary.len() { "…" } else { "" };
        line.push_str(&format!(" — {cut}{ellipsis}"));
    }
    if !source.snapshot.is_empty() {
        line.push_str(&format!(" (snapshot {})", source.snapshot));
    }
    let tools = tools_for(source);
    if !tools.is_empty() {
        line.push_str(&format!(" [{tools}]"));
    }
    line
}

/// The installed sources, appended once to the `knowledge_sources` description
/// so the model knows what is on disk and which tool answers from each.
pub fn describe_for_model(data_dir: &Path) -> String {
    let sources = sources(data_dir);
    if sources.is_empty() {
        return "No offline knowledge source is installed. The user can download some in Manage → \
                Knowledge bases."
            .to_owned();
    }
    let mut text =
        "Installed now, as `id: title — what it covers [tools that answer from it]`:".to_owned();
    for source in sources.iter().take(LISTED_SOURCES) {
        text.push('\n');
        text.push_str(&source_line(source, 80));
    }
    if sources.len() > LISTED_SOURCES {
        text.push_str(&format!(
            "\nand {} more: call this tool to list them.",
            sources.len() - LISTED_SOURCES
        ));
    }
    text
}

/// The category a source is listed under and filtered by.
fn heading(source: &SourceInfo) -> String {
    let category = source.category.trim().to_lowercase();
    if category.is_empty() {
        "other".to_owned()
    } else {
        category
    }
}

/// `knowledge_sources`: every installed source, optionally one category.
pub async fn sources_tool(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let dir = data_dir.to_owned();
    let category = arguments
        .get("category")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty());
    tokio::task::spawn_blocking(move || {
        let all = sources(&dir);
        if all.is_empty() {
            return nothing_installed();
        }
        let mut shown: Vec<&SourceInfo> = all
            .iter()
            .filter(|source| {
                category
                    .as_deref()
                    .is_none_or(|wanted| heading(source) == wanted)
            })
            .collect();
        shown.sort_by_key(|source| heading(source));
        if shown.is_empty() {
            return format!(
                "No installed source is in that category. {} installed in other categories; \
                 call again without `category`.",
                all.len()
            );
        }
        let mut text = format!(
            "{} installed offline knowledge source(s), as `id: title — what it covers [tools \
             that answer from it]`. Pass the id as `source`.\n",
            shown.len()
        );
        let mut category = String::new();
        for source in shown {
            if heading(source) != category {
                category = heading(source);
                text.push_str(&format!("\n{category}\n"));
            }
            text.push_str(&source_line(source, 240));
            text.push('\n');
        }
        text
    })
    .await
    .map_err(Into::into)
}

/// One line of provenance: what, when, under which licence.
pub fn citation(info: &SourceInfo) -> String {
    let mut parts = vec![format!("Source: {} [{}]", info.title, info.id)];
    if !info.snapshot.is_empty() {
        parts.push(format!("snapshot {}", info.snapshot));
    }
    if !info.license.is_empty() {
        parts.push(format!("licence {}", info.license));
    }
    if !info.attribution.is_empty() {
        parts.push(format!("by {}", info.attribution));
    }
    parts.join(" · ")
}

fn nothing_installed() -> String {
    "No offline knowledge source is installed. Ask the user to download one in Manage → \
     Knowledge bases. Until then this tool cannot look anything up."
        .to_owned()
}

fn select<'a>(
    providers: &'a [Box<dyn KnowledgeProvider>],
    arguments: &Value,
) -> anyhow::Result<Vec<&'a dyn KnowledgeProvider>> {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let mut selected: Vec<&dyn KnowledgeProvider> =
        providers.iter().map(|provider| provider.as_ref()).collect();
    if let Some(source) = text("source") {
        selected.retain(|provider| provider.info().id == source);
        if selected.is_empty() {
            bail!(
                "No installed source has the id `{source}`. Installed: {}.",
                id_list(providers)
            );
        }
    }
    if let Some(category) = text("category") {
        let category = category.to_lowercase();
        selected.retain(|provider| provider.info().category == category);
    }
    Ok(selected)
}

fn id_list(providers: &[Box<dyn KnowledgeProvider>]) -> String {
    providers
        .iter()
        .map(|provider| provider.info().id.clone())
        .collect::<Vec<_>>()
        .join(", ")
}

pub async fn search_tool(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let data_dir = data_dir.to_path_buf();
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || search(&data_dir, &arguments))
        .await
        .context("knowledge search task failed")?
}

pub async fn read_tool(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let data_dir = data_dir.to_path_buf();
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || read(&data_dir, &arguments))
        .await
        .context("knowledge read task failed")?
}

pub async fn query_tool(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let data_dir = data_dir.to_path_buf();
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || query(&data_dir, &arguments))
        .await
        .context("knowledge query task failed")?
}

pub async fn entity_tool(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let data_dir = data_dir.to_path_buf();
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || entity(&data_dir, &arguments))
        .await
        .context("knowledge entity task failed")?
}

fn argument<'a>(arguments: &'a Value, key: &str) -> Option<&'a str> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn describe_tables(provider: &dyn KnowledgeProvider) -> anyhow::Result<String> {
    let mut out = format!("{}\n", citation(provider.info()));
    for table in provider.tables()? {
        out.push_str(&format!("\nTable {} ({} rows)", table.name, table.rows));
        if !table.description.is_empty() {
            out.push_str(&format!(": {}", table.description));
        }
        out.push('\n');
        for column in &table.columns {
            out.push_str(&format!("  {} {}", column.name, column.kind));
            if !column.unit.is_empty() {
                out.push_str(&format!(" [{}]", column.unit));
            }
            if !column.description.is_empty() {
                out.push_str(&format!(" — {}", column.description));
            }
            out.push('\n');
        }
    }
    Ok(out)
}

fn cell(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::String(text) => text.replace('|', "\\|").replace('\n', " "),
        other => other.to_string(),
    }
}

/// Without `sql`: the tables and columns available. With it: the rows.
fn query(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let providers = providers(data_dir);
    let with_tables: Vec<&dyn KnowledgeProvider> = providers
        .iter()
        .map(|provider| provider.as_ref())
        .filter(|provider| provider.info().capabilities.sql)
        .collect();
    if with_tables.is_empty() {
        return Ok(
            "No installed knowledge pack has tables to query. The user can install packs in \
             Manage → Knowledge bases."
                .to_owned(),
        );
    }
    let source = argument(arguments, "source");
    let Some(sql) = argument(arguments, "sql") else {
        let mut out = String::new();
        for provider in with_tables
            .iter()
            .filter(|provider| source.is_none_or(|id| provider.info().id == id))
        {
            out.push_str(&describe_tables(*provider)?);
            out.push('\n');
        }
        if out.is_empty() {
            bail!(
                "No installed pack with tables has the id `{}`.",
                source.unwrap_or_default()
            );
        }
        out.push_str("Pass `source` and a SELECT statement in `sql` to query (SQLite dialect).");
        return Ok(out);
    };
    let provider = match source {
        Some(id) => with_tables
            .iter()
            .find(|provider| provider.info().id == id)
            .with_context(|| {
                format!(
                    "No installed pack with tables has the id `{id}`. Available: {}.",
                    with_tables
                        .iter()
                        .map(|provider| provider.info().id.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
        None if with_tables.len() == 1 => &with_tables[0],
        None => bail!(
            "`source` is required: {} packs have tables ({}).",
            with_tables.len(),
            with_tables
                .iter()
                .map(|provider| provider.info().id.clone())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let max_rows = arguments
        .get("max_rows")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 500) as usize;
    let result = provider.query(sql, max_rows)?;
    let mut out = format!("{}\n\n", citation(provider.info()));
    out.push_str(&format!("| {} |\n", result.columns.join(" | ")));
    out.push_str(&format!("|{}\n", " --- |".repeat(result.columns.len())));
    for row in &result.rows {
        let cells: Vec<String> = row.iter().map(cell).collect();
        out.push_str(&format!("| {} |\n", cells.join(" | ")));
    }
    if result.rows.is_empty() {
        out.push_str("(no rows)\n");
    }
    if result.truncated {
        out.push_str(&format!(
            "\n[only the first {max_rows} rows are shown; add a LIMIT, a WHERE clause or an aggregate]"
        ));
    }
    Ok(out)
}

fn claim_line(claim: &brazier_knowledge::Claim, incoming: bool) -> String {
    let value = if claim.value_is_entity && !claim.value_label.is_empty() {
        format!("{} ({})", claim.value_label, claim.value)
    } else {
        claim.value.clone()
    };
    let mut line = if incoming {
        format!("- {value} → {}", claim.property_label)
    } else {
        format!("- {}: {value}", claim.property_label)
    };
    if !claim.unit.is_empty() {
        line.push_str(&format!(" {}", claim.unit));
    }
    if !claim.qualifier.is_empty() {
        line.push_str(&format!(" [{}]", claim.qualifier));
    }
    line
}

/// `id` opens one entity with its facts; `query` finds entities by name.
fn entity(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let providers = providers(data_dir);
    let source = argument(arguments, "source");
    let graphs: Vec<&dyn KnowledgeProvider> = providers
        .iter()
        .map(|provider| provider.as_ref())
        .filter(|provider| provider.info().capabilities.graph)
        .filter(|provider| source.is_none_or(|id| provider.info().id == id))
        .collect();
    if graphs.is_empty() {
        return Ok(
            "No installed knowledge pack has a knowledge graph. The user can install packs in \
             Manage → Knowledge bases."
                .to_owned(),
        );
    }
    let property = argument(arguments, "property");
    let mut id = argument(arguments, "id").map(str::to_owned);
    let name = argument(arguments, "query");
    if id.is_none() && name.is_none() {
        bail!("pass `query` (a name) or `id`");
    }
    let mut out = String::new();
    for provider in &graphs {
        let mut others = Vec::new();
        if id.is_none()
            && let Some(name) = name
        {
            let mut found = provider.find_entities(name, 8)?;
            if found.is_empty() {
                continue;
            }
            id = Some(found.remove(0).id);
            others = found;
        }
        let Some(found) = provider.entity(id.as_deref().unwrap_or_default(), property)? else {
            id = argument(arguments, "id").map(str::to_owned);
            continue;
        };
        out.push_str(&format!("{} ({})", found.label, found.id));
        if !found.description.is_empty() {
            out.push_str(&format!(" — {}", found.description));
        }
        out.push_str(&format!("\n{}\n", citation(provider.info())));
        if !found.aliases.is_empty() {
            out.push_str(&format!("Also known as: {}\n", found.aliases.join(", ")));
        }
        for claim in &found.claims {
            out.push_str(&claim_line(claim, false));
            out.push('\n');
        }
        if !found.incoming.is_empty() {
            out.push_str("Referenced by:\n");
            for claim in &found.incoming {
                out.push_str(&claim_line(claim, true));
                out.push('\n');
            }
        }
        if found.claims.is_empty() && found.incoming.is_empty() {
            out.push_str(match property {
                Some(_) => "(no fact with that property)\n",
                None => "(no facts recorded)\n",
            });
        }
        if !others.is_empty() {
            out.push_str("Other matches (pass `id` to open one):\n");
            for other in &others {
                out.push_str(&format!(
                    "- {} ({}) — {}\n",
                    other.label, other.id, other.description
                ));
            }
        }
        return Ok(out);
    }
    Ok(format!(
        "No entity matches `{}`.",
        argument(arguments, "id").or(name).unwrap_or_default()
    ))
}

fn search(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .context("`query` is required")?
        .trim();
    if query.is_empty() {
        bail!("`query` must not be empty");
    }
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_HITS)
        .clamp(1, MAX_HITS) as usize;
    let providers = providers(data_dir);
    if providers.is_empty() {
        return Ok(nothing_installed());
    }
    let selected: Vec<_> = select(&providers, arguments)?
        .into_iter()
        .filter(|provider| provider.info().capabilities.search)
        .collect();
    if selected.is_empty() {
        return Ok(format!(
            "No installed source matches that filter. Installed: {}.",
            id_list(&providers)
        ));
    }
    let mut groups: Vec<(&SourceInfo, Vec<SearchHit>)> = Vec::new();
    for provider in &selected {
        match provider.search(query, limit) {
            Ok(hits) if !hits.is_empty() => groups.push((provider.info(), hits)),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, source = %provider.info().id, "knowledge search failed");
            }
        }
    }
    if groups.is_empty() {
        return Ok(format!(
            "Nothing matches \"{query}\" in: {}.\nSearch matches words in document titles, not \
             the full text. Try the name of the topic, or fewer words.",
            selected
                .iter()
                .map(|provider| provider.info().id.clone())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    // Sources with an exact title match come first, then installed order.
    groups.sort_by_key(|(_, hits)| !hits.iter().any(|hit| hit.exact));
    let mut out = format!("Results for \"{query}\":\n");
    let mut shown = 0usize;
    let per_source = (limit / groups.len()).max(3);
    for (info, hits) in &groups {
        if shown >= limit {
            break;
        }
        out.push_str(&format!("\n{}\n", citation(info)));
        for hit in hits.iter().take(per_source.min(limit - shown)) {
            out.push_str(&format!("- {} — document: {}\n", hit.title, hit.document));
            if !hit.snippet.is_empty() {
                out.push_str(&format!("  {}\n", hit.snippet));
            }
            shown += 1;
        }
    }
    out.push_str(
        "\nOpen one with knowledge_read (source = the id in brackets, document as shown).",
    );
    Ok(out)
}

fn read(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let document = arguments
        .get("document")
        .and_then(Value::as_str)
        .context("`document` is required")?
        .trim();
    if document.is_empty() {
        bail!("`document` must not be empty");
    }
    let start = arguments.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max_chars = arguments
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_CHARS)
        .clamp(500, MAX_CHARS) as usize;
    let providers = providers(data_dir);
    if providers.is_empty() {
        return Ok(nothing_installed());
    }
    let selected: Vec<_> = select(&providers, arguments)?
        .into_iter()
        .filter(|provider| provider.info().capabilities.documents)
        .collect();
    for provider in &selected {
        let Some(found) = provider.read(document)? else {
            continue;
        };
        let info = provider.info();
        let (page, total, truncated) = slice_chars(&found.text, start, max_chars);
        let mut out = format!("{}\n{}\n", found.title, citation(info));
        if !found.url.is_empty() {
            out.push_str(&format!("URL: {}\n", found.url));
        }
        out.push_str(&format!("Document: {}\n", found.document));
        if found.links.iter().any(|link| !link.external) {
            out.push_str(
                "Links are [label](target). A target without http is another document in this \
                 source: pass it to knowledge_read as `document`.\n",
            );
        }
        out.push('\n');
        out.push_str(&page);
        if truncated {
            let shown = start + page.chars().count();
            out.push_str(&format!(
                "\n\n[truncated at character {shown} of {total}. Call knowledge_read again with \
                 source \"{}\", document \"{}\" and start {shown}]",
                info.id, found.document
            ));
        } else if start > 0 {
            out.push_str(&format!("\n\n[end of document, {total} characters]"));
        }
        return Ok(out);
    }
    Ok(format!(
        "No document \"{document}\" in: {}.\nUse knowledge_search to find the document id first.",
        selected
            .iter()
            .map(|provider| provider.info().id.clone())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn installed() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        kiwix::install_fixture(dir.path(), "wikibooks_en_all", crate::zim::write_fixture).unwrap();
        dir
    }

    #[tokio::test]
    async fn search_and_read_cite_the_source_snapshot_and_licence() {
        let dir = installed();
        let empty = tempfile::tempdir().unwrap();
        let none = search_tool(empty.path(), &json!({ "query": "rust" }))
            .await
            .unwrap();
        assert!(none.contains("No offline knowledge source is installed"));

        // Without the keyword index the archive's title order answers.
        let found = search_tool(dir.path(), &json!({ "query": "rust" }))
            .await
            .unwrap();
        assert!(found.contains("Source: Wikibooks [wikibooks_en_all] · snapshot 2026-10-21"));
        assert!(found.contains("licence CC BY-SA 4.0"));
        assert!(found.contains("- Rust — document: Rust"));

        let page = read_tool(
            dir.path(),
            &json!({ "source": "wikibooks_en_all", "document": "QM" }),
        )
        .await
        .unwrap();
        assert!(page.starts_with("Quantum mechanics\nSource: Wikibooks [wikibooks_en_all]"));
        assert!(page.contains("URL: https://wiki.example.org/wiki/Quantum_mechanics"));
        assert!(page.contains("Document: Quantum_mechanics"));

        let missing = read_tool(dir.path(), &json!({ "document": "Nope" }))
            .await
            .unwrap();
        assert!(missing.contains("No document \"Nope\""));
        assert!(
            read_tool(dir.path(), &json!({ "source": "x", "document": "QM" }))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn keyword_index_finds_words_anywhere_in_a_title() {
        let dir = installed();
        let zim =
            crate::zim::Zim::open(&kiwix::archive_path(dir.path(), "wikibooks_en_all")).unwrap();
        zim_provider::build_index(
            &zim,
            &kiwix::index_path(dir.path(), "wikibooks_en_all"),
            kiwix::Layout::Wiki,
        )
        .unwrap();
        let found = search_tool(
            dir.path(),
            &json!({ "query": "mechanics", "category": "general" }),
        )
        .await
        .unwrap();
        assert!(found.contains("- Quantum mechanics — document: Quantum_mechanics"));
        let other = search_tool(
            dir.path(),
            &json!({ "query": "mechanics", "category": "legal" }),
        )
        .await
        .unwrap();
        assert!(other.contains("No installed source matches that filter"));
        let described = describe_for_model(dir.path());
        assert!(
            described.contains("- wikibooks_en_all: Wikibooks"),
            "{described}"
        );
        assert!(
            described.contains("[knowledge_search, knowledge_read]"),
            "{described}"
        );
        let listed = sources_tool(dir.path(), &json!({ "category": "general" }))
            .await
            .unwrap();
        assert!(listed.contains("- wikibooks_en_all: Wikibooks"), "{listed}");
        let none = sources_tool(dir.path(), &json!({ "category": "legal" }))
            .await
            .unwrap();
        assert!(
            none.contains("No installed source is in that category"),
            "{none}"
        );
    }

    #[tokio::test]
    async fn packs_answer_sql_and_graph_questions_with_a_citation() {
        packs::PackFlag::set_for_process(packs::PackFlag::All);
        let dir = tempfile::tempdir().unwrap();
        let none = query_tool(dir.path(), &json!({})).await.unwrap();
        assert!(none.contains("No installed knowledge pack has tables"));
        let built = dir.path().join("built.bkp");
        packs::tests::write_sample(&built, "world-cities");
        packs::install_local_file(dir.path(), &built).unwrap();

        let schema = query_tool(dir.path(), &json!({})).await.unwrap();
        assert!(schema.contains("Table cities (2 rows): Cities with population."));
        assert!(schema.contains("population integer [people] — Residents"));

        let rows = query_tool(
            dir.path(),
            &json!({ "sql": "SELECT name, population FROM cities ORDER BY population DESC" }),
        )
        .await
        .unwrap();
        assert!(rows.starts_with(
            "Source: World cities [world-cities] · snapshot 2026-10-01 · licence CC BY 4.0 · by GeoNames"
        ));
        assert!(rows.contains("| Paris | 2102650 |\n| Lyon | 522969 |"));
        assert!(
            query_tool(dir.path(), &json!({ "sql": "DELETE FROM cities" }))
                .await
                .is_err()
        );

        let paris = entity_tool(dir.path(), &json!({ "query": "paris" }))
            .await
            .unwrap();
        assert!(paris.starts_with("Paris (Q90) — capital of France\nSource: World cities"));
        assert!(paris.contains("- population: 2102650 people [2023]"));
        let missing = entity_tool(dir.path(), &json!({ "query": "atlantis" }))
            .await
            .unwrap();
        assert!(missing.contains("No entity matches"));

        // Pack documents are searched by body text, alongside other sources.
        let found = search_tool(dir.path(), &json!({ "query": "capital" }))
            .await
            .unwrap();
        assert!(found.contains("- Paris — document: paris"));
        assert!(found.contains("Paris is the capital of"));
    }

    /// Opt-in check against real Kiwix archives: point `BRAZIER_KIWIX_DIR` at a
    /// directory holding `archlinux_en_all*.zim` and
    /// `law.stackexchange.com_en_all*.zim`.
    #[cfg(unix)]
    #[tokio::test]
    async fn reads_real_archives_when_provided() {
        let Ok(source) = std::env::var("BRAZIER_KIWIX_DIR") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        for id in ["archlinux_en_all", "law.stackexchange.com_en_all"] {
            let file = std::fs::read_dir(&source)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(id) && name.ends_with(".zim"))
                })
                .unwrap_or_else(|| panic!("{id} not found in {source}"));
            kiwix::install_fixture(dir.path(), id, |destination| {
                std::os::unix::fs::symlink(&file, destination)?;
                Ok(())
            })
            .unwrap();
            let layout = kiwix::family(
                &kiwix::installed_records(dir.path())
                    .iter()
                    .find(|record| record.id == id)
                    .unwrap()
                    .family,
            )
            .unwrap()
            .layout;
            let zim = crate::zim::Zim::open(&kiwix::archive_path(dir.path(), id)).unwrap();
            zim_provider::build_index(&zim, &kiwix::index_path(dir.path(), id), layout).unwrap();
        }
        let arch = search_tool(dir.path(), &json!({ "query": "pacman tips" }))
            .await
            .unwrap();
        println!("{arch}");
        assert!(arch.contains("document: Pacman_tips"));
        let page = read_tool(
            dir.path(),
            &json!({ "source": "archlinux_en_all", "document": "Pacman" }),
        )
        .await
        .unwrap();
        println!("{}", &page[..page.len().min(1500)]);
        assert!(page.contains("]("));
        let law = search_tool(
            dir.path(),
            &json!({ "query": "pierce corporate veil", "category": "legal" }),
        )
        .await
        .unwrap();
        println!("{law}");
        assert!(law.contains("document: questions/"));
        assert!(!law.contains("questions/tagged"));
    }
}
