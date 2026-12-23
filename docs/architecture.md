# Architecture

Brazier separates user interface concerns from model and tool execution.

## Processes and trust boundaries

The GPUI desktop client starts `brazierd` on an ephemeral loopback port or
connects to the local daemon already serving its data directory. It authenticates
requests to that daemon with a local bearer token. A paired client uses its own
scoped credential.

`brazierd` owns:

- the SQLite conversation graph and attachment index;
- engine installation, lifecycle, health checks, and capability negotiation;
- Hugging Face metadata and downloads;
- the OpenAI-compatible and Brazier management APIs;
- tool permission decisions and isolated workers.

Model engines are always separate child processes. An engine crash must end an
in-flight run without corrupting conversations or terminating the daemon.
Engine adapters translate the canonical Brazier request into the engine's native
wire protocol. Unsupported modalities or controls fail before inference.

## Data model

A conversation is a container for a directed acyclic message graph. Every
message has an optional parent. A displayed branch is the path from a selected
tip to a root; sending while viewing an older message creates another child.
Generation settings, engine identity, model revision, tool definitions, usage,
and errors will be recorded as immutable run snapshots.

SQLite stores metadata in WAL mode. Large attachments and models belong in
content-addressed stores under the application data directory. Credentials and
Hugging Face tokens belong in the operating-system credential store, never in
SQLite or client storage. Application preferences that span clients (such as
onboarding completion) also live in SQLite. Migration 10 treats an
already-existing database as an onboarded installation so upgrades do not
replay the welcome flow.

## APIs

Public compatibility endpoints are `/v1/models`, `/v1/chat/completions`, and
`/v1/responses`. Brazier management endpoints are versioned below `/api/v1`.
Streaming uses Server-Sent Events. The daemon binds to loopback and requires a
random key by default. External binding and CORS policy require explicit
configuration. Keyless mode is restricted to loopback and cannot be combined
with a remote listener. A remote listener serves other devices HTTPS with a
pinned self-signed certificate; `--allow-insecure-remote` additionally accepts
their plaintext HTTP and does not disable authentication.

The canonical capability record separately describes input modalities, output
modalities, streaming, reasoning, and tools. Platform support is attached to an
engine installation, not inferred from model metadata alone.

## Audio and media interfaces

Brazier treats several different “audio” paths as distinct products. Do not
collapse them into a single Audio badge meaning.

1. **Batch ASR (preprocess)** — Implemented via `whisper.cpp`. An attached
   audio file is transcribed offline; the transcript is injected as text into
   the chat request. Works with ordinary text chat models. Exposed as
  `features.audio_interfaces.batch_asr` and
  `POST /v1/audio/transcriptions`.

2. **Native model audio** — The selected chat model accepts audio tokens or
   OpenAI-style `input_audio` parts (`capabilities.audio_input = "native"`).
   Brazier hydrates blobs to `input_audio` instead of running Whisper. Detection
   is conservative (name/config heuristics for known audio-LLMs). If the chat
   engine rejects `input_audio`, Brazier falls back once to batch ASR using the
   original blob metadata.

3. **Streaming ASR** — Low-latency chunked transcription via the managed
   `streaming-asr` Python engine (NVIDIA Nemotron ASR Streaming / Transformers).
   Exposed as `audio_interfaces.streaming_asr` and
   `POST /v1/audio/transcriptions` with `stream=true` for complete files. Live
   capture creates `/v1/audio/transcriptions/sessions/{id}`, uploads signed
   16-bit PCM on its authenticated `audio` request, and reads partials from an
   independent authenticated `events` SSE request. The two channels avoid
   half-duplex streaming-upload response constraints. This remains
   distinct from chat attachment hydration.

   The worker process is resident: it loads the model once, then accepts file
   requests or `start` / `audio` / `finish` NDJSON commands. A live feature
   generator blocks for appended PCM while generation continues on its own
   thread. Loading Nemotron costs about three seconds, and paying it per
   utterance is the difference between 3.1 s and 0.18 s a turn. A worker that
   dies, fails a live session, or holds a different model is replaced on the
   next request — one cold request, then warm again. Its source is put on
   `PYTHONPATH` from the recipe directory, so the worker always matches the
   daemon shipping it rather than whatever copy the last runtime build installed.

   A streaming decoder needs trailing audio to emit its final tokens, so
   utterances are padded with silence before transcription; without it
   "which test is failing" comes back as "which test".

   Audio arrives from the capture graph at 24 kHz, and whisper.cpp reads only
   16 kHz — it refuses rather than resamples — so WAVs are inspected and, when
   they need it, converted in the daemon (`wav.rs`) rather than through ffmpeg:
   a microphone should not need a system media toolchain to be heard. Every
   transcription response carries the engine that served it and the
   milliseconds it took, which is how a machine with both interfaces installed
   answers which one it should use.

