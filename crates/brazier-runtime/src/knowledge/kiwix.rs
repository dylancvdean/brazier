//! Kiwix archives beyond Wikipedia: the roadmap's Phase 1 sources.
//!
//! The official Kiwix catalogue lists thousands of ZIM files. Brazier offers
//! the ones named in the offline knowledge roadmap, grouped by its categories,
//! and nothing else: an id is only installable when it matches one of the
//! families below, and bytes only come from an allowlisted mirror path and
//! must match the metalink SHA-256.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::{Context, bail};
use quick_xml::Reader;
use quick_xml::events::Event;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::active_downloads::{StopFlag, StopReason};
use crate::db::Database;
use crate::wikipedia::{
    METALINK_HOSTS, MIRROR_HOSTS, attribute_value, fetch_text, language_name, local_name,
    mirror_rank, parse_metalink_file, unix_now, write_json,
};
use crate::zim::Zim;

const CATALOG_URL: &str = "https://library.kiwix.org/catalog/v2/entries?count=-1";
const CATALOG_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// Stack Overflow alone is about 115 GB, so the limit sits above it.
const MAX_ARCHIVE_BYTES: u64 = 200 * 1024 * 1024 * 1024;

/// How documents in an archive are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layout {
    /// One page per title; redirects are alternative titles.
    Wiki,
    /// `questions/<id>/<slug>` pages; everything else is listings.
    StackExchange,
}

/// One group of archives the roadmap names.
pub struct Family {
    pub key: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub layout: Layout,
    /// Licence the publisher states for its text. The archive's own `License`
    /// metadata wins when it has one.
    pub license: &'static str,
    pub license_url: &'static str,
    pub attribution: &'static str,
    /// Directory under `/zim/` on Kiwix mirrors.
    directory: &'static str,
    /// Canonical article URL prefix with `{host}` for the archive's source
    /// host. Empty when the web address cannot be derived from a path.
    article_url: &'static str,
}

const CC_BY_SA_4: &str = "https://creativecommons.org/licenses/by-sa/4.0/";

pub const FAMILIES: &[Family] = &[
    Family {
        key: "wiktionary",
        label: "Wiktionary",
        category: "general",
        layout: Layout::Wiki,
        license: "CC BY-SA 4.0",
        license_url: CC_BY_SA_4,
        attribution: "Wiktionary contributors",
        directory: "wiktionary",
        article_url: "https://{host}/wiki/",
    },
    Family {
        key: "wikivoyage",
        label: "Wikivoyage",
        category: "general",
        layout: Layout::Wiki,
        license: "CC BY-SA 4.0",
        license_url: CC_BY_SA_4,
        attribution: "Wikivoyage contributors",
        directory: "wikivoyage",
        article_url: "https://{host}/wiki/",
    },
    Family {
        key: "wikibooks",
        label: "Wikibooks",
        category: "general",
        layout: Layout::Wiki,
        license: "CC BY-SA 4.0",
        license_url: CC_BY_SA_4,
        attribution: "Wikibooks contributors",
        directory: "wikibooks",
        article_url: "https://{host}/wiki/",
    },
    Family {
        key: "stack-exchange-technical",
        label: "Stack Exchange · technical",
        category: "technical",
        layout: Layout::StackExchange,
        license: "CC BY-SA",
        license_url: "https://stackoverflow.com/help/licensing",
        attribution: "Stack Exchange contributors",
        directory: "stack_exchange",
        article_url: "https://{host}/",
    },
    Family {
        key: "archwiki",
        label: "ArchWiki",
        category: "technical",
        layout: Layout::Wiki,
        license: "GFDL 1.3 or later",
        license_url: "https://www.gnu.org/copyleft/fdl.html",
        attribution: "ArchWiki contributors",
        directory: "other",
        article_url: "https://{host}/title/",
    },
    Family {
        key: "ifixit",
        label: "iFixit",
        category: "technical",
        layout: Layout::Wiki,
        license: "CC BY-NC-SA 3.0",
        license_url: "https://creativecommons.org/licenses/by-nc-sa/3.0/",
        attribution: "iFixit",
        directory: "ifixit",
        article_url: "",
    },
    Family {
        key: "wikimed",
        label: "WikiMed",
        category: "scientific",
        layout: Layout::Wiki,
        license: "CC BY-SA 4.0",
        license_url: CC_BY_SA_4,
        attribution: "Wikipedia contributors (WikiProject Medicine)",
        directory: "wikipedia",
        article_url: "https://{host}/wiki/",
    },
    Family {
        key: "wikiversity",
        label: "Wikiversity",
        category: "scientific",
        layout: Layout::Wiki,
        license: "CC BY-SA 4.0",
        license_url: CC_BY_SA_4,
        attribution: "Wikiversity contributors",
        directory: "wikiversity",
        article_url: "https://{host}/wiki/",
    },
    Family {
        key: "stack-exchange-scientific",
        label: "Stack Exchange · scientific",
        category: "scientific",
        layout: Layout::StackExchange,
        license: "CC BY-SA",
        license_url: "https://stackoverflow.com/help/licensing",
        attribution: "Stack Exchange contributors",
        directory: "stack_exchange",
        article_url: "https://{host}/",
    },
    Family {
        key: "stack-exchange-legal",
        label: "Law Stack Exchange",
        category: "legal",
        layout: Layout::StackExchange,
        license: "CC BY-SA",
        license_url: "https://stackoverflow.com/help/licensing",
        attribution: "Stack Exchange contributors",
        directory: "stack_exchange",
        article_url: "https://{host}/",
    },
    Family {
        key: "wikisource",
        label: "Wikisource",
        category: "literature",
        layout: Layout::Wiki,
        license: "CC BY-SA 4.0; hosted works carry their own terms",
        license_url: CC_BY_SA_4,
        attribution: "Wikisource contributors",
        directory: "wikisource",
        article_url: "https://{host}/wiki/",
    },
    Family {
        key: "wikiquote",
        label: "Wikiquote",
        category: "literature",
        layout: Layout::Wiki,
        license: "CC BY-SA 4.0",
        license_url: CC_BY_SA_4,
        attribution: "Wikiquote contributors",
        directory: "wikiquote",
        article_url: "https://{host}/wiki/",
    },
];

