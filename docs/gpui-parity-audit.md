# GPUI Parity Push & Follow-Up Audit (`59eff914..HEAD`)

Audit of all changes from `v0.5.4-beta.1` (`59eff914`) through `HEAD` (`6b2ecf72`), covering Phase 0 foundations/voice/protocol, the parallel GPUI feature parity merges, `v0.5.5-beta.1`/`beta.2`, and PRs #160 and #161.

Every finding below was verified directly against the code in `HEAD`.

---

## Critical

### C1. Stored Remote Connection API Key Exfiltration & Broken Key Clearing
- **Files:** `crates/brazierd/src/api.rs:3870-3906` (`test_remote_connection_draft`), `crates/brazier-runtime/src/remote.rs:121-143`, `apps/gpui/src/settings/integrations.rs:130-143`
- **Root cause:** `test_remote_connection_draft` does `request.api_key.filter(|k| !k.is_empty()).or_else(|| existing.api_key)` without checking whether `base_url`'s origin matches `existing.base_url`. Any `Management`-scoped caller can point `base_url` at an attacker-controlled server and exfiltrate the stored bearer token. Worse, GPUI's explicit security guard (`api_key: ""` on URL change) is stripped by `.filter(|k| !k.is_empty())` and silently falls back to `existing.api_key`. `certificate_sha256` is also not normalized/cleared like `remote::upsert`.
- **Stage:** Stage 1

### C2. `Event::Finished` vs `Event::OperationFinished` Merge Split Breaks Chat Tools, Profile Save-and-Continue, and Settings Clean State
- **Files:** `apps/gpui/src/main.rs:3542-3759`, `apps/gpui/src/main.rs:4867-4872`, `apps/gpui/src/main.rs:5685-5782`, `apps/gpui/src/domains/chat.rs:1127-1134`, `apps/gpui/src/shell.rs:2394-2397`
- **Root cause:** `session::run` only emits `Event::OperationFinished`, never `Event::Finished` (which only tests synthesize). Cleanup wired solely into `Event::Finished` never runs in production:
  - `self.tools_request` is never cleared, leaving the Chat Tools popover stuck on `"Loading tools…"` forever and hanging `Manage -> Chat Tools` (`Page::Tools`).
  - `self.after_save_nav` never executes after saving from an unsaved-edits dialog on `Page::Profile(_)`.
  - `self.settings.mark_saved(section, cx)` never runs on `Page::Preferences(_)`.
- **Stage:** Stage 2

### C3. Computer Use Browser Auto-Loop Always Terminates After 0–1 Steps
- **Files:** `apps/gpui/src/main.rs:3669-3683`, `apps/gpui/src/domains/computer.rs:431-501`, `apps/gpui/src/workspace/browser.rs:2203-2220`
- **Root cause:** `handle_operation_finished` for `JobKind::Desktop` unconditionally sets `self.computer.auto_session = None` even on `Ok(())`. Completing `StartBrowser` wipes `auto_session` immediately, and `Suggest` appending an assistant thought step causes `advance_computer_auto` to abort on `last["role"] == "user"`.
- **Stage:** Stage 3

### C4. Chat Computer Use Approval Dialog Permanently Disables "Allow" for Screenshots & Recovery Actions
- **Files:** `apps/gpui/src/session.rs:1437-1455`, `apps/gpui/src/domains/chat.rs:953-1033`
- **Root cause:** `domains/chat.rs` requires a non-empty `proposal.location["kind"]` or disables both Allow buttons with a legacy-location warning, while `session.rs` passes `&Value::Null` as the location for `Screenshot`, `Wait`, `Memorize`, `Terminate`, and browser-recovery actions in default `"Ask"` mode.
- **Stage:** Stage 2

### C5. Attachment-Only Chat Sends Are Silently Dropped and Stuck in `"Sending…"`
- **Files:** `apps/gpui/src/main.rs:710-777`, `apps/gpui/src/main.rs:5959-6025`, `apps/gpui/src/coordinator.rs:1396-1405`
- **Root cause:** `send()` accepts empty `prompt` when attachments exist, clears attachments, pushes an optimistic `"queued"` message, and calls `coordinator.submit_text_with_id(..., "", false)`. `submit_text_with_id` returns `None` on empty text with zero effects — wiping attachments, leaking `PendingChatJob`, and leaving the bubble stuck.
- **Stage:** Stage 2