4. **Realtime voice — native-tool duplex models** — Full-duplex
   speech-to-speech over the OpenAI Realtime duplex protocol
   (`/v1/realtime?duplex=1`) via vLLM-Omni (Fish Realtime1-Mini) or the
   experimental Fish MLX worker. The model itself calls host tools natively.
   Dedicated Voice workspace mode and `/api/v1/voice/sessions` — not file-attach
   chat. PersonaPlex/Moshi support and LLM/ASR orchestration were removed.

**Automatic weight placement.** llama.cpp launch planning reads the GGUF tensor
layout on every launch, so restored defaults and upgrades do not retain derived
placement values. On discrete-GPU systems the backbone and Engram/PLE table stay
on the device when they fit; remaining device budget caches hot CPU-resident
experts, host RAM holds the rest, and SSD overflow uses llama.cpp's direct-I/O
expert reader. Unified-memory systems do not duplicate experts in a separate
device cache: backbone and resident experts share the unified pool, while
Engram uses CPU placement and lazy mmap reads when the pool is too small. On
integrated Linux GPUs, weights kept on the CPU are memory-mapped, because pinned
host buffers count against the same limit as the weights on the GPU.
Explicit profile placement and extra llama.cpp arguments remain overrides.

**Remote servers.** A configured OpenAI-compatible endpoint is a fourth source
of chat models beside llama.cpp, MLX, and the local catalogue. Connections are
explicit — base URL, optional key, on/off — and their models appear as
`remote:{connection}/{model}`, so a conversation records where its answers came
from. Nothing is discovered on the network, requests carry the model name the
remote uses rather than Brazier's id, and keys live in `remote/connections.json`
with restricted permissions and are never returned by the API.

A remote server does not say what its models can do, so they are treated as
text-only unless the name marks a computer-use model. The capability switches in
a model's settings (Vision, Reasoning, Tools, Computer use) override that. They
are stored by the daemon in `model-settings.json`, apply to local models too,
and appear in the capabilities every client is given.

**Vision** attachments hydrate to `image_url` data URLs when the chat model
advertises `image`. **Video** uses system ffmpeg to sample frames into that
vision path, optionally with batch ASR on the soundtrack.

## Generation interfaces

Image and video *generation* are separate from vision *input* hydration and
from `/v1/chat/completions` modalities:

- Engine: `stable-diffusion.cpp` (`sd-cli`) with managed GitHub release
  binaries and source/fork builds.
- Models use `sdcpp-image:` / `sdcpp-video:` ids and optional `manifest.json`
  for multi-component checkpoints.
- Invoke via `POST /api/v1/generate/image|video`, bundled chat tools, or the
  Generate workspace mode. Defaults live in runtime settings
  (`default_image_gen_model`, `default_video_gen_model`).
- Each finished `POST /api/v1/generate/image|video` job is recorded in
  `generations.json` in the data directory (blob reference, settings, time;
  newest 500) and its response carries the entry's `history_id`.
  `GET /api/v1/generate/history` lists the entries for any client and
  `DELETE /api/v1/generate/history/{id}` removes one, leaving the blob.
