# Brazier

Brazier is an MIT-licensed desktop client and local API for running open weight AI
models. It features LLMs with llama.cpp, mlx-lm, mlx-vlm, and vLLM backends; image and video models with stable-diffusion.cpp (and tool integration for LLMs to call them); direct native-tool duplex voice with Fish Realtime1-Mini (vLLM-Omni / Fish MLX), and a sandboxed built-in agent and computer-use harness.

## Downloads


- [Download Brazier for macOS 14+ (Apple Silicon)](https://github.com/dylancvdean/brazier/releases/latest/download/Brazier.dmg)
- [Download for Linux (AppImage)](https://github.com/dylancvdean/brazier/releases/latest/download/Brazier.AppImage)
- [Download for Windows (NSIS)](https://github.com/dylancvdean/brazier/releases/latest/download/Brazier-Setup.exe)

## Released client features

| Feature | Status |
| --- | --- |
| Platforms | 🟨 Beta candidates for macOS Apple Silicon, Linux x64, and Windows x64; Windows packaging is experimental |
| Desktop app | GPUI powers the desktop app on macOS, Linux, and Windows. |
| Customization | ✅ Manage → Customization toggles workspace modes and app update preferences |
| Engines | ✅ llama.cpp, MLX-LM/VLM, stable-diffusion.cpp, whisper.cpp, WhisperKit, Nemotron ASR, vLLM-Omni / Fish MLX realtime voice, and remote OpenAI-compatible servers |
| Custom engine builds | ✅ Build llama.cpp, MLX, vLLM-Omni, Fish MLX, whisper.cpp, and stable-diffusion.cpp forks from a repository URL on supported platforms |
| Runtime management | ✅ Managed installs, source builds, system runtime discovery, activation, logs, and removal |
| Model discovery | 🟨 Hardware-sized recommendations and Hugging Face search |
| Chat | ✅ Persistent branching conversations, search, attachments, cancellation, run history, and import/export |
| API | ✅ OpenAI-compatible Models, Chat Completions, and Responses, plus transcription, generation, and agent endpoints |
| Tools and MCP | ✅ Built-in utilities, media generation, multi-round tool use, and custom stdio MCP servers |
| Knowledge bases | ✅ Desktop Manage and phone Settings download offline Wikipedia and other Kiwix archives, and knowledge packs from a registry you configure; chat and agent search, read and query them with citations ([status](https://github.com/dylancvdean/brazier-knowledge/blob/master/docs/roadmap-status.md)) |
| Multimodal input | ✅ Image, audio, and sampled video input with capability-aware fallback |
| Agent | 🟨 Sandboxed native agent harness on macOS, Linux, and Windows with brokered MCP tools |
| Computer Use | 🟨 Chromium, Android devices and emulators, Xcode iOS Simulators and supervised local desktop control. [Live View and remote setup](docs/remote-access.md#live-view-and-mobile-devices) cover the supported host platforms and permissions. Windows hosts support manual Android connections in this beta. |
| Media generation | 🟨 Curated image/video models and managed runtimes; backend reliability varies and AMD APU Vulkan support is experimental |
| Speech recognition | ✅ whisper.cpp, WhisperKit, and Nemotron streaming ASR |
| Multi-GPU | 🟨 Manual llama.cpp GPU splits are supported; automatic and cross-engine placement are not |
| Voice | 🟨 Native-tool duplex voice via Fish Realtime1-Mini (vLLM-Omni / Fish MLX) with direct host tool calls; dictation and batch/streaming transcription are separate; hardware VAD/latency qualification is an optional regression signal |

In Manage → Runtimes, llama.cpp and whisper.cpp offer a **Release channel**
selector. **Stable** follows upstream's stable release; **Nightly** selects the
newest published numbered build, including prereleases. Each engine remembers
its own channel. After switching channels, use **Update** to replace an installed
managed runtime. stable-diffusion.cpp follows its upstream rolling release stream.

## Development

### GPUI desktop

The desktop client lives in [apps/gpui](apps/gpui). With Rust 1.100
and the platform build tools installed, build the client, daemon and safety helper together. Linux builds also need ALSA development headers.

```sh
cargo build --locked -p brazier -p brazierd -p brazier-safety --features brazierd/voice
cargo run --locked -p brazier
```

The root `pnpm build` and `pnpm dev` commands also target GPUI. Keep the
three binaries together. On macOS, `bash apps/gpui/bundle.sh` creates an
ad hoc signed `apps/gpui/dist/Brazier Dev.app`. Pass `release` for an optimized build.

GPUI shares the local desktop daemon, models and conversation database.
Set `BRAZIER_DATA_DIR` to an empty directory for an isolated run. Search chat titles
and messages with Cmd/Ctrl+F. Press Return or Enter to send or queue a follow-up.
Use Shift+Enter for a new line.
Click the current host in the sidebar to switch hosts or manage connections.
Open Downloads with Cmd/Ctrl+J to follow the queue without leaving chat.

See the [desktop feature guide](apps/gpui/README.md) for supported workflows.
To reopen onboarding during development:

```sh
BRAZIER_FORCE_WELCOME=1 cargo run --locked -p brazier
```

### Daemon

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

### Mobile

A paired phone can follow host Agent tasks, send images and follow-ups, review approvals, apply isolated worktree changes and open a task’s browser or device screen. See the [mobile guide](apps/mobile/README.md) for setup, development and iOS TestFlight builds.

## Security

Brazier collects no telemetry. Non-upstream forks,
remote-code models, network tools, and code execution require explicit trust.

Agent mode runs model-chosen commands on your machine. It runs on Brazier's
built-in harness (broker + OS sandbox when available) and asks before anything writes,
executes, or leaves the workspace. Two modes pick the tool surface: Light
exposes the standard set including delegation, and Heavy adds the extra tools
you enable under Manage → Agent, plus `/plan`, `/review`, undo, command rules and
hooks. Windows uses AppContainer and Job Object isolation; macOS uses
Seatbelt and Linux uses Bubblewrap. `skip-permissions` mode exists and still
refuses credential paths, but it removes the prompts.
