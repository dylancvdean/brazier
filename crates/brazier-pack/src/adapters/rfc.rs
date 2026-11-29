//! RFCs (https://www.rfc-editor.org/): `rfc-index.xml` gives every RFC's
//! title, date, status and relations; `rfcNNNN.txt` files, where present,
//! give the text. Without a text file the document holds the abstract.

use std::path::PathBuf;

use anyhow::Context;
use brazier_knowledge::pack::{ColumnSpec, PackMeta, TableSpec};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde_json::{Value, json};

use crate::BuildArgs;

#[derive(Default)]
struct Entry {
    id: String,
    title: String,
    authors: Vec<String>,
    month: String,
    year: String,
    pages: String,
    status: String,
    stream: String,
    abstract_text: String,
    obsoletes: Vec<String>,
    obsoleted_by: Vec<String>,
    updates: Vec<String>,
    updated_by: Vec<String>,
}

/// `RFC0791` or `RFC791` → 791.
fn number(doc_id: &str) -> Option<u32> {
    doc_id.strip_prefix("RFC")?.parse().ok()
}

fn links(label: &str, ids: &[String]) -> Option<String> {
    let links: Vec<String> = ids
        .iter()
        .filter_map(|id| number(id))
        .map(|number| format!("[RFC {number}](rfc{number})"))
        .collect();
    (!links.is_empty()).then(|| format!("{label}: {}", links.join(", ")))
}

