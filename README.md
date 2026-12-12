# Brazier

Brazier is an MIT-licensed desktop client and local API for running open weight AI
models. It features LLMs with llama.cpp, mlx-lm, mlx-vlm, and vLLM backends; image and video models with stable-diffusion.cpp (and tool integration for LLMs to call them); bidirectional voice with PersonaPlex, and a sandboxed built-in agent and computer-use harness.

<p align="center">
  <img src="assets/chat-screenshot.png" alt="Brazier chat workspace" width="49%" />
  <img src="assets/agent-screenshot.png" alt="Brazier agent workspace" width="49%" />
</p>

## Downloads


- [Download for macOS (Apple Silicon)](https://github.com/dylancvdean/brazier/releases/latest/download/Brazier.dmg)
- [Download Brazier Native for macOS 14+ (Apple Silicon)](https://github.com/dylancvdean/brazier/releases/latest/download/BrazierNative-macOS-arm64.dmg) — a separate SwiftUI app that can share local models and chats
- [Download for Linux (AppImage)](https://github.com/dylancvdean/brazier/releases/latest/download/Brazier.AppImage)
- [Download for Windows (NSIS)](https://github.com/dylancvdean/brazier/releases/latest/download/Brazier-Setup.exe)

## Released client features

| Feature | Status |
| --- | --- |
| Platforms | 🟨 Beta candidates for macOS Apple Silicon, Linux x64, and Windows x64; Windows packaging is experimental |
| Desktop app | GPUI is the default for development and upcoming desktop packages. The earlier Electron and separate SwiftUI clients remain available. |
| Customization | ✅ Manage → Customization toggles workspace modes and app update preferences |
| Engines | ✅ llama.cpp, MLX-LM/VLM, stable-diffusion.cpp, whisper.cpp, WhisperKit, Nemotron ASR, PersonaPlex, and remote OpenAI-compatible servers |
| Custom engine builds | ✅ Build llama.cpp, MLX, whisper.cpp, stable-diffusion.cpp, and PersonaPlex forks from a repository URL on supported platforms |
| Runtime management | ✅ Managed installs, source builds, system runtime discovery, activation, logs, and removal |
| Model discovery | 🟨 Hardware-sized recommendations and Hugging Face search |
| Chat | ✅ Persistent branching conversations, search, attachments, cancellation, run history, and import/export |
| API | ✅ OpenAI-compatible Models, Chat Completions, and Responses, plus transcription, generation, and agent endpoints |
| Tools and MCP | ✅ Built-in utilities, media generation, multi-round tool use, and custom stdio MCP servers |
| Knowledge bases | ✅ Desktop Manage and phone Settings download offline Wikipedia and other Kiwix archives, and knowledge packs from a registry you configure; chat and agent search, read and query them with citations ([status](https://github.com/dylancvdean/brazier-knowledge/blob/master/docs/roadmap-status.md)) |
| Multimodal input | ✅ Image, audio, and sampled video input with capability-aware fallback |
| Agent | 🟨 Sandboxed native agent harness on macOS, Linux, and Windows with brokered MCP tools |
| Computer Use | 🟨 Browser-first observe–act mode with multi-dialect VLM adapters (OpenAI tools, Fara1.5 XML, UI-TARS, prompted JSON), isolated Chromium/CDP sessions, and durable task recovery on macOS/Linux; desktop OS control probes X11/Wayland/macOS and fails closed; Computer Use is unavailable on Windows in this beta |
| Media generation | 🟨 Curated image/video models and managed runtimes; backend reliability varies and AMD APU Vulkan support is experimental |
| Speech recognition | ✅ whisper.cpp, WhisperKit, and Nemotron streaming ASR |
| Multi-GPU | 🟨 Manual llama.cpp GPU splits are supported; automatic and cross-engine placement are not |
| Voice | 🟨 PersonaPlex bidirectional voice and shared chat/agent conversations work; hardware VAD/latency qualification is an optional regression signal |

In Manage → Runtimes, llama.cpp and whisper.cpp offer a **Release channel**
selector. **Stable** follows upstream's stable release; **Nightly** selects the
newest published numbered build, including prereleases. Each engine remembers
its own channel. After switching channels, use **Update** to replace an installed
managed runtime. stable-diffusion.cpp follows its upstream rolling release stream.

## Development

### GPUI desktop

The default development client lives in [apps/gpui](apps/gpui). With Rust 1.100
and the platform build tools installed, build the client, daemon and safety helper together. Linux builds also need ALSA and Opus development headers.

```sh
cargo build --locked -p brazier -p brazierd -p brazier-safety --features brazierd/voice
cargo run --locked -p brazier
```

The root `pnpm build` and `pnpm dev` commands also target GPUI. Keep the
three binaries together. On macOS, `bash apps/gpui/bundle.sh` creates an
ad hoc signed `apps/gpui/dist/Brazier GPUI.app`. Pass `release` for an optimized build.

GPUI shares the local desktop daemon, models and conversation database.
Set `BRAZIER_DATA_DIR` to an empty directory for an isolated run. Filter chats
by title, select a model, send with Return or Enter, or use Shift+Enter for a new line.
Click the current host in the sidebar to switch hosts or manage connections.
Open Downloads with Cmd/Ctrl+J to follow the queue without leaving chat.

The next desktop packages use GPUI for macOS, Linux and Windows. Brazier
Native remains a separate SwiftUI build. See the [GPUI feature guide](apps/gpui/README.md)
for supported workflows and remaining differences from the released clients.

### Electron development

Prerequisites are Node.js 24+, pnpm 11+, and Rust 1.100.

```sh
pnpm install
cargo test --workspace
pnpm dev:electron
```

The window has no menu bar, so development builds bind the two things a menu
would normally provide: `Cmd/Ctrl+R` reloads the renderer and
`Cmd/Ctrl+Alt+I` toggles developer tools.


The first launch asks what you want to use Brazier for, then checks only the
host tools that choice needs (and can set up Homebrew-based dependencies for
you on macOS). To reopen it during development:

```sh
pnpm dev:welcome
# or: BRAZIER_FORCE_WELCOME=1 pnpm dev:electron
```

Run the daemon independently:

```sh
cargo run -p brazierd -- --no-auth
```

The daemon prints a `BRAZIER_READY` JSON record containing the selected address.
Authentication is enabled by default and a random session key is emitted in
that record for the desktop process.

Persistent or remote deployments should keep the daemon behind encrypted
transport and pair a separately scoped credential for each client. See the
[remote daemon trust guide](docs/remote-access.md).

Arch users can use
the PKGBUILD, which is an easy way to test release performance. See [the release
guide](docs/releasing.md) for release credentials and signature verification.

The desktop download page supports [Pirate Face model torrents](docs/pirateface.md),
including an offline catalogue and seeding verified Hugging Face downloads.
Experimental Voice mode is disabled by default behind build-time flags; the
same guide documents how to enable development builds.

## Security

Brazier collects no telemetry. Non-upstream forks,
remote-code models, network tools, and code execution require explicit trust.

Agent mode runs model-chosen commands on your machine. It runs on Brazier's
built-in harness (broker + OS sandbox when available) and asks before anything writes,
executes, or leaves the workspace. Two modes pick the tool surface: Simple
exposes the standard set, and Powerful adds the extra tools you enable under
Manage → Agent. Windows uses AppContainer and Job Object isolation; macOS uses
Seatbelt and Linux uses Bubblewrap. `skip-permissions` mode exists and still
refuses credential paths, but it removes the prompts.
