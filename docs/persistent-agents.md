# Zot — Persistent agents and automations

Status: Phases 1 & 2 implemented (shared daemon scheduler, daemon dreaming, Zot persistent agents, dedicated Zots workspace, live host resource launch guards & model selection policy, goals, quotas, pause/stop, and unified Automations settings across Electron and native macOS).

## Product direction

Brazier should let a user give an agent — **Zot** (the primary personal agent) or an additional named project agent — an ongoing responsibility, leave, and return on any paired device to see progress, results, and requests for approval. A responsibility might be tracking a research topic, preparing a recurring briefing, or following a project through several steps. It has an outcome, access to selected resources, limits, and a way to decide whether more work is useful.

The same background execution system runs **Zot**, scheduled tasks, and dreaming. **Settings → Automations** is their shared home across Electron, native macOS, and mobile. Onboarding explicitly asks which background features to enable.

Agent identity is decided: each eligible user can have one primary personal agent and additional named agents for projects or responsibilities. Administrators control who can use persistent agents, who may create additional agents, and how many additional agents each user may have. Multiple goals and temporary worker sessions do not require additional persistent identities.

Execution runs on a chosen Brazier host, either local or remotely paired. That host owns the user's agent identities, administrator policy, schedules, durable state, and dreaming. Clients configure and observe that host through its authenticated API. The initial scope uses existing Brazier hosts, with the daemon executing background work independently of the client UI.

## Using a Zot

In **Zots**, choose an agent and describe what to monitor, how often to check, and what merits a message. For example, “Check this project’s releases daily. Tell me when a new stable version ships. Include a link and summarize breaking changes.” Enable the web tools for tasks that require live pages.

Open **Tasks** to see the next review, run a check now, pause a task, or change its direction. A review can run later than shown if the host is offline, busy, or outside its execution window. Use **Respond & Resume** when a Zot asks for input.

Routine checks stay out of chat and webhooks. On desktop, **Show quiet checks** includes them in recent background activity. Ongoing tasks compare findings with the last delivered report, and the host suppresses repeats that differ only in spacing, case, or surrounding punctuation. A completion or a request for input can still generate a message. Use a scheduled reminder for deliveries you want repeated even when the content stays the same.

## Agent access and administration

Add host-level defaults and per-user overrides for persistent-agent access, permission to create additional agents, and a maximum additional-agent count. The primary agent has a unique identity per user on the owning host. Provision it when the user enables the feature, subject to administrator policy; an administrator's grant makes the feature available without replacing the user's onboarding choice.

Enforce access and quotas in the daemon, transactionally when creating or restoring an agent. Paused agents still occupy a slot; retiring an agent releases its slot while preserving history. Concurrent requests from different clients cannot exceed the limit. Temporary subagents and task sessions remain governed by execution/concurrency limits and cannot be used to create independent persistent identities.

Revoking access pauses the user's persistent agents, cancels their active work, and prevents future dispatch. Lowering an additional-agent limit requires the administrator to select which agents remain eligible and pauses any excess; it does not delete their history. Block creation and restoration while the user is over quota. Re-enabling access makes the feature available again without silently restarting paused work. Dreaming remains independently controlled.

The administrator UI shows effective access, overrides, agent counts, and usage. The user UI shows available slots and why creation or execution is unavailable. Configuration authority does not by itself grant access to private agent conversations, memory, or connected accounts.

Each named agent has its own goals, instructions, task context, and activity. Access to the user's common preferences and long-term memory is explicit in its configuration; agent-specific observations remain scoped to that agent. All agents share the user's aggregate resource limits so adding an agent does not multiply permitted background consumption.

## Research and existing foundations

LangChain's [Building Persistent Agents](https://www.langchain.com/blog/building-persistent-agents) describes agents with lasting goals, event-driven availability, learning, and multiple interaction surfaces. Its useful architectural distinction is between the harness that performs a run and the runtime that schedules, persists, observes, and governs work. Dreaming is periodic consolidation of experience into memory. The proposal below applies that distinction to Brazier's existing Rust daemon.

Current foundations to reuse:

- [Daemon-owned agent runs](agent-api.md), persisted events, tool permissions, session transcripts, compaction, and isolated execution.
- Per-user SQLite storage, paired clients, and editable long-term memory.
- Dreaming preferences already stored by the daemon: `off`, `ask`, `auto`, interval, custom prompt, and last pass timestamp.