### C6. Onboarding Calls Non-Existent `/api/v1/models/recommendations` (404) and Reads Wrong Fields
- **Files:** `apps/gpui/src/onboarding.rs:196, 573, 1515-1539` vs `crates/brazierd/src/api.rs:834, 6403-6411`
- **Root cause:** Daemon serves `GET /api/v1/recommendations`, not `/api/v1/models/recommendations`. In addition, `welcome_models_step` reads `display_name`/`model_name`/`reason`/`context_length` instead of `label`/`summary`/`context_tokens`.
- **Stage:** Stage 4

### C7. Onboarding Computer Use Toggle Sends `POST` Instead of `PUT` (405 Method Not Allowed)
- **Files:** `apps/gpui/src/onboarding.rs:219-224` vs `crates/brazierd/src/api.rs:541-543`
- **Root cause:** `finish_welcome()` sends `POST /api/v1/preferences/workspace`, which only registers `GET` and `PUT`.
- **Stage:** Stage 4

---

## High

### H1. UTF-8 Char-Boundary Panic in `foundation::humanize_error`
- **Files:** `apps/gpui/src/foundation.rs:605-626`
- **Root cause:** `status_code_and_detail` slices `&text[i..i + 3]` before verifying `bytes[i + 1..i + 3]` are ASCII digits; panics on any digit followed by a 3/4-byte UTF-8 character (e.g. `"Step 3…"`).
- **Stage:** Stage 2

### H2. UTF-8 Expansion Panic & Raw JSON False Matches in Conversation Search
- **Files:** `crates/brazier-storage/src/db.rs:29-50, 1413-1439`
- **Root cause:** `snippet_around` computes `char_index` in `trimmed.to_lowercase()` and slices `chars[start..end]` in original `trimmed`, panicking when lowercasing expands char count (e.g. `İ` -> `i\u{0307}`). `LIKE` also runs on raw `content_json`, producing false positives on JSON keys like `"image_url"`/`"text"`.
- **Stage:** Stage 1

### H3. Self-Revocation via `/api/v1/auth/users/{id}/devices` Aborts Mid-Handler with 401 and Skips Voice Teardown
- **Files:** `crates/brazierd/src/api.rs:1237-1256, 2009-2047`, `crates/brazierd/src/lib.rs:90-108`
- **Root cause:** `require_auth` only exempts `DELETE /api/v1/auth/clients/{id}` from self-cancellation. Revoking one's own user devices cancels the request permit before awaiting `voice_state()`, returning 401 and aborting voice session teardown.
- **Stage:** Stage 1

### H4. Every Hugging Face Model Advertises Removed `"personaplex"` Compatibility
- **Files:** `crates/brazier-runtime/src/hf.rs:113-129, 302`
- **Root cause:** `infer_hub_capabilities` still includes `"personaplex"` in `engines`, which falls into `_ => true` in `compatible()`.
- **Stage:** Stage 1

### H5. Un-subscribed `InputState`/`TextareaState` Fields Leave Save Buttons Permanently Disabled
- **Files:** `apps/gpui/src/configure.rs:636-660, 1374-1387`, `apps/gpui/src/manage_extras.rs:1100-1102, 3615-3669`, `apps/gpui/src/domains/models/pirate.rs:139-143, 795-805`
- **Root cause:** Per-model settings inputs, HF token input, and Pirate Face key input never subscribe to `InputEvent` -> `cx.notify()`, leaving Save disabled when editing/pasting. Pirate Face also never clears the secret from the input on save.
- **Stage:** Stage 4

### H6. Removing Any Hugging Face Gated-Access Request Always Fails Locally
- **Files:** `apps/gpui/src/manage_extras.rs:1754-1786`
- **Root cause:** Calls `workspace::segment(repo)` (which rejects `'/'`) before the slash-splitting encoder, failing every `owner/repo` with `"Invalid repository name."`.
- **Stage:** Stage 4

