//! Each adapter against a small sample in the upstream format, then the
//! publish and index steps a registry is made from.

use std::path::Path;

use brazier_knowledge::KnowledgeProvider;
use brazier_knowledge::pack::PackProvider;
use brazier_knowledge::registry::RegistryIndex;
use serde_json::json;

use crate::publish::{IndexArgs, PublishArgs};
use crate::{BuildArgs, adapters, publish};

fn args(input: &Path, out: &Path) -> BuildArgs {
    BuildArgs {
        input: input.to_path_buf(),
        out: out.to_path_buf(),
        version: "2026.10".to_owned(),
        snapshot: "2026-10-01".to_owned(),
        id: None,
        title: None,
        summary: None,
        category: None,
        group: None,
        partition_kind: None,
        partition: None,
        language: None,
        license: None,
        license_url: None,
        attribution: None,
        homepage: None,
    }
}

fn open(path: &Path) -> PackProvider {
    PackProvider::open(path, "pack").unwrap()
}

fn geonames_input(dir: &Path) {
    std::fs::write(
        dir.join("countryInfo.txt"),
        "# comment\n#ISO\tISO3\tISO-Numeric\tfips\tCountry\tCapital\tArea(in sq km)\tPopulation\tContinent\ttld\tCurrencyCode\tCurrencyName\tPhone\tPostal Code Format\tPostal Code Regex\tLanguages\tgeonameid\tneighbours\tEquivalentFipsCode\n\
         AD\tAND\t020\tAN\tAndorra\tAndorra la Vella\t468\t82904\tEU\t.ad\tEUR\tEuro\t376\tAD###\t^(?:AD)*(\\d{3})$\tca\t3041565\tES,FR\t\n\
         FR\tFRA\t250\tFR\tFrance\tParis\t547030\t66987244\tEU\t.fr\tEUR\tEuro\t33\t#####\t^(\\d{5})$\tfr-FR\t3017382\tCH,DE,BE,LU,IT,AD,MC,ES\t\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("cities15000.txt"),
        "3041563\tAndorra la Vella\tAndorra la Vella\tALV,Andorra\t42.50779\t1.52109\tP\tPPLC\tAD\t\t07\t\t\t\t20430\t\t1037\tEurope/Andorra\t2020-03-03\n\
         2988507\tParis\tParis\tLutece,Paname\t48.85341\t2.3488\tP\tPPLC\tFR\t\t11\t75\t751\t75056\t2138551\t\t42\tEurope/Paris\t2024-06-24\n\
         3017382\tFrance\tFrance\t\t46\t2\tA\tPCLI\tFR\t\t00\t\t\t\t66987244\t\t543\tEurope/Paris\t2024-01-01\n",
    )
    .unwrap();
}

#[test]
fn geonames_becomes_queryable_tables_and_rebuilds_identically() {
    let input = tempfile::tempdir().unwrap();
    geonames_input(input.path());
    let out = tempfile::tempdir().unwrap();
    let path = adapters::geonames::build(&args(input.path(), out.path())).unwrap();
    let first = std::fs::read(&path).unwrap();
    let provider = open(&path);
    assert_eq!(provider.info().license, "CC BY 4.0");
    assert_eq!(provider.info().snapshot, "2026-10-01");
    let result = provider
        .query(
            "SELECT p.name, p.population, p.elevation, c.name FROM places p \
             JOIN countries c ON c.iso2 = p.country ORDER BY p.population DESC",
            10,
        )
        .unwrap();
    assert_eq!(
        result.rows[0],
        vec![json!("Paris"), json!(2138551), json!(null), json!("France")]
    );
    assert_eq!(result.rows.len(), 2);
    let tables = provider.tables().unwrap();
    let population = tables[1]
        .columns
        .iter()
        .find(|column| column.name == "population")
        .unwrap();
    assert_eq!(population.unit, "people");

    let again = tempfile::tempdir().unwrap();
    let rebuilt = adapters::geonames::build(&args(input.path(), again.path())).unwrap();
    assert_eq!(first, std::fs::read(rebuilt).unwrap());
}

