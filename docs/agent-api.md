# Agent runs API (v1)

The daemon-hosted runtime supports structured tool calls, text-encoded tool
calls (Qwen/Hermes, XML, Harmony, Mistral, and known-tool fenced JSON), and
manual approvals and model review. It separates inline reasoning from visible
text when a model does not provide a reasoning channel. The desktop client uses
these same endpoints.

A run asks the model configured on an existing agent session to answer a new
prompt. The daemon runs the model loop and executes tools through its existing
policy broker. Disconnecting from a run does **not** stop it.

## Authentication and host selection

Use `Authorization: Bearer <api key>` on every request, including SSE. Paired
devices need the **Agent** scope; starting, resuming, or compacting also requires
**Inference**. Sessions and runs are private to the authenticated user on the
selected daemon. A user's paired devices share that user's sessions. Session
IDs from another user return `404`, not a discoverable ownership error.

Send requests to the daemon that owns the workspace and session. This daemon
also picks the model. It supports its own models and remote model connections
that are already configured there (`remote:<connection>/<model>`). The run API
does not accept an inference URL, token, or execution host in the request.
To use a separate inference host without changing the stored session model,
set `inferenceConnection` when starting a run. Its value is the ID of an
enabled connection already saved on the execution daemon, and the session's
model ID is sent to that inference host unchanged. Tools, transcripts,
approvals, and SSE stay on the execution daemon. The run records the resolved
`remote:<connection>/<model>` ID and uses it on resume.
To trust a remote certificate by fingerprint (including a paired daemon's
self-signed certificate), set `certificate_sha256` on the execution
daemon's saved `/api/v1/remote/connections` entry. Use 64 hexadecimal
characters for the SHA-256 of the leaf certificate's DER encoding. Pinned
connections require HTTPS and reject a different certificate before making an
HTTP request. Omission retains an existing pin; an empty string clears it.

## Routes

`GET /api/v1/agent/sessions` returns the current user's 100 most recent sessions
in `data`. Add `?summary=true` to search the user's entire history on the client.
Each summary includes workspace, model, status and worktree metadata. It omits
compaction text and file undo and redo records. Open a session with
`GET /api/v1/agent/sessions/{session_id}` to load its full details.

The detail response includes `last_run_completion` so a client can restore the
run report without replaying the event stream. It contains the latest run’s
`run-completed` event, omitting `tool_calls` because the transcript already
contains those details. A missing, unfinished, failed or cancelled run returns
`null` in this field. Older hosts may omit the field. Clear the previous report
when a new run starts.

