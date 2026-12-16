# Third-party engines

The built-in registry and external OpenAI chat and embeddings adapters are implemented. Manage
can register Strata and Rapid-MLX, select pinned catalog weights and stream chat
through the daemon. The bundled Strata and Rapid-MLX manifests download pinned sources and set up managed environments from one action on their supported hosts. Strata builds its Metal or CUDA engine locally. External installs can still use existing executables on the host. The local-binary installer
copies digest-pinned executables into managed storage and supports offline rollback.
The signed index reader is available for release builds. The default catalog
contains the bundled recipes until a feed and release key are provisioned.
The 16 GiB M1 smoke run used Rapid-MLX with Qwen3-0.6B and verified chat after
restart with zero model bytes to fetch. Qualification for the Qwen4 MTP path
and Strata SSD expert reads is pending on the larger hosts. See the
[authoring and qualification guide](engines.md) for the implemented interface.

Model-specific, heavily tuned inference engines appear faster than Brazier can
ship them. This plan lets anyone package an engine so that `brazierd` can
install, launch, supervise, and route to it like a built-in. Brazier does not
have to ship or review the engine's code.

## Built-in runtime baseline

Built-ins have dedicated implementations in the runtime:

- `engine_registry.rs` maps model-id prefixes (`gguf:`, `mlx:`,
  `vllm:`, `whisper:`, `sdcpp-image:`, …) to engine ids.
- `Runtime` in `engine.rs` activates, deactivates, and resets engines through
  engine-specific state. Inventory activation and deactivation resolve the
  registered runtime slot. Inference and residency still use dedicated backends.
- `RuntimeSettings` has a field for each engine (`vllm_python`, `mlx_lm_python`,
  `whisper_binary`, `streaming_asr_python`, …), and each one needs its own UI in
  every client.
- `engine-recipes/*.json` are compiled in with `include_str!`. They only
  describe how to check out and build an engine, not how to run it or talk to
  it.

Most of these engines already work the same way. The daemon reserves a loopback
port, starts a subprocess, waits for health, and then speaks OpenAI-compatible
HTTP to it; llama.cpp, MLX, and vLLM all do this. Remote OpenAI-compatible
connections reuse the same client path. Third-party engines should use this
path too.

## Design

An engine is a package: a directory with an `engine.json` manifest. The
manifest is data, not code. It says how to install the engine, how to launch
it, which wire protocol it speaks, which models it can serve, what it can do,
and which settings it takes. The daemon has one generic adapter, the process
engine, that drives any manifest. Built-in engines move behind the same
registry, so routing, residency, and the clients stop special-casing engine
ids.

Engines always run as separate processes. A crash, leak, or hang stays in the
engine's process and cannot take down the daemon. That is the main reason not
to have in-process plugins (dylibs or WASM).

### Packaging a model-specific executable

A recipe can launch any executable supported by the host. An HTTP server or
BEP worker that already implements a supported operation can be the entry
point directly. For a one-shot CLI, Python API, or proprietary wire format,
the recipe author ships a small adapter as the entry point. Brazier supervises
that adapter. The user installs both pieces in one plan.

For example, a transcription adapter receives a BEP request with a staged
audio path, invokes the CLI with the exact model and input paths as separate
arguments, checks its exit status, translates the transcript into BEP events,
and emits a terminal event. It must propagate cancellation to the CLI, keep
descendants in the supervised process group, and send diagnostic output to
stderr. The adapter and its dependencies are versioned and pinned alongside
the executable. The daemon never guesses what arbitrary stdout means.

### Manifest

