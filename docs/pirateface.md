# Pirate Face

Both desktop UIs offer Hugging Face / Pirate Face under **Download Models**.
Download the model list once, then search it offline and use **Update Model List**
to fetch a newer build. The daemon downloads the official
`pirateface/magnet-index` torrent. Dated additions and removal lists are applied
in order; failed verification leaves the previous catalogue intact.

Before the first model or index download, choose whether to seed completed
downloads. The **Seed completed downloads** toggle saves that choice on the host
and covers both models and index torrents. Turning it off stops completed
torrents; turning it on resumes only torrents stopped by that toggle, preserving
manual pauses and ratio limits. While downloading, torrents still upload pieces
to peers. Existing installations ask too, rather than assuming consent.

The offline list ranks all matching entries before applying the display limit.
It uses the selected host's GPU/RAM budget, platform compatibility, the same
hardware-tier recommendations as Hugging Face discovery, and preferred Unsloth
quantizations. Known fits precede unknown sizes and oversized models. The index
does not publish popularity or file sizes: estimates from model parameter counts
and quantization names are labelled, and GGUF families without a named quant are
estimated at Q4. Choose files to check fit against actual download sizes.
Curated picks respect pinned quants such as Bonsai's Q1_0; tier-selected families
whose fitting quant cannot be established offline remain visible with unknown
size rather than being incorrectly rejected using a Q4 assumption.

Choose a model, its torrent variant, and its files. Select every shard of a split
GGUF, or all weights, configuration, and tokenizer files for an MLX snapshot.
Downloads stay separate from the library until torrent verification and published
SHA-256 checks finish. GGUF and MLX can be installed into the library; other
formats can be kept in torrent storage. Installation creates an independent copy.

The embedded librqbit client provides DHT and tracker discovery, selective file
downloads, pause/resume, rechecking, transfer and peer statistics, upload/download
limits, and a seeding ratio target. State survives daemon restarts. Torrents
continue while the selected host's daemon runs. **Remove · Keep Files** stops
tracking a torrent without deleting its data or installed models. A 20 GiB free
space reserve is required. No firewall, router, or startup settings are changed.

If a swarm stalls, **HTTP Fallback** obtains missing files from the exact Hugging
Face revision and validates SHA-256 before rechecking and seeding. Completed
files are reused; an interrupted HTTP file restarts when fallback is selected
again. The engine uses the torrent's v1 hashes for hybrid torrents; BEP 52
per-file swarms and community publishing are not implemented.

**Seed Existing HF Files** checks Brazier's Hugging Face download directories and
the standard HF hub cache (`HF_HUB_CACHE`, `HF_HOME`, or `~/.cache/huggingface/hub`).
Every selected file must match Pirate Face's published SHA-256. Missing or
mismatched files stop the operation; this action never downloads payload data.
Verified seed copies protect the original HF files from torrent writes. For a
model not yet listed, use the official `pf seed` publishing workflow; publishing
requires a community account key.

Some model licenses require acceptance on Pirate Face. Accept those terms on
the model page and save your community key from Pirate Face Settings. The key is
stored privately on the host and sent only to Pirate Face. Public models need no
account. Peer sharing exposes your public IP address and uses upload bandwidth;
both UIs show this before joining a model swarm.

Integration references:

- https://pirateface.co/skill.md
- https://pirateface.co/skills/pirateface-community-seeding/SKILL.md
- https://github.com/pirateface/pirateface_cli (`pirateface/index/mirror.py` and `shards.py`)

# Experimental voice builds

Voice is disabled by default. Its implementation is retained. Enable it at build
time with `cargo build -p brazierd --features voice` and
`BRAZIER_ENABLE_VOICE=1 pnpm --filter @brazier/desktop build` or
`BRAZIER_ENABLE_VOICE=1 swift build --package-path apps/macos`.

Default builds hide Voice navigation, onboarding, recommendations, and settings,
and reject `/api/v1/voice/*` requests even if a previous version enabled the mode.
Chat audio attachments and transcription remain available.