/// Roadmap categories in display order.
pub const CATEGORIES: &[(&str, &str)] = &[
    ("general", "General"),
    ("technical", "Technical"),
    ("scientific", "Scientific"),
    ("legal", "Legal"),
    ("literature", "Literature"),
];

/// Stack Exchange sites offered as "technical".
const TECHNICAL_SITES: &[&str] = &[
    "stackoverflow.com",
    "serverfault.com",
    "superuser.com",
    "askubuntu.com",
    "unix.stackexchange.com",
    "dba.stackexchange.com",
    "security.stackexchange.com",
    "softwareengineering.stackexchange.com",
    "codereview.stackexchange.com",
    "networkengineering.stackexchange.com",
    "devops.stackexchange.com",
    "electronics.stackexchange.com",
    "raspberrypi.stackexchange.com",
    "arduino.stackexchange.com",
    "tex.stackexchange.com",
    "emacs.stackexchange.com",
    "vi.stackexchange.com",
    "apple.stackexchange.com",
    "android.stackexchange.com",
    "webmasters.stackexchange.com",
    "webapps.stackexchange.com",
    "gamedev.stackexchange.com",
    "datascience.stackexchange.com",
    "ai.stackexchange.com",
    "crypto.stackexchange.com",
    "reverseengineering.stackexchange.com",
    "retrocomputing.stackexchange.com",
    "engineering.stackexchange.com",
    "robotics.stackexchange.com",
    "dsp.stackexchange.com",
    "gis.stackexchange.com",
    "opensource.stackexchange.com",
    "sqa.stackexchange.com",
    "iot.stackexchange.com",
    "langdev.stackexchange.com",
];

/// Stack Exchange sites offered as "scientific". MathOverflow is one of them.
const SCIENTIFIC_SITES: &[&str] = &[
    "mathoverflow.net",
    "math.stackexchange.com",
    "physics.stackexchange.com",
    "chemistry.stackexchange.com",
    "biology.stackexchange.com",
    "stats.stackexchange.com",
    "cs.stackexchange.com",
    "cstheory.stackexchange.com",
    "astronomy.stackexchange.com",
    "earthscience.stackexchange.com",
    "bioinformatics.stackexchange.com",
    "scicomp.stackexchange.com",
    "quantumcomputing.stackexchange.com",
    "mattermodeling.stackexchange.com",
    "medicalsciences.stackexchange.com",
    "psychology.stackexchange.com",
    "economics.stackexchange.com",
    "space.stackexchange.com",
    "hsm.stackexchange.com",
    "or.stackexchange.com",
    "proofassistants.stackexchange.com",
    "mathematica.stackexchange.com",
    "academia.stackexchange.com",
];

const LEGAL_SITES: &[&str] = &["law.stackexchange.com", "patents.stackexchange.com"];

static WIKI_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?P<project>wiktionary|wikivoyage|wikibooks|wikiversity|wikisource|wikiquote|archlinux|ifixit)_(?P<lang>[a-z0-9-]+)_all$",
    )
    .expect("wiki name")
});
static WIKIMED_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^wikipedia_(?P<lang>[a-z0-9-]+)_medicine$").expect("wikimed"));
static SITE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?P<host>[a-z0-9]+(?:\.[a-z0-9]+){1,3})_(?P<lang>[a-z0-9-]+)_all$")
        .expect("site name")
});
static SNAPSHOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}$").expect("snapshot"));

pub fn family(key: &str) -> Option<&'static Family> {
    FAMILIES.iter().find(|family| family.key == key)
}

