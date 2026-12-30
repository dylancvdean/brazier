# Brazier desktop

Build the Rust client alongside its daemon with `cargo build --locked -p brazier -p brazierd -p brazier-safety --features brazierd/voice`.
Start it with `cargo run --locked -p brazier`. Set `BRAZIER_DATA_DIR` before launch
for a separate test profile.

Closing the window keeps Brazier running, including downloads, the current draft
and its local daemon. Closing also stops microphone capture and interactive
desktop control. Use **Show Brazier** in the menu bar or system tray to return,
or launch the app again. Wayland and desktops without a tray use minimization
so the window remains available from the task switcher.

Choose **Quit Brazier** in the tray or command palette to exit. Quitting stops
only a daemon that Brazier started.

The window follows system appearance at startup and while open. On macOS,
launch a test bundle with `BRAZIER_APPEARANCE_SMOKE=1` and a temporary
`BRAZIER_DATA_DIR` to check app-only light and dark overrides and restoration.

## Navigation

Use the top bar to switch workspaces. The sidebar shows history for the active
workspace and the host selector at the bottom. The sliders at the top right
open **Manage**, which remembers the last section during the session.
**Workspace Modes** controls the toolbar and numbered shortcuts for the current host.
The sliders inside the composer open **Chat settings**.
Choose **Tools** in the composer to toggle tools and memory recall.

| Action | macOS | Windows and Linux |
| --- | --- | --- |
| Close to background | ⌘W | Ctrl+W |
| Quit Brazier | ⌘Q | Ctrl+Q |
| Find a command, model or conversation | ⌘K | Ctrl+K |
| New chat, task or generation | ⌘N | Ctrl+N |
| Search the current history | ⌘F | Ctrl+F |
| Toggle sidebar | ⌘B | Ctrl+B |
| Choose model | ⇧⌘M | Ctrl+Shift+M |
| Send or queue a chat message | Return | Enter |
| Interrupt a streaming reply and send | ⌘Return | Ctrl+Enter |
| Insert a new line | Shift+Return | Shift+Enter |
| Stop the current response, task or generation | ⌘. | Ctrl+. |
| New incognito chat | ⇧⌘N | Ctrl+Shift+N |
| Toggle incognito | ⇧⌘I | Ctrl+Shift+I |
| Switch to a visible workspace | ⌘1–6 | Ctrl+1–6 |
| Downloads | ⌘J | Ctrl+J |
| Manage | ⌘, | Ctrl+, |
| Refresh | ⌘R | Ctrl+R |

In Agent, search matches titles, folders, models and task status. Matching
folders open temporarily. Use the arrow keys and Enter to open a task.
Escape restores your folder layout and returns to the task composer.
In Computer and Generate, use the same keys to search and open a session or
preview a result. Generate searches loaded prompts, models, file names, types
and seeds. Use **Load more** to include older results. **Restore draft** brings
back both prompt fields after browsing previews.

Opening a saved Computer session lets you inspect its steps without running
them. **Run automatically** applies when you start a session or send a new
task. **Suggest next step** lets you review a proposal before running it.

In Chat, search filters titles immediately and searches messages on the host after a
short pause. Press Enter to search immediately. Use the up and down arrows
to select a result, then press Enter to open it. Clicking a snippet jumps
to the matching message, including on an earlier branch. Escape clears
the search and returns focus to the composer.

While a reply is streaming, press Enter or click **Queue** to send one follow-up
after the reply finishes. **Undo** moves it back to the composer. Switching
conversations or stopping the reply also returns the follow-up to its draft.
Use **View chat** to return to a reply in progress.

When generation fails after the host has saved your message, **Retry** generates
a reply with the model shown in the composer. Your next draft stays in place.
If an edit fails to save, you can keep editing or choose **Cancel** to
restore the previous draft and branch.

Brazier keeps unsent text and attachments in memory for each conversation
and agent task, including the new chat and new task drafts. Quitting or
switching hosts clears those drafts.
Leaving an incognito chat discards its draft. Models marked **Remote** send
messages and attachments to their configured server, including in incognito.

Each Zot also keeps its own text draft in memory. Switch between Zots while a
reply is in progress, or use **Load older messages** and **Go to bottom** to
move through a long conversation. During a Zot reply, **Stop waiting**
(⌘. or Ctrl+.) disconnects the desktop from that reply. The Zot may still
finish on the host.

Use **Refresh** in Chat, Model Library or Downloads to pick up newly copied
models or remote servers that have come online. Rescanning requires
management access on the host.

