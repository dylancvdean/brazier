//! GeoNames (https://download.geonames.org/export/dump/): `countryInfo.txt`
//! and one place dump such as `cities15000.txt` or `allCountries.txt`.
//! Columns follow the upstream `readme.txt`.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use anyhow::{Context, ensure};
use brazier_knowledge::pack::{ColumnSpec, PackMeta, TableSpec};
use serde_json::Value;

use super::tables::typed;
use crate::BuildArgs;

pub fn build(args: &BuildArgs) -> anyhow::Result<PathBuf> {
    let mut places = None;
    let mut names: Vec<PathBuf> = std::fs::read_dir(&args.input)
        .with_context(|| format!("read {}", args.input.display()))?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    names.sort();
    for path in names {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name == "allCountries.txt" || (name.starts_with("cities") && name.ends_with(".txt")) {
            places = Some(path);
        }
    }
    let places = places.context("no cities*.txt or allCountries.txt in the input directory")?;
    let countries = args.input.join("countryInfo.txt");

    let mut writer = args.writer(PackMeta {
        id: "geonames".to_owned(),
        title: "GeoNames".to_owned(),
        summary: "Countries and populated places with coordinates, population and elevation."
            .to_owned(),
        category: "geography".to_owned(),
        language: "en".to_owned(),
        license: "CC BY 4.0".to_owned(),
        license_url: "https://creativecommons.org/licenses/by/4.0/".to_owned(),
        attribution: "GeoNames".to_owned(),
        homepage: "https://www.geonames.org/".to_owned(),
        ..PackMeta::default()
    })?;

    writer.create_table(&TableSpec {
        name: "countries".to_owned(),
        description: "One row per country or territory.".to_owned(),
        columns: vec![
            ColumnSpec::new("iso2", "text", "ISO 3166-1 alpha-2 code"),
            ColumnSpec::new("iso3", "text", "ISO 3166-1 alpha-3 code"),
            ColumnSpec::new("name", "text", "Country name in English"),
            ColumnSpec::new("capital", "text", "Capital city"),
            ColumnSpec::new("area", "real", "Land and water area").unit("km²"),
            ColumnSpec::new("population", "integer", "Residents").unit("people"),
            ColumnSpec::new(
                "continent",
                "text",
                "Continent code: AF, AS, EU, NA, OC, SA, AN",
            ),
            ColumnSpec::new("currency_code", "text", "ISO 4217 currency code"),
            ColumnSpec::new("currency_name", "text", "Currency name"),
            ColumnSpec::new("languages", "text", "Comma-separated language codes"),
            ColumnSpec::new(
                "neighbours",
                "text",
                "Comma-separated iso2 codes of bordering countries",
            ),
        ],
        indexes: vec!["iso2".to_owned(), "name".to_owned()],
    })?;
    // 0 ISO, 1 ISO3, 4 Country, 5 Capital, 6 Area, 7 Population, 8 Continent,
    // 10 CurrencyCode, 11 CurrencyName, 15 Languages, 17 neighbours.
    let picks: [(usize, &str); 11] = [
        (0, "text"),
        (1, "text"),
        (4, "text"),
        (5, "text"),
        (6, "real"),
        (7, "integer"),
        (8, "text"),
        (10, "text"),
        (11, "text"),
        (15, "text"),
        (17, "text"),
    ];
    let file =
        std::fs::File::open(&countries).with_context(|| format!("open {}", countries.display()))?;
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        ensure!(
            fields.len() >= 18,
            "countryInfo.txt: a row has {} columns",
            fields.len()
        );
        let row: Vec<Value> = picks
            .iter()
            .map(|(at, kind)| typed(kind, fields[*at]))
            .collect();
        writer.insert_row("countries", &row)?;
    }

    writer.create_table(&TableSpec {
        name: "places".to_owned(),
        description: "Populated places. Join `country` to `countries.iso2`.".to_owned(),
        columns: vec![
            ColumnSpec::new("geonameid", "integer", "GeoNames id"),
            ColumnSpec::new("name", "text", "Name of the place"),
            ColumnSpec::new(
                "ascii_name",
                "text",
                "Name in plain ASCII, for matching without accents",
            ),
            ColumnSpec::new("latitude", "real", "WGS84 latitude").unit("degrees"),
            ColumnSpec::new("longitude", "real", "WGS84 longitude").unit("degrees"),
            ColumnSpec::new(
                "feature_code",
                "text",
                "GeoNames feature code, e.g. PPLC for a capital",
            ),
            ColumnSpec::new("country", "text", "ISO 3166-1 alpha-2 country code"),
            ColumnSpec::new("admin1", "text", "First-level administrative division code"),
            ColumnSpec::new("population", "integer", "Residents").unit("people"),
            ColumnSpec::new("elevation", "integer", "Elevation above sea level").unit("m"),
            ColumnSpec::new("timezone", "text", "IANA time zone"),
        ],
        indexes: vec![
            "name".to_owned(),
            "ascii_name".to_owned(),
            "country".to_owned(),
        ],
    })?;
    // 0 geonameid, 1 name, 2 asciiname, 4 latitude, 5 longitude, 7 feature
    // code, 8 country code, 10 admin1, 14 population, 15 elevation, 17 timezone.
    let picks: [(usize, &str); 11] = [
        (0, "integer"),
        (1, "text"),
        (2, "text"),
        (4, "real"),
        (5, "real"),
        (7, "text"),
        (8, "text"),
        (10, "text"),
        (14, "integer"),
        (15, "integer"),
        (17, "text"),
    ];
    let file =
        std::fs::File::open(&places).with_context(|| format!("open {}", places.display()))?;
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        ensure!(
            fields.len() >= 19,
            "{}: a row has {} columns",
            places.display(),
            fields.len()
        );
        // `allCountries.txt` also lists mountains, rivers and regions;
        // feature class P is cities, towns and villages.
        if fields[6] != "P" {
            continue;
        }
        let row: Vec<Value> = picks
            .iter()
            .map(|(at, kind)| typed(kind, fields[*at]))
            .collect();
        writer.insert_row("places", &row)?;
    }
    writer.finish()
}