/// Which family a catalogue name belongs to, and its language tag.
fn classify(name: &str) -> Option<(&'static Family, String, String)> {
    if let Some(captures) = WIKI_NAME.captures(name) {
        let key = match &captures["project"] {
            "archlinux" => "archwiki",
            other => other,
        };
        return Some((family(key)?, captures["lang"].to_owned(), String::new()));
    }
    if let Some(captures) = WIKIMED_NAME.captures(name) {
        return Some((
            family("wikimed")?,
            captures["lang"].to_owned(),
            String::new(),
        ));
    }
    let captures = SITE_NAME.captures(name)?;
    let host = &captures["host"];
    let key = if TECHNICAL_SITES.contains(&host) {
        "stack-exchange-technical"
    } else if SCIENTIFIC_SITES.contains(&host) {
        "stack-exchange-scientific"
    } else if LEGAL_SITES.contains(&host) {
        "stack-exchange-legal"
    } else {
        return None;
    };
    Some((family(key)?, captures["lang"].to_owned(), host.to_owned()))
}

/// Lower is better. Text-only editions are preferred; `mini` editions hold
/// only article introductions and are never offered.
fn flavour_rank(flavour: &str) -> Option<u8> {
    match flavour {
        "nopic" => Some(0),
        "" => Some(1),
        "maxi" => Some(2),
        _ => None,
    }
}

/// `<name>[_<flavour>]_<YYYY-MM>.zim`, and nothing else.
fn filename_matches(filename: &str, name: &str, flavour: &str) -> bool {
    let Some(stem) = filename.strip_suffix(".zim") else {
        return false;
    };
    let prefix = if flavour.is_empty() {
        format!("{name}_")
    } else {
        format!("{name}_{flavour}_")
    };
    stem.strip_prefix(&prefix)
        .is_some_and(|snapshot| SNAPSHOT.is_match(snapshot))
}