In **Download Models**, **Browse Trending** clears the current model search.
**Refresh** repeats the last submitted search. For gated models, accept the
terms on the model page, then expand **Hugging Face token** to save a read
token on the selected host. **Model access** shows pending requests and
their most recent checks.

## Connections and invitations

Click the current host at the bottom left to switch between this computer and
saved profiles. **Manage Connections…** opens a sheet over the workspace.
Escape or Done returns to your draft. Switching hosts clears the current draft
and attachments. An incognito chat requires confirmation before switching.

- **Add Host** accepts an HTTPS origin, API key and optional certificate fingerprint. Connect once or verify and save. Only enable private-network HTTP for a trusted private IP address: HTTP sends credentials unencrypted. Saved credentials use macOS Keychain, Windows Credential Manager, or the Linux desktop keyring (Secret Service). Brazier removes the old private-file store after migrating its credentials; if the OS store is unavailable, unlock or start it, or connect once without saving.
- **Pair** takes the nine-digit code shown on the host, and lists hosts on this network that are waiting to pair. Enter an address for one that is not listed. The same field accepts a full invitation, and you can open a PNG of its QR code or scan it with the camera on a Mac. Review the address, account, data scope, warnings, reachability suggestions and expiry countdown before connecting.
- **Invite Devices** is also available under **Manage → Pairing**. Chat and generation are selected by default. Choose additional permissions only for trusted devices. Automatic prefers a local network address, then Tailscale. Use Advanced for a custom HTTPS endpoint.
- Creating a local invitation with automatic addressing opens the HTTPS listener on all interfaces. Invitations expire after five minutes or a single use. The listener stays open until you disable network access. Cancel a pending invite or revoke a paired device separately.
- **Users & Devices** lets administrators rename the host (or reset to the computer name), rename users, add or remove members, control Agent and remote computer access, and revoke individual devices or all devices for a user. Removing a member deletes their data on that host. Devices without the management scope or administrator grant see an identity/data-scope note instead of admin controls.
- Saved hosts show a health status dot and advice from the host ping endpoint, with Test and Reconnect actions. Editing only a saved host's name works offline without reconnecting. Clearing a saved API key keeps the host profile. A saved host whose address changed on the same network is found again automatically.
- While a model loads, the chat shows what the host is doing. Cancel stops the load; choosing another model stops it and loads that one instead.

## Settings

Choose a host before opening **Manage**. Use **Save Changes** to apply edits and **Revert** to discard them. Draft edits survive host refreshes; if the host version changed, a conflict banner explains that saving will check for conflicts or Revert will load the host version. Leaving with unsaved edits, switching hosts, or quitting prompts to Save, Discard, or Cancel. The footer save bar stays visible while edits are dirty, and field help plus inline validation appear beside inputs.

- **Engine** controls hardware, context, sampling, reasoning, memory policy and runtime build defaults. Model Library overrides still take precedence.
- **Chat**, **Agent**, **Computer Use**, **Generate** and **Voice** set workspace defaults. **Conversation Options** applies to the current chat.
- **Automations** controls background execution, quotas, member access and notification delivery. Edit Zots and their goals, steer an upcoming review, create schedules, review dreaming changes, and cancel active runs. New schedules start disabled.
- **Web Search**, **MCP Servers** and **Remote Models** configure host integrations. Leave masked key fields blank to keep the current key. Enabling an MCP server runs the configured command on the selected host. MCP tools are shown collapsed behind a cached-tool count and removal uses a confirmation modal; arguments are shell-quoted. Remote servers derive an ID from the label or URL, default the label to the ID, offer Strata defaults, test drafts before saving, and warn about plaintext HTTP credentials and llama.cpp KV hints.
- **Memory** shows kind, source, tags, pinned state, created and updated times, filters locally and searches the host with a short debounce, supports paginated Load More, and disables recall controls while memory is off. Dreaming settings live in Automations.
- **Knowledge** requires a Name, Path and optional License review form before importing local folders. Catalogues group by category or language and search variant labels and language codes. Installed snapshots, indexing state, and independent Update and Remove actions appear on archive cards.
- **OpenAI Server** manages this computer. The server is off by default and uses port 7614 unless changed. Port and key-name validation appear inline; key names are 1–80 characters and Return generates a key. Applying settings asks for confirmation because restarting may interrupt replies, downloads and agent tasks. Listen on localhost or enable authenticated HTTPS on all interfaces. On localhost only, you can turn off API keys; this also opens agent and management APIs to local callers. Paired devices keep network access authenticated.
- **Customization** keeps accent, automatic title and desktop update preferences on this computer. Theme follows the system appearance. Automatic titles use the current chat model after the first reply; "When faster than 20 tok/s" asks only when generation exceeds 20 tokens per second. Incognito chats skip this request. Update checks show the last-checked time, release notes, a skip-version action, and keep installation confirmation in a modal dialog.

