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
                http,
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

/// Sentence appended to the tool descriptions so the model knows what is on disk.
pub fn describe_for_model(data_dir: &Path) -> String {
    let sources = sources(data_dir);
    if sources.is_empty() {
        return "No offline knowledge source is installed. The user can download some in Manage → \
                Knowledge bases."
            .to_owned();
    }
    let list = sources
        .iter()
        .take(40)
        .map(|source| format!("{} ({})", source.id, source.title))
        .collect::<Vec<_>>()
        .join(", ");
    let more = if sources.len() > 40 {
        format!(", and {} more", sources.len() - 40)
    } else {
        String::new()
    };
    format!("Installed sources: {list}{more}.")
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
        assert!(describe_for_model(dir.path()).contains("wikibooks_en_all (Wikibooks)"));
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