fn snapshot_of(filename: &str) -> String {
    filename
        .trim_end_matches(".zim")
        .rsplit('_')
        .next()
        .unwrap_or("")
        .to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CatalogEntry {
    id: String,
    family: String,
    language: String,
    language_code: String,
    site: String,
    flavour: String,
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
    sources: Vec<CatalogEntry>,
}

/// What is on disk for one installed archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledRecord {
    pub id: String,
    pub family: String,
    pub language: String,
    pub site: String,
    pub flavour: String,
    pub title: String,
    pub summary: String,
    pub article_count: u64,
    pub filename: String,
    /// `YYYY-MM-DD` from the archive's own metadata, else `YYYY-MM` from its name.
    pub snapshot: String,
    pub license: String,
    /// Host of the original site, from the archive's metadata.
    pub source_host: String,
    pub bytes: u64,
    pub sha256: String,
    pub installed_at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstalledView {
    pub bytes: u64,
    pub filename: String,
    pub snapshot: String,
    pub sha256: String,
    pub installed_at: u64,
    /// The keyword index over titles exists. Until then search matches title
    /// prefixes only.
    pub indexed: bool,
}

/// What the settings page shows for one archive.
#[derive(Debug, Clone, Serialize)]
pub struct KiwixSource {
    pub id: String,
    pub family: String,
    pub family_label: String,
    pub category: String,
    pub language: String,
    pub language_name: String,
    pub flavour: String,
    pub title: String,
    pub summary: String,
    pub article_count: u64,
    pub size_bytes: u64,
    pub filename: String,
    pub snapshot: String,
    pub license: String,
    pub license_url: String,
    pub in_catalog: bool,
    pub installed: Option<InstalledView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CategoryView {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct KiwixLibrary {
    pub categories: Vec<CategoryView>,
    pub sources: Vec<KiwixSource>,
    pub fetched_at: Option<u64>,
    pub catalog_error: Option<String>,
}

/// Work stored on a download-queue row. The URL is checked again before any
/// byte is fetched, so a rewritten job payload cannot point the downloader
/// somewhere else.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KiwixRequest {
    pub id: String,
    pub family: String,
    pub language: String,
    pub site: String,
    pub flavour: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub title: String,
    pub summary: String,
    pub article_count: u64,
}

impl KiwixRequest {
    pub fn label(&self) -> String {
        let family = family(&self.family).map_or("Kiwix", |family| family.label);
        if self.title.is_empty() || self.title == family {
            format!("{family} · {}", language_name(&self.language))
        } else {
            format!("{} · {}", self.title, language_name(&self.language))
        }
    }

    pub fn snapshot(&self) -> String {
        snapshot_of(&self.filename)
    }
}

pub fn root(data_dir: &Path) -> PathBuf {
    data_dir.join("knowledge").join("kiwix")
}

pub fn archive_path(data_dir: &Path, id: &str) -> PathBuf {
    root(data_dir).join(format!("{id}.zim"))
}

pub fn index_path(data_dir: &Path, id: &str) -> PathBuf {
    root(data_dir).join(format!("{id}.titles.sqlite"))
}

pub async fn library(
    http: &reqwest::Client,
    data_dir: &Path,
    refresh: bool,
) -> anyhow::Result<KiwixLibrary> {
    let (entries, fetched_at, catalog_error) = load_catalog(http, data_dir, refresh).await;
    let installed = installed_records(data_dir);
    let mut sources = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in &entries {
        let Some(family) = family(&entry.family) else {
            continue;
        };
        seen.insert(entry.id.clone());
        let record = installed.iter().find(|record| record.id == entry.id);
        sources.push(KiwixSource {
            id: entry.id.clone(),
            family: family.key.to_owned(),
            family_label: family.label.to_owned(),
            category: family.category.to_owned(),
            language: entry.language.clone(),
            language_name: language_name(&entry.language),
            flavour: entry.flavour.clone(),
            title: entry.title.clone(),
            summary: entry.summary.clone(),
            article_count: entry.article_count,
            size_bytes: entry.size_bytes,
            filename: entry.filename.clone(),
            snapshot: snapshot_of(&entry.filename),
            license: family.license.to_owned(),
            license_url: family.license_url.to_owned(),
            in_catalog: true,
            installed: record.map(|record| installed_view(data_dir, record)),
        });
    }
    for record in &installed {
        if seen.contains(&record.id) {
            continue;
        }
        let Some(family) = family(&record.family) else {
            continue;
        };
        sources.push(KiwixSource {
            id: record.id.clone(),
            family: family.key.to_owned(),
            family_label: family.label.to_owned(),
            category: family.category.to_owned(),
            language: record.language.clone(),
            language_name: language_name(&record.language),
            flavour: record.flavour.clone(),
            title: record.title.clone(),
            summary: record.summary.clone(),
            article_count: record.article_count,
            size_bytes: record.bytes,
            filename: record.filename.clone(),
            snapshot: record.snapshot.clone(),
            license: license_of(record, family),
            license_url: family.license_url.to_owned(),
            in_catalog: false,
            installed: Some(installed_view(data_dir, record)),
        });
    }
    sources.sort_by(|left, right| {
        family_rank(&left.family)
            .cmp(&family_rank(&right.family))
            .then(language_rank(&left.language).cmp(&language_rank(&right.language)))
            .then(left.language_name.cmp(&right.language_name))
            .then(left.title.cmp(&right.title))
            .then(left.id.cmp(&right.id))
    });
    Ok(KiwixLibrary {
        categories: CATEGORIES
            .iter()
            .map(|(key, label)| CategoryView {
                key: (*key).to_owned(),
                label: (*label).to_owned(),
            })
            .collect(),
        sources,
        fetched_at,
        catalog_error,
    })
}

fn family_rank(key: &str) -> usize {
    FAMILIES
        .iter()
        .position(|family| family.key == key)
        .unwrap_or(usize::MAX)
}

fn language_rank(language: &str) -> u8 {
    match language {
        "en" => 0,
        "en-simple" => 1,
        "mul" => 2,
        _ => 3,
    }
}

pub fn license_of(record: &InstalledRecord, family: &Family) -> String {
    if record.license.is_empty() {
        family.license.to_owned()
    } else {
        record.license.clone()
    }
}

fn installed_view(data_dir: &Path, record: &InstalledRecord) -> InstalledView {
    InstalledView {
        bytes: record.bytes,
        filename: record.filename.clone(),
        snapshot: record.snapshot.clone(),
        sha256: record.sha256.clone(),
        installed_at: record.installed_at,
        indexed: index_path(data_dir, &record.id).is_file(),
    }
}

/// Resolve one catalogue id to a checksummed mirror URL. Fails closed when the
/// id is not a roadmap source in the current catalogue.
pub async fn resolve_install(
    http: &reqwest::Client,
    data_dir: &Path,
    id: &str,
) -> anyhow::Result<KiwixRequest> {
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
                    .unwrap_or_else(|| "Kiwix catalogue is unavailable".to_owned())
            );
        }
    }
    let Some(entry) = entries.into_iter().find(|entry| entry.id == id) else {
        bail!("`{id}` is not one of the Kiwix archives Brazier manages");
    };
    let family = family(&entry.family).context("unknown Kiwix family")?;
    let metalink = fetch_text(http, &entry.metalink_url).await?;
    let file = parse_metalink_file(&metalink, &entry.filename).context("read Kiwix metalink")?;
    let url = file
        .urls
        .iter()
        .filter(|url| validate_archive_url(url, family, &entry.filename).is_ok())
        .min_by_key(|url| mirror_rank(url))
        .cloned()
        .unwrap_or_else(|| {
            format!(
                "https://download.kiwix.org/zim/{}/{}",
                family.directory, entry.filename
            )
        });
    validate_archive_url(&url, family, &entry.filename)?;
    if file.size_bytes == 0 || file.size_bytes > MAX_ARCHIVE_BYTES {
        bail!("Kiwix archive size is missing or larger than the managed limit");
    }
    Ok(KiwixRequest {
        id: entry.id,
        family: entry.family,
        language: entry.language,
        site: entry.site,
        flavour: entry.flavour,
        filename: entry.filename,
        url,
        sha256: file.sha256,
        size_bytes: file.size_bytes,
        title: entry.title,
        summary: entry.summary,
        article_count: entry.article_count,
    })
}