## Workspaces

- **Chat** streams Markdown, shows saved reasoning and tool details, and follows the selected branch. Edit a text prompt or regenerate from any user message to create another branch. Use the arrows beside the branch counter to switch replies. Chat settings include temperature, response limits, reasoning, rename, delete and JSON import/export. Attach files up to 32 MB each. **Dictate** records up to 60 seconds in memory. Choose Discard or transcribe on the displayed host. Review the draft before sending a message or running an agent task. A WAV attachment can be transcribed into the draft with whisper.cpp.
- **Manage** includes the **Model Library** for selecting and loading chat models, **Download Models** for searching Hugging Face and **Downloads** for the queue. Use **Recommended** for hardware-specific model suggestions. **Configure** edits the selected model’s persistent overrides on the host. Blank fields inherit defaults. Runtimes offers managed installs and custom source builds with a repository, revision, accelerator and job count. Successful builds activate automatically.
- **Agent** creates sandboxed tasks on the selected host. Specify a host workspace path if needed. Open an existing session to continue, review single-use approvals, resume or cancel a run. Text and attachments stay in memory for each task while you switch between sessions. A rejected run returns its prompt to the task draft. **Runs on** identifies the machine that owns the workspace. Use **Tools** to select Computer Use and the screens the agent may drive. New-task choices are saved separately for each connection. Changes inside a task apply to that task alone. For isolated Git worktrees, open **Review changes** to see the affected files before applying them to a clean source checkout. An updated host checks the reviewed revision again when you apply.
- **Live View** beside Chat or Agent lets you watch and interact with a browser, an Android device or an iOS Simulator. An agent screen opens after the agent connects. Select a running device explicitly when several are connected. **Detach** leaves the session running. **Stop** ends the session. Shutting down the virtual device affects other sessions too. See [host setup and remote access](../../docs/remote-access.md#live-view-and-mobile-devices).
- **Generate** submits image and video prompts. Configure a host default or select an available media model. When none is installed, **Recommended models** and **Download models** put the selected type first. Compatible models let you attach first and last frames or multiple image, video and audio references. Lock a seed across runs, or search history and reuse a past result's settings and seed. Preview images inline or expand them. For MP4 and WebM outputs, **Play video** opens the embedded player with seeking, volume, mute and fullscreen. It uses installed FFmpeg and FFprobe binaries. **Open externally** opens the video in FFplay if available. You can always save the original to Downloads.
- **Zots** lists persistent agents, goals and schedules. New daily jobs start disabled with no tools. Review them before enabling.
- **Memory and Knowledge** manage saved facts, search installed sources and install archives. Chat tools and memory recall are opt-in.
- **Computer use** starts supervised browser tasks on hosts with Chromium and a vision model. Capture a screenshot, review one proposed action, then submit it to the host. Check the execution location before approving. Stop closes the browser and keeps the history. Set a new task to continue in a fresh browser. On a local Mac or Linux host, request OS permissions to start a supervised desktop task. The independent overlay reserves Escape. Every input needs approval. Switch to the target window during each countdown. A task ends after 12 steps or 10 minutes.
- **Voice** connects your microphone and speakers directly to a native-tool duplex model (vLLM-Omni or Fish MLX, e.g. Fish Realtime1-Mini) after you start a call. Start is enabled only when a realtime-ready runtime and compatible native-tool duplex model are available; setup is locked during a call and changes apply next start. The transcript card keeps the full session history with user speech, model speech, and native tool activity, with copy and save actions. Setup includes persona, renewal budget, and dictation/WAV transcription engine and model choices. Host hardware qualification requires Silero VAD and saves its report through the native save dialog. Dictation records continuously for up to 60 seconds with a level meter and explicit Transcribe/Discard actions. Use headphones to avoid feedback.
- **Customization → Desktop updates** offers Sparkle update checks (macOS release bundles) or signed manifest downloads (Windows and Linux AppImage). Older builds without Sparkle need one manual replacement. macOS debug and plain Cargo builds cannot update in place. On installed Windows and writable Linux AppImage builds, choose **Download update**, then **Install and restart**; installation always asks for confirmation. Brazier checks the signed manifest and package checksum before installation. Arch packages update through the system package manager.
- **Support** shows the host and client versions, redaction details, and a Reveal in File Manager action for the saved diagnostic ZIP. Copy a version summary or save the redacted bundle to Downloads or a chosen path.

## Current limits

The GPUI client processes one interactive request at a time. It uses prompted
JSON for computer actions and requires manual approval for input. OpenAI Server requires authentication by default and issues individually revocable inference keys. Network access still requires a key even if plaintext HTTP is explicitly enabled. A key also grants access to that user's chat history and memories through the host's regular API. Desktop Updates offers automatic checks and downloads in supported release packages; installation still requires confirmation. System packages use their package manager. **Support** can export a redacted bundle to a location you choose or recover the local daemon.

## Shared UI foundation helpers

These helpers live in `ember` and are intended for every page and domain:

- `ember::confirm_dialog(id, title, message, confirm_label, destructive, disabled, &focus, on_cancel, on_confirm, cx)` plus `ember::ConfirmFocus::{new, open, close}` renders a focus-trapped `AlertDialog`-role modal. Destructive dialogs focus Cancel and do not intercept Enter globally; non-destructive dialogs confirm on Enter. Escape always cancels.
- `ember::copy_button(id, key, label, value, copied, cx)` and `Desktop::copy_to_clipboard(key, value, cx)` / `Desktop::copy_feedback_is_copied(key)` share 1.5-second "Copied" feedback. `ember::CopyControl` is the entity-backed equivalent for `&mut App` render closures such as Markdown code blocks.
- `ember::ellipsis(id, text, cx)`, `ember::middle_ellipsis(id, text, cx)` and `ember::clamped_text(id, text, lines, cx)` add truncation with full-text hover tooltips and accessible labels. `ember::middle_truncate(text, max_chars)` is the pure string form.
- `ember::format_datetime_secs`, `ember::format_datetime_millis`, `ember::format_local_datetime`, `ember::humanize_timestamp`, `ember::relative_time`, `ember::format_elapsed` and `ember::format_elapsed_secs` format timestamps and durations.
- `ember::NumericField` validates/clamps integer or decimal input, produces range errors, and exposes `should_commit` for commit-on-blur/Enter (`NumericCommit::{Value, Empty, Invalid}`; `commit_into_input` writes a normalized value back).
- `ember::InlineConfirm` tracks one timeout-bound inline destructive confirmation (arm/disarm/take/expire/suppress_repeat). Sidebar chat delete uses it.
- `ember::shortcut_label(key, shift)` returns platform-aware shortcut text (`⌘B` / `Ctrl+B`).
- `ember::loading(label, cx)` is the shared spinner and skeleton loading pattern; `ember::role_button`, `ember::focusable` and `ContextMenuExt` / `PopupMenuItem` back accessible custom controls and right-click menus.
- Settings schema help metadata is available through `settings::schema::help(key)`.
- Desktop state persists sidebar visibility/width, last Manage section, and window bounds in `gpui-appearance.json`. Narrow windows turn the sidebar into an overlay. A fatal session ending shows a recoverable panel with Retry, Restart UI and Restart App.

## Contributing to GPUI

Register pages and workspace actions in the owning entry in `src/domains.rs`.
The registry routes rendering, page loads, and requests to each domain; the
domain's `requests.rs` contains daemon operations. `main.rs` owns the root view
and shared session lifecycle, `panels.rs` the shared workspace frame and forms,
and `workspace.rs` the shared page/action types and request lifecycle.

| Domain module (under `src/domains`) | Owner |
| --- | --- |
| `chat.rs` | Chat, composer, tools and memory |
| `models.rs` | Models, runtimes, downloads and knowledge |
| `platform.rs` | Connections, pairing, preferences, appearance and updates |
| `agents.rs` | Agent sessions, Zots and automations |
| `generate.rs` | Image and video generation |
| `voice.rs` | Live voice and transcription |
| `computer.rs` | Computer use and approval UI |

Use `ember.rs` semantics (`type_scale`, `space`, `radius`, `motion`) and theme
colors rather than introducing per-page values. Use the shared buttons for
keyboard focus, pressed and disabled states, and give icon-only buttons
accessible labels. Reuse the shell's Lucide glyphs for the same concepts.
Use motion helpers that respect the system reduced-motion preference.

## Checks

With FFmpeg installed and the binaries built, run `cargo test --locked -p brazier -- --include-ignored`
to exercise the real daemon in a temporary directory. Set `BRAZIER_CHROMIUM_PATH` to a Chromium executable to include browser capture, approval denial, restart and shutdown checks. See the
[release guide](../../docs/releasing.md) for packaging and smoke checks.
