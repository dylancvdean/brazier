# Third-party engines

Status: plan. Building it starts after the native macOS app lands.

Model-specific, heavily tuned inference engines appear faster than Brazier can
ship them. This plan lets anyone package an engine so that `brazierd` can
install, launch, supervise, and route to it like a built-in. Brazier does not
have to ship or review the engine's code.

## Where engines live today

Each engine is wired into the runtime by hand:

- `runtimes::engine_for_model_id` maps model-id prefixes (`gguf:`, `mlx:`,
  `vllm:`, `whisper:`, `sdcpp-image:`, …) to engine ids.
- `Runtime` in `engine.rs` activates, deactivates, and resets engines through
  `match` arms on those ids, about fifty engine-specific branches in total.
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

The fields:

- **`id`**: `{publisher}.{name}`, lowercase `[a-z0-9-]` in each part. The
  community index reserves ids, so two listed engines can't collide. A locally
  installed, unlisted engine is still loaded under its own id, but an id that
  matches a listed engine from another source is refused. Bare ids such as
  `llama.cpp`, `mlx-lm`, and `vllm` are reserved for built-ins.
- **`kinds`**: any of `chat`, `embeddings`, `image`, `video`,
  `transcription`, `streaming-transcription`, `speech`. Realtime full-duplex
  voice stays built-in for now.
- **`platforms`**: where the engine can be installed. Manage hides an engine
  on a platform it doesn't list, and its models are not offered there.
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
  - The daemon always binds the engine to loopback and always picks the port.
- **`protocol`**: see [Protocols](#protocols).
- **`models.match`**: rules that let the engine claim models in the shared
  model library or the Hugging Face catalog. A rule matches on file globs and
  on `config.json` keys such as `architectures`, `model_type`, or
  `quantization_config.quant_method`. A rule can also say `"format": "exl3"`.
- **`capabilities`**: uses the `ModelCapabilities` shape from
  `brazier-protocol`. It is a ceiling, not a promise. See
  [Capabilities](#capabilities).
- **`secrets`**: credentials the engine asks for, such as `huggingface`. The
  user approves each one at install. By default an engine gets no daemon
  credentials, and its environment is scrubbed of anything Brazier itself
  holds.
- **`settings`**: see [Settings](#settings).

### Model ids and routing

A model served by an extension engine gets the id `ext:{engine-id}/{model-ref}`,
for example `ext:sglang.sglang/Qwen/Qwen3-32B`. Engine ids can't contain `/`, so
the first `/` always separates the engine from the model. This follows
`remote:{connection}/{model}`.

`engine_for_model_id` becomes a lookup in an `EngineRegistry`. The registry
knows the built-in prefixes and the `ext:` namespace, so adding an engine never
changes routing code. A model in the shared library that more than one engine
claims has one id per engine, and the model picker groups them as "run with …".
The default engine is chosen in this order: the user's pin for that model, then
the built-in engine, then the first installed engine in alphabetical order.

### Protocols

`protocol.type` decides which client the daemon uses:

| Type | Used for | Daemon client |
|---|---|---|
| `openai-chat` | chat, embeddings | the existing streaming chat client (llama.cpp/vLLM/remote path) |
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

Small SDKs (`brazier-engine` for Python, a `brazier-engine` crate for Rust)
implement the framing, so wrapping a custom pipeline is about one handler
function per request kind.

### Lifecycle and supervision

The process engine reuses what `vllm.rs` and the llama.cpp server path already
do:

- **Start**: reserve a loopback port, start the process in its own process
  group, and poll health until ready or until `ready_timeout_secs` passes.
  BEP engines are ready when they send `hello`.
- **Logs**: stdout and stderr go to `<data-dir>/logs/engines/{id}.log`,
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

That intersection is what clients see in `ModelDescriptor.capabilities`.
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
  idle. The previous version is kept for one-click rollback until the next
  upgrade.
- **Removal** deletes the engine directory and its settings. Models in the
  shared library stay. The `ext:` ids that pointed at it disappear from the
  model list, and conversations keep their history.

### Community index

The index is a separate repository (working name `dylancvdean/brazier-engines`).
It holds one reviewed manifest per engine and a generated `index.json`.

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
- **Daemon credentials**: engines get none, beyond the secrets the user
  approved at install. Their environment is built from scratch rather than
  inherited, and they never see the daemon's API keys, remote connection keys,
  or pairing material.
- **Network exposure**: engines bind to loopback on a port the daemon
  chooses, and only the daemon talks to them. Clients never reach an engine
  directly, so authentication, remote access, and CORS stay the daemon's
  responsibility.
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

**Electron and Native Manage**: an Engines section lists installed engines,
with their trust badge, health, and logs, and has a Browse view of the index.
Both render the install-plan review and the settings schema generically. The
model picker and model library show which engine serves each model.

**Mobile and remote clients** need no changes. Extension models appear in the
model list with their `engine` field and capabilities, and chat, agent, and
voice route through the daemon as they do for built-ins.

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
  hardware notes.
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
| 0. Registry | Replace `engine_for_model_id` and the `Runtime` match arms with an `EngineRegistry` of adapters, with built-ins as adapters | No behavior change; existing tests pass; adding an engine touches no routing code |
| 1. Process engines | Manifest v1, `openai-chat`, `prebuilt`/`python`/`external` installs, `ext:` ids, lifecycle, logs, mock engine, `engine validate`/`run` | An engine such as SGLang or TabbyAPI installs from a local folder and chats, including tools, from Electron and Native |
| 2. Product surface | Engines API, Manage UI in Electron and Native, install-plan review, settings schema rendering, `models.match` in library and catalog, capability probing | A user installs an engine from a URL, configures it, and picks its models without editing files |
| 3. Index | `brazier-engines` repo, signing, CI validation, Browse view, update notices | Listed engines install with one confirmation, and tampered entries are refused |
| 4. BEP and kinds | BEP, Python and Rust SDKs, `openai-images`/`openai-audio`, image, transcription, speech, and embeddings kinds, `engine conformance`, `docs/engines.md` | A Python BEP engine generates images in Generate, and a transcription engine works in Voice |
| 5. Built-ins | Move built-ins to manifests where they add nothing special (likely vLLM, mlx-vlm, whisper.cpp), and move their settings into schemas | Fewer engine-specific `RuntimeSettings` fields and recipes |

Phase 1 alone covers most of the current wave of tuned engines, because most of
them ship an OpenAI-compatible server: SGLang, TabbyAPI/ExLlamaV3, MLC LLM,
ik_llama.cpp, KTransformers, llamafile, LMDeploy, and TensorRT-LLM's server.

## Not planned

- In-process plugins (dylib, WASM). Process isolation is the point.
- Sandboxing extension engines by default (see [Trust model](#trust-model)).
- Hosting third-party binaries, or auditing third-party engine code.
- Third-party realtime full-duplex voice engines. PersonaPlex stays built-in
  until BEP has a streaming audio channel worth standardizing.

## Open questions

- Who reviews index submissions, and where the index signing key is kept.
- Whether a model claimed by several engines should default to the fastest
  qualified engine for the user's hardware rather than to the built-in.