### H7. Removing Any Installed Wikipedia Archive from `Page::Knowledge` Always Fails 400
- **Files:** `apps/gpui/src/domains/models.rs:2171-2175, 2227-2235`, `apps/gpui/src/manage_extras.rs:3385-3407`
- **Root cause:** Wikipedia archives report `backend: "kiwix"`, so `ConfirmAction::RemoveKnowledge` sends `DELETE /api/v1/knowledge/kiwix/{id}` instead of `/api/v1/knowledge/wikipedia/{id}`.
- **Stage:** Stage 4

### H8. Remote Host Source Builds & Discover Filter by Local Client OS/Arch Instead of Remote Host Hardware
- **Files:** `apps/gpui/src/configure.rs:1109-1147, 1284-1294, 2446-2478`, `apps/gpui/src/domains/models.rs:4126-4135`
- **Root cause:** Inspects compile-time `std::env::consts::OS`/`ARCH` and `cfg!(target_os/arch)` instead of `self.manage.hardware["os"]`/`["architecture"]`.
- **Stage:** Stage 4

### H9. Regression: Live macOS Camera QR Pairing Scanner Deleted While Swift Bridge Remains Linked
- **Files:** deleted `apps/gpui/src/scanner.rs`, `apps/gpui/src/connections.rs:437-474`, `apps/gpui/ScannerBridge.swift:6`, `apps/gpui/build.rs:20`
- **Root cause:** Commit `fe298c46` deleted `scanner.rs` and removed the `#[cfg(mac_bundle)]` `"Scan QR Code"` button calling `brazier_scan_pairing`.
- **Stage:** Stage 4

### H10. Chat Send Lifecycle Regressions (Thread Blanking, Lost Queued Sends, Dropped Stopping Sends)
- **Files:** `apps/gpui/src/main.rs:5943-6026, 3181-3189`, `apps/gpui/src/session.rs:708-726, 1813-1819`
- **Root cause:** Normal follow-up optimistic messages use `"parent_id": null` (blanking prior history until `StreamThread`); queued sends while streaming capture stale `history`, always fail drift check, and discard user input; sending while `stopping` wipes composer and drops the job.
- **Stage:** Stage 2

### H11. Quit & Unsaved-Edits Flow Defects
- **Files:** `apps/gpui/src/main.rs:2574-2578, 2716-2723, 2792-2804, 6459-6461`, `apps/gpui/src/background.rs:175-193`
- **Root cause:**
  - `Picker::Inference` "Save" executes `PendingNav` synchronously before the async PUT completes.
  - System tray `Request::Quit` unconditionally `break;`s out of the tray/single-instance listener loop when unsaved edits defer quit, and does not unhide a hidden window.
  - `has_unsaved_edits` omits `Page::Preferences(_)`, letting macOS `Cmd+Q` and tray quit discard unsaved settings.
- **Stage:** Stage 2

### H12. Settings -> Voice Permanently Disables Dictation ASR Buttons & Misreports Batch ASR
- **Files:** `apps/gpui/src/workspace/preferences.rs:12, 43-78`, `apps/gpui/src/domains/voice.rs:1386-1388, 3030-3079`, `apps/gpui/src/settings.rs:1142-1182`
- **Root cause:** `preferences::load(api, Section::Voice)` only loads `/api/v1/runtime/settings` and never fetches `/api/v1/capabilities`.
- **Stage:** Stage 3

### H13. Streaming ASR SSE Errors Swallowed & `streaming-asr` -> Whisper Fallback Is Dead Code
- **Files:** `apps/gpui/src/domains/voice/requests.rs:165-186, 287-332`, `apps/gpui/src/domains/voice/config.rs:146-161`, `crates/brazierd/src/api.rs:11005-11017`
- **Root cause:** `brazierd` sends SSE `event: error` without `"type": "error"`, which GPUI ignores; `resolve_asr_fallback` overloads `None` to mean both "no fallback" and "fallback to default Whisper", so fallback never runs.
- **Stage:** Stage 3

