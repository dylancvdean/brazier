//! Managed offline Wikipedia archives and the lookup used by chat and the agent.
//!
//! Brazier only offers text-only (`nopic`) Wikipedia ZIM files from the official
//! Kiwix catalog: the complete dump and the "top articles" selection for each
//! language. Picture editions, topic slices, and arbitrary URLs are not
//! downloadable. Bytes are fetched from an allowlisted mirror and checked
//! against the metalink SHA-256 before the archive can be opened.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::active_downloads::StopFlag;
use crate::db::Database;
use crate::zim::{self, Article, Zim};

const CATALOG_URL: &str =
    "https://library.kiwix.org/catalog/v2/entries?category=wikipedia&tag=_pictures:no&count=-1";
const CATALOG_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const MAX_ARCHIVE_BYTES: u64 = 80 * 1024 * 1024 * 1024;
const DEFAULT_CHARS: u64 = 8_000;
const MAX_CHARS: u64 = 50_000;

static ARCHIVE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^wikipedia_(?P<lang>[a-z0-9_-]+)_(?P<variant>all|top)$").expect("archive name")
});
static ARCHIVE_FILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^wikipedia_[a-z0-9_-]+_nopic_[0-9]{4}-[0-9]{2}\.zim$").expect("archive file")
});

pub(crate) const MIRROR_HOSTS: &[&str] = &[
    "download.kiwix.org",
    "mirror.download.kiwix.org",
    "dumps.wikimedia.org",
    "ftp.nluug.nl",
    "mirrors.dotsrc.org",
    "ftpmirror.your.org",
    "lb.download.kiwix.org",
];

pub(crate) const METALINK_HOSTS: &[&str] = &[
    "download.kiwix.org",
    "mirror.download.kiwix.org",
    "lb.download.kiwix.org",
];

/// What the settings page shows for one managed archive.
#[derive(Debug, Clone, Serialize)]
pub struct WikipediaArchive {
    pub id: String,
    pub language: String,
    pub language_name: String,
    pub language_code: String,
    pub variant: String,
    pub variant_label: String,
    pub title: String,
    pub summary: String,
    pub article_count: u64,
    pub size_bytes: u64,
    pub filename: String,
    pub snapshot: String,
    pub in_catalog: bool,
    pub installed: Option<InstalledArchive>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledArchive {
    pub bytes: u64,
    pub filename: String,
    pub snapshot: String,
    pub sha256: String,
    pub installed_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WikipediaLibrary {
    pub archives: Vec<WikipediaArchive>,
    pub fetched_at: Option<u64>,
    pub catalog_error: Option<String>,
}

/// Work stored on a download-queue row. The URL is checked again before any
/// byte is fetched, so a rewritten job payload cannot point the downloader
/// somewhere else.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikipediaArchiveRequest {
    pub id: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub language: String,
    pub language_name: String,
    pub language_code: String,
    pub variant: String,
    pub title: String,
    pub summary: String,
    pub article_count: u64,
}

impl WikipediaArchiveRequest {
    pub fn label(&self) -> String {
        format!(
            "Wikipedia · {} · {}",
            self.language_name,
            variant_label(&self.variant)
        )
    }

