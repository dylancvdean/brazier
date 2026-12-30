# Brazier Mobile

An Expo SDK 54 companion for iOS and Android. Pair it with one or more Brazier
hosts that support invite preview, then prepare a text model, open conversation
history, and stream text chat. The tools menu in the composer chooses which of
the host's tools (web search, page fetch, MCP servers and the rest) the model
may call; tool calls and their results show in the conversation. Conversations and completed replies are saved on
the host. Stopping generation keeps the user message but discards the
unfinished reply. Settings holds the theme (system, dark, light) and the paired
hosts; each host keeps its own credential and pinned certificate.

Models on the host in use are managed from Settings → **On** *host* → Models:
the installed library (filter, sort, delete), each model's saved settings (the
ones the desktop app's Configure dialog edits, stored on the host for every
device), the host's recommendations, Hugging Face search and the download
queue. This needs an invite with host management; a phone paired without it
sees the library and is told how to pair again.

In Chat or Agent, tap the title to choose a model. With management access,
**Add a model** or **Add or manage models** opens the host library. Back
returns to the workspace with your draft. **Refresh list** asks the host to rescan.
With inference access alone, the picker reads the host's current list. If the
connection fails, **Retry** keeps your draft while reconnecting.

For gated models, use **Open model page** to request access or accept the
terms. **Hugging Face token** saves a read token on the selected host. A token
supplied by the host's environment can only be changed there. Downloads
continue on the host when you leave the library. **Show finished** expands
completed downloads in the queue.

The picker marks models served by another provider as **Remote**. Incognito
keeps a chat out of Brazier history and memory. The remote server still
receives the conversation and supported files sent to that model.

## Layout

Chat, Agent, Generate and Zots share one menu (`src/WorkspaceDrawer.tsx`): the
machine models run on, the workspaces, then what the workspace keeps. Open it
with the button at the top left or a drag from the left edge. On the screens
under Settings the same drag goes back. In Chat, Agent and Generate the title
is also the model picker.

On a paired host, open **Agent → Menu → Search tasks** to filter saved tasks
by title, folder, Git branch, model or status. Combine words to narrow the
list. Press Search to open a single match. A draft stays with its task while
you switch tasks in the app. Unsent drafts live in memory only.

### Agent on a paired host