### H14. Realtime Voice Barge-In Never Sends `response.cancel` & Parallel Tool Calls Send Premature `response.create`
- **Files:** `apps/gpui/src/voice.rs:167-171, 561-566, 584-591, 611-634`
- **Root cause:** Local VAD barge-in drains the buffer without sending `response.cancel`, so server audio resumes ~90 ms later; `response.create` fires after every tool completion even while other tools remain in flight.
- **Stage:** Stage 3

### H15. Zots "Complete Zot" No-Op, Multi-Zot Stream Wedge, and Unread Badges
- **Files:** `apps/gpui/src/zots.rs:183-185, 363-366, 708-778, 869, 2455-2478`, `crates/brazier-protocol/src/automations.rs:265-282, 304-313`
- **Root cause:** `"Complete Zot"` sends unsupported `{"status":"completed"}` to `PATCH /api/v1/automations/agents/{id}`; global `stream_generation` leaves Zot A wedged in `turns` when Zot B starts streaming; unread badges read nonexistent `agent["unread_count"]` instead of `panel["unread_counts"][id]`.
- **Stage:** Stage 3

### H16. Automations Schedules Tab Reads Enriched Fields Missing from `/api/v1/automations/overview`
- **Files:** `apps/gpui/src/settings/automations.rs:1816-1877`, `apps/gpui/src/workspace/preferences.rs:15`, `crates/brazierd/src/api/automations.rs:266-270, 321, 687-787`
- **Root cause:** `/api/v1/automations/overview` returns raw `ScheduledJob` records, while the UI reads enriched `job_json()` fields (`owner`, `effective_model`, `tool_count`, `schedule_summary`, `next_run_at_local`).
- **Stage:** Stage 3

### H17. Computer Use `Page::Steps` Updates Wipe `panel["sessions"]` and `panel["permissions"]`
- **Files:** `apps/gpui/src/main.rs:5175-5188`, `apps/gpui/src/domains/computer.rs:1612-1615`, `apps/gpui/src/panels.rs:357`
- **Root cause:** In-session `Event::Panel(Page::Steps(_), ...)` overwrites `self.panel` without preserving `sessions` or `permissions`, emptying the sidebar and disabling `"Continue desktop session"`.
- **Stage:** Stage 3

### H18. Incomplete Checkout SHA Pinning in `.github/workflows/release.yml` (PR #161)
- **Files:** `.github/workflows/release.yml:65, 184, 237, 353`
- **Root cause:** `verify`, `appimage`, `windows`, and `publish` still check out mutable `${{ inputs.tag || github.ref }}` instead of `needs.validate.outputs.commit`.
- **Stage:** Stage 5

### H19. Guaranteed Failing Unit Tests in `apps/macos` and `apps/desktop` (Incomplete PersonaPlex Removal)
- **Files:**
  - `apps/macos/Tests/BrazierKitTests/GenerationVoiceTests.swift:115-120`
  - `apps/desktop/src/renderer/src/model-utils.test.ts:102-105`
  - `apps/desktop/src/renderer/src/buildFeatures.test.ts:12-16`
- **Stage:** Stage 5

---

## Medium