pub async fn download_archive(
    http: &reqwest::Client,
    data_dir: &Path,
    db: &Database,
    request: &KiwixRequest,
    job_id: &str,
    cancel: &Arc<StopFlag>,
) -> anyhow::Result<()> {
    validate_id(&request.id)?;
    let (family, _, _) =
        classify(&request.id).with_context(|| format!("`{}` is not managed", request.id))?;
    if family.key != request.family
        || !filename_matches(&request.filename, &request.id, &request.flavour)
        || flavour_rank(&request.flavour).is_none()
    {
        bail!("archive filename does not match {}", request.id);
    }
    validate_archive_url(&request.url, family, &request.filename)?;
    let directory = root(data_dir);
    tokio::fs::create_dir_all(&directory)
        .await
        .context("create Kiwix directory")?;
    // Fetch and index beside the installed snapshot, which stays readable
    // until its replacement is complete.
    let destination = directory.join(format!("{}.incoming.zim", request.id));
    let incoming_index = directory.join(format!("{}.incoming.titles.sqlite", request.id));
    let _ = db.start_download_job(job_id).await;
    let bytes = crate::download::download_external_file(
        http,
        data_dir,
        "kiwix",
        &request.filename,
        &request.url,
        &destination,
        Some(request.size_bytes),
        Some(&request.sha256),
        Some((db.clone(), job_id.to_owned())),
        Some(Arc::clone(cancel)),
    )
    .await?;

    let _ = db
        .update_download_job_message(job_id, "Indexing titles")
        .await;
    let index = incoming_index.clone();
    let layout = family.layout;
    let archive = destination.clone();
    let metadata = tokio::task::spawn_blocking(move || -> anyhow::Result<ArchiveMetadata> {
        let zim = Zim::open(&archive)?;
        let metadata = ArchiveMetadata::read(&zim);
        super::zim_provider::build_index(&zim, &index, layout)?;
        Ok(metadata)
    })
    .await
    .context("index task failed")?;
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(error) => {
            let _ = tokio::fs::remove_file(&incoming_index).await;
            return Err(error);
        }
    };
    // A stop requested while indexing must not install anything. A pause
    // keeps the verified download so resuming does not fetch it again.
    if let Some(reason) = cancel.reason() {
        let _ = tokio::fs::remove_file(&incoming_index).await;
        if reason == StopReason::Cancel {
            let _ = tokio::fs::remove_file(&destination).await;
        }
        bail!("the download was stopped before it was installed");
    }
    tokio::fs::rename(&destination, archive_path(data_dir, &request.id))
        .await
        .context("install Kiwix archive")?;
    tokio::fs::rename(&incoming_index, index_path(data_dir, &request.id))
        .await
        .context("install title index")?;

    let record = InstalledRecord {
        id: request.id.clone(),
        family: request.family.clone(),
        language: request.language.clone(),
        site: request.site.clone(),
        flavour: request.flavour.clone(),
        title: request.title.clone(),
        summary: request.summary.clone(),
        article_count: request.article_count,
        filename: request.filename.clone(),
        snapshot: metadata.date.unwrap_or_else(|| request.snapshot()),
        license: metadata.license.unwrap_or_default(),
        source_host: metadata.source.unwrap_or_else(|| request.site.clone()),
        bytes,
        sha256: request.sha256.clone(),
        installed_at: unix_now(),
    };
    write_json(&directory.join(format!("{}.json", request.id)), &record).await?;
    db.complete_download_job(job_id, &request.sha256, bytes)
        .await?;
    Ok(())
}

struct ArchiveMetadata {
    date: Option<String>,
    license: Option<String>,
    source: Option<String>,
}

impl ArchiveMetadata {
    fn read(zim: &Zim) -> Self {
        Self {
            date: zim.metadata("Date").filter(|date| {
                date.len() <= 10 && date.starts_with(|ch: char| ch.is_ascii_digit())
            }),
            license: zim.metadata("License").filter(|text| text.len() <= 80),
            source: zim.metadata("Source").and_then(|source| host_of(&source)),
        }
    }
}

/// Host from a `Source` value, which is either a bare host or a URL.
fn host_of(source: &str) -> Option<String> {
    let trimmed = source.trim();
    let host = match reqwest::Url::parse(trimmed) {
        Ok(url) => url.host_str()?.to_owned(),
        Err(_) => trimmed.trim_matches('/').to_owned(),
    };
    let valid = !host.is_empty()
        && host.contains('.')
        && host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '.' || ch == '-');
    valid.then_some(host)
}

pub async fn remove(data_dir: &Path, id: &str) -> anyhow::Result<()> {
    validate_id(id)?;
    let directory = root(data_dir);
    let files = [
        archive_path(data_dir, id),
        directory.join(format!("{id}.json")),
    ];
    if !files.iter().any(|path| path.is_file()) {
        bail!("Kiwix archive `{id}` is not installed");
    }
    let leftovers = [
        index_path(data_dir, id),
        directory.join(format!("{id}.incoming.zim")),
        directory.join(format!("{id}.incoming.titles.sqlite")),
    ];
    for path in files.iter().chain(&leftovers) {
        if path.is_file() {
            tokio::fs::remove_file(path)
                .await
                .with_context(|| format!("remove {}", path.display()))?;
        }
    }
    Ok(())
}

