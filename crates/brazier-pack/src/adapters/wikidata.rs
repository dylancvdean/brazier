//! Wikidata JSON dumps (https://dumps.wikimedia.org/wikidatawiki/entities/):
//! one entity per line inside a JSON array. The dump is far larger than
//! memory, so it is read as a stream; pipe it through a decompressor and pass
//! `-` as the input. Filters keep the pack to the facts worth carrying.

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use anyhow::Context;
use brazier_knowledge::pack::PackMeta;
use serde_json::Value;

use crate::BuildArgs;

const LANGUAGE: &str = "en";

fn text_in<'a>(entity: &'a Value, field: &str) -> &'a str {
    entity[field][LANGUAGE]["value"].as_str().unwrap_or("")
}

/// `http://www.wikidata.org/entity/Q712226` → `Q712226`; `1` (no unit) → ``.
fn unit_id(unit: &str) -> &str {
    match unit.rsplit_once('/') {
        Some((_, id)) => id,
        None => "",
    }
}

/// `+2020-01-01T00:00:00Z` at the precision Wikidata records: 9 year, 10 month, 11 day.
fn time_text(value: &Value) -> Option<String> {
    let time = value["time"].as_str()?;
    let (sign, rest) = time.split_at(1);
    let date = rest.split('T').next()?;
    let mut parts = date.splitn(3, '-');
    let year = parts.next()?.trim_start_matches('0');
    let year = if year.is_empty() { "0" } else { year };
    let month = parts.next()?;
    let day = parts.next()?;
    let text = match value["precision"].as_u64().unwrap_or(11) {
        11.. => format!("{year}-{month}-{day}"),
        10 => format!("{year}-{month}"),
        9 => year.to_owned(),
        // A decade; anything coarser is only a rough position in time.
        8 => format!("{}0s", year.parse::<u64>().ok()? / 10),
        _ => format!("around {year}"),
    };
    Some(if sign == "-" {
        format!("{text} BCE")
    } else {
        text
    })
}

/// A statement value as text, whether it names an entity, and its unit.
fn value_of(snak: &Value) -> Option<(String, bool, String)> {
    if snak["snaktype"] != "value" {
        return None;
    }
    let value = &snak["datavalue"]["value"];
    match snak["datavalue"]["type"].as_str()? {
        "wikibase-entityid" => Some((value["id"].as_str()?.to_owned(), true, String::new())),
        "quantity" => Some((
            value["amount"].as_str()?.trim_start_matches('+').to_owned(),
            false,
            unit_id(value["unit"].as_str().unwrap_or("")).to_owned(),
        )),
        "time" => Some((time_text(value)?, false, String::new())),
        "string" => Some((value.as_str()?.to_owned(), false, String::new())),
        "monolingualtext" => Some((value["text"].as_str()?.to_owned(), false, String::new())),
        "globecoordinate" => Some((
            format!("{}, {}", value["latitude"], value["longitude"]),
            false,
            "degrees".to_owned(),
        )),
        _ => None,
    }
}

/// The date a statement applies to (P585), else its start (P580).
fn qualifier(statement: &Value) -> String {
    for property in ["P585", "P580"] {
        if let Some(date) = statement["qualifiers"][property]
            .as_array()
            .and_then(|snaks| snaks.first())
            .filter(|snak| snak["snaktype"] == "value")
            .and_then(|snak| time_text(&snak["datavalue"]["value"]))
        {
            return date;
        }
    }
    String::new()
}

pub fn build(
    args: &BuildArgs,
    properties: &[String],
    instance_of: &[String],
) -> anyhow::Result<PathBuf> {
    let properties: HashSet<&str> = properties.iter().map(String::as_str).collect();
    let instance_of: HashSet<&str> = instance_of.iter().map(String::as_str).collect();
    let mut writer = args.writer(PackMeta {
        id: "wikidata".to_owned(),
        title: "Wikidata".to_owned(),
        summary: "Facts about people, places, organisations and things.".to_owned(),
        category: "general".to_owned(),
        language: LANGUAGE.to_owned(),
        license: "CC0 1.0".to_owned(),
        license_url: "https://creativecommons.org/publicdomain/zero/1.0/".to_owned(),
        attribution: "Wikidata contributors".to_owned(),
        homepage: "https://www.wikidata.org/".to_owned(),
        ..PackMeta::default()
    })?;
    let input: Box<dyn BufRead> = if args.input.as_os_str() == "-" {
        Box::new(BufReader::new(std::io::stdin()))
    } else {
        Box::new(BufReader::new(
            std::fs::File::open(&args.input)
                .with_context(|| format!("open {}", args.input.display()))?,
        ))
    };
    // A dump is one JSON array; one cut short has no closing bracket.
    let (mut opened, mut closed) = (false, false);
    for (number, line) in input.lines().enumerate() {
        let line = line?;
        let line = line.trim().trim_end_matches(',');
        match line {
            "[" => opened = true,
            "]" => closed = true,
            _ => {}
        }
        if line.len() < 2 {
            continue;
        }
        let entity: Value =
            serde_json::from_str(line).with_context(|| format!("line {}", number + 1))?;
        let (Some(id), label) = (entity["id"].as_str(), text_in(&entity, "labels")) else {
            continue;
        };
        if label.is_empty() {
            continue;
        }
        if entity["type"] == "property" {
            if properties.is_empty() || properties.contains(id) {
                writer.add_property(id, label)?;
            }
            continue;
        }
        let claims = entity["claims"].as_object();
        if !instance_of.is_empty() {
            let kept = claims
                .and_then(|claims| claims.get("P31"))
                .and_then(Value::as_array)
                .is_some_and(|statements| {
                    statements.iter().any(|statement| {
                        statement["rank"] != "deprecated"
                            && statement["mainsnak"]["datavalue"]["value"]["id"]
                                .as_str()
                                .is_some_and(|class| instance_of.contains(class))
                    })
                });
            if !kept {
                continue;
            }
        }
        let aliases: Vec<String> = entity["aliases"][LANGUAGE]
            .as_array()
            .map(|aliases| {
                aliases
                    .iter()
                    .filter_map(|alias| alias["value"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        writer.add_entity(id, label, text_in(&entity, "descriptions"), &aliases)?;
        for (property, statements) in claims.into_iter().flatten() {
            if !properties.is_empty() && !properties.contains(property.as_str()) {
                continue;
            }
            // Wikidata marks the value to prefer (usually the latest) with a
            // rank; those go first so a reader meets the current figure first.
            let mut ranked: Vec<&Value> = statements
                .as_array()
                .into_iter()
                .flatten()
                .filter(|statement| statement["rank"] != "deprecated")
                .collect();
            ranked.sort_by_key(|statement| statement["rank"] != "preferred");
            for statement in ranked {
                let Some((value, is_entity, unit)) = value_of(&statement["mainsnak"]) else {
                    continue;
                };
                writer.add_claim(
                    id,
                    property,
                    &value,
                    is_entity,
                    &unit,
                    &qualifier(statement),
                )?;
            }
        }
    }
    anyhow::ensure!(
        closed || !opened,
        "the dump ends without its closing `]`; it is incomplete"
    );
    writer.resolve_claim_units()?;
    writer.finish()
}
