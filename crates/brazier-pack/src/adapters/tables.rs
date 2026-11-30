//! Tables from CSV or TSV files. A JSON manifest names the files and gives
//! every column a type, a unit and a description, which is what lets a model
//! write a correct query. This covers statistical sources published as
//! delimited files (FRED, World Bank, Our World in Data, FoodData Central).

use std::path::PathBuf;

use anyhow::{Context, bail, ensure};
use brazier_knowledge::pack::{ColumnSpec, PackMeta, TableSpec};
use serde::Deserialize;
use serde_json::Value;

use crate::BuildArgs;

#[derive(Deserialize)]
struct Manifest {
    tables: Vec<Table>,
}

#[derive(Deserialize)]
struct Table {
    name: String,
    description: String,
    /// Path relative to the manifest.
    file: String,
    /// `,` by default; use `\t` for TSV.
    #[serde(default)]
    delimiter: Option<String>,
    columns: Vec<Column>,
    /// Columns to index for lookups.
    #[serde(default)]
    indexes: Vec<String>,
}

#[derive(Deserialize)]
struct Column {
    name: String,
    /// Header of the column in the file; the column's own name by default.
    #[serde(default)]
    source: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    unit: String,
    description: String,
}

/// A cell as the declared type. Empty and unparseable numbers become NULL so
/// aggregates skip them instead of counting them as zero.
pub fn typed(kind: &str, text: &str) -> Value {
    let text = text.trim();
    match kind {
        "integer" => text.parse::<i64>().map_or(Value::Null, Value::from),
        "real" => text
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .map_or(Value::Null, Value::from),
        _ if text.is_empty() => Value::Null,
        _ => Value::from(text),
    }
}

pub fn build(args: &BuildArgs) -> anyhow::Result<PathBuf> {
    let manifest: Manifest = serde_json::from_slice(
        &std::fs::read(&args.input).with_context(|| format!("open {}", args.input.display()))?,
    )
    .context("read manifest")?;
    ensure!(!manifest.tables.is_empty(), "the manifest lists no tables");
    let base = args.input.parent().unwrap_or(std::path::Path::new("."));
    let mut writer = args.writer(PackMeta::default())?;
    for table in &manifest.tables {
        writer.create_table(&TableSpec {
            name: table.name.clone(),
            description: table.description.clone(),
            columns: table
                .columns
                .iter()
                .map(|column| {
                    ColumnSpec::new(&column.name, &column.kind, &column.description)
                        .unit(&column.unit)
                })
                .collect(),
            indexes: table.indexes.clone(),
        })?;
        let delimiter = match table.delimiter.as_deref() {
            None | Some(",") => b',',
            Some("\t" | "\\t") => b'\t',
            Some(other) if other.len() == 1 => other.as_bytes()[0],
            Some(other) => bail!("`{other}` is not a one-character delimiter"),
        };
        let path = base.join(&table.file);
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .from_path(&path)
            .with_context(|| format!("open {}", path.display()))?;
        let headers = reader.headers()?.clone();
        let positions = table
            .columns
            .iter()
            .map(|column| {
                let wanted = column.source.as_deref().unwrap_or(&column.name);
                headers
                    .iter()
                    .position(|header| header.trim_start_matches('\u{feff}').trim() == wanted)
                    .with_context(|| format!("{} has no column `{wanted}`", path.display()))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        for record in reader.records() {
            let record = record.with_context(|| format!("read {}", path.display()))?;
            let row: Vec<Value> = table
                .columns
                .iter()
                .zip(&positions)
                .map(|(column, position)| typed(&column.kind, record.get(*position).unwrap_or("")))
                .collect();
            writer.insert_row(&table.name, &row)?;
        }
    }
    writer.finish()
}