    pub fn snapshot(&self) -> String {
        snapshot_of(&self.filename)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CatalogEntry {
    id: String,
    language: String,
    language_name: String,
    language_code: String,
    variant: String,
    title: String,
    summary: String,
    article_count: u64,
    size_bytes: u64,
    filename: String,
    metalink_url: String,
}

#[derive(Serialize, Deserialize)]
struct CatalogCache {
    fetched_at: u64,
    archives: Vec<CatalogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstalledRecord {
    id: String,
    language: String,
    language_name: String,
    language_code: String,
    variant: String,
    title: String,
    summary: String,
    article_count: u64,
    filename: String,
    snapshot: String,
    bytes: u64,
    sha256: String,
    installed_at: u64,
}

pub fn root(data_dir: &Path) -> PathBuf {
    data_dir.join("knowledge").join("wikipedia")
}

/// Sentence appended to the tool description so the model knows what is on disk.
pub fn describe_for_model(data_dir: &Path) -> String {
    let installed = installed_records(data_dir);
    if installed.is_empty() {
        return "No offline Wikipedia archive is installed. The user can download a text-only \
                archive in Manage → Knowledge bases."
            .to_owned();
    }
    let list = installed
        .iter()
        .map(|record| {
            format!(
                "{} ({})",
                record.language_name,
                variant_label(&record.variant).to_lowercase()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("Installed archives: {list}.")
}

pub async fn library(
    http: &reqwest::Client,
    data_dir: &Path,
    refresh: bool,
) -> anyhow::Result<WikipediaLibrary> {
    let (entries, fetched_at, catalog_error) = load_catalog(http, data_dir, refresh).await;
    let installed = installed_records(data_dir);
    let mut archives = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in entries {
        seen.insert(entry.id.clone());
        let record = installed.iter().find(|record| record.id == entry.id);
        archives.push(view_catalog(&entry, record, true));
    }
    for record in &installed {
        if seen.contains(&record.id) {
            continue;
        }
        archives.push(view_installed_only(record));
    }
    archives.sort_by(|left, right| {
        left.language_name
            .cmp(&right.language_name)
            .then(left.language.cmp(&right.language))
            .then(variant_rank(&left.variant).cmp(&variant_rank(&right.variant)))
    });
    Ok(WikipediaLibrary {
        archives,
        fetched_at,
        catalog_error,
    })
}

/// Resolve one catalog id to a checksummed mirror URL. Fails closed when the
/// id is not a current text-only Wikipedia archive.
pub async fn resolve_install(
    http: &reqwest::Client,
    data_dir: &Path,
    id: &str,
) -> anyhow::Result<WikipediaArchiveRequest> {
    validate_id(id)?;
    let (mut entries, _, catalog_error) = load_catalog(http, data_dir, false).await;
    if !entries.iter().any(|entry| entry.id == id) {
        let (fresh, _, fresh_error) = load_catalog(http, data_dir, true).await;
        if !fresh.is_empty() {
            entries = fresh;
        } else if entries.is_empty() {
            bail!(
                "{}",
                fresh_error
                    .or(catalog_error)
                    .unwrap_or_else(|| "Wikipedia catalog is unavailable".to_owned())
            );
        }
    }
    let Some(entry) = entries.into_iter().find(|entry| entry.id == id) else {
        bail!("`{id}` is not one of the managed text-only Wikipedia archives");
    };
    let metalink = fetch_text(http, &entry.metalink_url).await?;
    let resolved = parse_metalink(&metalink, &entry.filename).context("read Wikipedia metalink")?;
    validate_archive_url(&resolved.url, &entry.filename)?;
    if resolved.size_bytes == 0 || resolved.size_bytes > MAX_ARCHIVE_BYTES {
        bail!("Wikipedia archive size is missing or larger than the managed limit");
    }
    Ok(WikipediaArchiveRequest {
        id: entry.id,
        filename: entry.filename,
        url: resolved.url,
        sha256: resolved.sha256,
        size_bytes: resolved.size_bytes,
        language: entry.language,
        language_name: entry.language_name,
        language_code: entry.language_code,
        variant: entry.variant,
        title: entry.title,
        summary: entry.summary,
        article_count: entry.article_count,
    })
}

pub async fn download_archive(
    http: &reqwest::Client,
    data_dir: &Path,
    db: &Database,
    request: &WikipediaArchiveRequest,
    job_id: &str,
    cancel: &std::sync::Arc<StopFlag>,
) -> anyhow::Result<()> {
    validate_id(&request.id)?;
    validate_archive_url(&request.url, &request.filename)?;
    if !request
        .filename
        .starts_with(&format!("{}_nopic_", request.id))
    {
        bail!("archive filename does not match {}", request.id);
    }
    let directory = root(data_dir);
    tokio::fs::create_dir_all(&directory)
        .await
        .context("create Wikipedia directory")?;
    let destination = directory.join(format!("{}.zim", request.id));
    let _ = db.start_download_job(job_id).await;
    let bytes = crate::download::download_external_file(
        http,
        data_dir,
        "kiwix-wikipedia",
        &request.filename,
        &request.url,
        &destination,
        Some(request.size_bytes),
        Some(&request.sha256),
        Some((db.clone(), job_id.to_owned())),
        Some(std::sync::Arc::clone(cancel)),
    )
    .await?;
    let record = InstalledRecord {
        id: request.id.clone(),
        language: request.language.clone(),
        language_name: request.language_name.clone(),
        language_code: request.language_code.clone(),
        variant: request.variant.clone(),
        title: request.title.clone(),
        summary: request.summary.clone(),
        article_count: request.article_count,
        filename: request.filename.clone(),
        snapshot: request.snapshot(),
        bytes,
        sha256: request.sha256.clone(),
        installed_at: unix_now(),
    };
    write_record(&directory.join(format!("{}.json", request.id)), &record).await?;
    cleanup_old_partials(data_dir, &request.id, &request.filename).await;
    db.complete_download_job(job_id, &request.sha256, bytes)
        .await?;
    Ok(())
}

pub async fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    validate_id(id)?;
    let directory = root(data_dir);
    let zim = directory.join(format!("{id}.zim"));
    let meta = directory.join(format!("{id}.json"));
    if !zim.is_file() && !meta.is_file() {
        bail!("Wikipedia archive `{id}` is not installed");
    }
    if zim.is_file() {
        tokio::fs::remove_file(&zim)
            .await
            .with_context(|| format!("remove {}", zim.display()))?;
    }
    if meta.is_file() {
        tokio::fs::remove_file(&meta)
            .await
            .with_context(|| format!("remove {}", meta.display()))?;
    }
    Ok(())
}

pub async fn wikipedia_tool(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let data_dir = data_dir.to_path_buf();
    let arguments = arguments.clone();
    tokio::task::spawn_blocking(move || lookup(&data_dir, &arguments))
        .await
        .context("wikipedia lookup task failed")?
}

fn lookup(data_dir: &Path, arguments: &Value) -> anyhow::Result<String> {
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .context("`query` is required")?
        .trim();
    if query.is_empty() {
        bail!("`query` must not be empty");
    }
    let language = arguments
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let start = arguments.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max_chars = arguments
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_CHARS)
        .clamp(500, MAX_CHARS) as usize;

    let mut records = installed_records(data_dir);
    if let Some(language) = language {
        records.retain(|record| language_matches(record, language));
    }
    if records.is_empty() {
        return Ok(if language.is_some() {
            "No installed Wikipedia archive matches that language. Manage → Knowledge bases lists the text-only archives that can be downloaded.".to_owned()
        } else {
            "No offline Wikipedia archive is installed. Ask the user to download a text-only archive in Manage → Knowledge bases. Until then this tool cannot look anything up.".to_owned()
        });
    }

    let queries = query_variants(query);
    let mut hits: Vec<Hit> = Vec::new();
    for record in &records {
        let path = root(data_dir).join(format!("{}.zim", record.id));
        if !path.is_file() {
            continue;
        }
        let zim = match Zim::open(&path) {
            Ok(zim) => zim,
            Err(error) => {
                tracing::warn!(%error, archive = %record.id, "could not open Wikipedia archive");
                continue;
            }
        };
        collect_hits(&zim, record, &queries, &mut hits);
    }
    if hits.is_empty() {
        let installed = records
            .iter()
            .map(|record| {
                format!(
                    "{} ({})",
                    record.language_name,
                    variant_label(&record.variant).to_lowercase()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Ok(format!(
            "No Wikipedia article title matches \"{query}\".\n\
             Installed archives: {installed}.\n\
             This searches article titles, not the full text. Call again with the article's \
             title, for example \"Quantum mechanics\"."
        ));
    }
    hits.sort_by(|left, right| {
        right
            .exact
            .cmp(&left.exact)
            .then(variant_rank(&left.variant).cmp(&variant_rank(&right.variant)))
            .then(language_rank(&left.language).cmp(&language_rank(&right.language)))
            .then(left.title.cmp(&right.title))
    });
    hits.dedup_by(|left, right| left.archive_id == right.archive_id && left.path == right.path);

    let Some(best) = hits.iter().find(|hit| hit.exact) else {
        return Ok(format_title_list(query, &hits));
    };
    let path = root(data_dir).join(format!("{}.zim", best.archive_id));
    let zim = Zim::open(&path)?;
    let Some(article) = zim.find_url(best.namespace, &best.path)? else {
        bail!("Wikipedia article disappeared while it was being read");
    };
    let (resolved, bytes) = zim.read(&article)?;
    let text = zim::article_text(&bytes, &resolved.mime);
    let (page, total, truncated) = slice_chars(&text, start, max_chars);
    let mut others = hits
        .iter()
        .filter(|hit| hit.archive_id != best.archive_id || hit.path != best.path)
        .take(5)
        .map(|hit| {
            format!(
                "- {} ({}, {})",
                hit.title,
                hit.language_name,
                variant_label(&hit.variant).to_lowercase()
            )
        })
        .collect::<Vec<_>>();
    let redirect_note = if article.title != resolved.title {
        format!(
            "\"{}\" redirects to \"{}\".\n",
            article.title, resolved.title
        )
    } else {
        String::new()
    };
    let mut out = format!(
        "Wikipedia · {} · {} · {}\n{redirect_note}\n{page}",
        best.language_name,
        variant_label(&best.variant).to_lowercase(),
        resolved.title
    );
    if truncated {
        let shown = start + page.chars().count();
        out.push_str(&format!(
            "\n\n[truncated at character {shown} of {total}. Call wikipedia again with query \"{}\" and start {shown}]",
            resolved.title
        ));
    } else if start > 0 {
        out.push_str(&format!("\n\n[end of article, {total} characters]"));
    }
    if !others.is_empty() {
        out.push_str("\n\nOther titles:\n");
        others.sort();
        out.push_str(&others.join("\n"));
    }
    Ok(out)
}

struct Hit {
    archive_id: String,
    language: String,
    language_name: String,
    variant: String,
    namespace: char,
    path: String,
    title: String,
    exact: bool,
}

fn collect_hits(zim: &Zim, record: &InstalledRecord, queries: &[String], hits: &mut Vec<Hit>) {
    for query in queries {
        let spaced = query.replace('_', " ");
        let underscored = query.replace(' ', "_");
        for namespace in ['C', 'A'] {
            for path in [&underscored, &spaced] {
                if let Ok(Some(article)) = zim.find_url(namespace, path) {
                    push_hit(hits, record, &article, true);
                }
            }
            if let Ok(found) = zim.title_prefix(namespace, &spaced, 8) {
                for article in found {
                    let exact = article.title == spaced || article.path == underscored;
                    push_hit(hits, record, &article, exact);
                }
            }
        }
    }
}

fn push_hit(hits: &mut Vec<Hit>, record: &InstalledRecord, article: &Article, exact: bool) {
    if let Some(existing) = hits.iter_mut().find(|hit| {
        hit.archive_id == record.id
            && hit.path == article.path
            && hit.namespace == article.namespace
    }) {
        existing.exact |= exact;
        return;
    }
    if !exact && hits.iter().filter(|hit| !hit.exact).count() >= 12 {
        return;
    }
    hits.push(Hit {
        archive_id: record.id.clone(),
        language: record.language.clone(),
        language_name: record.language_name.clone(),
        variant: record.variant.clone(),
        namespace: article.namespace,
        path: article.path.clone(),
        title: article.title.clone(),
        exact,
    });
}

fn format_title_list(query: &str, hits: &[Hit]) -> String {
    let lines = hits
        .iter()
        .take(8)
        .map(|hit| {
            format!(
                "- {} ({}, {})",
                hit.title,
                hit.language_name,
                variant_label(&hit.variant).to_lowercase()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "No exact Wikipedia article for \"{query}\". Closest titles:\n{lines}\n\
         Call wikipedia again with the exact title as query."
    )
}

fn query_variants(query: &str) -> Vec<String> {
    let collapsed = query.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = Vec::new();
    for base in [collapsed.replace('_', " "), collapsed.replace(' ', "_")] {
        push_unique(&mut out, base.clone());
        push_unique(&mut out, capitalize_first(&base));
    }
    out
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let upper: String = first.to_uppercase().collect();
    format!("{upper}{}", chars.as_str())
}

fn push_unique(out: &mut Vec<String>, value: String) {
    if !value.is_empty() && !out.iter().any(|existing| existing == &value) {
        out.push(value);
    }
}

pub(crate) fn slice_chars(text: &str, start: usize, max_chars: usize) -> (String, usize, bool) {
    let mut total = 0usize;
    let mut page = String::new();
    let mut taken = 0usize;
    for ch in text.chars() {
        if total >= start && taken < max_chars {
            page.push(ch);
            taken += 1;
        }
        total += 1;
    }
    let truncated = start.saturating_add(taken) < total;
    (page, total, truncated)
}

fn language_matches(record: &InstalledRecord, filter: &str) -> bool {
    let filter = filter.trim().to_lowercase();
    record.language.to_lowercase() == filter
        || record.language_code.to_lowercase() == filter
        || record.language_name.to_lowercase() == filter
}

fn language_rank(language: &str) -> u8 {
    match language {
        "en" => 0,
        "en-simple" => 1,
        _ => 2,
    }
}

fn variant_rank(variant: &str) -> u8 {
    match variant {
        "all" => 0,
        "top" => 1,
        _ => 2,
    }
}

fn variant_label(variant: &str) -> &'static str {
    match variant {
        "all" => "Complete",
        "top" => "Top articles",
        _ => "Wikipedia",
    }
}

async fn load_catalog(
    http: &reqwest::Client,
    data_dir: &Path,
    refresh: bool,
) -> (Vec<CatalogEntry>, Option<u64>, Option<String>) {
    let cache_path = root(data_dir).join("catalog.json");
    let cached = read_cache(&cache_path).await;
    let fresh = cached
        .as_ref()
        .is_some_and(|cache| unix_now().saturating_sub(cache.fetched_at) < CATALOG_TTL.as_secs());
    if !refresh && fresh {
        let cache = cached.unwrap();
        return (cache.archives, Some(cache.fetched_at), None);
    }
    match fetch_text(http, CATALOG_URL).await {
        Ok(body) => match parse_catalog(&body) {
            Ok(archives) if !archives.is_empty() => {
                let cache = CatalogCache {
                    fetched_at: unix_now(),
                    archives: archives.clone(),
                };
                if let Err(error) = write_cache(&cache_path, &cache).await {
                    tracing::warn!(%error, "could not cache Wikipedia catalog");
                }
                (archives, Some(cache.fetched_at), None)
            }
            Ok(_) => fallback_cache(
                cached,
                "Wikipedia catalog did not list any text-only archives",
            ),
            Err(error) => fallback_cache(cached, &error.to_string()),
        },
        Err(error) => fallback_cache(cached, &error.to_string()),
    }
}

fn fallback_cache(
    cached: Option<CatalogCache>,
    error: &str,
) -> (Vec<CatalogEntry>, Option<u64>, Option<String>) {
    match cached {
        Some(cache) => (
            cache.archives,
            Some(cache.fetched_at),
            Some(error.to_owned()),
        ),
        None => (Vec::new(), None, Some(error.to_owned())),
    }
}

pub(crate) async fn fetch_text(http: &reqwest::Client, url: &str) -> anyhow::Result<String> {
    let response = http
        .get(url)
        .timeout(Duration::from_secs(60))
        .header(
            "user-agent",
            format!("brazier/{}", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .with_context(|| format!("request {url}"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("{url} returned {status}");
    }
    response.text().await.with_context(|| format!("read {url}"))
}

fn parse_catalog(xml: &str) -> anyhow::Result<Vec<CatalogEntry>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_entry = false;
    let mut in_person = false;
    let mut field = String::new();
    let mut draft = EntryDraft::default();
    let mut archives = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => {
                let name = local_name(event.name());
                if name == "entry" {
                    in_entry = true;
                    draft = EntryDraft::default();
                }
                if in_entry && name == "link" {
                    capture_link(&event, &mut draft)?;
                }
                // `<author>` and `<publisher>` carry a `<name>` of their own.
                if matches!(name.as_str(), "author" | "publisher") {
                    in_person = true;
                }
                field = name;
            }
            Ok(Event::Empty(event)) => {
                if in_entry && local_name(event.name()) == "link" {
                    capture_link(&event, &mut draft)?;
                }
            }
            Ok(Event::Text(event)) => {
                if in_entry && !in_person {
                    let text = event.unescape().context("decode catalog text")?;
                    match field.as_str() {
                        "title" => draft.title.push_str(&text),
                        "summary" => draft.summary.push_str(&text),
                        "language" => draft.language_code.push_str(&text),
                        "name" => draft.name.push_str(&text),
                        "flavour" => draft.flavour.push_str(&text),
                        "articleCount" => draft.article_count.push_str(&text),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(event)) => {
                if matches!(local_name(event.name()).as_str(), "author" | "publisher") {
                    in_person = false;
                }
                if local_name(event.name()) == "entry" && in_entry {
                    if let Some(entry) = finish_entry(draft) {
                        archives.push(entry);
                    }
                    draft = EntryDraft::default();
                    in_entry = false;
                }
                field.clear();
            }
            Ok(Event::Eof) => break,
            Err(error) => bail!("Wikipedia catalog XML is invalid: {error}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(archives)
}

#[derive(Default, Clone)]
struct EntryDraft {
    title: String,
    summary: String,
    language_code: String,
    name: String,
    flavour: String,
    article_count: String,
    metalink_url: String,
    size_bytes: u64,
    filename: String,
}

fn capture_link(
    event: &quick_xml::events::BytesStart<'_>,
    draft: &mut EntryDraft,
) -> anyhow::Result<()> {
    let mut href = String::new();
    let mut length = None;
    for attribute in event.attributes() {
        let attribute = attribute.context("read catalog link")?;
        let key = String::from_utf8_lossy(attribute.key.local_name().as_ref()).into_owned();
        let value = attribute.unescape_value().context("decode catalog link")?;
        match key.as_str() {
            "href" => href = value.into_owned(),
            "length" => length = value.parse().ok(),
            _ => {}
        }
    }
    if !href.ends_with(".zim.meta4") || !allowed_metalink_url(&href) {
        return Ok(());
    }
    let filename = href
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_end_matches(".meta4")
        .to_owned();
    if !ARCHIVE_FILE.is_match(&filename) {
        return Ok(());
    }
    draft.metalink_url = href;
    draft.filename = filename;
    if let Some(length) = length {
        draft.size_bytes = length;
    }
    Ok(())
}

fn finish_entry(draft: EntryDraft) -> Option<CatalogEntry> {
    if draft.flavour != "nopic" || draft.metalink_url.is_empty() {
        return None;
    }
    let captures = ARCHIVE_NAME.captures(&draft.name)?;
    let language = captures.name("lang")?.as_str().to_owned();
    let variant = captures.name("variant")?.as_str().to_owned();
    let filename_prefix = format!("{}_nopic_", draft.name);
    if !draft.filename.starts_with(&filename_prefix) {
        return None;
    }
    Some(CatalogEntry {
        id: draft.name,
        language_name: language_name(&language),
        language,
        language_code: draft.language_code,
        variant,
        title: draft.title,
        summary: draft.summary,
        article_count: draft.article_count.parse().unwrap_or(0),
        size_bytes: draft.size_bytes,
        filename: draft.filename,
        metalink_url: draft.metalink_url,
    })
}

struct ResolvedMirror {
    url: String,
    sha256: String,
    size_bytes: u64,
}

fn parse_metalink(xml: &str, expected_filename: &str) -> anyhow::Result<ResolvedMirror> {
    let file = parse_metalink_file(xml, expected_filename)?;
    let url = choose_mirror(&file.urls, expected_filename)
        .unwrap_or_else(|| format!("https://download.kiwix.org/zim/wikipedia/{expected_filename}"));
    validate_archive_url(&url, expected_filename)?;
    Ok(ResolvedMirror {
        url,
        sha256: file.sha256,
        size_bytes: file.size_bytes,
    })
}

/// The one file a Kiwix metalink describes: its mirrors, size and SHA-256.
pub(crate) struct MetalinkFile {
    pub(crate) urls: Vec<String>,
    pub(crate) sha256: String,
    pub(crate) size_bytes: u64,
}

pub(crate) fn parse_metalink_file(
    xml: &str,
    expected_filename: &str,
) -> anyhow::Result<MetalinkFile> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_file = false;
    let mut field = String::new();
    let mut filename = String::new();
    let mut size_bytes = 0u64;
    let mut sha256 = String::new();
    let mut hash_is_sha256 = false;
    let mut urls = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => {
                let name = local_name(event.name());
                if name == "file" {
                    in_file = true;
                    filename = attribute_value(&event, "name").unwrap_or_default();
                }
                if name == "hash" {
                    hash_is_sha256 = attribute_value(&event, "type")
                        .is_some_and(|value| value.eq_ignore_ascii_case("sha-256"));
                }
                field = name;
            }
            Ok(Event::Empty(event)) => {
                if in_file
                    && local_name(event.name()) == "url"
                    && let Some(url) = attribute_value(&event, "href")
                {
                    urls.push(url);
                }
            }
            Ok(Event::Text(event)) => {
                if in_file {
                    let text = event.unescape().context("decode metalink text")?;
                    match field.as_str() {
                        "size" => {
                            if let Ok(value) = text.parse() {
                                size_bytes = value;
                            }
                        }
                        "hash" if hash_is_sha256 => sha256.push_str(text.trim()),
                        "url" => urls.push(text.trim().to_owned()),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(event)) => {
                let name = local_name(event.name());
                if name == "hash" {
                    hash_is_sha256 = false;
                }
                if name == "file" {
                    in_file = false;
                }
                field.clear();
            }
            Ok(Event::Eof) => break,
            Err(error) => bail!("Wikipedia metalink is invalid: {error}"),
            _ => {}
        }
        buf.clear();
    }
    if filename != expected_filename {
        bail!("metalink describes {filename}, not {expected_filename}");
    }
    let sha256 = sha256.to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.chars().all(|ch| ch.is_ascii_hexdigit()) {
        bail!("Wikipedia metalink has no SHA-256 checksum");
    }
    Ok(MetalinkFile {
        urls,
        sha256,
        size_bytes,
    })
}

fn choose_mirror(urls: &[String], filename: &str) -> Option<String> {
    urls.iter()
        .filter(|url| validate_archive_url(url, filename).is_ok())
        .min_by_key(|url| mirror_rank(url))
        .cloned()
}

pub(crate) fn mirror_rank(url: &str) -> usize {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return usize::MAX;
    };
    MIRROR_HOSTS
        .iter()
        .position(|host| parsed.host_str() == Some(host))
        .unwrap_or(usize::MAX)
}

fn validate_archive_url(url: &str, filename: &str) -> anyhow::Result<()> {
    if !ARCHIVE_FILE.is_match(filename) {
        bail!("refusing Wikipedia filename `{filename}`");
    }
    let parsed = reqwest::Url::parse(url).context("Wikipedia URL is invalid")?;
    if parsed.scheme() != "https" {
        bail!("Wikipedia archives are only downloaded over https");
    }
    let host = parsed.host_str().unwrap_or("");
    if !MIRROR_HOSTS.contains(&host) {
        bail!("`{host}` is not a managed Wikipedia mirror");
    }
    let path = parsed.path();
    let allowed = [
        format!("/zim/wikipedia/{filename}"),
        format!("/kiwix/zim/wikipedia/{filename}"),
        format!("/pub/kiwix/zim/wikipedia/{filename}"),
    ];
    if !allowed.iter().any(|suffix| path == suffix) {
        bail!("Wikipedia URL path is not the managed archive");
    }
    Ok(())
}

fn allowed_metalink_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" || !METALINK_HOSTS.contains(&parsed.host_str().unwrap_or("")) {
        return false;
    }
    let path = parsed.path();
    path.starts_with("/zim/wikipedia/") && path.ends_with(".zim.meta4")
}

pub(crate) fn local_name(name: quick_xml::name::QName<'_>) -> String {
    String::from_utf8_lossy(name.local_name().as_ref()).into_owned()
}

pub(crate) fn attribute_value(
    event: &quick_xml::events::BytesStart<'_>,
    key: &str,
) -> Option<String> {
    for attribute in event.attributes().flatten() {
        let name = String::from_utf8_lossy(attribute.key.local_name().as_ref()).into_owned();
        if name == key {
            return attribute
                .unescape_value()
                .ok()
                .map(|value| value.into_owned());
        }
    }
    None
}

fn view_catalog(
    entry: &CatalogEntry,
    installed: Option<&InstalledRecord>,
    in_catalog: bool,
) -> WikipediaArchive {
    WikipediaArchive {
        id: entry.id.clone(),
        language: entry.language.clone(),
        language_name: entry.language_name.clone(),
        language_code: entry.language_code.clone(),
        variant: entry.variant.clone(),
        variant_label: variant_label(&entry.variant).to_owned(),
        title: entry.title.clone(),
        summary: entry.summary.clone(),
        article_count: entry.article_count,
        size_bytes: entry.size_bytes,
        filename: entry.filename.clone(),
        snapshot: snapshot_of(&entry.filename),
        in_catalog,
        installed: installed.map(installed_view),
    }
}

fn view_installed_only(record: &InstalledRecord) -> WikipediaArchive {
    WikipediaArchive {
        id: record.id.clone(),
        language: record.language.clone(),
        language_name: record.language_name.clone(),
        language_code: record.language_code.clone(),
        variant: record.variant.clone(),
        variant_label: variant_label(&record.variant).to_owned(),
        title: record.title.clone(),
        summary: record.summary.clone(),
        article_count: record.article_count,
        size_bytes: record.bytes,
        filename: record.filename.clone(),
        snapshot: record.snapshot.clone(),
        in_catalog: false,
        installed: Some(installed_view(record)),
    }
}

fn installed_view(record: &InstalledRecord) -> InstalledArchive {
    InstalledArchive {
        bytes: record.bytes,
        filename: record.filename.clone(),
        snapshot: record.snapshot.clone(),
        sha256: record.sha256.clone(),
        installed_at: record.installed_at,
    }
}

/// One installed archive, for the knowledge provider layer.
pub struct InstalledSource {
    pub id: String,
    pub summary: String,
    pub language: String,
    pub language_name: String,
    pub variant_label: &'static str,
    pub article_count: u64,
    pub snapshot: String,
}

pub fn installed_sources(data_dir: &Path) -> Vec<InstalledSource> {
    installed_records(data_dir)
        .into_iter()
        .map(|record| InstalledSource {
            variant_label: variant_label(&record.variant),
            id: record.id,
            summary: record.summary,
            language: record.language,
            language_name: record.language_name,
            article_count: record.article_count,
            snapshot: record.snapshot,
        })
        .collect()
}

fn installed_records(data_dir: &Path) -> Vec<InstalledRecord> {
    let directory = root(data_dir);
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if ARCHIVE_NAME.find(id).is_none() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<InstalledRecord>(&bytes) else {
            continue;
        };
        if record.id != id || !directory.join(format!("{id}.zim")).is_file() {
            continue;
        }
        records.push(record);
    }
    records.sort_by(|left, right| left.language_name.cmp(&right.language_name));
    records
}

async fn read_cache(path: &Path) -> Option<CatalogCache> {
    let bytes = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn write_cache(path: &Path, cache: &CatalogCache) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    write_json(path, cache).await
}

async fn write_record(path: &Path, record: &InstalledRecord) -> anyhow::Result<()> {
    write_json(path, record).await
}

pub(crate) async fn write_json(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let temporary = path.with_extension("json.tmp");
    tokio::fs::write(&temporary, &bytes)
        .await
        .context("write Wikipedia metadata")?;
    tokio::fs::rename(&temporary, path)
        .await
        .context("commit Wikipedia metadata")?;
    Ok(())
}

async fn cleanup_old_partials(data_dir: &Path, id: &str, filename: &str) {
    let directory = crate::models_store::downloads_dir(data_dir);
    let Ok(mut entries) = tokio::fs::read_dir(&directory).await else {
        return;
    };
    let prefix = format!("kiwix-wikipedia__{id}_nopic_");
    let current = format!("kiwix-wikipedia__{filename}.partial");
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.ends_with(".partial") && name != current {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

fn validate_id(id: &str) -> anyhow::Result<()> {
    if ARCHIVE_NAME.is_match(id) {
        Ok(())
    } else {
        bail!("`{id}` is not a managed Wikipedia archive id")
    }
}

fn snapshot_of(filename: &str) -> String {
    filename
        .trim_end_matches(".zim")
        .rsplit('_')
        .next()
        .unwrap_or("")
        .to_owned()
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(crate) fn language_name(code: &str) -> String {
    let name = match code {
        "en" => "English",
        "en-simple" => "Simple English",
        "de" => "German",
        "fr" => "French",
        "es" => "Spanish",
        "pt" => "Portuguese",
        "it" => "Italian",
        "nl" => "Dutch",
        "pl" => "Polish",
        "ru" => "Russian",
        "uk" => "Ukrainian",
        "sv" => "Swedish",
        "da" => "Danish",
        "no" | "nb" => "Norwegian",
        "nn" => "Norwegian Nynorsk",
        "fi" => "Finnish",
        "cs" => "Czech",
        "sk" => "Slovak",
        "hu" => "Hungarian",
        "ro" => "Romanian",
        "bg" => "Bulgarian",
        "el" => "Greek",
        "tr" => "Turkish",
        "ar" => "Arabic",
        "he" => "Hebrew",
        "fa" => "Persian",
        "hi" => "Hindi",
        "bn" => "Bengali",
        "ur" => "Urdu",
        "ta" => "Tamil",
        "te" => "Telugu",
        "mr" => "Marathi",
        "gu" => "Gujarati",
        "kn" => "Kannada",
        "ml" => "Malayalam",
        "pa" => "Punjabi",
        "zh" => "Chinese",
        "zh-min-nan" => "Min Nan",
        "yue" => "Cantonese",
        "ja" => "Japanese",
        "ko" => "Korean",
        "vi" => "Vietnamese",
        "id" => "Indonesian",
        "ms" => "Malay",
        "th" => "Thai",
        "ca" => "Catalan",
        "eu" => "Basque",
        "gl" => "Galician",
        "af" => "Afrikaans",
        "sw" => "Swahili",
        "be-tarask" => "Belarusian (Taraškievica)",
        "sr" => "Serbian",
        "hr" => "Croatian",
        "sl" => "Slovenian",
        "lt" => "Lithuanian",
        "lv" => "Latvian",
        "et" => "Estonian",
        "hy" => "Armenian",
        "ka" => "Georgian",
        "az" => "Azerbaijani",
        "kk" => "Kazakh",
        "uz" => "Uzbek",
        "mn" => "Mongolian",
        "ne" => "Nepali",
        "si" => "Sinhala",
        "my" => "Burmese",
        "km" => "Khmer",
        "lo" => "Lao",
        "eo" => "Esperanto",
        "la" => "Latin",
        "cy" => "Welsh",
        "ga" => "Irish",
        "gd" => "Scottish Gaelic",
        "is" => "Icelandic",
        "sq" => "Albanian",
        "mk" => "Macedonian",
        "bs" => "Bosnian",
        "be" => "Belarusian",
        "fil" | "tl" => "Filipino",
        _ => return code.to_owned(),
    };
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CATALOG: &str = r#"<?xml version="1.0"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <title>Wikipedia</title>
    <summary>The free encyclopedia</summary>
    <language>eng</language>
    <name>wikipedia_en_all</name>
    <flavour>nopic</flavour>
    <articleCount>100</articleCount>
    <link rel="http://opds-spec.org/acquisition/open-access"
          href="https://lb.download.kiwix.org/zim/wikipedia/wikipedia_en_all_nopic_2026-06.zim.meta4"
          length="1200"/>
  </entry>
  <entry>
    <title>Wikipedia</title>
    <summary>With pictures</summary>
    <language>eng</language>
    <name>wikipedia_en_all</name>
    <flavour>maxi</flavour>
    <articleCount>100</articleCount>
    <link href="https://lb.download.kiwix.org/zim/wikipedia/wikipedia_en_all_maxi_2026-06.zim.meta4" length="9"/>
  </entry>
  <entry>
    <title>Basketball</title>
    <summary>Topic slice</summary>
    <language>eng</language>
    <name>wikipedia_en_basketball</name>
    <flavour>nopic</flavour>
    <link href="https://lb.download.kiwix.org/zim/wikipedia/wikipedia_en_basketball_nopic_2026-06.zim.meta4" length="9"/>
  </entry>
  <entry>
    <title>Simple</title>
    <summary>Simple English</summary>
    <language>eng</language>
    <name>wikipedia_en-simple_all</name>
    <author><name>Wikipedia</name></author>
    <publisher><name>openZIM</name></publisher>
    <flavour>nopic</flavour>
    <articleCount>50</articleCount>
    <link href="https://evil.example/zim/wikipedia/wikipedia_en-simple_all_nopic_2026-06.zim.meta4" length="9"/>
  </entry>
</feed>"#;

    const METALINK: &str = r#"<?xml version="1.0"?>
<metalink xmlns="urn:ietf:params:xml:ns:metalink">
  <publisher><url>https://kiwix.org</url></publisher>
  <file name="wikipedia_en_top_nopic_2026-09.zim">
    <size>42</size>
    <hash type="md5">aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</hash>
    <hash type="sha-256">8369b95b6b2179051b56ebed0d43fd3646020d03367eb03d7fc34d84090c501b</hash>
    <url>https://evil.example/zim/wikipedia/wikipedia_en_top_nopic_2026-09.zim</url>
    <url>https://dumps.wikimedia.org/kiwix/zim/wikipedia/wikipedia_en_top_nopic_2026-09.zim</url>
    <url>https://download.kiwix.org/zim/wikipedia/wikipedia_en_top_nopic_2026-09.zim</url>
  </file>
</metalink>"#;

    #[test]
    fn catalog_keeps_only_text_only_complete_and_top_archives() {
        let archives = parse_catalog(CATALOG).unwrap();
        assert_eq!(archives.len(), 1);
        assert_eq!(archives[0].id, "wikipedia_en_all");
        assert_eq!(archives[0].language_name, "English");
        assert_eq!(archives[0].size_bytes, 1200);
        assert!(archives[0].filename.ends_with(".zim"));
    }

    #[test]
    fn metalink_prefers_the_managed_mirror_and_rejects_other_hosts() {
        let resolved = parse_metalink(METALINK, "wikipedia_en_top_nopic_2026-09.zim").unwrap();
        assert_eq!(
            resolved.url,
            "https://download.kiwix.org/zim/wikipedia/wikipedia_en_top_nopic_2026-09.zim"
        );
        assert_eq!(resolved.size_bytes, 42);
        assert!(
            validate_archive_url(
                "https://evil.example/zim/wikipedia/wikipedia_en_top_nopic_2026-09.zim",
                "wikipedia_en_top_nopic_2026-09.zim"
            )
            .is_err()
        );
        assert!(parse_metalink(METALINK, "wikipedia_en_all_nopic_2026-06.zim").is_err());
    }

    #[tokio::test]
    async fn tool_reads_an_installed_fixture_and_explains_when_none_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let empty = wikipedia_tool(dir.path(), &json!({ "query": "Rust" }))
            .await
            .unwrap();
        assert!(empty.contains("No offline Wikipedia"), "{empty}");

        let id = "wikipedia_en_all";
        let storage = root(dir.path());
        std::fs::create_dir_all(&storage).unwrap();
        zim::write_fixture(&storage.join(format!("{id}.zim"))).unwrap();
        let record = InstalledRecord {
            id: id.to_owned(),
            language: "en".to_owned(),
            language_name: "English".to_owned(),
            language_code: "eng".to_owned(),
            variant: "all".to_owned(),
            title: "Wikipedia".to_owned(),
            summary: "fixture".to_owned(),
            article_count: 4,
            filename: "wikipedia_en_all_nopic_2026-06.zim".to_owned(),
            snapshot: "2026-06".to_owned(),
            bytes: 1,
            sha256: "ab".to_owned(),
            installed_at: 1,
        };
        std::fs::write(
            storage.join(format!("{id}.json")),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();

        let text = wikipedia_tool(dir.path(), &json!({ "query": "rust" }))
            .await
            .unwrap();
        assert!(text.contains("Rust is a language."), "{text}");
        assert!(text.contains("English"), "{text}");

        let alias = wikipedia_tool(dir.path(), &json!({ "query": "QM" }))
            .await
            .unwrap();
        assert!(alias.contains("studies matter"), "{alias}");
        assert!(alias.contains("redirects"), "{alias}");

        let missing = wikipedia_tool(dir.path(), &json!({ "query": "not a page" }))
            .await
            .unwrap();
        assert!(
            missing.contains("No Wikipedia article") || missing.contains("No exact"),
            "{missing}"
        );

        let note = describe_for_model(dir.path());
        assert!(note.contains("English"), "{note}");
    }
}
