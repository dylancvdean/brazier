# Pirate Face

The desktop app offers Hugging Face / Pirate Face under **Download Models**.
Choose **Download Model List** once, then search it offline. After that the
daemon looks for a newer list every six hours, and every 30 minutes after a
failed attempt; **Check for Updates** looks right away. The list is the official
`pirateface/magnet-index` torrent, published about once a week. Parts that have
not changed are reused, dated additions and removal lists are applied in order,
and failed verification leaves the previous list intact. Older list torrents are
removed once the new one is in use.

A new list can only arrive while someone is sharing it. When nobody has for 90
seconds, the page says so, the current list keeps working, and the update
finishes when a peer appears. An exact `owner/model` can be looked up online
without any list.

Before the first model or index download, choose whether to seed completed
downloads. The **Keep sharing finished downloads** toggle saves that choice on the host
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
estimated at Q4. Choose a version to check fit against actual download sizes.
Curated picks respect pinned quants such as Bonsai's Q1_0; tier-selected families
whose fitting quant cannot be established offline remain visible with unknown
size rather than being incorrectly rejected using a Q4 assumption.

**Choose Version** groups a model's files into complete versions, with every
shard of a split GGUF or every file of an MLX snapshot, shows their real sizes,
and marks the one recommended for this computer. **More options** still allows
picking files by hand.

Pirate Face does not store a torrent file for every model it lists. When one is
missing, the daemon asks the people sharing the model for it, for up to ten
seconds, and checks it against the listed hash. Versions that cannot be read are
left out; if none can, the model's row says so and offers Hugging Face instead.
Downloads stay separate from the library until torrent verification and published
SHA-256 checks finish. GGUF and MLX can be installed into the library; other
formats can be kept in torrent storage. Installation creates an independent copy.

The embedded librqbit client provides DHT and tracker discovery, selective file
downloads, pause/resume, rechecking, transfer and peer statistics, upload/download
limits, and a seeding ratio target. State survives daemon restarts. Torrents
continue while the selected host's daemon runs. **Remove** stops
tracking a torrent without deleting its data or installed models. A 20 GiB free
space reserve is required. No firewall, router, or startup settings are changed.

If nobody shares a model for 90 seconds, the daemon switches once, by itself, to
the exact Hugging Face revision for the missing files and validates SHA-256
before rechecking and seeding. **Use Hugging Face** does the same at any time.
Completed files are reused; an interrupted file restarts when it is chosen
again. The engine uses the torrent's v1 hashes for hybrid torrents; BEP 52
per-file swarms and community publishing are not implemented.

**Share My Existing Copy** checks Brazier's Hugging Face download directories and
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
the app shows this before joining a model swarm.

Integration references:

- https://pirateface.co/skill.md
- https://pirateface.co/skills/pirateface-community-seeding/SKILL.md
- https://github.com/pirateface/pirateface_cli (`pirateface/index/mirror.py` and `shards.py`)