#[test]
fn rfcs_become_linked_documents_and_a_table() {
    let input = tempfile::tempdir().unwrap();
    std::fs::write(
        input.path().join("rfc-index.xml"),
        r#"<?xml version="1.0"?><rfc-index xmlns="https://www.rfc-editor.org/rfc-index">
  <bcp-entry><doc-id>BCP0001</doc-id><is-also><doc-id>RFC9110</doc-id></is-also></bcp-entry>
  <rfc-entry><doc-id>RFC2818</doc-id><title>HTTP Over TLS</title>
    <author><name>E. Rescorla</name></author><date><month>May</month><year>2000</year></date>
    <page-count>7</page-count><abstract><p>How to use TLS to secure HTTP.</p></abstract>
    <obsoleted-by><doc-id>RFC9110</doc-id></obsoleted-by>
    <current-status>INFORMATIONAL</current-status><stream>IETF</stream></rfc-entry>
  <rfc-entry><doc-id>RFC9110</doc-id><title>HTTP Semantics</title>
    <author><name>R. Fielding</name><title>Editor</title></author><author><name>M. Nottingham</name></author>
    <date><month>June</month><year>2022</year></date><page-count>194</page-count>
    <obsoletes><doc-id>RFC2818</doc-id></obsoletes>
    <current-status>INTERNET STANDARD</current-status><stream>IETF</stream></rfc-entry>
</rfc-index>"#,
    )
    .unwrap();
    std::fs::write(
        input.path().join("rfc9110.txt"),
        "\u{feff}\n\nHTTP Semantics\n\nThe Hypertext Transfer Protocol is stateless.\n\u{c}\n",
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let path = adapters::rfc::build(&args(input.path(), out.path())).unwrap();
    let provider = open(&path);

    let current = provider.read("rfc9110").unwrap().unwrap();
    assert_eq!(current.title, "RFC 9110: HTTP Semantics");
    assert_eq!(current.url, "https://www.rfc-editor.org/rfc/rfc9110");
    assert!(current.text.contains("Authors: R. Fielding, M. Nottingham"));
    assert!(current.text.contains("Obsoletes: [RFC 2818](rfc2818)"));
    assert!(
        current
            .text
            .contains("The Hypertext Transfer Protocol is stateless.")
    );
    assert!(!current.text.contains('\u{c}'));
    let old = provider.read(&current.links[0].target).unwrap().unwrap();
    assert!(old.text.contains("Obsoleted by: [RFC 9110](rfc9110)"));
    assert!(
        old.text
            .contains("Abstract\n\nHow to use TLS to secure HTTP.")
    );

    assert_eq!(
        provider.search("stateless", 5).unwrap()[0].document,
        "rfc9110"
    );
    let rows = provider
        .query(
            "SELECT number, status, obsoleted_by FROM rfcs ORDER BY number",
            10,
        )
        .unwrap()
        .rows;
    assert_eq!(
        rows[0],
        vec![json!(2818), json!("INFORMATIONAL"), json!("9110")]
    );
    assert_eq!(rows.len(), 2);
}

fn statement(property: &str, value: serde_json::Value, kind: &str) -> serde_json::Value {
    json!({
        "mainsnak": { "snaktype": "value", "property": property,
                      "datavalue": { "value": value, "type": kind } },
        "rank": "normal"
    })
}

#[test]
fn wikidata_becomes_a_filtered_graph_with_units_and_dates() {
    let time = |text: &str| json!({ "time": text, "precision": 11 });
    let mut old = statement(
        "P1082",
        json!({ "amount": "+2125246", "unit": "1" }),
        "quantity",
    );
    old["qualifiers"] = json!({ "P585": [{ "snaktype": "value",
        "datavalue": { "value": { "time": "+1999-00-00T00:00:00Z", "precision": 9 }, "type": "time" } }] });
    let mut latest = statement(
        "P1082",
        json!({ "amount": "+2103778", "unit": "1" }),
        "quantity",
    );
    latest["rank"] = json!("preferred");
    latest["qualifiers"] = json!({ "P585": [{ "snaktype": "value",
        "datavalue": { "value": time("+2023-01-01T00:00:00Z"), "type": "time" } }] });
    let mut wrong = statement("P1082", json!({ "amount": "+1", "unit": "1" }), "quantity");
    wrong["rank"] = json!("deprecated");
    let entity = |id: &str, label: &str, claims: serde_json::Value| {
        json!({ "type": "item", "id": id, "labels": { "en": { "value": label } },
                "descriptions": { "en": { "value": format!("about {label}") } },
                "aliases": { "en": [{ "value": format!("{label} alias") }] }, "claims": claims })
    };
    let lines = [
        json!({ "type": "property", "id": "P1082", "labels": { "en": { "value": "population" } } }),
        json!({ "type": "property", "id": "P17", "labels": { "en": { "value": "country" } } }),
        json!({ "type": "property", "id": "P2046", "labels": { "en": { "value": "area" } } }),
        json!({ "type": "property", "id": "P18", "labels": { "en": { "value": "image" } } }),
        entity("Q712226", "square kilometre", json!({})),
        entity(
            "Q142",
            "France",
            json!({
                "P31": [statement("P31", json!({ "id": "Q6256" }), "wikibase-entityid")],
                "P571": [
                    statement("P571", json!({ "time": "+0840-00-00T00:00:00Z", "precision": 8 }), "time"),
                    statement("P571", json!({ "time": "+0800-00-00T00:00:00Z", "precision": 7 }), "time")
                ]
            }),
        ),
        entity(
            "Q7",
            "Former country",
            json!({ "P31": [{
                "mainsnak": { "snaktype": "value", "property": "P31",
                              "datavalue": { "value": { "id": "Q6256" }, "type": "wikibase-entityid" } },
                "rank": "deprecated" }] }),
        ),
        entity(
            "Q90",
            "Paris",
            json!({
                "P1082": [old, wrong, latest],
                "P17": [statement("P17", json!({ "id": "Q142" }), "wikibase-entityid")],
                "P2046": [statement("P2046", json!({ "amount": "+105.4",
                    "unit": "http://www.wikidata.org/entity/Q712226" }), "quantity")],
                "P18": [statement("P18", json!("Paris.jpg"), "string")],
                "P625": [{ "mainsnak": { "snaktype": "novalue", "property": "P625" }, "rank": "normal" }]
            }),
        ),
        json!({ "type": "item", "id": "Q1", "labels": { "fr": { "value": "sans anglais" } }, "claims": {} }),
    ];
    let input = tempfile::tempdir().unwrap();
    let dump = input.path().join("dump.json");
    let body: Vec<String> = lines.iter().map(|line| format!("{line},")).collect();
    std::fs::write(&dump, format!("[\n{}\n]\n", body.join("\n"))).unwrap();
    let out = tempfile::tempdir().unwrap();
    let properties: Vec<String> = ["P1082", "P17", "P2046", "P31"].map(str::to_owned).to_vec();
    let path = adapters::wikidata::build(&args(&dump, out.path()), &properties, &[]).unwrap();
    let provider = open(&path);
    assert_eq!(provider.info().license, "CC0 1.0");

    let found = provider.find_entities("paris alias", 5).unwrap();
    assert_eq!(found[0].id, "Q90");
    let paris = provider.entity("Q90", None).unwrap().unwrap();
    let facts: Vec<(String, String, String, String)> = paris
        .claims
        .iter()
        .map(|claim| {
            (
                claim.property_label.clone(),
                if claim.value_is_entity {
                    claim.value_label.clone()
                } else {
                    claim.value.clone()
                },
                claim.unit.clone(),
                claim.qualifier.clone(),
            )
        })
        .collect();
    let fact = |label: &str, value: &str, unit: &str, qualifier: &str| {
        (
            label.to_owned(),
            value.to_owned(),
            unit.to_owned(),
            qualifier.to_owned(),
        )
    };
    assert_eq!(
        facts
            .iter()
            .filter(|fact| fact.0 == "population")
            .collect::<Vec<_>>(),
        vec![
            &fact("population", "2103778", "", "2023-01-01"),
            &fact("population", "2125246", "", "1999"),
        ],
        "preferred first, deprecated dropped"
    );
    assert!(facts.contains(&fact("country", "France", "", "")));
    assert!(facts.contains(&fact("area", "105.4", "square kilometre", "")));
    assert_eq!(
        facts.len(),
        4,
        "properties outside the filter are left out: {facts:?}"
    );
    assert!(provider.entity("Q1", None).unwrap().is_none());

    let only = tempfile::tempdir().unwrap();
    let countries =
        adapters::wikidata::build(&args(&dump, only.path()), &[], &["Q6256".to_owned()]).unwrap();
    let provider = open(&countries);
    let france = provider.entity("Q142", None).unwrap().unwrap();
    let founded: Vec<&str> = france
        .claims
        .iter()
        .filter(|claim| claim.property == "P571")
        .map(|claim| claim.value.as_str())
        .collect();
    assert_eq!(founded, ["840s", "around 800"]);
    assert!(provider.entity("Q90", None).unwrap().is_none());
    assert!(
        provider.entity("Q7", None).unwrap().is_none(),
        "a deprecated classification does not count"
    );

    let cut = input.path().join("cut.json");
    std::fs::write(&cut, format!("[\n{}\n", body.join("\n"))).unwrap();
    let error = adapters::wikidata::build(&args(&cut, only.path()), &[], &[]).unwrap_err();
    assert!(error.to_string().contains("incomplete"), "{error}");
}

#[test]
fn delimited_files_and_json_lines_become_tables_and_documents() {
    let input = tempfile::tempdir().unwrap();
    std::fs::write(
        input.path().join("gdp.csv"),
        "\u{feff}Country Name,Country Code,Year,\"GDP (current US$)\"\n\
         \"Korea, Rep.\",KOR,2023,1712792854202.37\nTuvalu,TUV,2023,\n",
    )
    .unwrap();
    let manifest = input.path().join("pack.json");
    std::fs::write(
        &manifest,
        json!({ "tables": [{
            "name": "gdp", "description": "Gross domestic product by country and year.",
            "file": "gdp.csv", "indexes": ["code"],
            "columns": [
                { "name": "country", "source": "Country Name", "type": "text", "description": "Country" },
                { "name": "code", "source": "Country Code", "type": "text", "description": "ISO alpha-3 code" },
                { "name": "year", "source": "Year", "type": "integer", "description": "Calendar year" },
                { "name": "gdp", "source": "GDP (current US$)", "type": "real", "unit": "current US$",
                  "description": "Gross domestic product" }
            ]
        }] })
        .to_string(),
    )
    .unwrap();
    let out = tempfile::tempdir().unwrap();
    let mut build = args(&manifest, out.path());
    assert!(
        adapters::tables::build(&build).is_err(),
        "an id is required"
    );
    build.id = Some("world-bank-gdp".to_owned());
    build.title = Some("World Bank GDP".to_owned());
    build.license = Some("CC BY 4.0".to_owned());
    let path = adapters::tables::build(&build).unwrap();
    let provider = open(&path);
    let rows = provider
        .query("SELECT country, year, gdp FROM gdp ORDER BY code", 5)
        .unwrap()
        .rows;
    assert_eq!(
        rows[0],
        vec![json!("Korea, Rep."), json!(2023), json!(1712792854202.37)]
    );
    assert_eq!(
        rows[1][2],
        json!(null),
        "a missing figure is NULL, not zero"
    );
    assert_eq!(provider.tables().unwrap()[0].columns[3].unit, "current US$");

    let lines = input.path().join("docs.jsonl");
    std::fs::write(
        &lines,
        format!(
            "{}\n\n{}\n",
            json!({ "id": "a", "title": "Alpha", "url": "https://example.org/a", "body": "See [Beta](b)." }),
            json!({ "id": "b", "title": "Beta", "body": "The second letter." })
        ),
    )
    .unwrap();
    let mut build = args(&lines, out.path());
    build.id = Some("letters".to_owned());
    build.title = Some("Letters".to_owned());
    build.group = Some("alphabet".to_owned());
    build.partition_kind = Some("discipline".to_owned());
    build.partition = Some("Greek".to_owned());
    let path = adapters::documents::build(&build).unwrap();
    let provider = open(&path);
    let alpha = provider.read("a").unwrap().unwrap();
    assert_eq!(alpha.links[0].target, "b");
    assert!(provider.read("b").unwrap().is_some());
    assert_eq!(provider.meta().partition, "Greek");
}

#[test]
fn publishing_gives_a_registry_a_client_accepts() {
    let input = tempfile::tempdir().unwrap();
    geonames_input(input.path());
    let out = tempfile::tempdir().unwrap();
    let pack = adapters::geonames::build(&args(input.path(), out.path())).unwrap();
    let registry = out.path().join("registry");
    let publish_args = PublishArgs {
        pack: pack.clone(),
        out: registry.clone(),
        base_url: None,
        level: 19,
    };
    let entry = publish::publish(&publish_args).unwrap();
    let first = std::fs::read(registry.join("geonames-2026.10.bkp.zst")).unwrap();
    publish::publish(&publish_args).unwrap();
    assert_eq!(
        first,
        std::fs::read(registry.join("geonames-2026.10.bkp.zst")).unwrap()
    );
    assert!(entry.ends_with("geonames.entry.json"));

    let index_path = publish::index(&IndexArgs {
        dir: registry.clone(),
        generated_at: "2026-11-01T00:00:00Z".to_owned(),
        out: None,
    })
    .unwrap();
    let index = RegistryIndex::parse(&std::fs::read_to_string(index_path).unwrap()).unwrap();
    let listed = index.pack("geonames").unwrap();
    assert_eq!(listed.file.url, "geonames-2026.10.bkp.zst");
    assert_eq!(listed.file.bytes, first.len() as u64);
    assert_eq!(listed.counts.tables, 2);
    assert_eq!(listed.meta.license, "CC BY 4.0");
    let unpacked = zstd::decode_all(first.as_slice()).unwrap();
    assert_eq!(unpacked, std::fs::read(&pack).unwrap());
    assert_eq!(listed.file.unpacked_bytes, unpacked.len() as u64);
    assert!(publish::describe(&pack).unwrap().contains("2 tables"));

    // A pack whose version would escape the output directory, or whose id
    // is reserved for local imports, is not published.
    for (id, version) in [("escape", "../../2026"), ("import-notes", "1")] {
        let odd = out.path().join(format!("{id}.bkp"));
        let meta = brazier_knowledge::pack::PackMeta {
            id: id.to_owned(),
            version: "1".to_owned(),
            title: "Odd".to_owned(),
            ..Default::default()
        };
        let mut writer = brazier_knowledge::pack::PackWriter::create(&odd, &meta).unwrap();
        writer.add_document("a", "A", "", "text").unwrap();
        writer.finish().unwrap();
        let conn = rusqlite::Connection::open(&odd).unwrap();
        conn.execute(
            "UPDATE pack_meta SET value = ?1 WHERE key = 'version'",
            [version],
        )
        .unwrap();
        drop(conn);
        let refused = publish::publish(&PublishArgs {
            pack: odd,
            out: registry.clone(),
            base_url: None,
            level: 3,
        });
        assert!(refused.is_err(), "{id} {version}");
    }

    let empty = tempfile::tempdir().unwrap();
    assert!(
        publish::index(&IndexArgs {
            dir: empty.path().to_path_buf(),
            generated_at: "2026-11-01T00:00:00Z".to_owned(),
            out: None,
        })
        .is_err()
    );
}