```json
{
  "manifest_version": 1,
  "id": "sglang.sglang",
  "display_name": "SGLang",
  "version": "0.5.2",
  "publisher": "sglang",
  "homepage": "https://github.com/sgl-project/sglang",
  "license": "Apache-2.0",
  "kinds": ["chat"],
  "platforms": [
    { "os": "linux", "arch": "x86_64", "accelerators": ["cuda"] }
  ],
  "install": {
    "method": "python",
    "python": ">=3.10,<3.13",
    "requirements": ["sglang[all]==0.5.2"]
  },
  "launch": {
    "argv": [
      "{python}", "-m", "sglang.launch_server",
      "--model-path", "{model_path}",
      "--host", "127.0.0.1", "--port", "{port}",
      "--context-length", "{context_size}",
      "{settings.extra_args...}"
    ],
    "env": { "HF_HUB_OFFLINE": "1" },
    "health": { "path": "/health", "ready_timeout_secs": 600 },
    "models_per_process": 1
  },
  "protocol": { "type": "openai-chat", "tool_calls": "openai", "reasoning": "reasoning_content" },
  "models": {
    "match": [
      { "files": ["config.json", "*.safetensors"], "config": { "architectures": ["*ForCausalLM"] } }
    ]
  },
  "capabilities": {
    "input_modalities": ["text"],
    "output_modalities": ["text"],
    "streaming": true,
    "tools": true,
    "reasoning": true
  },
  "secrets": [],
  "settings": {
    "engine": { "type": "object", "properties": {
      "mem_fraction_static": { "type": "number", "minimum": 0.1, "maximum": 0.95, "default": 0.85,
        "title": "GPU memory fraction", "arg": ["--mem-fraction-static", "{value}"] }
    } },
    "model": { "type": "object", "properties": {} }
  }
}
```

A store recipe has its own publisher-qualified `id`, which is the engine id
used for installation, settings, pins, and routing. Independent recipes for
the same upstream executable use distinct ids and can coexist. One recipe
can contain several named platform variants under that id. The single-target
form above is shorthand for one default variant.

Each variant declares host constraints (OS, architecture, accelerator and,
where relevant, device generation, driver/runtime ranges and memory), its
install artifacts and dependency lock, and any launch overrides. The daemon
checks the host before downloading, selects the first compatible variant in
author-declared order, and includes the selected variant and resolved hashes
in the review plan. A missing required probe yields an explanation and an
unverified status. An incompatible target is ineligible. Browse can explain
either result. For Python, pin transitive distributions and hashes per
variant. For source builds, pin source revisions and fetched build inputs.

The fields:

- **`id`**: `{publisher}.{name}`, lowercase `[a-z0-9-]` in each part. The
  community index reserves ids, so two listed engines can't collide. A locally
  installed, unlisted engine is still loaded under its own id, but an id that
  matches a listed engine from another source is refused. Bare ids such as
  `llama.cpp`, `mlx-lm`, and `vllm` are reserved for built-ins.
- **`kinds`**: any of `chat`, `embeddings`, `image`, `video`,
  `transcription`, `streaming-transcription`, `speech`. Realtime full-duplex
  voice stays built-in for now.
- **`platforms`**: where the engine can be installed. Manage offers compatible variants and explains why other variants are unavailable.
- **`install.method`**:
  - `prebuilt`: a per-platform archive URL with its sha256.
  - `python`: a managed Python environment with pinned requirements, as
    MLX and vLLM use today.
  - `recipe`: inline `BuildRecipe` steps, built through the existing
    build-plan review flow.
  - `external`: the user points at an existing binary or environment.
- **`launch`**: an argv/env template. Template values are resolved by the
  daemon, and each value is passed as its own argument, never through a shell.
  - Daemon values: `{port}`, `{python}`, `{engine_dir}`, `{model_path}`,
    `{model_ref}`, `{scratch_dir}`.
  - The shared runtime controls every client already has: `{context_size}`,
    `{gpu_layers}`, `{threads}`, `{batch_size}`.
  - Declared settings, as `{settings.<name>}`.
  - `{settings.extra_args...}` expands a reviewed list of extra arguments, as
    vLLM's extra arguments do today.
  - For HTTP the daemon selects a port and requires the entry point to bind to loopback.