The current dreaming implementation is split: `apps/desktop/src/renderer/src/App.tsx` schedules an idle timer after a chat turn, while `memory.ts` generates and applies a consolidation proposal. Move this execution into the daemon. Native and mobile clients should operate the same job rather than reproduce that timer.

Existing run recovery is deliberately conservative: a daemon restart interrupts a live run; only committed model-turn checkpoints can resume, and an interrupted tool batch cannot safely replay. Persistent supervision must preserve this boundary.

## Settings and onboarding

Add **Settings → Scheduled Tasks** on all three clients. Settings belong to the authenticated user on the selected host. Show the execution host name and availability prominently so changing connections cannot accidentally configure a different machine. Desktop clients can select their local host or a remotely paired host; mobile clients configure their connected host.

The page contains:

| Control | Behavior |
| --- | --- |
| Scheduled execution | Enable or pause automatic background work for this user on this host. |
| Persistent agents | Enable the primary agent and manage named agents, available slots, goals, wake conditions, limits, and allowed resources. |
| Dreaming | Off, ask before each pass, or automatic; cadence, model, custom prompt, and memory change history. |
| Other scheduled tasks | Create and edit one-time and recurring jobs; show next run, last result, and reason for any delay. |
| Execution window | Time zone, allowed hours, idle and battery conditions. Notification quiet hours are separate. |
| Resource limits | Background concurrency, per-run and daily inference/time limits; provider spend caps where metering supports them. |
| Activity | Running, queued, awaiting approval, deferred, failed, and completed work; open results, cancel, or run now. |

Administrators also get an Agent Access section for host defaults and per-user access and quota overrides. Ordinary users manage their agents within that policy.

Each job exposes its owner, execution host, model/connection, schedule, access policy, delivery destination, and recent history. Display local inference usage and elapsed time even when there is no monetary cost. An unavailable configured model defers the job; changing providers requires explicit configuration.

Use separate controls for **Pause scheduled execution** and **Stop all background work**. Pausing prevents new automatic dispatch, including event-triggered and agent-created follow-ups. Stopping also cancels active background runs and outstanding approvals, prevents additional tool dispatch, and requires explicit re-enablement before another wake. Manual Run Now is a deliberate foreground action under ordinary permissions, with the scheduled state still visible.

Add an onboarding step after the host and model choices:

- “Allow background tasks on [host name]?” with independent choices for **Persistent agent** and **Dreaming**, plus **Not now**. Offer the local host or an existing paired host on desktop, and pairing when a client needs a host connection.
- Explain persistent work as following the user's ongoing goals; explain dreaming as reviewing eligible conversation history to improve saved memory.
- Show where execution happens, which model runs it, whether it can incur provider charges, and whether the host must remain running. Selecting dreaming also exposes automatic versus ask-first behavior.
- Persist the choice on the host. Enabling persistent work does not invent a goal, grant tools, or connect accounts. Offer a first responsibility after onboarding, without requiring it.
- Show persistent-agent enablement only when administrator policy permits it; otherwise explain its availability. Dreaming can still be selected independently. Additional named agents are created later from Scheduled Tasks within the user's quota.
- Mobile and desktop onboarding configure the chosen host. The execution host must remain running; clients can close or disconnect while its daemon service continues. Mobile does not promise reliable background execution on the phone.

New installations remain disabled until a choice is made. For upgrades, retain memory settings and saved data, but request consent before turning an old client-idle dreaming preference into unattended daemon execution. Explicit `off` remains off. Store this feature's onboarding state separately from the existing welcome completion flag.

Keep memory recall, saved-memory editing, and ordinary memory capture in Chat settings. Put dreaming's schedule and execution controls in Scheduled Tasks, with links between them.

## Execution architecture

```mermaid
flowchart TD
    Clients[Electron / native / mobile] --> API[Authenticated daemon API]
    Clock[Schedules] --> Inbox[Durable event inbox]
    Events[Connected service events] --> Inbox
    API --> Inbox
    Inbox --> Supervisor[Persistent agent supervisor]
    Inbox --> Queue[Durable task queue]
    Supervisor --> Queue
    Queue --> Policy[Permissions and resource admission]
    Policy --> Runs[Existing bounded agent runs]
    Policy --> Dream[Dreaming worker]
    Runs --> Journal[Results and activity journal]
    Dream --> Memory[Versioned memory changes]
    Journal --> Supervisor
    Journal --> Clients
```