Pair with **Agent** and **Inference** access. The host runs the agent and
owns its files. Tap **Choose folder** for projects available to your account
or start without one. The host owner can [share a project with a member](../../docs/remote-access.md#share-a-project-with-a-paired-member).
New tasks work in that folder directly unless you
choose **Use a separate Git worktree** for a Git repository. Tap **Isolated**
to check the task branch, working folder and source checkout. On a host with
worktree review, check the list of files and confirm **Apply to source
checkout**. The source must be clean. If either side changes after review,
refresh before trying again. Changes are left unstaged.

Tap the photo button to attach up to eight images to a task or follow-up.
Use a model with image input. If the phone loses acknowledgement of a new
task, tap **Check delivery**. The phone checks for the run and returns a
missing message and its photos to the draft for review. **Compact context**
starts a host run to summarize a long task. Short tasks keep all their
messages. Tap **Review approval request** or **View question** to return to
a pending decision. After a run, expand the summary to see changed files,
commands, host actions, approval decisions and failures. Updated hosts
restore the latest completed run’s report when you reopen the task.

Open **…** beside a task or press and hold its title to rename or delete
it. Stop a running task first. For an isolated checkout, review the branch,
path and any uncommitted files before confirming deletion. Unapplied
edits can be lost, including staged versions. Commits stay on the branch.

Open **Tools** to set the runtime, tools and screen types for a new task.
The runtime is fixed once a task exists. **All standard** leaves screen
access unchanged. To use the agent’s screen, the owner must also enable
**Computer use from paired devices** for your account on the host. See
[Live View and mobile devices](../../docs/remote-access.md#live-view-and-mobile-devices)
for Android SDK and Mac simulator setup.

Tap **Live View** beside the last completed screen action to watch that
device. If there is no unique match, pick a screen under **This task**.
You can also tap the monitor in the Agent header to see all task screens
or start a temporary browser, Android screen or iOS Simulator. Task
screens open in **Watch** mode. **Control** lets you tap,
drag, type, open a URL or launch an app by package or bundle ID. The agent
can keep acting while you control the screen. Tap the diagonal arrows to
expand the screen. Return to the sheet for keyboard and app controls.
Resuming a paused task screen returns you to **Watch**. If the host owner
changes your access, reopen **Tools** or use its refresh button.
Close Live View to stop watching. Shutting down the device is a separate action and affects all users.

These are paired-host controls. **This device** has its own
[on-device agent](#agent-on-this-device) and local workspace.

`src/ui.tsx` holds the shared parts: `Header`, `Group` and `Row` for lists,
`Segmented`, `Sheet`, `Drawer`, `Composer` and the buttons. Build screens from
these rather than styling a new bar or card. Colours come from
`packages/theme`; `src/theme.ts` adds the surfaces only the phone uses.

## Voice on a paired host

In **Settings → Host defaults → Advanced**, enable realtime voice and save.
**Voice & transcription** edits the same switch and the host's default model,
persona and transcription models. These changes apply to all clients. A
management invite is needed to edit defaults. An inference-only invite can
use voice once the host is ready.

Use **Settings → On *host* → Models → Recommended** to review the voice model
terms and queue downloads. Install and activate the matching Fish MLX or
vLLM-Omni engine on the host using desktop. Live voice runs on the paired
host. The phone handles the microphone, playback and echo cancellation.

- In a new, empty Chat, tap the waveform in the send position to start a
  call with host defaults. Typing or attaching a file brings Send back.
- Open **Voice** in the menu to pick a different model or persona for
  this call. Tool access starts off. Enabling it lets the host run its
  voice tools without asking again for each call.
- Voice starts a separate session. It cannot read the current chat.
  Backgrounding the app ends the session. If the server requests renewal,
  earlier turns stay visible but the model starts with fresh context.
- To dictate into a chat or agent task, tap the microphone, then **Insert
  transcript**. The phone sends a WAV recording of up to 60 seconds to the
  host and appends the text to the draft for review. This needs an available
  transcription engine and works with realtime voice turned off.

Accent, automatic chat title policy and workspace shortcuts are device
preferences. Generated titles are opt-in and use a separate request to
the selected model after the first reply. Incognito chats are excluded.

Voice uses native modules. Rebuild after pulling native changes. The
checked-in iOS bridge mirrors plugins/voice/BrazierVoice.m. Android
prebuild registers the Kotlin bridge through plugins/with-voice.cjs.

## Set up the workspace

From the repository root, use Node 24 and the pnpm version pinned in
`package.json`:

```sh
corepack enable
pnpm install --frozen-lockfile
pnpm --filter @brazier/mobile check
pnpm --filter @brazier/mobile test
pnpm --filter @brazier/mobile llama:artifacts
```

`llama:artifacts` downloads the prebuilt llama.cpp libraries for `llama.rn`
(an iOS xcframework and Android `.so` files) and checks them against the
SHA-256 values in the package. The package would do this in its install script,
which this workspace does not run. Repeat it after `llama.rn` is reinstalled;
native builds fail without it.

The iOS project is committed for Xcode Cloud. Expo generates the Android
project locally; it is not committed.

### Android

Install JDK 17 or 21, Android SDK Platform 36, Android Build Tools 36.0.0,
NDK 27.1.12297006 and CMake 3.22.1.
Set `ANDROID_HOME` and start an API 35+ emulator or connect a USB-debuggable
device. From the repo root:

```sh
pnpm --filter @brazier/mobile android
```

If this checkout already has a generated Android project, rerun
`pnpm --filter @brazier/mobile exec expo prebuild --platform android --no-install`
and rebuild the APK to pick up the native TLS provider. A JavaScript reload
alone keeps the previous native networking code.

To build a debug APK separately and run it with Metro:

```sh
pnpm --filter @brazier/mobile exec expo prebuild --platform android --no-install
(cd apps/mobile/android && ./gradlew :app:assembleDebug)
"$ANDROID_HOME/platform-tools/adb" install -r apps/mobile/android/app/build/outputs/apk/debug/app-debug.apk
"$ANDROID_HOME/platform-tools/adb" reverse tcp:8081 tcp:8081
pnpm --filter @brazier/mobile start --localhost
```

### iOS

On macOS with Xcode, an iOS Simulator, and CocoaPods installed:

```sh
pnpm --filter @brazier/mobile ios
```

For a physical iPhone, run `pnpm --filter @brazier/mobile ios --device` and
configure a signing team in Xcode if prompted. Paste an invite on a simulator;
use a physical device to test camera scanning.

### TestFlight with Xcode Cloud

The iOS app uses Apple's Xcode Cloud, under personal team `4U2WZ7WJT4`.
Its App Store Connect listing is [Brazier Mobile](https://appstoreconnect.apple.com/apps/6839438555/testflight)
(`ai.brazier.mobile`); the installed app displays **Brazier**.
No Expo account or EAS token is required.

Open `apps/mobile/ios/Brazier.xcworkspace` after installing the workspace
packages and running `pod install --deployment` in `apps/mobile/ios`.
The shared scheme is `Brazier`. In Xcode, choose **Integrate → Create Workflow**,
select **Brazier**, and connect this GitHub repository.
Configure the workflow as follows:

- Name: **Master → TestFlight**.
- Start condition: **Branch Changes**, with the exact branch **master**.
- Files and Folders: **Custom Rules → Start a build**, with **Any File**
  under `/apps/mobile` or `/packages/pairing` (recursive). These are the mobile
  app and its shared invite code; unrelated desktop, Rust, and documentation
  changes do not start TestFlight builds. Use a manual start for root dependency
  or workspace configuration changes that affect mobile without changing either
  of these folders.
- Action: **Archive**, iOS, scheme **Brazier**, configuration **Release**.
- Distribution preparation: **TestFlight (Internal Testing Only)**.
- Post-action: **TestFlight Internal Testing**, group **Brazier Internal**.
- Use the latest stable Xcode/macOS image compatible with the app.

The connected [Master → TestFlight workflow](https://appstoreconnect.apple.com/teams/e3cc8a33-1ac0-4665-98c9-31cd24d0f31c/xcode-cloud/products/5a1c8513-5003-4686-a295-5ac62e266e80/workflows/92686A25-B109-4793-B628-F736D591076B)
uses `master` for both code-push and manual starts. Apple stores these settings
in Xcode Cloud, not a GitHub Actions YAML file.
Rebuild the iOS app after changes to the native pairing bridge. The
checked-in `ios/Brazier/BrazierTLSPinning.m` and the Expo plugin copy
must match for Xcode Cloud and local prebuilds to use the same checks.

The committed `ios/ci_scripts/ci_post_clone.sh` installs Node 24 and pinned
pnpm, checks the mobile app, and installs locked CocoaPods dependencies.
`ci_pre_xcodebuild.sh` uses Xcode Cloud's build number so each TestFlight
upload is unique. Apple manages cloud signing; desktop notarization secrets
are unrelated to iOS signing.

The native iOS project, shared scheme, and Podfile.lock are committed so Xcode
Cloud can discover the app before running scripts. After changing Expo native
configuration or native dependencies, regenerate and review the project:

```sh
pnpm --filter @brazier/mobile exec expo prebuild --platform ios --no-install
(cd apps/mobile/ios && pod install)
```

Keep `ios/ci_scripts` and the shared scheme when regenerating; avoid
`expo prebuild --clean`, which deletes that directory. Commit native changes
and the updated lockfile. Do not commit `Pods`, `.xcode.env.local`, signing
credentials, or Xcode user data. TestFlight installs include the JavaScript
bundle and do not need Metro. External testers may require Beta App Review;
App Store publication requires a separate App Review submission.

The local `plugins/with-ios-scenes.cjs` config plugin moves React Native startup
to `SceneDelegate` and preserves that change during prebuild. Its Swift source
is `plugins/SceneDelegate.swift`; the appended copy in `AppDelegate.swift` is
generated. `app.json` supplies the scene manifest. This is required when building
with the iOS 27 SDK: UIKit terminates apps using only the old app delegate
lifecycle before they display a screen. Scene callbacks also forward lifecycle
events and links to the Expo app delegate.

The **Mobile iOS** GitHub workflow builds and launches a Release simulator app
for mobile changes, checking that it stays alive without Metro. To repeat the
launch check locally after building a Release simulator app:

```sh
bash apps/mobile/scripts/smoke-ios.sh <simulator-udid> <path-to-Brazier.app>
```

## Models on this device

**This device** sits next to the paired hosts in Settings and works with no
host paired. It supports text chat, **Agent** tasks and local media generation. Conversations are saved in the app's
documents on the phone, and so are the models.

Open **Models** to add one. **Recommended** lists models chosen for the
phone: only ones a runtime on it can load, ordered by quality among those that
fit its memory, with one best pick for chat and one for images, each with its
size and what it is good at. **Search Hugging Face** finds others: results are
limited to formats the phone can run (GGUF chat models, MLX repositories on
iOS, image checkpoints), can be sorted by downloads, trend, likes or date, and
page with **Show more results**. Tap a result to see its files with their
quantisation, size and whether each fits the phone's memory and free space,
and download one. Typing `owner/name` or pasting a huggingface.co link opens
that repository directly. The screen also lists what is stored, with a
**Delete** action. Only public, ungated repositories work.

The recommendations are the catalogue in `src/local/catalogue.ts`. After
changing it, run `pnpm --filter @brazier/mobile catalogue:verify`, which checks
each entry against Hugging Face: the repository is public, the file exists,
the size matches, and a GGUF's architecture is one the bundled llama.cpp loads.

### Agent on this device

Choose **This device**, then open the menu and tap **Agent**. Pick a
GGUF model trained for function calling. Agent lists models by runtime, so
a model without a tool-capable chat template can still appear. Apple
Intelligence and MLX models are available in ordinary chat.

Start a task with a message, or tap **Files & terminal** to create a workspace
before choosing a model. For example, run these commands one at a time.

```sh
printf 'pear\napple\npear\n' > fruit
sort fruit | uniq > distinct
cat distinct
```

The agent can read these files and use the same commands. Try asking it to
count the unique lines in `fruit` and save the answer in `summary.txt`. Tap a
tool call to see what ran. Open **Files & terminal** to inspect files or share
selected text. The menu lets you reopen, rename or delete a task.

- Each task has a private virtual text filesystem shared by its branches.
  The app saves files and the working directory on the phone. Deleting a
  task removes its files. Ordinary chats have no access to the shell.
- The shell understands quotes, pipelines, output redirects and a small set
  of built-ins. Run `help` for a list. It cannot start processes, install
  packages, read device paths or open network connections. A workspace holds
  64 entries including the root, 32,768 characters per file and 131,072 total.
- The calculator, clock and shell are enabled by default. In **Tools**,
  enable **Web search** or **Web fetch** for online tasks. Starting or
  reopening a task turns web access off. Enabled web tools can send task
  details and file contents in searches and URLs. Only enable them for
  trusted tasks.
- A reply gets up to six successful tool rounds, or fewer if configured in
  Settings, plus two retries and up to four calls per round. Stopping during
  inference discards pending file changes. It cannot retract web requests.

### Tools on this device

A GGUF model chatting on this device can call three tools that run on the
phone, with no host involved (`src/local/tools.ts`):

- **Web search** asks DuckDuckGo's HTML endpoint, which needs no account or
  API key, and falls back to its lite endpoint. DuckDuckGo limits how often one
  network may search; the tool then reports that instead of results.
- **Web fetch** reads one public page and returns its readable text: the
  article or main part, without scripts, styles and navigation. It reads at
  most 512 KB, waits at most 15 seconds, and returns the first 3,000 characters,
  because a phone model's context is small. Pages are requested over `https`
  only (an `http` address is upgraded) and only from public names: loopback,
  private, link-local and other reserved addresses, local-network names and
  URLs with credentials are refused. Redirects are followed by the tool, at
  most five, and each address is checked before it is contacted. A public name
  that resolves to a private address is not detected.
- **Current time** reads the phone's clock.

The tools menu in the composer turns each one on or off; the choice is kept
apart from the host tools of the same name. With every tool off, nothing but
the model runs. A search query or page address leaves the phone only when the
model calls a tool. Tool calls and results show in the conversation and are
saved with it, as with a host. Settings lets you limit tool rounds. The model receives shortened results
from earlier turns. A page
can contain text written to steer the model; turn the web tools off for a
conversation that should stay on the phone.
Apple Intelligence and MLX models chat without tools, and the menu is hidden
for them.

GGUF models run through llama.cpp (`llama.rn`, pinned to
0.13.0-rc.12 for its newer llama.cpp), using Metal on an iPhone and the CPU in the iOS Simulator.
On iOS 26 and later with Apple Intelligence turned on, **Apple Intelligence**
(Apple's Foundation Models system model) is also listed, with nothing to
download. It is checked at runtime and weak-linked, so the app still installs
on earlier versions and simply does not list it there. Its Swift source is
`plugins/on-device/BrazierAppleModelEngine.swift`; `BrazierOnDevice.m` is the
bridge the app calls, and `plugins/with-on-device.cjs` copies both into the
Xcode project during prebuild.

On an iPhone or iPad with iOS 17 or later, MLX repositories (for example from
`mlx-community`) can be downloaded too and run through Apple's
[mlx-swift-lm](https://github.com/ml-explore/mlx-swift-lm). MLX cannot run in
the iOS Simulator, so it is not offered there. MLX needs iOS 17, which is why
the app's minimum iOS version is 17.0. It is built as a separate framework
target, `BrazierMLX` (`plugins/mlx/BrazierMLXEngine.swift`), which the app
embeds without linking and loads the first time it is needed. `plugins/mlx/mlx_target.rb` creates the target and its Swift package
references (pinned to exact versions); the Podfile runs it after `pod install`
and it does nothing once the target exists. Package versions are locked in
`ios/Brazier.xcworkspace/xcshareddata/swiftpm/Package.resolved`.

### Images on this device

A repository that Hugging Face tags as an image model (`text-to-image`,
`stable-diffusion`, `sd.cpp`, `diffusers`) lists its single-file checkpoints
instead: any GGUF, or a `.safetensors` at the top level. They run through
[stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp) and
appear in **Generate**, not in Chat. Models that need separate text-encoder or
VAE files (FLUX, SD3 and later) are not supported. Loading an image model
frees the chat model, and the other way round.

`modules/brazier-sdcpp` is the native module, autolinked on both platforms.
`SDCPP_COMMIT` pins the upstream commit; `scripts/fetch.sh` checks it out into
`vendor/` (not committed). `cpp/brazier_sd.cpp` is the shared wrapper around
the library's C API, with a thin bridge per platform (`ios/BrazierSdcpp.mm`,
`android/`).

- iOS: the Podfile runs `scripts/build-ios.sh`, which needs `cmake` and builds
  a static `sdcpp.xcframework` with Metal for arm64 devices and arm64
  simulators (a few minutes, once per pinned commit). Intel simulators are
  excluded. Metal is used on an A14 or newer; older chips and the Simulator
  use the CPU.
- Android: Gradle compiles the library from source with the NDK for
  `arm64-v8a` and `x86_64`, CPU only.

`src/local/images.ts` holds the `ImageRuntime` interface and the engine that
loads one model and runs one job at a time; `Generator` in `src/media.ts` is
what the Generate screen talks to, implemented by a paired host and by this
device.

## History

**Generate** lists past generations under the form as a gallery by day, searchable by prompt and model. An entry
opens with its media (**Save to Photos**, **Share**), prompt, negative prompt, model, settings and date; **Reuse
settings** puts them back in the form and **Delete** removes the entry.

- Paired host: the host records what its Generate endpoints produce (`GET /api/v1/generate/history`,
  `DELETE /api/v1/generate/history/{id}`), so the phone lists what the desktop app and other phones generated as
  well, and deleting an entry deletes it for all of them. The phone keeps a copy of the list
  (`generate-history-<host>.json` in the app's documents) to show when the host cannot be reached. A host too old
  to keep a history lists only what this phone generated on it. Media a chat model made with a tool is in its
  conversation, not here.
- This device: entries and their images are kept in the app's documents (`local/generate-history.json`,
  `local/images/`); deleting an entry deletes its image.

Both hold the newest 500. `src/history.ts` has the store and the host client, `src/Gallery.tsx` the gallery.

The menu of Chat (`src/Conversations.tsx`) lists conversations with the one written to last first, searches them
by title and message text, and renames and deletes them (**⋯**, or a long press), on a host through its conversation endpoints and
on this device in `src/local/conversations.ts`.

Title matches appear as you type. Press **Search** to check messages immediately,
or wait a moment. Clear the search to return to the full list. If a host is
unavailable, matching titles remain visible and **Retry search** checks again.
The drawer keeps its cached conversations during refresh. **Retry** fetches
the list again after a connection failure.

Unsent text and attachments stay in memory for each chat or on-device task
while its screen is mounted. Switching conversations returns any queued
follow-ups to the draft they came from. Starting an incognito chat moves the
current new-chat draft into it. Leaving incognito discards that draft.

Paired Agent tasks keep separate text and image drafts in memory. When
you reopen a task, unread guidance stays queued for the same run. If the
run ended first, review those messages in the composer. Zot chats keep
separate text drafts.

In **Zots**, scroll up and tap **Load older messages** to see earlier history.
**Stop waiting** disconnects this phone from the reply. The Zot can still
finish on the host. If delivery was interrupted, check the latest messages
before resending any text restored to the composer.

Completion notifications open on the host and account that produced them.
The app asks before switching hosts, since doing so clears in-memory drafts.
For older notifications with no host information and multiple paired hosts,
open the item from its original host's history.
Declining the notification prompt turns **Settings → Completion alerts** off.
Enable it again there to request permission or open the system settings.

`src/local/engine.ts` is the interface Chat talks to; a paired host and this
device both implement it, and each on-device runtime is a `Runtime` behind it.

## Pair and chat

1. Use the host's direct HTTPS address on a reachable network or a trusted
   HTTPS reverse proxy. See [remote access](../../docs/remote-access.md).
2. In desktop **Manage → Connections → Invite Devices**, create a one-time
   invite with **Inference** access. Include **Agent** to run tasks or use
   Live View. Scan the QR or paste the complete **Copy invite** text into
   the mobile app. Direct connections need the certificate in that invite.
3. Review the host, origin, and scopes, then confirm. The app stores its
   credential in Keychain (iOS) or Keystore-backed encrypted storage (Android).
   If the host revokes it, choose **Pair again** and use a new invite.
4. Choose a text model to prepare it for chat. Open a saved conversation or start
   a new one, send a message, and use **Stop** to abort generation.

If the certificate at a saved address changes, check with the host owner
before proceeding. Once you have confirmed the change, go to **Settings →
Run models on**, open **…** beside that host, select **Remove**, and scan
a fresh invite. Removing the host only forgets the connection on this phone.

A model's reasoning is shown folded above its reply, with a paired host or on
this device, and is saved with the reply. **Regenerate** under the last reply
writes it again, and **Edit** under a message you sent puts it back in the
composer to send again. Either way the earlier version stays saved as another
branch; where a message has more than one, **‹ 2/3 ›** under it switches
between them, as in the desktop app.

With a paired host, **+** attaches photos and videos from the library and
files: documents always, images with a vision model, audio when the host
transcribes or the model hears, video when the host has ffmpeg and the model
sees. A photo stored as HEIC is sent as a JPEG, whether it comes from Photos
or from Files. A file is sent to the host when it is chosen, 50 MB at most.
Earlier media the chosen model cannot read is left out of what the model is
sent, with a note in its place, and stays in the conversation for a model that
can.

For a model on this device, **+** attaches text files and the text of Word
(.docx), RTF and HTML documents, read on the phone and saved in the message.
The first 6,000 characters of a file are kept. PDF and media need a paired
host.

An **incognito chat**, started with the ghost at the top of a new chat, is kept only on the screen:
no conversation is made on the host or the phone, the host is not asked to
save the reply, and memories are not recalled. Leaving it, or closing the app,
discards it, and deletes from the host the files that were attached to it
(unless the same file is also in a saved message or already was on the host).
If the app is closed instead, those files stay on the host.

Chats with a paired host use what the host remembers: each turn recalls the
host's saved memories with the host's memory settings (the defaults when the
phone was paired without **management** access, which reading them needs).
While the host's memory is on, the model can also save a new memory or search
the saved ones during a reply; the host runs both, as it does for the desktop
app. **Settings → Memory** lists, searches and forgets memories. Chats on this
device do not use memory.

For a local Android emulator smoke test, a **debug** build also accepts
`http://10.0.2.2:7614` (the emulator's host-loopback alias). Start a local
daemon on port 7614 with authentication enabled, then issue an inference invite
via the authenticated `POST /api/v1/auth/pairings` endpoint. Paste the legacy
format below with its actual ID and one-time code. Do not use a real credential
or a public host with this debug-only HTTP exception.

```text
Daemon URL: http://10.0.2.2:7614
Pairing id: <id>
Pairing code: <code>
```
