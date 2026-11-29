//! Keyword index over document titles.
//!
//! A ZIM archive can only be binary-searched by exact title prefix. This index
//! lets "pacman mirror" find "Pacman/Tips and tricks" without loading the
//! archive's own Xapian index. It is an SQLite FTS5 table built once after
//! install, next to the archive.

use std::path::{Path, PathBuf};

use anyhow::Context;
use rusqlite::{Connection, OpenFlags, params};

const VERSION: &str = "1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleHit {
    pub key: String,
    pub title: String,
    pub exact: bool,
}

/// Build the index at `path` from `(title, key)` pairs. The file appears only
/// when the build finished, so a half-written index is never opened.
pub fn build<I>(path: &Path, entries: I) -> anyhow::Result<u64>
where
    I: IntoIterator<Item = anyhow::Result<(String, String)>>,
{
    let temporary = temporary_path(path);
    let _ = std::fs::remove_file(&temporary);
    let count = write(&temporary, entries).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?;
    std::fs::rename(&temporary, path).context("commit title index")?;
    Ok(count)
}

fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".building");
    path.with_file_name(name)
}

fn write<I>(path: &Path, entries: I) -> anyhow::Result<u64>
where
    I: IntoIterator<Item = anyhow::Result<(String, String)>>,
{
    let mut connection = Connection::open(path).context("create title index")?;
    connection.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE VIRTUAL TABLE titles USING fts5(
             title, key UNINDEXED, tokenize = 'unicode61 remove_diacritics 2', detail = none
         );",
    )?;
    let transaction = connection.transaction()?;
    let mut count = 0u64;
    {
        let mut insert = transaction.prepare("INSERT INTO titles (title, key) VALUES (?1, ?2)")?;
        for entry in entries {
            let (title, key) = entry?;
            insert.execute(params![title, key])?;
            count += 1;
        }
    }
    transaction.execute(
        "INSERT INTO meta (key, value) VALUES ('version', ?1), ('entries', ?2)",
        params![VERSION, count.to_string()],
    )?;
    transaction.commit()?;
    Ok(count)
}

/// True when `path` holds an index this build can read.
pub fn is_current(path: &Path) -> bool {
    let Ok(connection) = open(path) else {
        return false;
    };
    connection
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
            row.get::<_, String>(0)
        })
        .is_ok_and(|version| version == VERSION)
}

fn open(path: &Path) -> anyhow::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open {}", path.display()))
}

/// Titles containing every word of `query`, best match first. When no title
/// holds all the words, titles holding any of them are returned instead.
pub fn search(path: &Path, query: &str, limit: usize) -> anyhow::Result<Vec<TitleHit>> {
    let words = words(query);
    if words.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let connection = open(path)?;
    let wanted = normalise(query);
    let mut hits = run(&connection, &words.join(" AND "), limit, &wanted)?;
    if hits.is_empty() && words.len() > 1 {
        hits = run(&connection, &words.join(" OR "), limit, &wanted)?;
    }
    Ok(hits)
}

fn run(
    connection: &Connection,
    expression: &str,
    limit: usize,
    wanted: &str,
) -> anyhow::Result<Vec<TitleHit>> {
    let mut statement = connection.prepare(
        "SELECT title, key FROM titles WHERE titles MATCH ?1
         ORDER BY bm25(titles), length(title), title LIMIT ?2",
    )?;
    // Over-fetch so an exact title buried under shorter partial matches still
    // makes it to the front.
    let rows = statement.query_map(params![expression, (limit * 4).max(40) as i64], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut hits = Vec::new();
    for row in rows {
        let (title, key) = row?;
        if hits.iter().any(|hit: &TitleHit| hit.key == key) {
            continue;
        }
        let exact = normalise(&title) == wanted;
        hits.push(TitleHit { key, title, exact });
    }
    hits.sort_by_key(|hit| !hit.exact);
    hits.truncate(limit);
    Ok(hits)
}

/// FTS5 terms for a free-text query. Each word is quoted, so nothing the model
/// types is read as FTS5 syntax.
pub fn words(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let term = format!("\"{}\"", word.to_lowercase());
        if !out.contains(&term) {
            out.push(term);
        }
        if out.len() == 12 {
            break;
        }
    }
    out
}

fn normalise(text: &str) -> String {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(titles: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("titles.sqlite");
        let count = build(
            &path,
            titles
                .iter()
                .map(|title| Ok(((*title).to_owned(), title.replace(' ', "_")))),
        )
        .unwrap();
        assert_eq!(count, titles.len() as u64);
        (dir, path)
    }

    #[test]
    fn finds_titles_by_any_word_order_and_ranks_exact_first() {
        let (_dir, path) = index(&[
            "Pacman",
            "Pacman/Tips and tricks",
            "Mirrors",
            "Pacman mirror list",
            "Café culture",
        ]);
        assert!(is_current(&path));
        let hits = search(&path, "mirror pacman", 5).unwrap();
        assert_eq!(hits[0].title, "Pacman mirror list");
        let hits = search(&path, "pacman", 5).unwrap();
        assert_eq!(hits[0].title, "Pacman");
        assert!(hits[0].exact);
        assert_eq!(hits.len(), 3);
        let hits = search(&path, "cafe", 5).unwrap();
        assert_eq!(hits[0].key, "Café_culture");
    }

    #[test]
    fn falls_back_to_any_word_and_ignores_fts_syntax() {
        let (_dir, path) = index(&["Quantum mechanics", "Classical mechanics"]);
        let hits = search(&path, "quantum physics", 5).unwrap();
        assert_eq!(hits[0].title, "Quantum mechanics");
        assert!(search(&path, "\"mechanics\" OR NEAR(", 5).is_ok());
        assert!(search(&path, "  ", 5).unwrap().is_empty());
    }

    #[test]
    fn a_failed_build_leaves_no_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("titles.sqlite");
        let entries = vec![
            Ok(("A".to_owned(), "A".to_owned())),
            Err(anyhow::anyhow!("bad")),
        ];
        assert!(build(&path, entries).is_err());
        assert!(!path.exists());
        assert!(!is_current(&path));
    }
}
