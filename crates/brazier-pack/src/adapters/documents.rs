//! Documents from JSON Lines: the generic route for text collections whose
//! own format is converted by a small script upstream of this tool.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use anyhow::Context;
use brazier_knowledge::pack::PackMeta;
use serde::Deserialize;

use crate::BuildArgs;

#[derive(Deserialize)]
struct Line {
    id: String,
    title: String,
    #[serde(default)]
    url: String,
    /// Plain text; links are written `[label](target)`.
    body: String,
}

pub fn build(args: &BuildArgs) -> anyhow::Result<PathBuf> {
    let mut writer = args.writer(PackMeta::default())?;
    let file = std::fs::File::open(&args.input)
        .with_context(|| format!("open {}", args.input.display()))?;
    for (number, line) in BufReader::new(file).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let document: Line =
            serde_json::from_str(&line).with_context(|| format!("line {}", number + 1))?;
        writer.add_document(&document.id, &document.title, &document.url, &document.body)?;
    }
    writer.finish()
}
