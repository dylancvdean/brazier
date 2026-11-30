# Building knowledge packs

`brazier-pack` (`crates/brazier-pack`) turns upstream data into the packs
described in [pack-spec.md](pack-spec.md) and prepares a directory a registry
can be served from. It never downloads anything: the worker fetches the
upstream files, then runs the three steps below. The same inputs and arguments
give byte-identical output, so anyone can rebuild a published pack and compare
checksums.

```sh
# 1. Build. --version and --snapshot come from the inputs, not the clock.
brazier-pack build geonames --input ./geonames --out ./built \
    --version 2026.10 --snapshot 2026-10-01

# 2. Compress and write the registry entry (built/…bkp -> site/…bkp.zst + …entry.json).
brazier-pack publish ./built/geonames.bkp --out ./site

# 3. Combine every entry into the index clients read.
brazier-pack index ./site --generated-at 2026-10-02T00:00:00Z
```

Upload `./site` as it is. Entries hold paths relative to `index.json`, so the
directory works at any address; pass `--base-url` to `publish` only when pack
files live on a different host than the index (users then add that host as a
download host). Point Brazier at `…/index.json` in Manage → Knowledge bases or
with `BRAZIER_KNOWLEDGE_REGISTRY`.

To try a registry locally, serve the directory on loopback, which is the one
place plain `http` is accepted:

```sh
python3 -m http.server 8765 --bind 127.0.0.1 --directory ./site
BRAZIER_KNOWLEDGE_PACKS=all BRAZIER_KNOWLEDGE_REGISTRY=http://127.0.0.1:8765/index.json cargo run -p brazierd -- --no-auth
```

`brazier-pack inspect <pack>` prints a pack's provenance, counts and checksum.

## Sources

Every `build` takes `--input`, `--out`, `--version`, `--snapshot` and optional
provenance overrides (`--id`, `--title`, `--license`, `--attribution`, …).

| Command | Input | Output |
| --- | --- | --- |
| `build geonames` | Directory with `countryInfo.txt` and `cities*.txt` or `allCountries.txt` from `download.geonames.org/export/dump/` | Tables `countries`, `places` |
| `build rfc` | Directory with `rfc-index.xml` and optional `rfcNNNN.txt` from `rfc-editor.org` | One document per RFC with obsoletes/updates links; table `rfcs` |
| `build wikidata` | JSON dump, one entity per line, or `-` for standard input | Entities, properties and claims |
| `build tables` | JSON manifest naming CSV or TSV files | One table per file |
| `build documents` | JSON Lines with `id`, `title`, `url`, `body` | Documents |

Wikidata is filtered with `--properties P31,P17,P1082,…` and `--instance-of
Q6256,Q515,…`; the dump is streamed, so pipe it through a decompressor:

```sh
bzcat latest-all.json.bz2 | brazier-pack build wikidata --input - --out ./built \
    --version 2026.10 --snapshot 2026-10-01 --properties P31,P17,P36,P1082,P2046
```

Only English labels are kept. Deprecated statements are dropped and preferred
ones come first. Units given as an entity are replaced by that entity's label
when it is in the pack.

`build tables` is the route for statistical sources published as delimited
files. The manifest gives each column a type, unit and description:

```json
{ "tables": [{
    "name": "gdp", "description": "Gross domestic product by country and year.",
    "file": "gdp.csv", "indexes": ["code"],
    "columns": [
      { "name": "country", "source": "Country Name", "type": "text", "description": "Country" },
      { "name": "code", "source": "Country Code", "type": "text", "description": "ISO alpha-3 code" },
      { "name": "year", "source": "Year", "type": "integer", "description": "Calendar year" },
      { "name": "gdp", "source": "GDP (current US$)", "type": "real", "unit": "current US$",
        "description": "Gross domestic product" }
    ] }] }
```

`build documents` is the route for text collections: a script converts the
source's own format to JSON Lines, with links written `[label](target)` where
the target is another document's `id`.

## Partitions

Large collections are built as several packs that share `--group` and differ
in `--partition`, with `--partition-kind` set to `discipline`, `jurisdiction`
or `court`:

```sh
brazier-pack build documents --input ca.jsonl --out ./built --id state-codes-ca \
    --title "State statutory codes" --category state-law --group state-codes \
    --partition-kind jurisdiction --partition California \
    --version 2026.10 --snapshot 2026-10-01
```

Each partition installs and updates on its own.

## Adding a source

An adapter is a function in `crates/brazier-pack/src/adapters/` that reads
files and calls `PackWriter`. It must write rows in the order it reads them,
fill in column units and descriptions, set the licence and attribution
defaults, and come with a test on a sample in the upstream format.