fn parse_index(xml: &str) -> anyhow::Result<Vec<Entry>> {
    let mut reader = Reader::from_str(xml);
    let mut path: Vec<String> = Vec::new();
    let mut entries = Vec::new();
    let mut entry: Option<Entry> = None;
    loop {
        match reader.read_event().context("read rfc-index.xml")? {
            Event::Start(start) => {
                let name = String::from_utf8_lossy(start.local_name().as_ref()).into_owned();
                if name == "rfc-entry" {
                    entry = Some(Entry::default());
                }
                path.push(name);
            }
            Event::End(end) => {
                if end.local_name().as_ref() == b"rfc-entry"
                    && let Some(done) = entry.take()
                {
                    entries.push(done);
                }
                path.pop();
            }
            Event::Text(text) => {
                let Some(entry) = entry.as_mut() else {
                    continue;
                };
                let text = text.unescape().context("decode rfc-index.xml")?;
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                let tail: Vec<&str> = path.iter().rev().take(2).map(String::as_str).collect();
                match tail.as_slice() {
                    ["doc-id", "rfc-entry"] => entry.id = text.to_owned(),
                    ["title", "rfc-entry"] => entry.title = text.to_owned(),
                    ["name", "author"] => entry.authors.push(text.to_owned()),
                    ["month", "date"] => entry.month = text.to_owned(),
                    ["year", "date"] => entry.year = text.to_owned(),
                    ["page-count", _] => entry.pages = text.to_owned(),
                    ["current-status", _] => entry.status = text.to_owned(),
                    ["stream", _] => entry.stream = text.to_owned(),
                    ["p", "abstract"] => {
                        if !entry.abstract_text.is_empty() {
                            entry.abstract_text.push_str("\n\n");
                        }
                        entry.abstract_text.push_str(text);
                    }
                    ["doc-id", "obsoletes"] => entry.obsoletes.push(text.to_owned()),
                    ["doc-id", "obsoleted-by"] => entry.obsoleted_by.push(text.to_owned()),
                    ["doc-id", "updates"] => entry.updates.push(text.to_owned()),
                    ["doc-id", "updated-by"] => entry.updated_by.push(text.to_owned()),
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(entries)
}

pub fn build(args: &BuildArgs) -> anyhow::Result<PathBuf> {
    let index = args.input.join("rfc-index.xml");
    let xml =
        std::fs::read_to_string(&index).with_context(|| format!("open {}", index.display()))?;
    let mut entries = parse_index(&xml)?;
    entries.sort_by_key(|entry| number(&entry.id));

    let mut writer = args.writer(PackMeta {
        id: "rfc".to_owned(),
        title: "RFCs".to_owned(),
        summary: "Internet standards and related documents published by the RFC Editor.".to_owned(),
        category: "technical".to_owned(),
        language: "en".to_owned(),
        license: "IETF Trust Legal Provisions".to_owned(),
        license_url: "https://trustee.ietf.org/documents/trust-legal-provisions/".to_owned(),
        attribution: "RFC Editor and the document authors".to_owned(),
        homepage: "https://www.rfc-editor.org/".to_owned(),
        ..PackMeta::default()
    })?;
    writer.create_table(&TableSpec {
        name: "rfcs".to_owned(),
        description: "One row per RFC. `document` is the id to pass to knowledge_read.".to_owned(),
        columns: vec![
            ColumnSpec::new("number", "integer", "RFC number"),
            ColumnSpec::new("document", "text", "Document id in this pack"),
            ColumnSpec::new("title", "text", "Title"),
            ColumnSpec::new("authors", "text", "Authors, comma-separated"),
            ColumnSpec::new("year", "integer", "Year of publication"),
            ColumnSpec::new("month", "text", "Month of publication"),
            ColumnSpec::new(
                "status",
                "text",
                "Current status, e.g. INTERNET STANDARD, HISTORIC",
            ),
            ColumnSpec::new("stream", "text", "Publishing stream, e.g. IETF, IRTF"),
            ColumnSpec::new("pages", "integer", "Page count").unit("pages"),
            ColumnSpec::new(
                "obsoleted_by",
                "text",
                "RFC numbers that replace this one, comma-separated",
            ),
        ],
        indexes: vec!["number".to_owned(), "status".to_owned()],
    })?;
    for entry in &entries {
        let Some(number) = number(&entry.id) else {
            continue;
        };
        let document = format!("rfc{number}");
        let replaced: Vec<String> = entry
            .obsoleted_by
            .iter()
            .filter_map(|id| self::number(id))
            .map(|number| number.to_string())
            .collect();
        let row: [Value; 10] = [
            json!(number),
            json!(document),
            json!(entry.title),
            json!(entry.authors.join(", ")),
            entry.year.parse::<i64>().map_or(Value::Null, Value::from),
            json!(entry.month),
            json!(entry.status),
            json!(entry.stream),
            entry.pages.parse::<i64>().map_or(Value::Null, Value::from),
            json!(replaced.join(", ")),
        ];
        writer.insert_row("rfcs", &row)?;

        let mut body = format!(
            "RFC {number} · {} {} · {}\n",
            entry.month, entry.year, entry.status
        );
        if !entry.authors.is_empty() {
            body.push_str(&format!("Authors: {}\n", entry.authors.join(", ")));
        }
        for line in [
            links("Obsoleted by", &entry.obsoleted_by),
            links("Updated by", &entry.updated_by),
            links("Obsoletes", &entry.obsoletes),
            links("Updates", &entry.updates),
        ]
        .into_iter()
        .flatten()
        {
            body.push_str(&line);
            body.push('\n');
        }
        body.push('\n');
        let text = std::fs::read(args.input.join(format!("rfc{number}.txt"))).ok();
        match text {
            Some(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                body.push_str(
                    text.trim_start_matches('\u{feff}')
                        .replace('\u{c}', "")
                        .trim(),
                );
            }
            None if !entry.abstract_text.is_empty() => {
                body.push_str("Abstract\n\n");
                body.push_str(&entry.abstract_text);
            }
            None => body.push_str("(The text of this RFC is not in this pack.)"),
        }
        writer.add_document(
            &document,
            &format!("RFC {number}: {}", entry.title),
            &format!("https://www.rfc-editor.org/rfc/rfc{number}"),
            &body,
        )?;
    }
    writer.finish()
}
