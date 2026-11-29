//! A ZIM archive behind the common provider interface.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use brazier_knowledge::{
    Capabilities, Document, KnowledgeProvider, SearchHit, SourceInfo, title_index,
};

use super::kiwix::{self, Layout};
use super::render;
use crate::zim::{Article, Zim};

/// Archives whose title index is being built right now.
static BUILDING: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub struct ZimProvider {
    info: SourceInfo,
    archive: PathBuf,
    index: PathBuf,
    layout: Layout,
    /// Derives a document's web address from its path.
    url: Box<dyn Fn(&str) -> String + Send + Sync>,
}

impl ZimProvider {
    pub fn kiwix(data_dir: &Path, record: &kiwix::InstalledRecord) -> Option<Self> {
        let family = kiwix::family(&record.family)?;
        let url_record = record.clone();
        Some(Self {
            info: SourceInfo {
                id: record.id.clone(),
                title: if record.title.is_empty() {
                    family.label.to_owned()
                } else {
                    record.title.clone()
                },
                summary: record.summary.clone(),
                backend: "kiwix".to_owned(),
                category: family.category.to_owned(),
                language: record.language.clone(),
                snapshot: record.snapshot.clone(),
                license: kiwix::license_of(record, family),
                license_url: family.license_url.to_owned(),
                attribution: family.attribution.to_owned(),
                homepage: kiwix::homepage(record),
                documents: record.article_count,
                capabilities: Capabilities {
                    search: true,
                    documents: true,
                    ..Capabilities::default()
                },
            },
            archive: kiwix::archive_path(data_dir, &record.id),
            index: kiwix::index_path(data_dir, &record.id),
            layout: family.layout,
            url: Box::new(move |document| kiwix::article_url(&url_record, document)),
        })
    }

    /// An archive installed by the Wikipedia section.
    pub fn wikipedia(data_dir: &Path, source: &crate::wikipedia::InstalledSource) -> Self {
        let root = crate::wikipedia::root(data_dir);
        let host = format!("{}.wikipedia.org", wiki_subdomain(&source.language));
        Self {
            info: SourceInfo {
                id: source.id.clone(),
                title: format!(
                    "Wikipedia · {} · {}",
                    source.language_name,
                    source.variant_label.to_lowercase()
                ),
                summary: source.summary.clone(),
                backend: "kiwix".to_owned(),
                category: "general".to_owned(),
                language: source.language.clone(),
                snapshot: source.snapshot.clone(),
                license: "CC BY-SA 4.0".to_owned(),
                license_url: "https://creativecommons.org/licenses/by-sa/4.0/".to_owned(),
                attribution: "Wikipedia contributors".to_owned(),
                homepage: format!("https://{host}"),
                documents: source.article_count,
                capabilities: Capabilities {
                    search: true,
                    documents: true,
                    ..Capabilities::default()
                },
            },
            archive: root.join(format!("{}.zim", source.id)),
            index: root.join(format!("{}.titles.sqlite", source.id)),
            layout: Layout::Wiki,
            url: Box::new(move |document| {
                format!("https://{host}/wiki/{}", document.replace(' ', "_"))
            }),
        }
    }

    /// An index older than its archive describes a replaced snapshot.
    fn index_is_current(&self) -> bool {
        let modified = |path: &Path| std::fs::metadata(path).and_then(|file| file.modified());
        title_index::is_current(&self.index)
            && match (modified(&self.index), modified(&self.archive)) {
                (Ok(index), Ok(archive)) => index >= archive,
                _ => true,
            }
    }

    fn open(&self) -> anyhow::Result<Zim> {
        Zim::open(&self.archive)
    }

    /// Start building the keyword index unless one exists or is under way.
    fn index_in_background(&self) {
        if self.index_is_current() {
            return;
        }
        let Ok(mut building) = BUILDING.lock() else {
            return;
        };
        if !building.insert(self.index.clone()) {
            return;
        }
        drop(building);
        let archive = self.archive.clone();
        let index = self.index.clone();
        let layout = self.layout;
        std::thread::spawn(move || {
            let result = Zim::open(&archive).and_then(|zim| build_index(&zim, &index, layout));
            if let Err(error) = result {
                tracing::warn!(%error, archive = %archive.display(), "could not index titles");
            }
            if let Ok(mut building) = BUILDING.lock() {
                building.remove(&index);
            }
        });
    }