- To lease temporary conditioning media, include an optional `draft_id` in
  `POST /api/v1/blobs` (1–128 ASCII letters, digits, hyphens or underscores).
  The response still includes the content digest used in generation requests.
  `DELETE /api/v1/blobs/drafts/{draft_id}` releases that user's draft, or just
  one reference if `?sha256={digest}` is supplied. Both return `204`, including
  repeated releases. Other drafts and durable references retain their files;
  an admitted generation keeps its inputs even after a release. Upload and
  delete requests without a draft retain their existing behavior.

Unsupported modalities fail in `brazierd` before inference.

## Acceleration targets

The target is picked from what the machine actually has, and one case is not a
preference but a safety property. An AMD GPU outside a ROCm build's compiled
architectures still enumerates as a ROCm device, so llama.cpp commits to the HIP
backend and then dispatches a kernel with no code object for the hardware: the
HSA queue wedges and the process aborts with a GPU hang rather than failing.

The only thing that knows which architectures are covered is the build itself.
HIP embeds device code as a fat binary whose bundles carry their target ids as
plain strings, so `rocm.rs` reads them out of the installed files and compares
against the architectures the kernel reports through KFD topology
(`/sys/class/kfd`, published by amdgpu with no ROCm userspace installed). A
mismatch is refused at install and activation, pointing at Vulkan. Nothing in
this repository lists which GPUs ROCm supports, so nothing goes stale when AMD
ships a new part or llama.cpp changes its release matrix.

Before a ROCm build exists there is nothing authoritative to check, so AMD
machines are recommended Vulkan — it runs on all of them, ROCm does not. ROCm
stays selectable and says plainly that the builds do not generally cover
integrated graphics. Whether a GPU is an APU is used only for that wording:
some APUs are covered and some discrete cards are not, so it never decides.

## Engine builds

Build recipes in `engine-recipes` are shipped and reviewed with Brazier. A user
may replace the Git origin and revision, but a fork cannot replace the command
list. Git hooks are disabled, commands are spawned with argument arrays rather
than a shell, and installations receive separate source, build, virtual
environment, and prefix directories.

This boundary reduces accidental command injection but does not make source
builds safe: compilers and Python build backends execute code from the selected
fork. The UI must show the complete plan and an untrusted-native-code warning
for every non-whitelisted origin before execution.

## Chat, voice, and the agent

Chat and Agent remain daemon-persisted surfaces. Voice is a direct full-duplex
multimodal surface that speaks the OpenAI Realtime duplex protocol to
vLLM-Omni (Fish Realtime1-Mini) or the experimental Fish MLX worker. It does
not route transcripts to Chat or Agent, build voice context prompts, bind agent
sessions, or forward spoken agent approvals; those PersonaPlex-era orchestration
paths were removed.

A live voice session carries persona instructions and allowed host tool
definitions in `session.update`. When the model emits a native function call,
the client executes it through `POST /api/v1/voice/sessions/{id}/tools/execute`;
the daemon runs only enabled tools and returns the output to the model. Model
speech and user transcripts are shown in the Voice pane and are not stored as
chat answers.

Voice capture still uses bundled Silero VAD v5 (with an energy fallback) on the
microphone stream for barge-in detection, echo protection, and hardware
qualification metrics. Dictation and WAV transcription are separate paths over
the batch/streaming ASR endpoints. See
[voice-agent-integration.md](voice-agent-integration.md) for the component map.

### Prompt templates and reuse

Chat and Agent have separate editable defaults. The host expands placeholders once, leaving unknown names alone. Model-specific system prompts can use the common placeholders too. Put stable instructions first and frequently changing values last. The defaults use `{date}` because `{datetime}` changes every second. A model's chat template may place tool schemas after the system message, so even a trailing timestamp can prevent reuse of those schemas.

For SSD-offloaded GGUF models, supported llama.cpp builds can persist KV state for saved chats and agent runs. The Engine setting `persist_prompt_cache` controls automatic persistence. The cache can contain conversation content, including tool results. Brazier separates directories by user and server build under `prompt-cache` in the host data directory. Each has a 4096 MiB budget and a 256-token minimum. Turning persistence off leaves existing files on disk. Explicit server cache flags are managed separately.