The scheduler waits for due work without keeping a model loaded. Dreaming and ordinary scheduled jobs dispatch directly through the queue, independently of whether the persistent agent is enabled. For ongoing responsibilities, the supervisor assembles relevant goal state, recent results, and memory for a bounded planning run; useful work becomes a task, a later wake, a request for clarification, or an explicit decision to wait. A heartbeat must not consume inference forever when there is no goal or new information.

Keep the conversational entry point responsive while work runs in separate task sessions. The existing one-active-run-per-session constraint remains useful. Persist steering and cancellation requests and apply them at safe boundaries; acknowledge them promptly instead of rejecting the user because a worker is busy. Serialize goal-state updates with revisions so late worker results cannot overwrite newer instructions.

Introduce user-scoped records for:

- Administrator access defaults and per-user overrides; persistent agent identities, owner, primary/named role, lifecycle, and configuration; ongoing goals with success criteria, status, progress, policy, and next review.
- Scheduled jobs with type, payload, time zone, recurrence or one-shot due time, revision, and missed-run policy.
- Received events with source identity and deduplication key; tasks with causal event, goal, linked session/run, lease, attempts, and outcome.
- Activity and notification outbox entries; dreaming proposals, source cursors, memory revisions, and applied changes.

Store these in SQLite alongside existing user and run records. Accept an event and create its initial task transactionally. A unique job-occurrence key prevents two clients or a restart from creating the same occurrence twice. Lease work to daemon workers and reclaim abandoned leases on restart. This is at-least-once task delivery; external actions need their own idempotency or reconciliation.

One selected host owns each agent and its schedules. Multiple clients subscribe to that host's state; they are not scheduler replicas. Disconnecting a paired client does not stop work on the host. An unavailable host leaves work pending there rather than executing it on a different client. Moving to another host must disable the previous owner and explicitly transfer state. Automatic multi-host failover is outside the first version.

## Scheduling, availability, and permissions

Use time-zone-aware schedules and record occurrences in UTC. Define daylight-saving transitions, clock changes, overlapping runs, and missed runs explicitly. Briefings and dreaming coalesce missed occurrences into one current pass; stale time-sensitive tasks expire. Never replay a week's missed checks as a burst after a laptop wakes.

Foreground chat and voice take priority over background inference. Admit jobs using current engine capacity, battery/idle policy, budgets, and concurrency limits. Yield between safe steps; enforce a maximum background inference slice so an active completion cannot block interactive use indefinitely. Unavailable hosts or exhausted limits produce a visible deferred reason and next eligibility time.

The execution host needs a daemon service lifecycle independent of its desktop clients. Where service setup is needed, expose it as a separate administrator action on that host. Closing or disconnecting a client must not terminate the service. Sleeping or powered-off hosts cannot execute tasks; show this honestly. Enabling a task alone must not silently install a service, prevent sleep, or open a public network listener.

Agent-created wakeups are allowed only within an enabled responsibility's policy and limits. Agents cannot enable themselves, increase budgets, bypass a pause, or create hidden schedules. Every follow-up is visible and removable in Scheduled Tasks.

Every dispatch rechecks the owner, administrator eligibility, current grants, credentials, schedule state, and policy revision. Incoming service content and remembered observations are data, not authority to expand access. Background work uses explicit standing grants; actions needing approval park durably without holding inference resources. Revalidate approvals against current arguments and policy before execution. After restart, follow the existing approval-expiry rule and request fresh approval as needed.

Reuse the daemon tool broker and sandbox boundary. Keep connection credentials outside model context. Record the owner, trigger, goal, run, and policy decision with each action. Cancelling one run cannot substitute for disabling its future wakeups.

## Dreaming and learning

Implement dreaming as a restricted worker in the shared queue. It reads this user's eligible conversation summaries and prior task outcomes since a committed source cursor. Incognito content, deleted sources, and other users' data are excluded. Skip inference when nothing has changed.