    fn find(&self, zim: &Zim, document: &str) -> anyhow::Result<Option<Article>> {
        let trimmed = document.trim().trim_start_matches('/');
        let mut candidates = vec![trimmed.to_owned()];
        if self.layout == Layout::Wiki {
            let underscored = trimmed.replace(' ', "_");
            for candidate in [underscored.clone(), capitalize_first(&underscored)] {
                if !candidates.contains(&candidate) {
                    candidates.push(candidate);
                }
            }
        }
        for candidate in &candidates {
            for namespace in ['C', 'A'] {
                if let Some(article) = zim.find_url(namespace, candidate)? {
                    return Ok(Some(article));
                }
            }
        }
        // A title rather than a path: exact title matches only.
        for query in [trimmed.to_owned(), capitalize_first(trimmed)] {
            for namespace in ['C', 'A'] {
                if let Some(article) = zim
                    .title_prefix(namespace, &query, 4)?
                    .into_iter()
                    .find(|article| article.title == query && self.is_document(article))
                {
                    return Ok(Some(article));
                }
            }
        }
        Ok(None)
    }

    fn is_document(&self, article: &Article) -> bool {
        is_document(article, self.layout)
    }

    fn prefix_search(&self, zim: &Zim, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits: Vec<SearchHit> = Vec::new();
        for variant in [query.to_owned(), capitalize_first(query)] {
            for namespace in ['C', 'A'] {
                let Ok(found) = zim.title_prefix(namespace, &variant, limit * 3) else {
                    continue;
                };
                for article in found {
                    if hits.len() >= limit {
                        return hits;
                    }
                    if !self.is_document(&article)
                        || hits.iter().any(|hit| hit.document == article.path)
                    {
                        continue;
                    }
                    hits.push(SearchHit {
                        source: self.info.id.clone(),
                        exact: article.title.eq_ignore_ascii_case(query),
                        document: article.path,
                        title: article.title,
                        snippet: String::new(),
                    });
                }
            }
        }
        hits
    }
}

impl KnowledgeProvider for ZimProvider {
    fn info(&self) -> &SourceInfo {
        &self.info
    }

    fn search(&self, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>> {
        let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
        if query.is_empty() {
            return Ok(Vec::new());
        }
        if self.index_is_current() {
            return Ok(title_index::search(&self.index, &query, limit)?
                .into_iter()
                .map(|hit| SearchHit {
                    source: self.info.id.clone(),
                    document: hit.key,
                    title: hit.title,
                    snippet: String::new(),
                    exact: hit.exact,
                })
                .collect());
        }
        // No keyword index yet: answer from the archive's own title order and
        // build the index for next time.
        self.index_in_background();
        let zim = self.open()?;
        Ok(self.prefix_search(&zim, &query, limit))
    }

    fn read(&self, document: &str) -> anyhow::Result<Option<Document>> {
        let zim = self.open()?;
        let Some(article) = self.find(&zim, document)? else {
            return Ok(None);
        };
        let (resolved, bytes) = zim.read(&article)?;
        let rendered = render::render(&bytes, &resolved.mime, &resolved.path);
        Ok(Some(Document {
            url: (self.url)(&resolved.path),
            document: resolved.path,
            title: resolved.title,
            text: rendered.text,
            links: rendered.links,
        }))
    }
}

/// Whether a directory entry is something a reader would open.
fn is_document(article: &Article, layout: Layout) -> bool {
    if article.namespace != 'C' && article.namespace != 'A' {
        return false;
    }
    match layout {
        Layout::Wiki => article.is_redirect() || article.mime.starts_with("text/html"),
        Layout::StackExchange => {
            !article.is_redirect()
                && article.mime.starts_with("text/html")
                && is_question_path(&article.path)
        }
    }
}

/// `questions/<digits>/<slug>`: one question with its answers.
fn is_question_path(path: &str) -> bool {
    let mut parts = path.splitn(3, '/');
    parts.next() == Some("questions")
        && parts
            .next()
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        && parts.next().is_some_and(|slug| !slug.is_empty())
}

/// Write the keyword index over every document title in `zim`.
pub fn build_index(zim: &Zim, index: &Path, layout: Layout) -> anyhow::Result<()> {
    let entries = (0..zim.entry_count()).filter_map(|position| match zim.entry_at(position) {
        Ok(article) if is_document(&article, layout) => Some(Ok((article.title, article.path))),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    });
    title_index::build(index, entries)?;
    Ok(())
}

fn wiki_subdomain(language: &str) -> &str {
    match language {
        "en-simple" => "simple",
        other => other,
    }
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let upper: String = first.to_uppercase().collect();
    format!("{upper}{}", chars.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_question_pages_count_in_a_stack_exchange_dump() {
        assert!(is_question_path("questions/30579/is-it-legal"));
        assert!(!is_question_path("questions/30579"));
        assert!(!is_question_path("questions/tagged/business"));
        assert!(!is_question_path("users/1/someone"));
    }
}