pub fn installed_records(data_dir: &Path) -> Vec<InstalledRecord> {
    let directory = root(data_dir);
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(id) = name.strip_suffix(".json") else {
            continue;
        };
        if classify(id).is_none() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<InstalledRecord>(&bytes) else {
            continue;
        };
        if record.id != id || !archive_path(data_dir, id).is_file() {
            continue;
        }
        records.push(record);
    }
    records.sort_by(|left, right| {
        family_rank(&left.family)
            .cmp(&family_rank(&right.family))
            .then(left.id.cmp(&right.id))
    });
    records
}

/// Web address of one document, when the family's layout allows deriving it.
pub fn article_url(record: &InstalledRecord, document: &str) -> String {
    let Some(family) = family(&record.family) else {
        return String::new();
    };
    if family.article_url.is_empty() || record.source_host.is_empty() {
        return String::new();
    }
    let encoded = document.replace(' ', "_").replace('?', "%3F");
    format!(
        "{}{encoded}",
        family.article_url.replace("{host}", &record.source_host)
    )
}

pub fn homepage(record: &InstalledRecord) -> String {
    if record.source_host.is_empty() {
        String::new()
    } else {
        format!("https://{}", record.source_host)
    }
}

async fn load_catalog(
    http: &reqwest::Client,
    data_dir: &Path,
    refresh: bool,
) -> (Vec<CatalogEntry>, Option<u64>, Option<String>) {
    let cache_path = root(data_dir).join("catalog.json");
    let cached: Option<CatalogCache> = match tokio::fs::read(&cache_path).await {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(_) => None,
    };
    let fresh = cached
        .as_ref()
        .is_some_and(|cache| unix_now().saturating_sub(cache.fetched_at) < CATALOG_TTL.as_secs());
    if !refresh && fresh {
        let cache = cached.unwrap();
        return (cache.sources, Some(cache.fetched_at), None);
    }
    let fetched = match fetch_text(http, CATALOG_URL).await {
        Ok(body) => parse_catalog(&body).and_then(|sources| {
            if sources.is_empty() {
                bail!("Kiwix catalogue did not list any managed archives")
            }
            Ok(sources)
        }),
        Err(error) => Err(error),
    };
    match fetched {
        Ok(sources) => {
            let cache = CatalogCache {
                fetched_at: unix_now(),
                sources: sources.clone(),
            };
            let written = async {
                tokio::fs::create_dir_all(root(data_dir)).await?;
                write_json(&cache_path, &cache).await
            }
            .await;
            if let Err(error) = written {
                tracing::warn!(%error, "could not cache Kiwix catalogue");
            }
            (sources, Some(cache.fetched_at), None)
        }
        Err(error) => match cached {
            Some(cache) => (
                cache.sources,
                Some(cache.fetched_at),
                Some(error.to_string()),
            ),
            None => (Vec::new(), None, Some(error.to_string())),
        },
    }
}

#[derive(Default)]
struct EntryDraft {
    title: String,
    summary: String,
    language_code: String,
    name: String,
    flavour: String,
    article_count: String,
    metalink_url: String,
    size_bytes: u64,
}

fn parse_catalog(xml: &str) -> anyhow::Result<Vec<CatalogEntry>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_entry = false;
    let mut in_person = false;
    let mut field = String::new();
    let mut draft = EntryDraft::default();
    let mut best: Vec<CatalogEntry> = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(event)) => {
                let name = local_name(event.name());
                if name == "entry" {
                    in_entry = true;
                    draft = EntryDraft::default();
                }
                if in_entry && name == "link" {
                    capture_link(&event, &mut draft);
                }
                // `<author>` and `<publisher>` carry a `<name>` of their own.
                if matches!(name.as_str(), "author" | "publisher") {
                    in_person = true;
                }
                field = name;
            }
            Ok(Event::Empty(event)) => {
                if in_entry && local_name(event.name()) == "link" {
                    capture_link(&event, &mut draft);
                }
            }
            Ok(Event::Text(event)) => {
                if in_entry && !in_person {
                    let text = event.unescape().context("decode catalogue text")?;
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
                    if let Some(entry) = finish_entry(std::mem::take(&mut draft)) {
                        keep_best(&mut best, entry);
                    }
                    in_entry = false;
                }
                field.clear();
            }
            Ok(Event::Eof) => break,
            Err(error) => bail!("Kiwix catalogue XML is invalid: {error}"),
            _ => {}
        }
        buf.clear();
    }
    Ok(best)
}

/// One archive per id: the preferred flavour.
fn keep_best(best: &mut Vec<CatalogEntry>, entry: CatalogEntry) {
    match best.iter_mut().find(|existing| existing.id == entry.id) {
        Some(existing) => {
            if flavour_rank(&entry.flavour) < flavour_rank(&existing.flavour) {
                *existing = entry;
            }
        }
        None => best.push(entry),
    }
}

