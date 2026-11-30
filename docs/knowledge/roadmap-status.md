# Offline knowledge roadmap: status in this repository

What the repository does today for each part of the offline knowledge roadmap,
what waits on infrastructure outside it, and what was and was not checked
about sizes and redistribution. Checked on 2026-11-29.

## What exists

| Piece | State |
| --- | --- |
| Provider interface (`crates/brazier-knowledge`): search, read, tables, SQL, entities | Done; Kiwix archives, packs and local imports implement it |
| Tools: `knowledge_search`, `knowledge_read`, `knowledge_query`, `knowledge_entity`, `wikipedia` | Done, in chat and the agent; every result names source, snapshot, licence |
| Kiwix catalogue, install, title index, link-preserving reader | Done for every Phase 1 source |
| Pack format and reader | Done, [pack-spec.md](pack-spec.md) |
| Registry client: versions, checksums, licences, partitions, updates | Done; address is configuration only, none ships |
| Pack builder and registry publisher (`brazier-pack`) | Done, [builder.md](builder.md) |
| Source adapters | GeoNames, RFCs, Wikidata, generic tables, generic documents. Others below. |
| Local import of the user's own files | Done (HTML, Markdown, text) |
| Desktop and mobile management | Kiwix sources and packs on both; registry address and import on desktop |

No embeddings are used anywhere: Kiwix search is a title index, packs use
SQLite FTS5.

## Waiting on infrastructure

- A build worker that fetches upstream data and runs `brazier-pack`.
- Storage serving the published directory over `https`.
- The registry address, entered in settings or `BRAZIER_KNOWLEDGE_REGISTRY`.
- A schedule: quarterly for dynamic packs, annually for static ones. Each run
  is `build`, `publish`, `index` with a new `--version`; clients show an update
  when the registry's version differs from the installed one.

## Phase 1: Kiwix

All sources install from the upstream catalogue. Sizes are the English
archives the catalogue listed on 2026-11-29, in the flavour Brazier selects.

| Category | Source | Size |
| --- | --- | --- |
| General | Wikipedia (text-only, `nopic`) | 52.7 GB (snapshot 2026-06) |
| General | Wiktionary | 14.8 GB |
| General | Wikivoyage | 0.27 GB |
| General | Wikibooks | 3.5 GB |
| Technical | Stack Overflow | 114.9 GB |
| Technical | Other technical Stack Exchange sites (34) | 28.3 GB together |
| Technical | ArchWiki | 0.04 GB |
| Technical | iFixit | 3.6 GB (snapshot 2025-12) |
| Scientific | WikiMed | 1.05 GB |
| Scientific | Wikiversity | 1.6 GB |
| Scientific | Scientific Stack Exchange sites incl. MathOverflow (23) | 16.2 GB together |
| Legal | Law Stack Exchange, Ask Patents | 0.19 GB, 0.04 GB |
| Literature | Wikisource | 3.9 GB |
| Literature | Wikiquote | 0.4 GB |

About 242 GB for everything in English, of which Stack Overflow and Wikipedia
are 168 GB. Other languages are listed in the app and not counted here.

Licences shown for Kiwix sources come from each archive's own metadata after
install, with the Wikimedia and Stack Exchange defaults before it. Brazier
does not rehost these archives; it downloads them from Kiwix mirrors.

## Phase 2 and 3: packs

"Adapter" says whether `brazier-pack` can build the source today. "Generic"
means the data fits `build tables` or `build documents` after a conversion
script that is not written yet. Sizes of built packs are unknown until the
worker builds them; none of the roadmap's size estimates were verified.

"Licence seen" records what the upstream site stated when fetched on
2026-11-29. It is not legal review. "Not checked" means no statement was
fetched in this work.

| Category | Source | Adapter | Licence seen |
| --- | --- | --- | --- |
| General | Filtered Wikidata | Yes, tested on real entity JSON | CC0 for the data namespaces (Wikidata:Copyright) |
| Technical | RFCs | Yes, tested on the real index and RFC texts | IETF Trust Legal Provisions grant copying and distribution of unmodified documents; older RFCs predate them and were not checked |
| Scientific | arXiv abstracts | Generic documents | Not checked |
| Scientific | PubMed abstracts | Generic documents | NLM terms page says NLM gives no copyright advice on the data; abstracts may be copyrighted by publishers. Unresolved |
| Scientific | OpenStax | Generic documents | Not checked |
| Federal law | USC, CFR, Constitution Annotated, Supreme Court opinions | Generic documents | Not checked |
| State law | Statutory codes, 50 states | Generic documents, one partition per state | Not checked; varies by state |
| Literature | Gutenberg, Standard Ebooks, Perseus | Generic documents | Standard Ebooks states its ebooks are public domain; Gutenberg and Perseus not checked |
| Geography | GeoNames | Yes, tested on the real dump (34,253 places, 252 countries: 4.4 MB pack, 1.6 MB compressed) | CC BY 4.0 (upstream readme) |
| Geography | Natural Earth | No (shapefiles need a converter) | Public domain (terms of use) |
| Economics | FRED, World Bank, UN statistics, Our World in Data | Generic tables | World Bank: CC BY 4.0 by default, some datasets differ. FRED, UN, OWID not checked; FRED series come from third parties with their own terms |
| Nutrition | USDA FoodData Central, Open Food Facts | Generic tables | Open Food Facts: ODbL for the database. USDA not checked |
| Reference | WordNet, chemical properties | Generic tables | Not checked; no chemical data source chosen |
| Phase 3 | arXiv full text, PubMed Central OA | Generic documents, partition by discipline | Not checked; per-article licences |
| Phase 3 | Federal and state case law | Generic documents, partition by court | CourtListener bulk data page says files are free of known copyright restrictions |
| Phase 3 | State administrative regulations | Generic documents, partition by jurisdiction | Not checked |

ODbL and CC BY-SA sources carry share-alike or attribution duties that a
redistributed pack must meet; the pack records licence, licence URL and
attribution, and every tool result shows them, but whether that satisfies each
licence was not reviewed.

## Client-side and external

| Source | Approach | State |
| --- | --- | --- |
| Stanford Encyclopedia of Philosophy | Import a copy the user has | Works through local import. SEP states all rights reserved, so no pack is built or hosted |
| Internet Encyclopedia of Philosophy | Import a copy the user has | Works through local import. IEP is copyrighted by its authors |
| Software documentation | User-configured MCP | Existing MCP support; nothing added |
| Personal documents | Local import with keyword search | Done. No embeddings |
