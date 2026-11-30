# Brazier knowledge pack specification

Spec version: 1. The reference reader and writer are in
`crates/brazier-knowledge/src/pack.rs`; the registry index is in
`crates/brazier-knowledge/src/registry.rs`.

A knowledge pack is one SQLite database file (extension `.bkp`). It can hold
any mix of three things, and a reader offers only what is present:

| Content | Tables | Used by |
| --- | --- | --- |
| Documents with links | `documents`, `documents_fts` | `knowledge_search`, `knowledge_read` |
| Structured tables | the pack's own tables, described in `pack_tables` and `pack_columns` | `knowledge_query` |
| Knowledge graph | `entities`, `properties`, `claims`, `entities_fts` | `knowledge_entity` |

Search is SQLite FTS5 (`unicode61 remove_diacritics 2`). There are no
embeddings.

## Identity and provenance

`pack_meta(key TEXT PRIMARY KEY, value TEXT)` carries:

| Key | Meaning |
| --- | --- |
| `spec_version` | `1` |
| `id` | Stable id: lowercase letters, digits, `.`, `_`, `-`; at most 96 characters; starts with a letter or digit. Also the installed file name. |
| `version` | Version of this build, for example `2026.10`. A registry listing a different version than the installed one is an update. |
| `title`, `summary` | Shown to users and models. |
| `category` | Roadmap category, for example `geography` or `federal-law`. |
| `group`, `partition_kind`, `partition` | For a collection split into several packs: the shared group id, what it is split by (`discipline`, `jurisdiction`, `court`), and this pack's value. Each partition is a separate pack that installs on its own. |
| `language` | BCP 47 code, when the pack has one language. |
| `snapshot` | Date of the source data, `YYYY-MM-DD` or `YYYY-MM`. |
| `license`, `license_url` | Licence of the content. |
| `attribution` | Who to credit. |
| `homepage` | Where the source lives. |
| `builder` | Tool and version that produced the pack. |

Every tool result begins with a line built from these: source title and id,
snapshot, licence and attribution.

## Documents

```sql
CREATE TABLE documents(
  id TEXT PRIMARY KEY, title TEXT NOT NULL, url TEXT NOT NULL, body TEXT NOT NULL);
```

`body` is plain text with links written `[label](target)`. A target that is
another document's `id` is an internal link and can be passed to
`knowledge_read`; `http(s)` targets are external. `url` is the canonical
address of the document at its source, or empty.

`documents_fts` is an external-content FTS5 table over `title` and `body`.

## Structured tables

A pack may define any number of tables. Names are lowercase identifiers of at
most 64 characters and may not collide with the tables in this document.
Column types are `text`, `integer` or `real`.

```sql
CREATE TABLE pack_tables(name TEXT PRIMARY KEY, description TEXT NOT NULL);
CREATE TABLE pack_columns(
  table_name TEXT, position INTEGER, name TEXT, type TEXT, unit TEXT, description TEXT,
  PRIMARY KEY(table_name, position));
```

`unit` and `description` are what lets a model write a correct query and state
a figure with its unit, so builders must fill them in.

Readers run model-written SQL under these rules: the file is opened read-only,
one statement only, the SQLite authorizer permits reads and built-in functions
and nothing else (no writes, `ATTACH`, pragmas or extensions), results are
capped by row count and cell size, and a query is stopped after 10 seconds.

## Knowledge graph

```sql
CREATE TABLE entities(
  id TEXT PRIMARY KEY, label TEXT NOT NULL, description TEXT NOT NULL,
  aliases TEXT NOT NULL, claim_count INTEGER NOT NULL DEFAULT 0);
CREATE TABLE properties(id TEXT PRIMARY KEY, label TEXT NOT NULL);
CREATE TABLE claims(
  entity TEXT NOT NULL, property TEXT NOT NULL, value TEXT NOT NULL,
  value_entity INTEGER NOT NULL, unit TEXT NOT NULL, qualifier TEXT NOT NULL);
```

`aliases` is newline-separated. A claim's `value` is either a literal or, when
`value_entity` is 1, the id of another entity. `qualifier` is free text such as
the date a figure applies to. `entities_fts` indexes `label` and `aliases`.

## Reproducible builds

The writer produces byte-identical files for identical input: fixed page size,
no journal, rows inserted in the order given, a final `VACUUM`, and no
timestamps in the file. Builders must feed rows in a stable order and take the
`version` and `snapshot` from their inputs, not from the clock.

## Registry index

A registry is a JSON document at an address the user configures (Manage →
Knowledge bases, or the `BRAZIER_KNOWLEDGE_REGISTRY` environment variable).
Brazier ships with no registry address.

```json
{
  "spec_version": 1,
  "generated_at": "2026-11-01T00:00:00Z",
  "packs": [
    {
      "id": "geonames", "version": "2026.10", "title": "GeoNames",
      "category": "geography", "snapshot": "2026-10-01",
      "license": "CC BY 4.0", "attribution": "GeoNames",
      "documents": 0, "tables": 3, "entities": 0,
      "file": {
        "url": "packs/geonames-2026.10.bkp.zst",
        "bytes": 123, "sha256": "…",
        "compression": "zstd",
        "unpacked_bytes": 456, "unpacked_sha256": "…"
      }
    }
  ]
}
```

Each entry repeats the pack's `pack_meta` fields, so clients can show
versions, licences and partitions without downloading anything.

Rules a client enforces:

- The registry address is `https`, or `http` on a loopback address for local
  testing. No credentials in the address.
- Redirects are not followed, for the index or for pack files, and the index
  may be at most 16 MB.
- Ids starting `import-` are reserved for collections built on the user's
  machine; a registry pack may not use one.
- `file.url` is relative to the index or absolute. An absolute address must be
  on the registry's own origin or on a host the user listed as a download host.
- `compression` is `zstd` or `none`.
- The download is checked against `bytes` and `sha256`; the unpacked file
  against `unpacked_bytes` (decompression stops past it) and
  `unpacked_sha256`; and the pack's own `id` and `version` must match the
  entry. Only then is it installed.

## Local use without a registry

- `POST /api/v1/knowledge/imports` builds a pack from a folder of HTML,
  Markdown or text files on the daemon's machine. Nothing is fetched. This is
  the route for sources Brazier does not redistribute.
- A `.bkp` file placed in `<data dir>/knowledge/packs/` and named `<id>.bkp`
  is picked up as an installed pack.

## Feature flag

Knowledge packs are off by default. The daemon reads `BRAZIER_KNOWLEDGE_PACKS`:

| Value | Effect |
| --- | --- |
| unset, empty, `0`, `off` | No pack feature: no registry, installs, imports, pack tools or pack UI. |
| `all` (or `1`, `true`, `on`) | Every pack the registry lists is offered. |
| `geonames,rfc` | Only the named pack ids are offered; imports of the user's own files are also on. |

With the flag off the `knowledge_query` and `knowledge_entity` tools are not
offered to models, installed packs are not served, and the pack routes answer
404 (`GET /api/v1/knowledge/packs` answers `{"enabled": false}` so clients can
hide the section). Kiwix archives are not packs and are unaffected.

## Building packs

Packs and registry indexes are built with `brazier-pack`, which lives in
[brazier-knowledge](https://github.com/dylancvdean/brazier-knowledge) along
with the status of each roadmap source.