fn capture_link(event: &quick_xml::events::BytesStart<'_>, draft: &mut EntryDraft) {
    let Some(href) = attribute_value(event, "href") else {
        return;
    };
    if !href.ends_with(".zim.meta4") {
        return;
    }
    draft.size_bytes = attribute_value(event, "length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
    draft.metalink_url = href;
}

fn finish_entry(draft: EntryDraft) -> Option<CatalogEntry> {
    flavour_rank(&draft.flavour)?;
    let (family, language, site) = classify(&draft.name)?;
    let filename = draft
        .metalink_url
        .rsplit('/')
        .next()?
        .strip_suffix(".meta4")?
        .to_owned();
    if !filename_matches(&filename, &draft.name, &draft.flavour)
        || !allowed_metalink_url(&draft.metalink_url, family, &filename)
    {
        return None;
    }
    Some(CatalogEntry {
        id: draft.name,
        family: family.key.to_owned(),
        language,
        language_code: draft.language_code,
        site,
        flavour: draft.flavour,
        title: draft.title,
        summary: draft.summary,
        article_count: draft.article_count.parse().unwrap_or(0),
        size_bytes: draft.size_bytes,
        filename,
        metalink_url: draft.metalink_url,
    })
}

fn allowed_metalink_url(url: &str, family: &Family, filename: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https"
        && METALINK_HOSTS.contains(&parsed.host_str().unwrap_or(""))
        && parsed.path() == format!("/zim/{}/{filename}.meta4", family.directory)
}

fn validate_archive_url(url: &str, family: &Family, filename: &str) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(url).context("Kiwix URL is invalid")?;
    if parsed.scheme() != "https" {
        bail!("Kiwix archives are only downloaded over https");
    }
    let host = parsed.host_str().unwrap_or("");
    if !MIRROR_HOSTS.contains(&host) {
        bail!("`{host}` is not a managed Kiwix mirror");
    }
    let directory = family.directory;
    let allowed = [
        format!("/zim/{directory}/{filename}"),
        format!("/kiwix/zim/{directory}/{filename}"),
        format!("/pub/kiwix/zim/{directory}/{filename}"),
    ];
    if !allowed.iter().any(|path| parsed.path() == path) {
        bail!("Kiwix URL path is not the managed archive");
    }
    Ok(())
}

pub fn validate_id(id: &str) -> anyhow::Result<()> {
    if id.len() <= 120 && classify(id).is_some() {
        Ok(())
    } else {
        bail!("`{id}` is not a Kiwix archive Brazier manages")
    }
}