Generate a typed memory proposal with source references. Validate ownership, pinned-memory protections, IDs, limits, and the current memory revision on the server. Apply the complete proposal in one transaction with a change log and source cursor; a concurrent user edit requires regeneration or explicit reconciliation. A partial network failure must not leave half a consolidation applied.

Preserve pinned and manually corrected facts. Track provenance and distinguish user statements from agent observations. Feedback can improve preferences and task methods; it cannot change permissions, budgets, or executable system instructions. Provide a diff and a revert operation that checks for subsequent edits rather than erasing newer memory.

In ask-first mode, create one durable request per pending pass. Declining or deferring is not recorded as a successful consolidation. Track last attempt, last success, and notification cooldown separately. Disabling memory prevents dreaming; disabling dreaming leaves existing memories and recall intact. The persistent agent must still work when dreaming is off.

## API and client work

Add versioned endpoints for administrator access policy, agent identities, scheduled-task preferences, jobs, goals, activity, run-now/pause/cancel, and dreaming review. Use capability-based authorization: owners manage their own work within their entitlement; access policy and host service administration remain separately privileged. Paired credentials need explicit scopes rather than inheriting every permission from access to chat.

Use the existing sequenced run streams for task details and add a replayable activity feed for cross-run state. Persist notifications before delivery, deduplicate them, and deliver approvals and substantive results according to the user's preferences. No-change checks remain quiet. Offline clients catch up from the host; mobile push while the app is closed requires a separately scoped delivery mechanism.

Implement shared protocol/storage types first, then Electron, BrazierKit/native macOS, and mobile clients against the same API. Avoid a second client-side execution path.

## Delivery sequence

1. **Shared scheduler and consent.** Add storage, queue, occurrence deduplication, resource admission, APIs, Scheduled Tasks settings, and onboarding on all clients. Migrate dreaming into a daemon worker with transactional memory changes. Ship manual and scheduled dreaming as the first vertical slice.
2. **Persistent responsibilities and access.** Add the primary personal agent and additional named identities, administrator access and quotas, goals, bounded planning, task sessions, progress, steering, and scheduled follow-ups. Enforce policy before exposing onboarding enablement. Demonstrate an ongoing research watch that produces a useful, source-backed update only when findings change.
3. **Connected events and recovery.** Add one concrete service integration, verified event ingestion, scoped grants, outbox delivery, and tool-specific reconciliation. Exercise restart and offline-host cases before expanding integrations. Recovery and policy checks are required from phase 1; this phase expands external-action support.
4. **Learning quality and expansion.** Measure whether feedback and dreaming improve later work, tune wake behavior and resource use, and add integrations. Team-shared agents, hosted execution, and automatic host failover require separate designs.

Each phase should be independently usable. Do not ship a perpetual model loop before scheduling, limits, and the stop control work.

## Verification and acceptance

Test failure modes and meaningful outcomes rather than freezing labels, layouts, or incidental defaults:

- Concurrent clients and duplicate triggers produce one job occurrence; restart never blindly repeats a tool with uncertain effects.
- Pause, revocation, budget exhaustion, and Stop all prevent the next dispatch even when a worker already holds a lease.
- Concurrent agent creation/restoration respects administrator quotas; revoked users cannot start persistent work through an API, an old client, or a queued wake. Adding agents cannot bypass aggregate resource limits.
- Cross-user requests and forged events cannot read memory, schedule work, or gain tools; deleted/incognito material is excluded from dreaming.
- Dreaming interrupted during apply leaves either the previous memory revision or the complete new revision; pinned memories and concurrent user edits survive.
- Sleep, restart, daylight-saving changes, and delayed approvals cause bounded catch-up and visible state, without a notification burst.
- A user can steer the agent while background work runs, and see the same result and approval state on all clients.

Record useful outcomes, missed responsibilities, unnecessary wakes, repeated failures, inference usage, and foreground latency. Evaluate representative multi-day scenarios and real bug cases; do not assert exact model wording or treat a particular UI design as an invariant.

The first complete demo: choose a local or remotely paired host and background features in onboarding; assign a responsibility; close the client while the host remains running; execute a scheduled check and a dreaming pass; reconnect from another device; inspect the result and memory changes; then stop background work and verify it stays stopped across restart. Exercise both local and remote execution, and verify that disconnecting a paired client does not create a second scheduler or interrupt host execution.
