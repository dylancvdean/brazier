# Brazier desktop

Build the Rust client alongside its daemon with `cargo build --locked -p brazier -p brazierd -p brazier-safety --features brazierd/voice`.
Start it with `cargo run --locked -p brazier`. Set `BRAZIER_DATA_DIR` before launch
for a separate test profile. Closing the app stops only a daemon it started.

The window follows system appearance at startup and while open. On macOS,
launch a test bundle with `BRAZIER_APPEARANCE_SMOKE=1` and a temporary
`BRAZIER_DATA_DIR` to check app-only light and dark overrides and restoration.

## Navigation

Use the top bar to switch workspaces. The sidebar shows history for the active
workspace and the host selector at the bottom. The sliders at the top right
open **Manage**. The sliders inside the composer open **Chat settings**.
Choose **Tools** in the composer to toggle tools and memory recall.

| Action | macOS | Windows and Linux |
| --- | --- | --- |
| Find a command, model or conversation | ⌘K | Ctrl+K |
| New chat | ⌘N | Ctrl+N |
| Search conversations | ⌘F | Ctrl+F |
| Toggle sidebar | ⌘B | Ctrl+B |
| Choose model | ⇧⌘M | Ctrl+Shift+M |
| Send chat message | ⌘Return | Ctrl+Enter |
| Downloads | ⌘J | Ctrl+J |
| Manage | ⌘, | Ctrl+, |
| Refresh | ⌘R | Ctrl+R |

Search filters conversation titles as you type. Press Return in the search
field to search message content on the host.

## Workspaces

- **Chat** streams Markdown, shows saved reasoning and tool details, and follows the selected branch. Edit a text prompt or regenerate from any user message to create another branch. Click the branch counter to switch replies. Chat settings include temperature, response limits, reasoning, rename, delete and JSON import/export. Attach one file up to 32 MB per turn. **Dictate** records up to 60 seconds in memory. Choose Discard or transcribe on the displayed host. Review the draft before sending a message or running an agent task. A WAV attachment can be transcribed into the draft with whisper.cpp.
- **Manage** includes the **Model Library** for selecting and loading chat models, **Download Models** for searching Hugging Face and **Downloads** for the queue. Use **Recommended** for hardware-specific model suggestions. **Configure** edits the selected model’s persistent overrides on the host. Blank fields inherit defaults. Runtimes offers managed installs and custom source builds with a repository, revision, accelerator and job count. Successful builds activate automatically.
- **Agent** creates sandboxed tasks on the selected host. Specify a host workspace path if needed. Open an existing session to continue, review single-use approvals, resume or cancel a run.
- **Generate** submits image and video prompts. Configure a default model on the host or select an available media model. Preview images inline or play a silent loop of the first six seconds of MP4 and WebM outputs with an installed FFmpeg. Save the original to Downloads for full playback.
- **Zots** lists persistent agents, goals and schedules. New daily jobs start disabled with no tools. Review them before enabling.
- **Memory and Knowledge** manage saved facts, search installed sources and install archives. Chat tools and memory recall are opt-in.
- **Computer use** starts supervised browser tasks on hosts with Chromium and a vision model. Capture a screenshot, review one proposed action, then submit it to the host. Check the execution location before approving. Stop closes the browser and keeps the history. Set a new task to continue in a fresh browser. On a local Mac or Linux host, request OS permissions to start a supervised desktop task. The independent overlay reserves Escape. Every input needs approval. Switch to the target window during each countdown. A task ends after 12 steps or 10 minutes.
- The **host selector** switches between local and remote sessions. Use a trusted HTTPS origin and API key. You can also preview a one-time invitation, verify the host and scopes, then pair. Credentials are session-only unless you explicitly save a pairing to the shared macOS Keychain. Use **Share this computer** to enable HTTPS, enter this computer’s network origin with its port, create a QR invite or revoke a device. Disable network access when you no longer need it.
- **Voice** connects your microphone and speakers to PersonaPlex after you start a call. Use a voice-enabled host with a compatible runtime and weights. Model speech appears in the transcript. Use headphones to avoid feedback.
- **Desktop Updates** in Manage looks for compatible GPUI installers on GitHub. Download and verify the package, then quit and run the installer yourself.

## Remaining differences

The GPUI client processes one interactive request at a time. It uses prompted
JSON for computer actions and requires manual approval for input. Automatic submission of spoken tasks, automatic installer execution, persistent non-Mac
credentials and some advanced management workflows still differ from older clients.

## Checks

With FFmpeg installed and the binaries built, run `cargo test --locked -p brazier -- --include-ignored`
to exercise the real daemon in a temporary directory. Set `BRAZIER_CHROMIUM_PATH` to a Chromium executable to include browser capture, approval denial, restart and shutdown checks. See the
[release guide](../../docs/releasing.md) for packaging and smoke checks.