- **M1 (`crates/brazierd/src/api/automations.rs:344-357`):** `PUT /api/v1/automations/settings` overwrites saved custom timezone/offset whenever window hours are edited or cleared. *(Stage 1)*
- **M2 (`crates/brazierd/src/api/automations.rs:140-178`, `crates/brazierd/src/api.rs:1495-1511`):** `system_timezone_info()` uses Windows `BaseUtcOffset` (ignores DST) and both it and `host_computer_name()` run blocking `std::process::Command::output()` directly on Tokio workers. *(Stage 1)*
- **M3 (`crates/brazierd/src/api.rs:7108-7132`):** Voice recommendation setups (`QueuedWork::Voice`) never populate `default_voice_model`. *(Stage 1)*
- **M4 (`crates/brazierd/src/api.rs:3709-3755`):** Lost-update race & redundant granted checks in `POST /api/v1/huggingface/access/check`. *(Stage 1)*
- **M5 (`apps/gpui/src/chat_extras.rs:131-146`, `apps/gpui/src/domains/chat.rs:770-781`):** Tool-generated media in Chat is hidden by default behind collapsed tool details. *(Stage 2)*
- **M6 (`apps/gpui/src/domains/chat/media.rs:15, 434, 500`):** Private chat images are base64-decoded on every frame; `private_images` cache is never read. *(Stage 2)*
- **M7 (`apps/gpui/src/chat_extras.rs:1045-1091`, `apps/gpui/src/main.rs:4594-4804`):** `ensure_inline_image` lacks blob hash validation, response size limit, `connection_generation` guard, and `Event::Host` cache clearing. *(Stage 2)*
- **M8 (`apps/gpui/src/domains/chat.rs:1978-1998`):** `"Recall memory"` toggle in Chat Tools is wrongly disabled for non-tool-calling models. *(Stage 2)*
- **M9 (`apps/gpui/src/inference.rs:286-348, 544-658, 868, 890, 1263-1335`):** Inference panel double-counts KV cache, renders duplicate residency bars, leaves `context_size` text input dead, and displays raw float noise. *(Stage 2)*
- **M10 (`apps/gpui/src/main.rs:521, 1808, 3542-3759`):** `memory_loading` and `searching` flags stick permanently on daemon errors. *(Stage 2)*
- **M11 (`apps/gpui/src/domains/computer.rs`, `apps/gpui/src/domains/agents.rs`, `apps/gpui/src/domains/agents/commands.rs`):** Non-exclusive `JobKind::Desktop` & `JobKind::Agent` ops leave `self.busy == false`, allowing duplicate concurrent submissions/approvals. *(Stage 3)*
- **M12 (`apps/gpui/src/settings/automations.rs:1167, 1188-1203`):** Resource limit inputs say `"Custom value in GiB"` while parsing/saving raw MiB. *(Stage 3)*
- **M13 (`apps/gpui/src/zots.rs:1305-1335, 1381-1391`):** Zot workspace banner recovery buttons navigate out of Zots to `Settings -> Automations`. *(Stage 3)*
- **M14 (`apps/gpui/src/domains/agents.rs:611, 631-648`, `apps/gpui/src/panels.rs:46, 79-81`):** Agent approval denial notes are never cleared and leak across 8 shared hash slots. *(Stage 3)*
- **M15 (`apps/gpui/src/settings/server.rs:103-120, 404-414`, `apps/gpui/src/settings.rs:982-991, 1047-1057`):** OpenAI Server footer bypasses confirmation modal and `keys_missing` guard, and `server_dirty()` wrongly tracks `client_name`. *(Stage 4)*
- **M16 (`apps/gpui/src/hosts.rs:420-423, 626-785, 995, 1033-1052, 1116-1121`, `apps/gpui/src/pairing.rs:201-205, 534-564`):** Host switcher mixes Vec position with `option.index`; `"Test Connection"` on local pings remote; `probe_host_key` cancels sibling probes; `"Edit Host in Connections…"` opens blank Add form; active-host health probe omits `expected_instance_id` (papered over with `#[allow(dead_code)]` in PR #160). *(Stage 4)*
- **M17 (`apps/gpui/src/domains/generate/ui.rs:369-400`, `apps/gpui/src/domains/generate/state.rs:234-235`):** Generate `"Load more"` corrupts `v.panel` after navigating away; integrated-GPU resolution clamping never matches daemon hardware JSON. *(Stage 4)*
- **M18 (`apps/gpui/src/manage_extras.rs:1006, 1049, 3560, 3723`, `apps/gpui/src/domains/models.rs:1730-1813`):** Duplicate desynced HF access-request state (and duplicate "Create a token" button), plus unreachable gated-access UI for image/video recommendations. *(Stage 4)*
- **M19 (`apps/gpui/src/settings/integrations.rs:231-238, 372-376`):** Remote Connections `"Test Draft"` stays stuck on `"Testing draft…"` after completion and fails on unmodified existing servers. *(Stage 4)*
- **M20 (`.github/workflows/ci.yml:132-159`):** `release-packages` builds macOS `.app` without running any smoke test. *(Stage 5)*
- **M21 (`apps/macos/Sources/BrazierKit/VoiceAPI.swift:24-30`, `apps/macos/Sources/BrazierMac/Voice/VoiceController.swift`):** `VoiceAPI` advertises `openai-realtime-duplex` while `VoiceController` still speaks Moshi binary frames. *(Stage 5)*
- **M22 (`apps/desktop/src/renderer/src/components/ManagePanel.tsx:4439-4443`, `apps/desktop/src/renderer/src/components/manage/buildRuntime.ts:3-11`):** Electron Manage -> Runtimes hides and cannot build `vllm-omni` / `fish-mlx`. *(Stage 5)*

---

## Low

- **L1 (`crates/brazierd/src/agent_harness.rs:320-364`):** `RunSummary::tool_entry_mut` double-counts/duplicates tool calls without `toolCallId`. *(Stage 1)*
- **L2 (`crates/brazier-storage/src/automation_store.rs:2771-2783`):** `revert_dream_run_tx` hardcodes `source = 'dreaming'` on restored user memories. *(Stage 1)*
- **L3 (`crates/brazierd/src/api.rs:6790-6796, 4799`, `crates/brazier-agent/src/computer_exec.rs:464, 481-501`):** `StartRecommendationSetupRequest.works` missing `#[serde(default)]`; `add_memory` uncapped; `computer_setup` reports `local_control: auth.owner` without loopback/local-control check. *(Stage 1)*
- **L4 (`apps/gpui/src/workspace.rs:120,141,153,174`, `apps/gpui/src/shell.rs:376-405, 2064-2073, 3170, 3555-3573`, `apps/gpui/src/panels.rs:281`, `apps/gpui/src/main.rs:3297`, `apps/gpui/src/domains/chat.rs:384-396`):** Dead `workspace::Action` variants (`Build`, `Search`, `FindMemory`, `Install`); `highlighted_snippet` UTF-8 boundary assumption; horizontal search snippet layout; Manage sidebar filter/render desync & duplicate `Ctrl+Q`; Chat Settings rename `Enter` blocked; dead `Page::Updates` check; duplicate empty-state CTA. *(Stage 2)*
- **L5 (`apps/gpui/src/coordinator.rs`, `apps/gpui/src/settings/automations.rs:459-472`, `apps/gpui/src/zots.rs:853`, `apps/gpui/src/domains/voice.rs:1126-1136`):** Orphaned voice orchestration code in `coordinator.rs`; unwired `Record::save_label`; Zots sort by nonexistent `created_at_ms`; 60ms `Levels` tick clobbering voice status messages. *(Stage 3)*
- **L6 (`apps/gpui/src/domains/models/requests.rs:753-769`, `apps/gpui/src/manage_extras.rs:1945-2001`, `apps/gpui/src/settings.rs:589-595`, `apps/gpui/src/onboarding.rs:869-870`, `apps/gpui/src/domains/models/pirate.rs:445`):** Capability overrides saved before daemon save; runtime install stream stuck on EOF without `done`; dead `fallback_model` visibility check; onboarding host-switch race; byte-slicing `revision` in `pirate.rs`. *(Stage 4)*
- **L7 (`scripts/daemon-artifact.mjs`, `.github/actions/cache-swift/action.yml`, `docs/releasing.md`):** Dead `daemon-artifact.mjs` pack/verify code, uncached SwiftPM resolution, and stale release docs. *(Stage 5)*

---

## Remediation Stages

1. **Stage 1 — Backend Security, Storage & Daemon (`crates/`)**: C1, H2, H3, H4, M1–M4, L1–L3 + regression tests.
2. **Stage 2 — GPUI Core Lifecycle, Foundation, Chat & Inference (`apps/gpui`)**: C2, C4, C5, H1, H10, H11, M5–M10, L4 + regression tests.
3. **Stage 3 — GPUI Voice, Computer Use, Zots, Agents & Automations (`apps/gpui`)**: C3, H12–H17, M11–M14, L5 + regression tests.
4. **Stage 4 — GPUI Onboarding, Models, Generate, Settings, Hosts & Pairing (`apps/gpui`)**: C6, C7, H5–H9, M15–M19, L6 + regression tests.
5. **Stage 5 — CI/CD, Cross-Platform Tests & Docs**: H18, H19, M20–M22, L7 + full workspace verification.