- **`protocol`**: see [Protocols](#protocols).
- **`models.match`**: rules that let the engine claim models in the shared
  model library. Downloads offers only entries in the installed recipe catalog. A rule matches on file globs and
  on `config.json` keys such as `architectures`, `model_type`, or
  `quantization_config.quant_method`. A rule can also say `"format": "exl3"`. For a tuned executable that only
  supports particular weights, allow an exact repository id and revision or
  verified local artifact digest. A matching architecture alone is insufficient
  when the recipe requires a particular checkpoint.
- **`capabilities`**: uses the `ModelCapabilities` shape from
  `brazier-protocol`. It is a ceiling, not a promise. See
  [Capabilities](#capabilities).
- **`secrets`**: credentials the engine asks for, such as `huggingface`. The
  user approves each one at install. By default an engine gets no daemon
  credentials, and its environment is scrubbed of anything Brazier itself
  holds.
- **`settings`**: see [Settings](#settings).

### Recipe-owned model downloads

Installing a recipe adds its display name to the engine list in Downloads,
even on a machine with no local weights. Selecting it opens the recipe's
model and component choices in place of the Hugging Face search bar. With
one model, show its choices immediately. With several, show a model selector
first. Installing the engine and downloading a model are separate actions.

The recipe author defines every offered model, source, file, label, and
allowed combination in `models.catalog`. Each entry has a stable model id.
Named sources identify Hugging Face repositories at immutable commits. Common
files are always included. Each group specifies how many options the user
may select, and selecting an option includes **all** its files. Separate
groups let a user choose a quant and independently add a drafter or projector.
File sets can span repositories. For example, this catalog entry uses
illustrative sources and revisions:

```json
{
  "id": "vision-3b",
  "label": "Vision 3B",
  "sources": {
    "base": { "repo": "example/vision-3b-gguf", "revision": "1111111111111111111111111111111111111111" },
    "draft": { "repo": "example/vision-3b-drafter", "revision": "2222222222222222222222222222222222222222" }
  },
  "files": ["base:tokenizer.json"],
  "groups": [
    { "id": "quant", "label": "Weights", "min": 1, "max": 1, "options": [
      { "id": "q4", "label": "Q4", "files": ["base:model-Q4.gguf"] },
      { "id": "q8", "label": "Q8 (two shards)", "files": ["base:q8/part-1.gguf", "base:q8/part-2.gguf"] }
    ] },
    { "id": "drafter", "label": "Speculative decoding", "min": 0, "max": 1, "options": [
      { "id": "small", "label": "Small drafter", "files": ["draft:drafter.gguf"] }
    ] },
    { "id": "projector", "label": "Vision", "min": 0, "max": 1, "options": [
      { "id": "fp16", "label": "FP16 projector", "files": ["base:mmproj-f16.gguf"] }
    ] }
  ]
}
```

File references use `source:relative/path`. An option may declare
`requires` and `conflicts_with` lists of qualified `group.option` ids in
the same entry. Clients explain unmet constraints and the daemon validates
the selection again. Manifest validation rejects dangling references,
unsafe paths and entries with no valid selection. Clients render the recipe's
labels and bounds generically so new component types need no client changes.

Recipe authors can supply ordered recommended presets. Each names a catalog
model, its component choices and launch defaults, plus optional minimum
host RAM, dedicated GPU memory or unified memory in GiB. Evaluate against
the inference host. Never add unified memory to itself as RAM and VRAM.
Preselect the first eligible preset whose thresholds match. Show the
author's recommendation and let users choose another compatible option.
When no rule matches or memory is unknown, present the catalog for manual
selection. Keep hard platform constraints and available disk checks separate.

A recipe can name a selected file or directory and bind it to a launch
argument. Optional components contribute their whole argv group only when
selected. This lets an SSD engine receive the exact checkpoint path and
offload flags, and an MLX engine receive its model directory.

The daemon resolves the selection into an immutable download plan. Show
selected files, bytes available locally, bytes to fetch and gated-repository
access requirements before starting. Use the daemon's Hugging Face connection
for gated downloads. Extend the persistent download queue with a recipe model
job that records the resolved revisions, file paths, expected digests and
destination layout. Resume that same plan after interruption, reuse verified
shared artifacts across recipes, and publish the selected bundle only after
every selected file verifies. An unchecked option contributes no files.

Expose the bundle as a local directory at `{model_path}`, with files under
their source alias and original relative path. Give wrappers a daemon-written
selection descriptor via `{model_selection_path}` with model id, selected
group/option ids and resolved local paths. Persist the selection with the
installed model so launch, retry and rollback use the same files. Derive the
model ref for catalog installs from the catalog id and a digest of the
resolved selection so different quants and component combinations can coexist.
Probe capabilities for that selection, including vision with a projector.
Removing a recipe keeps downloaded model artifacts in the shared library.

### Model ids and routing

A model served by an extension engine gets the id `ext:{engine-id}/{model-ref}`,
for example `ext:sglang.sglang/Qwen/Qwen3-32B`. Engine ids can't contain `/`, so
the first `/` always separates the engine from the model. This follows
`remote:{connection}/{model}`.

`engine_for_model_id` becomes a lookup in an `EngineRegistry`. The registry
knows the built-in prefixes and the `ext:` namespace, so adding an engine never
changes routing code. A model in the shared library that more than one engine
claims has one id per engine, and the model picker groups them as "run with …".
First filter by requested operation, required capabilities, model match and compatible host variant. Among eligible engines the default order is: the user's pin for that model, then
the built-in engine, then the first installed engine in alphabetical order.

### Protocols

`protocol.type` decides which client the daemon uses:

| Type | Used for | Daemon client |
|---|---|---|
| `openai-chat` | chat, embeddings | streaming chat for chat requests, a separate embeddings request and vector decoder for embeddings |
| `openai-images` | image | `/v1/images/generations`, results fed into the Generate pipeline |
| `openai-audio` | transcription, speech | `/v1/audio/transcriptions`, `/v1/audio/speech` |
| `bep` | anything else | Brazier Engine Protocol, below |

For `openai-chat` the manifest also says how the engine reports structured
output, because servers differ:

- **`tool_calls`**: `openai` if the server parses tool calls into structured
  calls, or `none`. Agent and Computer modes need `openai`.
- **`reasoning`**: `reasoning_content`, `think-tags`, `harmony`, or `none`.
  These reuse the parsers the built-ins already have.

**Brazier Engine Protocol (BEP)** is for engines that aren't OpenAI-shaped: a
custom diffusion pipeline, an ASR model with its own decoder, a research
runtime with only a Python API.

- **Transport**: newline-delimited JSON over the child's stdin and stdout.
  Engine logs go to stderr.
- **Engine sends**: a `hello` message with its protocol version, engine
  version, and probed capabilities.
- **Daemon sends**: `load`, `generate`, `transcribe`, `generate_image`,
  `embed`, `cancel`, `unload`, and `shutdown`, each with a request id.
- **Events back**: these mirror `StreamEvent`. They are `load_progress`,
  `prefill_progress`, `content`, `reasoning`, `tool_call_delta`,
  `transcript`, `artifact`, `stats`, `error`, and `end`.
- **Binary data**: images, audio, and outputs go through files in a
  per-request `{scratch_dir}`, not inline base64. The daemon hydrates
  attachments there and collects artifacts from there.
- **Versioning**: the protocol has a major and a minor version. The daemon
  refuses an engine that speaks a newer major version and ignores fields it
  doesn't know.

Each advertised operation needs a defined request, input and result type,
cancellation semantics and an end-to-end test. Include distinct speech and
video generation requests. Streaming transcription needs audio chunks,
end-of-input, partial and final transcripts, and bounded buffering. Enable
each operation in the catalog only after its daemon and client paths pass.
Full-duplex voice remains a separate future protocol extension.

Small SDKs (`brazier-engine` for Python, a `brazier-engine` crate for Rust)
implement the framing, so wrapping a custom pipeline is about one handler
function per request kind.

### Lifecycle and supervision

The process engine reuses what `vllm.rs` and the llama.cpp server path already
do:

- **Start**: reserve a loopback port, start the process in its own process
  group, and poll health until ready or until `ready_timeout_secs` passes.
  BEP engines are ready when they send `hello`.
- **Logs**: diagnostic output (stderr only for BEP) goes to `<data-dir>/logs/engines/{id}.log`,
  rotated, and are included in support bundles.
- **Residency**: the engine participates in `ModelResidency` like any local
  engine. JIT loading, idle unload, and "one heavy model at a time" apply.
  `models_per_process` says whether a model swap needs a restart.
- **Cancellation**: dropping the HTTP stream, or sending BEP `cancel`. An
  engine that doesn't stop within a grace period is killed and marked
  unhealthy.
- **Crashes**: the request fails with the engine's last log lines, the model
  shows "engine crashed", and the next request restarts the engine. After
  repeated crashes there is a backoff and the model is marked failed until the
  user retries.
- **Shutdown**: the daemon terminates every engine process group when it
  exits, so nothing is orphaned across restarts.

### Capabilities

The manifest's `capabilities` is the most the engine can do. After launch the
daemon takes the intersection with what it can observe:

- `/v1/models` metadata
- the BEP `hello`
- the model's own config: modalities, context length, chat template tool
  support

Publish supported operations on each model descriptor so pickers can select chat, embeddings, image, video, transcription or speech directly. That intersection is what clients see in `ModelDescriptor.capabilities`.
Requests that need a capability the model lacks fail before inference, as they
do today. `computer_use` is never self-declared. It needs the conformance
suite's computer-use check to have passed for that engine and model family.

### Settings

Engine-specific options never become `RuntimeSettings` fields:

- **Schema**: `settings.engine` and `settings.model` are a small JSON Schema
  subset (string, number, integer, boolean, enum, string list). Each property
  can have a title, description, default, and bounds, plus the
  Brazier-specific `arg` and `env` keys that template the value into the
  launch.
- **Storage**: engine-scope values live in
  `<data-dir>/engines/{id}/settings.json`. Model-scope values live in the
  existing per-model settings under `engine_options.{id}`.
- **Validation**: values are checked against the schema on write. An unknown
  key is rejected, so a typo can't silently do nothing.
- **Clients**: Electron and Native render the schema generically, so a new
  engine needs no client release. The shared controls (context, temperature,
  reasoning, max tokens) keep their dedicated UI and reach engines through the
  standard placeholders and request fields.

Built-in engine settings move into the same schema shape over time (phase 5).
Until then they stay where they are.

## Installation and distribution

Engines install under `<data-dir>/engines/{id}/{version}/`, with a `current`
pointer, so both Electron and Native see the same installs through the shared
daemon.

- **Sources**:
  - an entry in the community index;
  - a URL to an `engine.json`;
  - a git repository with `engine.json` at a pinned revision;
  - a local folder in developer mode, used in place so edits apply on
    restart.
- **Install** shows the full plan before anything runs: what is downloaded
  with its hashes, the requirements or build steps, the launch command, the
  requested secrets, and the trust warning. This is the same review the
  build-plan flow uses for source builds.
- **Upgrades** install side by side and switch `current` when the engine is
  idle and a staged smoke inference passes for the selected model and
  operation. Run the candidate under supervision before switching the pointer
  atomically. Failure leaves the previous version selected and restartable.
  On first install, distinguish installed from verified ready until the first
  operation-specific smoke test passes, and surface actionable failures. If
  no model is selected yet, defer verification until one is chosen.
  The previous version is kept for one-click rollback until the next
  upgrade.
- **Removal** deletes the engine directory and its settings. Models in the
  shared library stay. The `ext:` ids that pointed at it disappear from the
  model list, and conversations keep their history.

### Install in Brazier

Publish an HTTPS recipe page on the store's domain that works in a normal
browser and shows supported models, platforms, and how to get Brazier.
Its **Install in Brazier** button opens the desktop app using the public URI
form `brazier://install/engine/publisher.name`. Register the handler in
the shipped macOS, Windows and Linux packages and handle links on both cold
start and while running. Where Electron and Native coexist, either selected
handler must resolve the same recipe through the shared daemon.

Resolve the publisher-qualified id through the signed index. Accept exactly
this route and a valid id. Reject unknown routes, additional arguments and
unlisted ids. The app displays the normal install plan for the target host
and waits for approval. Reopening an installed recipe takes the user directly
to its options in Downloads. The website remains usable when there is no
handler or the browser declines to open it.

OS association is local and users can change handlers. Before publishing
the scheme, check the IANA registry and pursue provisional registration
under RFC 7595. The HTTPS recipe page is the canonical shareable address.

### Community index

The index is a separate repository (working name `dylancvdean/brazier-engines`).
It holds one reviewed manifest per recipe id and a generated `index.json`.

- **Entries**: each entry pins the manifest's sha256 and, for every install
  artifact, its URL and sha256 or a git revision.
- **Signing**: CI validates each entry with `brazierd engine validate` and
  the mock-backed conformance checks. The index is then signed with an
  Ed25519 key whose public half is compiled into `brazierd`, and the daemon
  refuses an index whose signature doesn't verify. Key rotation means
  shipping a new public key in a daemon release while the old one stays
  accepted for one release.
- **Updates**: the daemon fetches the index when Manage opens and at most
  once a day. It never installs or upgrades anything on its own. It shows
  "update available".
- **What listing means**: the manifest was reviewed and the artifacts are
  pinned, so what you install is what was reviewed. It does not mean the
  engine's code was audited. Manage says so.

Brazier doesn't host third-party binaries. Artifacts stay at their
publishers' URLs, pinned by hash.

## Trust model

Decision: extension engines run unsandboxed, with the user's privileges, like
the built-ins. The protection is informed consent and pinning, not
isolation.

- **Install warnings**: every install shows that the engine runs native code
  with full access to the user's account. The wording is stronger for
  unlisted sources (URL, git, local) than for index entries.
- **Daemon credentials** — Brazier constructs a clean environment and passes
  only explicitly approved secrets. Install steps, wrappers, and engines can
  read files and use network resources accessible to the user's account.
  Install review discloses this access for listed and unlisted recipes.
- **Network exposure** — Brazier supplies a loopback endpoint for HTTP engines
  and routes client requests through the daemon. An unsandboxed executable
  can open additional listeners or outbound connections.
- **Pinning**: a hash or revision mismatch at install or upgrade aborts the
  operation.

Sandboxing can be added later without changing the manifest: the agent
sandbox code (`agent_sandbox.rs`, `agent_sandbox_windows.rs`) already
implements bwrap, Seatbelt, and AppContainer launches.

## Clients

These management API additions are all additive under `/api/v1`:

- `GET /engines`: installed and available engines, each with its manifest
  summary, source, trust state (listed, unlisted, developer), install status,
  health, active model, versions, and probed capabilities.
- `POST /engines/install-plan` and `POST /engines/install`: plan first, then
  confirm with the plan's hash, as source builds work now.
- `POST /engines/{id}/upgrade`, `/rollback`, `DELETE /engines/{id}`.
- `GET/PUT /engines/{id}/settings` with the schema included.
- `GET /engines/{id}/logs`.
- `GET /engines/{id}/models/catalog` returns model choices for the installed
  recipe version. `POST /engines/{id}/models/download-plan` resolves a
  selection. `POST /engines/{id}/models/download` accepts the reviewed plan
  hash and returns a download queue job id.

**Electron and Native Manage**: an Engines section lists installed engines,
with their trust badge, health, and logs, and has a Browse view of the index.
Both render the install-plan review and the settings schema generically. The
model picker and model library show which engine serves each model.

**All clients** select models by descriptor operations and capabilities.
Migrate prefix-based chat, Generate, Voice and settings selectors, including
Electron and mobile. Keep legacy prefix inference only for older daemons
that omit operation metadata. Cover extension ids in each relevant picker.

## Developer tooling and testing

- `brazierd engine validate <dir>`: checks the schema, placeholders,
  platforms, and settings schema, and reports clear errors.
- `brazierd engine run <dir> --model <path-or-ref>`: installs into a
  throwaway prefix, launches, waits for health, and opens a REPL-style smoke
  chat.
- `brazierd engine conformance <dir> --model …` runs a qualification suite
  against a real model. It checks:
  - streaming deltas and the stream end;
  - cancel latency;
  - stats;
  - error shapes for bad requests;
  - load and unload;
  - restart after a kill.

  Each claimed capability also has a check: tool-call round trip, image input,
  reasoning separation, transcription, image output, and computer use. The
  output is a JSON report that index entries can include as "qualified on" with
  hardware notes. Show “tested on” only for a real report identifying the
  recipe version, variant, executable digest, model revision or digest,
  operation and hardware/runtime configuration. Keep a host constraint match
  and a mock CI pass distinct from this evidence.
- **Mock engine**: an in-repo mock under the brazier-runtime test fixtures
  speaks both `openai-chat` and `bep` with scripted, deterministic responses.
  Runtime tests use it to cover:
  - routing;
  - capability intersection;
  - settings templating;
  - crash recovery;
  - cancellation;
  - install-plan hashing.

  CI never needs a GPU or a real model.
- `docs/engines.md`: an authoring guide, with templates for the
  OpenAI-server, Python BEP, and Rust BEP cases.

## Versioning

- **`manifest_version`**: an integer. The daemon accepts versions it knows
  and refuses newer ones with "update Brazier to use this engine". Additive
  fields don't bump it.
- **BEP**: major and minor versions are negotiated in `hello`.
- **Index**: the index records the minimum `brazierd` version for each
  entry, and Manage hides entries the running daemon can't use.
- **Management API**: additions only, so older Electron, Native, and mobile
  builds keep working against a newer daemon. They just don't show the
  Engines UI.

## Phases

| Phase | Scope | Done when |
|---|---|---|
| 0. Registry seam | Register existing built-in dispatch behind a registry and preserve existing model ids | Existing callers and tests pass. Built-ins can migrate individually |
| 1. Two LLM recipes | Qualify one mixture-of-experts LLM that streams expert weights from SSD and one Qwen checkpoint served by a model-tuned MLX engine on Apple silicon. Pin the engine revision, model selection, startup options and test hardware for each. | For each recipe, install on a clean supported host, select the memory-recommended preset in Downloads, stream a chat response, cancel, restart and chat offline. Verify actual SSD expert reads on a cold run for the first recipe and the intended Qwen-specific MLX path for the second. Exercise optional components, interrupted download, reuse with zero model bytes transferred, and failed-upgrade recovery across the pair. |
| 2. Product surface | Generalize install variants, model matching, settings and Manage in Electron and Native. Migrate operation selectors across clients. Ship real conformance for the first two operations | Independent recipes for one upstream engine coexist. A model pin selects an eligible recipe. Authors can reproduce qualification results |
| 3. Index | Signed index, submission review, Browse, Install in Brazier links, qualification display and updates | Listed compatible recipes install with one confirmation. Tampered artifacts are refused. A real qualification report identifies the tested configuration. Test the install button on cold start, with Brazier running, already installed, and with no handler |
| 4. Remaining operations | Complete BEP SDKs, HTTP image/audio adapters, embeddings, image, video, speech, transcription and streaming transcription contracts and authoring guides | Each enabled operation passes a real model test through its normal consumer, including cancellation and the expected output type |
| 5. Built-ins | Move suitable built-ins and settings to manifests incrementally | Existing tools, model ids, saved settings and workflows continue to work |

### Implementation sequence for the first two recipes

Deliver phase 1 through the normal Downloads and chat flows. Both recipes
exercise the same chat operation. A second operation in phase 2 needs its own
request and result contract and a real consumer test.

| Change | Integration point | Acceptance check |
|---|---|---|
| Built-in registry | Keep the public `runtimes::engine_for_model_id` entry point. Look up the inventory slot separately from the model namespace so WhisperKit and shared voice engines keep their existing activation behavior. | Existing bindings resolve, including external library ids. Unknown engines cannot activate a slot. Remote models still resolve through their connection. |
| Manifest and install plan | Add versioned manifest types and validation to the runtime. Use the same validator in the CLI and daemon. Resolve a local recipe on the inference host, using the existing build-plan machinery for source steps. | A fixture produces a reviewable plan. Changing an artifact, variant, launch argument or requested credential invalidates approval. If another install changes the current version after review, the stale plan requires fresh approval. |
| Model selection and download | Add the installed recipe catalog and plan endpoints, then a recipe job in `download_queue.rs`. Persist the resolved selection before fetching. Expose a model descriptor once the complete bundle verifies. | Restart during a multi-file download, finish it, and select another quant sharing a component. Assert the exact files and transferred bytes for each job. |
| Chat adapter | Resolve an installed `ext:` id in `Runtime::resolve_model`. Pass its verified bundle and effective settings to a supervised process and feed the existing chat stream and residency paths. | Drive a deterministic worker through the public chat endpoint. Exercise load, streamed content, cancellation, process exit, restart and idle unload. Unknown recipe ids fail before spawn. |
| Client path | In Electron and native macOS, render the selected recipe's options, reviewed download plan and descriptor-backed chat choice. | On an empty library, install a local recipe, choose a preset, download, select the resulting model and chat. Connect an older client and exercise an existing built-in model. |
| Hardware qualification | Record the upstream executable and weights, immutable revisions, launch arguments, host and measured results for each candidate. Use the phase 1 criteria above on its declared host. | Attach a reproducible report per recipe. Keep either recipe pending if its specialized execution path cannot be observed. |

Select candidate engines before committing to a wire adapter. For each, record
how to invoke the pinned executable outside Brazier, how to establish readiness,
how to stop a request and what evidence identifies the specialized code path.
Use an existing compatible chat endpoint where available. If a candidate needs
a wrapper, include it in the reviewed install and run the same lifecycle tests
against the wrapper and its child process. The pinned recipes are [Strata](../engine-extensions/strata/engine.json) and
[Rapid-MLX](../engine-extensions/rapid-mlx/engine.json).

## Not planned

- In-process plugins (dylib, WASM). Process isolation is the point.
- Sandboxing extension engines by default (see [Trust model](#trust-model)).
- Hosting third-party binaries, or auditing third-party engine code.
- Third-party realtime full-duplex voice engines. vLLM-Omni and Fish MLX stay
  built-in until BEP has a streaming audio channel worth standardizing.

## Open questions

- Who reviews index submissions, and where the index signing key is kept.
- Whether a model claimed by several engines should default to the fastest
  qualified engine for the user's hardware rather than to the built-in.