If `workspace_listing` is enabled in `GET /api/v1/agent/capabilities`,
`GET /api/v1/agent/workspace` lists the signed-in user's authorized paths in
`data`, including folders without any tasks. Only the host owner key can
`POST` to that route with `{"path":"/project","user_id":"member-id"}` to
share a project. Omit `user_id` for the owner's own account. The owner
can send `DELETE` with the member ID and exact shared path to stop sharing.
This cancels runs and suspends access to these sessions, preserving files
and history. See [Sharing a project](remote-access.md#share-a-project-with-a-paired-member).

While a session uses a managed Git worktree, changing its folder or removing
its worktree metadata with a regular `PATCH` returns `409`. Use a separate
`PATCH` with `{"confine_to_worktree":false}` to return to the source folder.
The host checks for unapplied changes before removing the worktree.

`GET /api/v1/agent/sessions/{session_id}/worktree` returns a `worktree`
object or `null`. For a managed checkout, use `has_discardable_changes`
to warn about losing edits, including staged versions. `uncommitted_count`
counts pending paths and `uncommitted_paths` previews the first 20. Send
`cleanup_revision` back as `expected_cleanup_revision` in the session
`DELETE` query or the `PATCH` body when disabling isolation. A stale
review returns `409`. Only send `discard_unapplied=true` if the user
confirmed discarding those changes. Older hosts can omit the revision.

Create a session first with `POST /api/v1/agent/sessions`. For example:
`{"model":"gguf:my-model","title":"Example","workspace_path":"/path/on/daemon"}`.
The response includes its `id`. In the table, `R` =
`/api/v1/agent/sessions/{session_id}/runs`; `U` = `R/{run_id}`. These are
literal path parameters, not request fields.

| Method and path | Request | Response |
| --- | --- | --- |
| `POST R` | `{"text":"Explain this project","runId":"optional-client-id","images":[]}` | `202`, run object |
| `POST /api/v1/agent/sessions/{session_id}/compact` | Optional `{"inferenceConnection":"saved-id"}` | `202`, compaction run object; `409` if the session is busy |
| `GET R` | — | `200`, `{"data":[run,...]}`, newest first |
| `GET U` | — | `200`, run object |
| `GET U/events?after=0` | Optional `Last-Event-ID` header overrides `after` | `200`, `text/event-stream` |
| `POST U/approvals/{approval_id}` | Decision, below | `200`, existing daemon approval object |
| `POST U/cancel` | No body | `202` if cancellation is signaled, otherwise `200`; both return a run object |
| `POST U/steer` | `{"id":"client-id","text":"Also update the docs","images":[]}` | `202`; `409` once the run no longer takes messages |
| `DELETE U/steer/{steer_id}` | — | Takes back a message the run has not read yet |
| `POST U/questions/{question_id}` | `{"answer":"Use SQLite"}` | Answers a `question-asked` event |
| `POST /api/v1/agent/sessions/{session_id}/fork` | `{"message_id":"optional"}` | `200`, a new session with the transcript up to that message |
| `POST /api/v1/agent/sessions/{session_id}/undo`, `/redo` | No body | `200`, `{"session":...,"changed_paths":[...]}`; `409` if nothing can be undone |
| `POST U/resume` | No body | `202`, same run ID and sequence space; `409` if not resumable |

`runId` is optional and may contain 1–128 ASCII letters, digits, hyphens and
underscores. Pick one before sending if you need to look up the result of a
start whose response was lost. A duplicate ID or an active/interrupted run in
the same session yields `409`, without appending another user message.
`images` can contain up to eight base64 data URLs (PNG, JPEG, WebP or GIF),
subject to a 20 MiB request limit and the model's own image support.
Manual compaction requires Agent and Inference scopes. Follow the returned
run's SSE stream through the terminal event. The `run-completed` event reports
`compacted_messages`. When this is zero the transcript stays in place and the
host skips the `compacted` event. Otherwise replace the transcript with
`keptMessages`, which already includes the summary. A compact run adds no
user prompt or assistant reply and cannot be resumed.

Automatic compaction starts when the transcript has at least nine messages
and estimated input reaches 75% of the known context window. The estimate
includes the system prompt, tool definitions and message content at roughly
four bytes per token. Prefill events can update the context size. Compaction
keeps roughly six recent messages together with their tool calls, summarizes
earlier work and records a factual digest. A context overflow before streamed
output can trigger one retry with oversized tool outputs clipped.

### Reviewing an isolated checkout

Set `confine_to_worktree` to true on creation to work in a separate Git
checkout. Hosts with `worktree_review` in `GET /api/v1/agent/capabilities`
accept `GET /api/v1/agent/sessions/{session_id}/worktree?review=true`.
The result contains `running` and a `review` with `changed_paths`,
`source_clean` and `revision`. A task without a managed checkout returns
`{"worktree":null}`.

After confirmation, send the unmodified revision object as
`expected_revision` to `POST /api/v1/agent/sessions/{session_id}/apply-worktree`.
The host compares the worktree, base tree, new tree and source HEAD again.
A stale review, dirty source or active run prevents the apply. Successful
changes remain unstaged. Older clients may still send `{}` without a review.

### Computer Use from paired clients

`GET /api/v1/agent/capabilities` reports `can_use_computer`, `power_tools`,
`sandbox_trusted`, `computer_use_targets`, `computer_use_supported_targets`, `manual_compaction`,
`worktree_confinement` and `worktree_review`. These session defaults are
available with the Agent scope. For the host prerequisites and account
settings see [Live View](remote-access.md#live-view-and-mobile-devices).

Use `enabled_tools` to opt into `computer_use`. A supplied
`computer_use_targets` list on creation or update must be nonempty and
contain known targets. Omitting it on creation inherits the host defaults.
The daemon intersects the selection with its platform support before
advertising the tool. An empty intersection disables it. Use
`GET /api/v1/computer/devices` to check installed software and devices.
To disable screen actions, remove `computer_use` from the enabled tools.
Mobile targets are `android` and `ios_simulator`. Pass the exact serial
or UDID as `device_id` when several devices are online. Direct desktop
control and starting an isolated desktop have separate local restrictions.

| Route under `/api/v1` | Purpose |
| --- | --- |
| `GET /computer/devices` | List browser availability, Android serials and AVD names, and iOS Simulator UDIDs on the execution host. |
| `POST /computer/devices/boot` | Pass `target`, `id` (AVD name or simulator UDID) and optional `headless`. Wait for the returned `device.serial` or `device.udid`. |
| `POST /computer/devices/shutdown` | Pass `target` and the running emulator serial or simulator UDID as `id`. This stops matching sessions. |
| `GET /agent/sessions/{session_id}/computer` | Return the owned task’s active `sessions` for attachment. |
| `GET /computer/sessions/{id}/stream` | Follow base64-encoded image frames over SSE. Close the connection when hidden. |
| `POST /computer/sessions/{id}/preview` | Capture one frame. Start with `?since=` and pass back the last `frame_id` to omit duplicate images. An unchanged response has `unchanged: true`. Older hosts send the full image. |

Both preview routes check the caller’s access. Live frames stay out of
step history. Direct input and model actions can still appear in history.
Coordinates use 0–1000 on each axis relative to the current screen.
Refresh after a lost input response before deciding whether to repeat it.

### Main agent goals

Send `/goal <objective>` as the run text to set or replace a session goal.
The objective can contain up to 4 KiB of text.
Use `/goal` to inspect it and `/goal clear` to remove it. An active goal
survives compaction verbatim. Subagent prompts cannot set the parent's goal.

Before finishing, the main model checks its proposed reply against the goal
and recent evidence in a separate request without tools. It continues if
work remains and clears the goal on a verified result. A blocker, an
inconclusive check or repeated attempts to finish without further actions
pause work and retain the goal for the next user message. Cancellation stops
the run. These checks do not grant new permissions.

### Steering and questions

`steer` hands a message to a running agent, which reads it before its next
model turn. Keep the same `id` when retrying. If the run has ended, send the
message as a new run with that `id` as its `runId`: a message the agent already
read returns the run that read it instead of starting another.

An agent can ask a question with its `ask_user` tool. The run emits
`question-asked` with `questionId`, `question` and `options`, waits for the
answer, then emits `question-answered`. Cancelling the run withdraws the
question. Subagents cannot ask.

### Plan and review turns

In a Heavy session, run text starting with `/plan <task>` or `/review [what]`
starts a turn that is offered only tools that change nothing. The next ordinary
message works normally. Light sessions answer `400`.

### Undo

A Heavy run in a Git workspace records the files just before its first tool
that may change them, and again when it ends. `undo` puts back the difference
for the latest such run and `redo` applies it again, up to 20 runs. Later edits
to other parts of the files are kept. If the files no longer match, nothing
changes and the answer is `409`. Ignored files are not recorded, and edits
someone else makes during the run count as part of it.

### Workspace checks and skills

`PUT /api/v1/agent/workspaces/check` with
`{"workspace_path":"/path","command":"npm test"}` sets a command that runs
before a task that edited files may finish. It is an ordinary `bash` call with
the usual approvals. A failure goes back to the agent, up to three times.

Skills are folders with a `SKILL.md`, found in the workspace and home folders
`.agents/skills`, `.claude/skills` and `.codex/skills`, and in Brazier's own
data folder. `GET/POST /api/v1/skills` and `PUT/DELETE /api/v1/skills/{id}`
manage them and need host management access.

### Heavy instructions, rules and hooks

Besides the workspace's own `AGENTS.md` or `CLAUDE.md`, Heavy agents get the
host owner's file (`AGENTS.md` in Brazier's data folder, else the one in
`~/.agents`, `~/.codex` or `~/.claude`). A nested file is added to the result
of the first tool call that touches its folder.

`PUT /api/v1/preferences/agent` accepts `command_rules` and `hooks`, one entry
per line. Leaving a field out keeps what is stored.

```text
allow cargo test
deny git push
```

Rules match the first words of a `command` argument. `allow` skips the
approval for a single plain command without network access or paths outside the
workspace. `deny` refuses a command found anywhere in the line, in every
permission mode. Deny rules prevent accidents; they are not a sandbox.

```text
before bash: ./check-command.sh
after edit: npx prettier --write src
finish: say done
```

Hooks run on the host, outside the sandbox, in the workspace, for up to 60
seconds, with JSON on standard input (`event`, `session_id`, `tool`,
`arguments`, `output`). A failing `before` hook stops the tool. What an `after`
hook prints is added to the tool's result.

### Tool images

Tool-returned images are sent to the model after the complete tool-result
block. Computer Use retains the last three screenshots in the active run.
These images are not added to the durable transcript or SSE stream and are
not replayed after interruption.

Run object:

```json
{
  "id": "client-run",
  "sessionId": "session-id",
  "model": "gguf:my-model",
  "status": "awaiting-approval",
  "canResume": false,
  "approvalId": "approval-id",
  "error": null,
  "createdAt": "2026-01-01T12:00:00.000Z",
  "updatedAt": "2026-01-01T12:00:01.000Z"
}
```

`approvalId` and `error` are nullable. Route errors use the daemon's standard
`{"error":{"message":"..."}}` envelope; malformed JSON and invalid request
framing can also receive a framework rejection.

### Decisions

Use the ID and exact `approval.execution_location` from an `approval-required`
event. Show the location and the action summary to the user before approving.
For example:

```json
{
  "decision": "deny",
  "scope": "once",
  "expected_execution_location": {
    "kind": "daemon",
    "daemon_instance_id": "value-from-event",
    "daemon_display_name": "value-from-event",
    "platform": "macos",
    "arch": "aarch64"
  }
}
```

Copy the full location object from the event rather than rebuilding it from
this example. `decision` is `approve` or `deny`. `scope` is `once`, or
`session` when the approval explicitly permits it (`allow_session_scope`).
An optional `note` is a string. Approval is not tool completion; continue
reading events for the result. The daemon rechecks the approved arguments and
its policy before execution.

In `approve-for-me` permission mode, the run emits `approval-required` first
so the approval is visible immediately, then asks its model to review eligible
sandboxed actions against the original user instructions. `approval-reviewed`
with phase `started` means the reviewer is evaluating it; the user can still
approve or deny the held approval at any time. A clear approval records one
execution (`phase: "approved"`). Host, destructive, unisolated, and network
elevations, an incomplete set of user instructions after compaction, and an
unclear or failed review are declined by the daemon (`phase: "declined"`) and
the tool call is refused to the agent instead of waiting for an absent user.

## Stream and state

All calls emitted by the model are executed. For models known to handle
parallel calls, consecutive sandbox safe/read tools run concurrently; other
models, host actions, and all effectful actions run one at a time as effect
barriers. Tool messages are committed in model call order, and any held actions
are presented one at a time.

### Delegation

Sessions with `spawn_subagent` enabled also expose four controls.
Each child ID belongs to one parent run and has a separate transcript.
Assign distinct files to concurrent writers.

| Tool | Behavior |
| --- | --- |
| `spawn_subagent` | Supply one `prompt` or 1–128 distinct nonempty strings in `prompts`. By default the caller waits for the batch. Set `background: true` to receive `agents[].agent_id` immediately. |
| `list_agents` | Show each child's ID, task, role, model, status and pending message count. |
| `send_message` | Queue a `message` for `agent_id`. A busy child reads messages between tool rounds. A message left after completion starts another run in the same child session. |
| `wait_agent` | Wait for all children or a subset in `agent_ids`. The default timeout is 30 seconds. Set `timeout_ms` from 1 to 300000. A timeout returns available reports and leaves work running. |
| `stop_agent` | Cancel one `agent_id` and wait for its terminal status. |

The default `implementer` role inherits eligible parent tools. `researcher`
and `reviewer` use a read-only tool list. An explicit `model` takes precedence,
then the profile's `research_model` for researchers, then `subagent_model`,
then the parent model. Configure the research model to use a smaller model
for investigations.

The concurrency ceiling is `max_subagents` (default 2, range 1–128).
With a single llama.cpp slot, same-model agents take turns generating while
tools and approval waits overlap. Enable Parallel subagents in the model’s
Agent settings for simultaneous generation. This reserves extra KV memory
when the model loads for Agent mode. Chat loads one slot, and the first agent
request after it reloads the model with the full set; returning to chat keeps
that set. Parallel generation also shortens MTP drafts. Memory warnings can limit batching.
Every slot on one local llama.cpp server has the same context capacity.
Each child has its own transcript and compaction budget. Compatible streams
can share a server on distinct slots. A different local GGUF model waits for
active streams to finish and uses slot zero. Switching models can incur a reload.
Workers release their slots after each task. Later batches and follow-ups
can reuse those slots throughout the run. There is no shared turn or input
byte limit. Explicit tool-round limits still apply to individual runs.

When a child stalls on repeated calls, repeated responses with unchanged
results or six consecutive failed tool rounds, it gets a final tool-free
turn to report partial progress. A `partial` report keeps the child available
for `send_message` during the parent run. An isolated writer resumes in its
existing checkout and only merges on successful completion.

Reports include status, summary, observed file changes, commands, recognized
verification commands and failures. `conflicts` lists overlapping reported
paths across children and the parent. Before publishing a final answer, the
parent collects any unread results and gets another model turn.

### Writer isolation

At a Git repository root, each new implementer gets a private shallow
repository containing the current HEAD commit and a snapshot of staged,
unstaged and non-ignored untracked files. It has independent objects,
refs, configuration, hooks and index. It has no parent remotes or earlier
history. Preparing the copy costs disk space and time proportional to
the snapshots. The normal sandbox and approvals still apply. Read-only roles inspect
the parent workspace. For a non-Git workspace or repository subdirectory,
the daemon serializes individual mutating tools across the parent and children.
Assign disjoint files to writers. Reads and model turns can overlap, so a
multi-step edit is not atomic across tool calls.

The daemon compares changed paths with the original snapshot, checks the
whole binary patch, and applies it under a workspace lock. An overlapping
path blocks the whole patch, even if different lines changed. Successful
integration removes the temporary checkout unless the writer made a commit
or added a branch, tag or stash. A conflict preserves it. Only file changes
are applied to the parent. Older linked checkouts still share Git metadata.
Expand the delegated task in the desktop app to copy its path and inspect
the child transcript. Compare the retained files with the current parent
checkout before carrying over any changes. External editors and independent
shell processes do not participate in the daemon's workspace lock.

### Restart recovery

SQLite records the parent and child IDs, actor, model, role, task, pending
messages, remaining budget, worktree state and results. Consuming an inbox
and appending its message to the child transcript share one transaction.
The daemon rechecks the original actor's access at startup. It reconstructs
registered batches, resumes safe checkpoints and delivers missing reports.
It never automatically reissues an interrupted command or unconfirmed
patch. An ambiguous outcome appears as `needs-review`. Inspect the workspace
and child transcript before cancelling that interrupted run and continuing
in a new turn. An explicit cancellation or orderly daemon shutdown ends
active work. Only interrupted runs qualify for restart recovery.

Session detail includes a `delegations` array grouped in the desktop app by
`parentRunId`. Each entry identifies the child with `childSessionId` and
includes `recoveryState`, plus any available `report` and `worktreePath`.

### Remote child controls

Hosts advertising `delegation_controls` accept
`POST /api/v1/agent/sessions/{session_id}/runs/{run_id}/delegations/{child_id}`.
Use the parent session and run, and the child's session ID. Send
`{"action":"message","childRunId":"…","message":"Check the tests"}` to queue
guidance or `{"action":"stop","childRunId":"…"}` to cancel only that child.
Omit `childRunId` only to stop a queued child that has no run yet.
A 202 acknowledges the request. On 409, refresh the parent before acting
again. Guidance does not resolve approvals. Fetch the full pending request
from the child session and submit its expected execution location as usual.

### Delegation events

When a run delegates work, use the session and run IDs from
`subagent-started` to subscribe to the child's stream and answer any of
its approval requests. Its transcript is distinct from the parent's; the
parent receives the child's final answer as a tool result. Children cannot
delegate further, be resumed independently, or use computer control.
Cancelling the parent also requests cancellation of its children.

The SSE `event` field equals JSON `type`. Each event has `sessionId`, `runId`,
`timestamp` (UTC), and `sequence` (integer starting at 1, equal to SSE `id`).
For example:

```text
id: 3
event: text-delta
data: {"type":"text-delta","sessionId":"session-id","runId":"client-run","timestamp":"2026-01-01T12:00:00.123Z","sequence":3,"channel":"text","delta":"Hello"}
```

| Event | Extra fields |
| --- | --- |
| `run-started`, `run-resumed`, `run-checkpoint`, `run-cancelled` | None |
| `run-interrupted` | `canResume` |
| `model-loading` | `phase`, `message` |
| `prefill-progress` | `total`, `cached`, `processed`, `elapsedMs`, `contextTotal` (nullable) |
| `text-delta` | `channel` (`text` or `reasoning`), `delta` |
| `message-committed` | `message`; persisted transcript entry (`role`, `timestamp`, and role-dependent fields) |
| `compacted` | `state` (`compactedAt`, `removedMessages`, `summary`, `summarySource`), `keptMessages` (replacement transcript) |
| `tool-call-proposed` | `toolCallId`, `tool`, `args`, `environment`, `risk` |
| `tool-started` | `toolCallId`, `tool`, `args`, `environment`, `sandbox` |
| `tool-output` | `toolCallId`, `tool`, `chunk` |
| `subagent-queued`, `subagent-recovery` | `parentRunId`, `childSessionId`, `recoveryState` |
| `subagent-started` | `toolCallId`, `childSessionId`, `childRunId`, `model`, `prompt` |
| `subagent-completed` | `toolCallId`, `childSessionId`, `childRunId`, `status`, `summary`, `report` |
| `approval-required` | `toolCallId`, `approval` (broker approval object) |
| `approval-reviewed` | `toolCallId`, `approvalId`, `phase` (`started`, `approved`, `declined`, `escalated`), optional `reason` |
| `approval-resolved` | `toolCallId`, `approvalId`, `status`, `decidedBy` (`user`, `model-review`, `system`) |
| `tool-completed` | `toolCallId`, `tool`, `environment`, `sandbox`, `output`, `truncated`, `changedPaths`, `durationMs`; optional or null `artifactId`, `exitCode`, `executionId` |
| `tool-failed` | `toolCallId`, `tool`, `environment`, `sandbox`, `error`, `denied`, `durationMs` |
| `run-completed` | `summary` (text), `tool_call_count`, `tool_calls`, `files_changed`, `commands_run`, `approvals_requested`, `approvals_auto_approved`, `approvals`, `host_actions`, `failures`. Manual compactions also include `compacted_messages`. |
| `run-failed` | `error` |

Track the highest sequence actually applied, not merely received, and send it
as `Last-Event-ID` on reconnect. The server replays events strictly after that
sequence before following the live run. Ignore SSE keepalive comments. Treat a
committed message as canonical; streamed text is provisional. Replace the
client transcript with `keptMessages` on `compacted`. The stream
closes after replay once the run is no longer running or awaiting approval.
If it ends without an outcome, fetch the run and reconnect if it is still live.

Normal transitions are `running ↔ awaiting-approval` and then
`completed`, `failed` or `cancelled`. After a daemon restart a previously
live run is `interrupted` and held approvals expire. Explicit Resume is
allowed only at a committed checkpoint, before the next model turn. It does not
append the original prompt again or replay prior tools. An interrupted tool
batch might have changed the workspace before exiting; the daemon refuses to
resume it. Cancel that run and inspect the workspace before starting new work.
On `run-interrupted` or `run-resumed`, discard provisional deltas not followed
by a committed message.

To interrupt with a new instruction, cancel the current run and wait for
`cancelled` (or `completed` if it finished first) before starting a new run
in the same session. A cancellation acknowledgement alone can arrive while
the session is still busy. When a follow-up comes directly after tool
results, the harness closes the previous turn with an assistant marker in
the inference request only. This preserves role alternation without
replaying tools or modifying stored messages.

Within v1, clients should use the run/sequence pair for identity, tolerate
additive fields and skip unknown event types while still advancing their
cursor. Events and runs live as long as their session. Clients that use the
lower-level tool broker should not run agents on the same session as clients
using the daemon-hosted runtime.

With the data-directory lock and discovery from [PR #117](https://github.com/dylancvdean/brazier/pull/117),
`brazierd` enforces one daemon per data directory. It holds an exclusive lock
for its lifetime; a competing daemon exits with status 73 before opening the
database. A second desktop app using the same directory discovers, verifies,
and connects to the running `--desktop` daemon instead of starting its own.
Older daemons without the lock do not participate; quit them before sharing a
data directory between apps.