Automatic caching is process-wide. Switching users or entering a private chat can reload the model. The server decides which compatible prefixes to restore. On Unix, ejection and daemon shutdown allow time for a best-effort save. A forced quit can lose unsaved entries.

## Agent mode

Agent mode is a workspace mode beside Chat, Voice, and Generate, not a separate
application. It reuses model selection, engines, persistence, and the daemon
API:

```text
Desktop client  →  brazierd
    HTTP and SSE   policy / sandbox / models
```

The desktop client uses the daemon-hosted
[Agent runs API](agent-api.md). Model calls, tool dispatch, transcripts, and
the SQLite event journal live in the daemon, so a client can reconnect
without owning the run lifetime. The API can also select a saved remote
inference connection by ID while execution stays on the session's daemon.

Agent runtimes are selected by `runtime_id`. Two modes share the built-in native
harness (`default simple`):

- **Light** (`light`) includes file access, shell, search, permission requests and [delegation](agent-api.md#delegation).
- **Heavy** (`heavy`) adds Git tools and the operator-enabled power tools
  (workspace search/tree, multi-file reads, code symbols, git history/blame,
  project checks, web search, web fetch, LSP diagnostics) toggled under
  Manage → Agent.

- **Native harness** (`crates/brazierd/src/agent_harness/`) — Brazier's
  orchestration loop: single-pass OpenAI SSE streaming, inline `<think>` and
  multi-dialect `<tool_call>`/XML/Harmony parsing, loop detection, proactive and
  overflow-triggered context compaction, wave-scheduled parallel reads with
  serialized writes, cancellation, and subagent slot coordination.

The daemon decides each session's tool set at creation from its mode: `simple`
gets the base catalog, `powerful` adds the power tools the operator enabled. An
explicit per-session tool list wins but must respect the mode — `simple`
sessions refuse power tools.

The execution broker decides which host privileges the run can use.
The daemon also serves tool schemas and the agent system prompt
(`/api/v1/agent/tools`, `/api/v1/agent/sessions/{id}/prompt`), so the contract an
agent model sees always matches the executor and the policy behind it. Sessions
persist transcripts through the daemon for UI continuity and may register
Brazier-only MCP tools as broker tools.

Agent system prompts are workspace-scoped settings in the daemon database, so
all tasks grouped under the same workspace share one override. Agent mode's
header opens the prompt editor. The editable value is a template composed from
named shortcuts such as `{workspace}`, `{system_info}`, and `{tools}`. The editor
lists each shortcut below the template and lets users inspect its current,
read-only expansion. The daemon resolves shortcuts from live session state when
the daemon runs a task; unknown shortcuts remain literal. With no override the
editor displays the complete default template—not a blank extension field.
Resetting removes the override and restores that template. Worktree tasks use
their source repository as the settings key. Execution permissions remain
enforced by the daemon policy broker independently of prompt text.

Agent mode also exposes the shared grouped tool picker. Its selection is stored
on the agent session and supplied both to the runtime's tool catalog and the
prompt template's `{tools}` expansion. Pre-task selections are written when the
session is created; changing an existing idle task updates the next run's
catalog and prompt. The daemon rejects tool names that
are not in its current built-in and MCP catalog.

### Policy and approvals

Every call is judged by `agent_policy` from the session's permission mode, the
tool's risk level, the paths in its arguments, and whether an OS sandbox actually
exists. The result is allow, ask, or refuse:

- `ask` — reads inside the workspace proceed; writes, execution, network use,
  and anything outside the workspace ask first.
- `sandbox-only` — sandboxed work proceeds without prompts and host access is
  refused outright.
- `skip-permissions` — sandboxed work is auto-approved; host actions still need
  their own separate opt-in.

**Approve for me** is a per-task setting. When it is on, the daemon still
surfaces each held approval immediately, then asks the same model already
running the task to review eligible sandboxed, non-destructive actions against
the user's instructions. The reviewer sees those instructions and the proposed
action and can approve it or decline it. The approval card shows that the
reviewer is evaluating it, and the user can approve or deny it at any time
instead. A declined or unreviewable action is refused to the agent rather than
left waiting on an absent user, so an unattended run can adapt and finish. The
timeline says when a check is in progress and records the outcome.

An approval is a daemon-side record bound to one session, tool, and argument
hash. The model cannot fabricate or reuse one: a grant issued for different
arguments, already spent, expired, or belonging to another session is refused.
Destructive and host actions never accept a session-wide grant. Credential paths
(`~/.ssh`, `~/.aws`, keychains, `~/.git-credentials`, and Brazier's own data
directory) are refused in every mode, including `skip-permissions`, and the
attempt is recorded.

### Sandbox

Sandboxing is per platform and reported honestly. macOS uses Seatbelt
(`sandbox-exec`) with a generated profile; Linux uses Bubblewrap (`bwrap`) 0.10+
(or a distribution build with the 0.6.3 secure-FD backport). It starts from an
empty filesystem and adds the system's programs and libraries read-only, so the
home folder, and toolchains installed there such as rustup, are absent. The
workspace is bound at `/tmp/brazier-workspace` from an open directory descriptor,
and a per-session scratch directory at `/tmp/brazier-scratch` is the `TMPDIR`.
Only those two reach the disk: the rest of `/tmp` is private to one command and
gone after it. On macOS `/tmp` is not writable, so a tool that hardcodes it fails
visibly instead of escaping. Network
access is off unless the profile grants it.

Where no backend exists or its startup probe fails (including Linux with an old
Bubblewrap), the daemon reports `backend: "none"`, `isolated: false`, and the UI
says "No sandbox" verbatim. Running a program is then treated as host execution:
it is refused in `sandbox-only` mode and needs the host opt-in elsewhere. Nothing
in the stack may claim isolation it did not apply. Detection occurs when the
daemon starts, so installing or upgrading the backend requires a daemon restart.

Filesystem tools run in the daemon rather than the sandbox, and enforce their own
boundary: paths are normalized, then compared in canonical form so a symlink
pointing out of the workspace counts as outside it and requires elevation.

### Sessions and recovery

Agent sessions are separate from chat conversations. The daemon stores the
transcript in runtime-neutral form, plus the tool-execution ledger, approvals,
standing grants, and stored artifacts for output too large to send to a model.
Restoring a session rebuilds context and re-checks the workspace; it never
re-runs a command. Compaction rewrites the transcript into a digest that keeps
goals, decisions, changed files, commands, and unresolved failures.

## Tools

Tool execution uses the same capability model as engines. Every tool declares
network, filesystem, process, and secret requirements. Grants are scoped to one
call, conversation, domain, or user-selected directory.

The web pack uses an SSRF-aware fetcher. Computer Use mode adds a model-agnostic
observe–act loop: dialect adapters (OpenAI tool calls, Fara XML, UI-TARS, and
prompted JSON across normalized and pixel coordinate spaces) emit
normalized `ComputerAction` values, and a daemon broker executes them against a
browser target or — when OS permissions allow — a desktop target. Browser
sessions run in isolated headless Chromium processes controlled through CDP;
if no working Chromium installation is available, the broker reports the target
as unavailable instead of fabricating observations or successful actions. The
daemon durably stores Computer Use sessions, steps, memories, and pending
approvals so an interrupted task can be resumed after restart. Desktop drivers probe macOS Screen
Recording/Accessibility and Linux X11/Wayland portals and fail closed until both
capture and input are granted.

On Linux an experimental third target, off by default, is a separate desktop that
the user does not see. It is not a security boundary. See
[Isolated desktop](isolated-desktop.md).

Workspace mode visibility (Chat, Agent, Generate, Voice, Computer) and app
update preferences live under Manage → Customization.

The code pack will prefer WASI and can delegate broader workloads to an
OCI runtime. Workers receive no network, host filesystem, or secrets unless the
specific grant provides them.
