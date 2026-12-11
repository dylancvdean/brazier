# Brazier desktop

Build the Rust client alongside its daemon with `cargo build --locked -p brazier -p brazierd`.
Start it with `cargo run --locked -p brazier`. Set `BRAZIER_DATA_DIR` before launch
for a separate test profile. Closing the app stops only a daemon it started.

## Workspaces

- **Chat** streams Markdown, shows saved reasoning and tool details, and follows the selected branch. Edit a text prompt or regenerate from any user message to create another branch. Click the branch counter to switch replies. Chat settings include temperature, response limits, reasoning, rename, delete and JSON import/export. Attach one file up to 32 MB per turn. A WAV attachment can be transcribed into the draft with whisper.cpp.
- **Models & downloads** selects and loads chat models, searches Hugging Face for GGUF files and manages the download queue. Runtimes lists detected engines and offers managed installs.
- **Agent** creates sandboxed tasks on the selected host. Specify a host workspace path if needed. Open an existing session to continue, review single-use approvals, resume or cancel a run.
- **Generate** submits image and video prompts. Configure a default model on the host or select an available media model. Preview generated images inline or save history items to Downloads.
- **Zots** lists persistent agents, goals and schedules. New daily jobs start disabled with no tools. Review them before enabling.
- **Memory and Knowledge** manage saved facts, search installed sources and install archives. Chat tools and memory recall are opt-in.
- **Computer use** starts supervised browser tasks on hosts with Chromium and a vision model. Capture a screenshot, review one proposed action, then submit it to the host. Check the execution location before approving. Stop closes the browser and keeps the history. Set a new task to continue in a fresh browser. Existing desktop sessions can be inspected and stopped.
- **This computer** switches between local and remote sessions. Use a trusted HTTPS origin and API key. Remote credentials are held in memory. Self-signed pairing and stored profiles are not supported yet.

## Remaining differences

Full live voice, autonomous computer control, inline media playback, custom
runtime builds, advanced model settings, workspace onboarding, connection pairing,
update installation and some specialist management workflows still require
the older clients. The GPUI client processes one interactive request at a time.

## Checks

After building both binaries, run `cargo test --locked -p brazier -- --include-ignored`
to exercise the real daemon in a temporary directory. Set `BRAZIER_CHROMIUM_PATH` to a Chromium executable to include browser capture, approval denial, restart and shutdown checks. See the
[release guide](../../docs/releasing.md) for packaging and smoke checks.