#[cfg(test)]
pub(crate) fn install_fixture(
    data_dir: &Path,
    id: &str,
    write: impl FnOnce(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<InstalledRecord> {
    let (family, language, site) = classify(id).context("fixture id")?;
    std::fs::create_dir_all(root(data_dir))?;
    let archive = archive_path(data_dir, id);
    write(&archive)?;
    let record = InstalledRecord {
        id: id.to_owned(),
        family: family.key.to_owned(),
        language,
        site: site.clone(),
        flavour: "nopic".to_owned(),
        title: family.label.to_owned(),
        summary: String::new(),
        article_count: 3,
        filename: format!("{id}_nopic_2026-10.zim"),
        snapshot: "2026-10-21".to_owned(),
        license: String::new(),
        source_host: if site.is_empty() {
            "wiki.example.org".to_owned()
        } else {
            site
        },
        bytes: std::fs::metadata(&archive)?.len(),
        sha256: "0".repeat(64),
        installed_at: 1,
    };
    std::fs::write(
        root(data_dir).join(format!("{id}.json")),
        serde_json::to_vec(&record)?,
    )?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, flavour: &str, directory: &str, file: &str, size: u64) -> String {
        format!(
            r#"<entry><title>T {name}</title><name>{name}</name><author><name>Someone</name></author>
               <publisher><name>openZIM</name></publisher><flavour>{flavour}</flavour>
            <language>eng</language><summary>S</summary><articleCount>10</articleCount>
            <link rel="http://opds-spec.org/acquisition/open-access" type="application/x-zim"
              href="https://lb.download.kiwix.org/zim/{directory}/{file}.meta4" length="{size}"/></entry>"#
        )
    }

    fn catalog() -> String {
        let entries = [
            entry(
                "wiktionary_en_all",
                "maxi",
                "wiktionary",
                "wiktionary_en_all_maxi_2026-11.zim",
                9,
            ),
            entry(
                "wiktionary_en_all",
                "nopic",
                "wiktionary",
                "wiktionary_en_all_nopic_2026-11.zim",
                5,
            ),
            entry(
                "wikipedia_en_medicine",
                "mini",
                "wikipedia",
                "wikipedia_en_medicine_mini_2026-10.zim",
                1,
            ),
            entry(
                "wikipedia_en_medicine",
                "nopic",
                "wikipedia",
                "wikipedia_en_medicine_nopic_2026-10.zim",
                2,
            ),
            entry(
                "wikipedia_en_all",
                "nopic",
                "wikipedia",
                "wikipedia_en_all_nopic_2026-10.zim",
                2,
            ),
            entry(
                "archlinux_en_all",
                "maxi",
                "other",
                "archlinux_en_all_maxi_2026-10.zim",
                3,
            ),
            entry(
                "ifixit_en_all",
                "",
                "ifixit",
                "ifixit_en_all_2025-12.zim",
                4,
            ),
            entry(
                "law.stackexchange.com_en_all",
                "",
                "stack_exchange",
                "law.stackexchange.com_en_all_2026-10.zim",
                6,
            ),
            entry(
                "mathoverflow.net_en_all",
                "",
                "stack_exchange",
                "mathoverflow.net_en_all_2026-08.zim",
                7,
            ),
            entry(
                "stackoverflow.com_en_all",
                "",
                "stack_exchange",
                "stackoverflow.com_en_all_2026-07.zim",
                8,
            ),
            entry(
                "cooking.stackexchange.com_en_all",
                "",
                "stack_exchange",
                "cooking.stackexchange.com_en_all_2026-07.zim",
                8,
            ),
            entry(
                "wikivoyage_en_europe",
                "nopic",
                "wikivoyage",
                "wikivoyage_en_europe_nopic_2026-07.zim",
                8,
            ),
            // A catalogue entry pointing its metalink somewhere else is ignored.
            entry(
                "wikiquote_en_all",
                "nopic",
                "wikipedia",
                "wikiquote_en_all_nopic_2026-07.zim",
                8,
            ),
            entry(
                "wikisource_en_all",
                "nopic",
                "wikisource",
                "wikisource_en_all_nopic_2026-07.zim.exe",
                8,
            ),
        ];
        format!("<feed>{}</feed>", entries.join("\n"))
    }

    #[test]
    fn catalogue_keeps_roadmap_sources_and_prefers_text_only() {
        let sources = parse_catalog(&catalog()).unwrap();
        let ids: Vec<(&str, &str, &str)> = sources
            .iter()
            .map(|source| {
                (
                    source.id.as_str(),
                    source.family.as_str(),
                    source.flavour.as_str(),
                )
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                ("wiktionary_en_all", "wiktionary", "nopic"),
                ("wikipedia_en_medicine", "wikimed", "nopic"),
                ("archlinux_en_all", "archwiki", "maxi"),
                ("ifixit_en_all", "ifixit", ""),
                ("law.stackexchange.com_en_all", "stack-exchange-legal", ""),
                ("mathoverflow.net_en_all", "stack-exchange-scientific", ""),
                ("stackoverflow.com_en_all", "stack-exchange-technical", ""),
            ]
        );
        assert_eq!(sources[0].size_bytes, 5);
        assert_eq!(sources[4].site, "law.stackexchange.com");
        assert_eq!(snapshot_of(&sources[3].filename), "2025-12");
    }

    #[test]
    fn every_roadmap_category_has_a_family() {
        for (category, _) in CATEGORIES {
            assert!(FAMILIES.iter().any(|family| family.category == *category));
        }
        for family in FAMILIES {
            assert!(CATEGORIES.iter().any(|(key, _)| *key == family.category));
        }
    }

    #[test]
    fn downloads_only_come_from_the_family_directory_on_a_managed_mirror() {
        let law = family("stack-exchange-legal").unwrap();
        let file = "law.stackexchange.com_en_all_2026-10.zim";
        for good in [
            "https://download.kiwix.org/zim/stack_exchange/law.stackexchange.com_en_all_2026-10.zim",
            "https://ftp.nluug.nl/pub/kiwix/zim/stack_exchange/law.stackexchange.com_en_all_2026-10.zim",
            "https://mirrors.dotsrc.org/kiwix/zim/stack_exchange/law.stackexchange.com_en_all_2026-10.zim",
        ] {
            validate_archive_url(good, law, file).unwrap();
        }
        for bad in [
            "http://download.kiwix.org/zim/stack_exchange/law.stackexchange.com_en_all_2026-10.zim",
            "https://evil.example/zim/stack_exchange/law.stackexchange.com_en_all_2026-10.zim",
            "https://download.kiwix.org/zim/wikipedia/law.stackexchange.com_en_all_2026-10.zim",
            "https://download.kiwix.org/zim/stack_exchange/../other/law.stackexchange.com_en_all_2026-10.zim",
            "https://download.kiwix.org/zim/stack_exchange/other.zim",
        ] {
            assert!(validate_archive_url(bad, law, file).is_err(), "{bad}");
        }
        assert!(validate_id("../etc/passwd").is_err());
        assert!(validate_id("wikipedia_en_all").is_err());
        assert!(validate_id("cooking.stackexchange.com_en_all").is_err());
        assert!(validate_id("es.stackoverflow.com_mul_all").is_err());
        assert!(filename_matches(
            "ifixit_en_all_2025-12.zim",
            "ifixit_en_all",
            ""
        ));
        assert!(!filename_matches(
            "ifixit_en_all_x_2025-12.zim",
            "ifixit_en_all",
            ""
        ));
    }

    #[test]
    fn source_host_comes_from_a_bare_host_or_a_url() {
        assert_eq!(
            host_of("wiki.archlinux.org").as_deref(),
            Some("wiki.archlinux.org")
        );
        assert_eq!(
            host_of("https://www.ifixit.com/").as_deref(),
            Some("www.ifixit.com")
        );
        assert_eq!(host_of("not a host"), None);
    }
}
