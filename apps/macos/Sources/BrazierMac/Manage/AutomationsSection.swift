import BrazierKit
import SwiftUI

/// Unified home for automated inference actions on the connected host:
/// Zot persistent agents, daemon dreaming, scheduled tasks, limits, activity, and admin access.
struct AutomationsSection: View {
    private enum Tab: String, CaseIterable, Identifiable {
        case zot = "Zot", dreaming = "Dreaming", schedules = "Schedules", limits = "Limits & Activity"
        var id: Self { self }
    }

    let store: AppStore
    let client: BrazierClient
    @State private var tab: Tab = .zot
    @State private var overview: AutomationsOverview?
    @State private var models: [LocalModel] = []
    @State private var activity = Activity()
    @State private var confirmingStopAll = false

    // New agent sheet/form state
    @State private var creatingAgent = false
    @State private var newAgentName = ""
    @State private var newAgentRole = ""
    @State private var newAgentInstructions = ""
    @State private var newAgentModel = ""
    @State private var newAgentSharedMemory = true

    // New goal form state
    @State private var addingGoalFor: PersistentAgent?
    @State private var newGoalTitle = ""
    @State private var newGoalInstructions = ""
    @State private var newGoalCriteria = ""
    @State private var newGoalCadence = 720

    private static let cadenceSlots: [Int] = [
        240, 360, 480, 600, 720,
        960, 1200, 1440,
        2880, 4320, 5760, 7200, 8640, 10080,
        20160, 30240, 40320
    ]

    // Steering sheet state
    @State private var steeringGoal: PersistentGoal?
    @State private var steeringNote = ""

    // Dreaming prompt editor state
    @State private var dreamPromptDraft = MemoryDream.defaultPrompt

    // Notification webhook draft state
    @State private var notifyWebhookDraft = ""

    private static let defaultWebTools: [String] = ["web_search", "fetch_url", "get_current_time", "calculator"]

    // New scheduled job state
    @State private var newJobName = ""
    @State private var newJobPrompt = ""
    @State private var newJobSchedule = "daily"
    @State private var newJobInterval = 720
    @State private var newJobHour = 9
    @State private var newJobMinute = 0
    @State private var newJobAgentID = ""

    private var chatModels: [LocalModel] { models.filter { $0.kind == .text } }
    private var localChatModels: [LocalModel] { chatModels.filter { !$0.id.hasPrefix("remote:") } }

    var body: some View {
        Form {
            headerSection
            if let overview {
                switch tab {
                case .zot: zotSections(overview)
                case .dreaming: dreamingSections(overview)
                case .schedules: scheduleSections(overview)
                case .limits: limitsAndActivitySections(overview)
                }
            } else if activity.running != nil {
                Section { ProgressView("Loading automations…") }
            }
            if activity.issue != nil || activity.notice != nil {
                Section { ActivityFooter(activity: activity) }
            }
        }
        .formStyle(.grouped)
        .task { await load() }
        .confirmationDialog("Stop all background work on \(overview?.host_name ?? store.profile.name)?",
                            isPresented: $confirmingStopAll, titleVisibility: .visible) {
            Button("Stop All Background Work", role: .destructive) {
                mutate {
                    _ = try await client.stopAllAutomations()
                    activity.notice = "Stopped all background work. Re-enable automations to resume."
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Cancels active background runs, clears pending approvals, and prevents future wakes until you explicitly turn automations back on.")
        }
        .sheet(isPresented: $creatingAgent) { newAgentSheet }
        .sheet(item: $addingGoalFor) { agent in newGoalSheet(for: agent) }
        .sheet(item: $steeringGoal) { goal in steerGoalSheet(for: goal) }
    }

    // MARK: - Header & Master Controls

    private var headerSection: some View {
        Section {
            SectionHeader(
                title: "Automations",
                summary: "Automated inference on \(overview?.host_name ?? store.profile.name): Zot persistent agents, dreaming, and scheduled tasks."
            )
            if let overview {
                HStack(spacing: 10) {
                    statusPill(overview.settings)
                    Text("\(overview.usage_today.runs_today)/\(overview.settings.max_daily_runs) runs today")
                        .font(.caption).foregroundStyle(.secondary)
                    if overview.usage_today.tokens_today > 0 {
                        Text("· \(overview.usage_today.tokens_today.formatted()) tokens")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    if overview.settings.enabled && !overview.settings.isStopped {
                        if overview.settings.paused {
                            Button("Resume") { mutate { _ = try await client.resumeAutomations() } }
                                .buttonStyle(.borderedProminent).controlSize(.small)
                        } else {
                            Button("Pause") { mutate { _ = try await client.pauseAutomations() } }
                                .controlSize(.small)
                        }
                        Button("Stop All…", role: .destructive) { confirmingStopAll = true }
                            .controlSize(.small)
                    } else {
                        Button("Enable on This Host") {
                            mutate {
                                _ = try await client.saveAutomationSettings(.object([
                                    "enabled": .bool(true),
                                    "paused": .bool(false),
                                    "onboarding_completed": .bool(true),
                                    "timezone": .string(TimeZone.current.identifier),
                                    "utc_offset_minutes": .number(Double(TimeZone.current.secondsFromGMT() / 60))
                                ]))
                            }
                        }
                        .buttonStyle(.borderedProminent).controlSize(.small)
                    }
                }
                if overview.settings.isStopped {
                    WarningBox(text: "Background work was stopped. Click “Enable on This Host” when you are ready to allow scheduled runs again.")
                }
            }
            Picker("Section", selection: $tab) {
                ForEach(Tab.allCases) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
        }
    }

    private func statusPill(_ settings: AutomationSettings) -> some View {
        let (label, color): (String, Color) = if settings.isStopped {
            ("Stopped", .red)
        } else if !settings.enabled {
            ("Off", .secondary)
        } else if settings.paused {
            ("Paused", .orange)
        } else {
            ("Active", .green)
        }
        return HStack(spacing: 5) {
            Circle().fill(color).frame(width: 7, height: 7)
            Text(label).font(.caption.weight(.semibold))
        }
        .padding(.horizontal, 8).padding(.vertical, 3)
        .background(color.opacity(0.14), in: Capsule())
    }

    // MARK: - Tab 1: Zot Persistent Agents & Goals

    @ViewBuilder private func zotSections(_ overview: AutomationsOverview) -> some View {
        Section("Zot — Persistent Agent") {
            if !overview.access.persistent_agent_allowed {
                WarningBox(text: overview.access.reason ?? "An administrator has not enabled Zot for this account.")
            } else {
                Toggle("Enable Zot on \(overview.host_name)", isOn: Binding(
                    get: { overview.settings.persistent_agent_enabled },
                    set: { on in
                        mutate {
                            _ = try await client.saveAutomationSettings(.object([
                                "persistent_agent_enabled": .bool(on),
                                "onboarding_completed": .bool(true)
                            ]))
                        }
                    }
                ))
                Text("Zot tracks ongoing responsibilities on this host while you are away, and stays quiet when nothing has changed.")
                    .font(.caption).foregroundStyle(.secondary)
                if overview.access.additional_agents_allowed {
                    HStack {
                        Text("Additional named agents: \(overview.access.active_additional_agents) of \(overview.access.max_additional_agents) slots used")
                            .font(.caption).foregroundStyle(.secondary)
                        Spacer()
                        Button("New Agent…", systemImage: "plus") {
                            newAgentName = ""; newAgentRole = ""; newAgentInstructions = ""; newAgentModel = ""; newAgentSharedMemory = true
                            creatingAgent = true
                        }
                        .controlSize(.small)
                        .disabled(overview.access.available_additional_slots <= 0 || overview.access.over_quota)
                    }
                }
            }
        }

        let activeAgents = overview.agents.filter { $0.status != "retired" }
        let retiredAgents = overview.agents.filter { $0.status == "retired" }

        if !activeAgents.isEmpty {
            Section("Agents & Responsibilities") {
                ForEach(activeAgents) { agent in
                    agentCard(agent, goals: overview.goals.filter { $0.agent_id == agent.id })
                }
            }
        } else if overview.settings.persistent_agent_enabled {
            Section("Agents & Responsibilities") {
                Text("Zot will appear here once provisioned.").foregroundStyle(.secondary)
            }
        }

        if !retiredAgents.isEmpty {
            Section("Retired Agents") {
                ForEach(retiredAgents) { agent in
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(agent.name).font(.headline)
                            Text("Retired · history preserved").font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Restore") {
                            mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "restore") }
                        }
                        .controlSize(.small)
                        .disabled(!agent.is_primary && (overview.access.available_additional_slots <= 0 || overview.access.over_quota))
                    }
                }
            }
        }
    }

    private func agentCard(_ agent: PersistentAgent, goals: [PersistentGoal]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(agent.name).font(.headline)
                        if agent.is_primary {
                            Text("Primary").font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Color.accentColor.opacity(0.16), in: Capsule())
                        }
                        if agent.status == "paused" {
                            Text("Paused").font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Color.orange.opacity(0.18), in: Capsule())
                        }
                    }
                    if !agent.role_description.isEmpty {
                        Text(agent.role_description).font(.caption).foregroundStyle(.secondary)
                    }
                    Text([agent.model ?? "Default chat model", agent.use_shared_memory ? "Shared memory on" : "Isolated memory"]
                        .joined(separator: " · "))
                        .font(.caption2).foregroundStyle(.tertiary)
                }
                Spacer()
                Button("Add Goal…", systemImage: "plus") {
                    newGoalTitle = ""; newGoalInstructions = ""; newGoalCriteria = ""; newGoalCadence = 720
                    addingGoalFor = agent
                }.controlSize(.small)
                Menu {
                    if agent.status == "active" {
                        Button("Pause Agent") { mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "pause") } }
                    } else {
                        Button("Resume Agent") { mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "resume") } }
                    }
                    Toggle("Use Shared Chat Memory", isOn: Binding(
                        get: { agent.use_shared_memory },
                        set: { on in mutate { _ = try await client.updatePersistentAgent(agent.id, body: .object(["use_shared_memory": .bool(on)])) } }
                    ))
                    Divider()
                    Button("Retire Agent", role: .destructive) {
                        mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "retire") }
                    }
                } label: { Image(systemName: "ellipsis.circle") }
                .menuStyle(.borderlessButton).fixedSize()
            }

            if goals.isEmpty {
                Text("No responsibilities yet. Add a goal for \(agent.name) to watch or work on.")
                    .font(.caption).foregroundStyle(.secondary)
            } else {
                ForEach(goals) { goal in
                    goalRow(goal)
                }
            }
        }
        .padding(.vertical, 4)
    }

    private func goalRow(_ goal: PersistentGoal) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline) {
                Text(goal.title).font(.subheadline.weight(.semibold))
                Text(goal.status.replacingOccurrences(of: "_", with: " ").capitalized)
                    .font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                    .background(goal.status == "needs_input" ? Color.orange.opacity(0.2) : Color.secondary.opacity(0.14), in: Capsule())
                Spacer()
                Button("Steer…") { steeringNote = goal.steering_note ?? ""; steeringGoal = goal }.controlSize(.small)
                Button("Run Now") {
                    mutate("goal-\(goal.id)") {
                        let result = try await client.runPersistentGoal(goal.id)
                        activity.notice = result.summary
                    }
                }.controlSize(.small)
                Menu {
                    if goal.status == "paused" {
                        Button("Resume Goal") { mutate { _ = try await client.updatePersistentGoal(goal.id, body: .object(["status": .string("active")])) } }
                    } else {
                        Button("Pause Goal") { mutate { _ = try await client.updatePersistentGoal(goal.id, body: .object(["status": .string("paused")])) } }
                    }
                    Button("Mark Completed") { mutate { _ = try await client.updatePersistentGoal(goal.id, body: .object(["status": .string("completed")])) } }
                    Divider()
                    Button("Delete Goal", role: .destructive) { mutate { try await client.deletePersistentGoal(goal.id) } }
                } label: { Image(systemName: "ellipsis") }
                .menuStyle(.borderlessButton).fixedSize()
            }
            if !goal.progress_summary.isEmpty {
                Text(goal.progress_summary).font(.caption).foregroundStyle(.secondary).lineLimit(3)
            }
            if let note = goal.steering_note, !note.isEmpty {
                Label("Steering queued: \(note)", systemImage: "arrow.turn.down.right")
                    .font(.caption).foregroundStyle(Color.accentColor)
            }
            HStack(spacing: 8) {
                Text("Every \(cadenceLabel(goal.cadence_minutes))")
                if let next = goal.next_review_at_ms, goal.status == "active" {
                    Text("· Next check \(Date(timeIntervalSince1970: Double(next) / 1000).formatted(.relative(presentation: .named)))")
                }
            }
            .font(.caption2).foregroundStyle(.tertiary)
        }
        .padding(8)
        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 8))
    }

    // MARK: - Tab 2: Daemon Dreaming

    @ViewBuilder private func dreamingSections(_ overview: AutomationsOverview) -> some View {
        let pref = overview.memory_preference
        Section("Dreaming Schedule") {
            if !pref.enabled {
                WarningBox(text: "Chat memory is turned off in Manage → Chat. Enable memory before dreaming can consolidate facts.")
            }
            if let pending = overview.pending_dream {
                VStack(alignment: .leading, spacing: 6) {
                    Label("Dreaming pass awaiting your approval", systemImage: "brain").font(.headline)
                    Text("\(pending.reason) (\(pending.source_count) recent conversations)").font(.caption).foregroundStyle(.secondary)
                    HStack {
                        Button("Approve & Dream") {
                            mutate("dream") {
                                let run = try await client.approveDaemonDream()
                                store.memoriesRevision += 1
                                activity.notice = "Dreaming complete: \(run.summaryText)."
                            }
                        }.buttonStyle(.borderedProminent).controlSize(.small)
                        Button("Not Now") { mutate { try await client.declineDaemonDream() } }.controlSize(.small)
                    }
                }
                .padding(8).background(Color.accentColor.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
            }
            Picker("Mode", selection: Binding(
                get: { pref.dreamingMode },
                set: { mode in saveMemoryPref(pref) { $0.dreamingMode = mode } }
            )) {
                ForEach(DreamingMode.allCases) { Text($0.label).tag($0) }
            }
            .pickerStyle(.segmented)
            Text(pref.dreamingMode.summary).font(.caption).foregroundStyle(.secondary)
            Stepper(value: Binding(
                get: { max(1, pref.dream_interval_days) },
                set: { days in saveMemoryPref(pref) { $0.dream_interval_days = max(1, days) } }
            ), in: 1...365) {
                let d = max(1, pref.dream_interval_days)
                LabeledContent("Dream every", value: "\(d) \(d == 1 ? "day" : "days")")
            }
            .disabled(pref.dreamingMode == .off)

            Picker("Dreaming model", selection: Binding(
                get: { overview.settings.dream_model ?? "" },
                set: { chosen in
                    mutate {
                        _ = try await client.saveAutomationSettings(.object([
                            "dream_model": chosen.isEmpty ? .null : .string(chosen)
                        ]))
                    }
                }
            )) {
                Text("Default chat model").tag("")
                ForEach(chatModels) { Text($0.displayName).tag($0.id) }
            }

            if let last = overview.settings.dream_last_success_ms {
                LabeledContent("Last consolidated",
                               value: Date(timeIntervalSince1970: Double(last) / 1000).formatted(date: .abbreviated, time: .shortened))
            }

            DisclosureGroup("Dreaming prompt") {
                VStack(alignment: .leading, spacing: 8) {
                    TextEditor(text: $dreamPromptDraft)
                        .font(.system(.callout, design: .monospaced))
                        .frame(minHeight: 140, maxHeight: 220)
                        .padding(6)
                        .background(.background, in: RoundedRectangle(cornerRadius: 6))
                        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.quaternary))
                    HStack {
                        Button("Reset to Default") {
                            dreamPromptDraft = defaultDreamPrompt(for: overview)
                            saveMemoryPref(pref) { $0.dream_prompt = nil }
                        }
                        Spacer()
                        Button("Save Prompt") {
                            let trimmed = dreamPromptDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                            let fallback = defaultDreamPrompt(for: overview)
                            let custom = trimmed.isEmpty || trimmed == fallback ? nil : trimmed
                            saveMemoryPref(pref) { $0.dream_prompt = custom }
                        }.buttonStyle(.borderedProminent)
                    }
                }.padding(.top, 4)
            }

            HStack {
                Button("Run Dreaming Now", systemImage: "brain") {
                    mutate("dream") {
                        let run = try await client.runDaemonDream()
                        store.memoriesRevision += 1
                        activity.notice = "Dreaming complete: \(run.summaryText)."
                    }
                }
                .disabled(!pref.enabled || activity.running != nil)
                if activity.isRunning("dream") { ProgressView().controlSize(.small) }
            }
        }

        Section("Memory Change History") {
            if overview.dream_history.isEmpty {
                Text("No daemon dreaming passes recorded yet.").foregroundStyle(.secondary)
            }
            ForEach(overview.dream_history) { run in
                DisclosureGroup {
                    if run.changes.isEmpty {
                        Text("No memories changed in this pass.").font(.caption).foregroundStyle(.secondary)
                    } else {
                        ForEach(Array(run.changes.enumerated()), id: \.offset) { _, change in
                            VStack(alignment: .leading, spacing: 2) {
                                Text(change.action.capitalized).font(.caption.weight(.semibold))
                                if let before = change.before_text {
                                    Text("- \(before)").font(.caption).foregroundStyle(.secondary)
                                }
                                if let after = change.after_text {
                                    Text("+ \(after)").font(.caption)
                                }
                            }
                            .padding(.vertical, 2)
                        }
                    }
                } label: {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(run.summaryText).font(.subheadline.weight(.medium))
                            Text([run.model, formatLocalSQLiteTimestamp(run.created_at)].compactMap { $0 }.joined(separator: " · "))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if run.status == "applied" && run.changedCount > 0 {
                            Button("Revert") {
                                mutate {
                                    _ = try await client.revertDreamRun(run.id)
                                    store.memoriesRevision += 1
                                    activity.notice = "Reverted dreaming pass."
                                }
                            }.controlSize(.small)
                        }
                    }
                }
            }
        }
    }

    // MARK: - Tab 3: Scheduled Tasks

    @ViewBuilder private func scheduleSections(_ overview: AutomationsOverview) -> some View {
        Section("Scheduled Tasks") {
            if overview.jobs.isEmpty {
                Text("No scheduled tasks yet. Create a recurring briefing or one-time task below.")
                    .foregroundStyle(.secondary)
            }
            ForEach(overview.jobs) { job in
                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        Toggle(isOn: Binding(
                            get: { job.enabled },
                            set: { on in mutate { _ = try await client.updateScheduledJob(job.id, body: .object(["enabled": .bool(on)])) } }
                        )) {
                            VStack(alignment: .leading, spacing: 1) {
                                Text(job.name).font(.headline)
                                Text(scheduleSummary(job)).font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                        Button("Run Now") {
                            mutate("job-\(job.id)") {
                                let res = try await client.runScheduledJob(job.id)
                                activity.notice = res.summary
                            }
                        }.controlSize(.small)
                        Button("Delete", role: .destructive) {
                            mutate { try await client.deleteScheduledJob(job.id) }
                        }.controlSize(.small)
                    }
                    if let reason = job.defer_reason {
                        Text("Deferred: \(reason)").font(.caption).foregroundStyle(.orange)
                    } else if let result = job.last_result, !result.isEmpty {
                        Text("Last result: \(result)").font(.caption).foregroundStyle(.secondary).lineLimit(2)
                    }
                }
                .padding(.vertical, 2)
            }
        }

        Section("New Scheduled Task") {
            TextField("Name", text: $newJobName, prompt: Text("Morning research briefing"))
            TextField("Prompt", text: $newJobPrompt, prompt: Text("What should run on this schedule?"), axis: .vertical)
                .lineLimit(2...5)
            Picker("Schedule", selection: $newJobSchedule) {
                Text("Daily").tag("daily")
                Text("Every N minutes").tag("interval")
            }
            if newJobSchedule == "daily" {
                HStack {
                    Stepper("Hour: \(String(format: "%02d", newJobHour))", value: $newJobHour, in: 0...23)
                    Stepper("Minute: \(String(format: "%02d", newJobMinute))", value: $newJobMinute, in: 0...55, step: 5)
                }
            } else {
                Picker("Every", selection: $newJobInterval) {
                    ForEach(Self.cadenceSlots, id: \.self) { mins in
                        Text(cadenceLabel(mins)).tag(mins)
                    }
                }
            }
            if !overview.agents.isEmpty {
                Picker("Run as agent", selection: $newJobAgentID) {
                    Text("None (standalone)").tag("")
                    ForEach(overview.agents.filter { $0.status != "retired" }) { Text($0.name).tag($0.id) }
                }
            }
            HStack {
                Spacer()
                Button("Add Scheduled Task") {
                    var body: [String: JSONValue] = [
                        "name": .string(newJobName.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "prompt": .string(newJobPrompt.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "schedule_kind": .string(newJobSchedule),
                        "enabled": .bool(true)
                    ]
                    if newJobSchedule == "daily" {
                        body["daily_hour"] = .number(Double(newJobHour))
                        body["daily_minute"] = .number(Double(newJobMinute))
                    } else {
                        body["interval_minutes"] = .number(Double(newJobInterval))
                    }
                    if !newJobAgentID.isEmpty { body["agent_id"] = .string(newJobAgentID) }
                    mutate {
                        _ = try await client.createScheduledJob(.object(body))
                        newJobName = ""; newJobPrompt = ""
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(newJobName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ||
                          newJobPrompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
    }

    // MARK: - Tab 4: Execution Window, Resource Limits, Activity & Admin Access

    @ViewBuilder private func limitsAndActivitySections(_ overview: AutomationsOverview) -> some View {
        let s = overview.settings
        Section("Resources & Model Policy") {
            if let res = overview.host_resources {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 12) {
                        if let avail = res.available_memory_bytes, let total = res.total_memory_bytes {
                            Label("\(formatGiB(avail)) free of \(formatGiB(total))", systemImage: "memorychip")
                                .font(.caption)
                        }
                        if let onAC = res.on_ac_power {
                            let pct = res.battery_percent.map { " (\($0)%)" } ?? ""
                            Label(onAC ? "AC Power\(pct)" : "Battery\(pct)",
                                  systemImage: onAC ? "powerplug.fill" : "battery.50")
                                .font(.caption)
                                .foregroundStyle(onAC ? Color.primary : Color.orange)
                        }
                        if let load = res.cpu_load_ratio {
                            Label("CPU \(Int((load * 100).rounded()))%", systemImage: "cpu")
                                .font(.caption)
                        }
                    }
                    if let loaded = res.loaded_chat_model {
                        Label("Loaded chat model: \(loaded)", systemImage: "checkmark.circle")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    if let blocked = res.launch_blocked_reason {
                        WarningBox(text: blocked)
                    }
                }
            }

            Toggle("Require AC power for background runs", isOn: Binding(
                get: { s.require_ac_power },
                set: { on in saveSettings(["require_ac_power": .bool(on)]) }
            ))

            Picker("Minimum free RAM to launch", selection: Binding(
                get: { s.min_free_memory_mb ?? 0 },
                set: { val in saveSettings(["min_free_memory_mb": val == 0 ? .null : .number(Double(val))]) }
            )) {
                Text("No minimum").tag(0)
                Text("2 GiB").tag(2048)
                Text("4 GiB").tag(4096)
                Text("8 GiB").tag(8192)
                Text("16 GiB").tag(16384)
            }

            Picker("Max background memory budget", selection: Binding(
                get: { s.max_background_memory_mb ?? 0 },
                set: { val in saveSettings(["max_background_memory_mb": val == 0 ? .null : .number(Double(val))]) }
            )) {
                Text("Use available headroom").tag(0)
                Text("4 GiB").tag(4096)
                Text("8 GiB").tag(8192)
                Text("16 GiB").tag(16384)
                Text("32 GiB").tag(32768)
            }

            Picker("Max CPU load to launch", selection: Binding(
                get: { s.max_cpu_load_percent ?? 0 },
                set: { val in saveSettings(["max_cpu_load_percent": val == 0 ? .null : .number(Double(val))]) }
            )) {
                Text("No limit").tag(0)
                Text("50%").tag(50)
                Text("75%").tag(75)
                Text("90%").tag(90)
                Text("100%").tag(100)
            }

            Picker("Model selection policy", selection: Binding(
                get: { s.model_selection_policy },
                set: { val in saveSettings(["model_selection_policy": .string(val)]) }
            )) {
                Text("Configured model only (defer if tight)").tag("configured_only")
                Text("Prefer already-loaded local model").tag("prefer_loaded")
                Text("Auto-fit smaller local model when tight").tag("auto_fit_fallback")
            }

            if s.model_selection_policy == "auto_fit_fallback" {
                Picker("Fallback local model", selection: Binding(
                    get: { s.fallback_model ?? "" },
                    set: { val in saveSettings(["fallback_model": val.isEmpty ? .null : .string(val)]) }
                )) {
                    Text("Automatic (largest fitting local model)").tag("")
                    ForEach(localChatModels) { Text($0.id).tag($0.id) }
                }
                Text("Automatic fallback only chooses local models on this host and never switches to a paid remote provider.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }

        Section("Execution Window & Limits") {
            LabeledContent("Time zone", value: s.timezone)
            Toggle("Defer while interactive chat or voice is busy", isOn: Binding(
                get: { s.idle_only },
                set: { on in saveSettings(["idle_only": .bool(on)]) }
            ))
            Toggle("Restrict to allowed hours", isOn: Binding(
                get: { s.window_start_hour != nil && s.window_end_hour != nil },
                set: { on in
                    saveSettings(on
                        ? ["window_start_hour": .number(9), "window_end_hour": .number(21),
                           "timezone": .string(TimeZone.current.identifier),
                           "utc_offset_minutes": .number(Double(TimeZone.current.secondsFromGMT() / 60))]
                        : ["window_start_hour": .null, "window_end_hour": .null])
                }
            ))
            if let start = s.window_start_hour, let end = s.window_end_hour {
                HStack {
                    Picker("From", selection: Binding(get: { start }, set: { saveSettings(["window_start_hour": .number(Double($0))]) })) {
                        ForEach(0..<24, id: \.self) { Text(String(format: "%02d:00", $0)).tag($0) }
                    }
                    Picker("To", selection: Binding(get: { end }, set: { saveSettings(["window_end_hour": .number(Double($0))]) })) {
                        ForEach(0..<24, id: \.self) { Text(String(format: "%02d:00", $0)).tag($0) }
                    }
                }
            }
            Stepper(value: Binding(get: { s.max_daily_runs }, set: { saveSettings(["max_daily_runs": .number(Double($0))]) }),
                    in: 1...200) {
                LabeledContent("Daily run limit", value: "\(s.max_daily_runs) runs")
            }
            Stepper(value: Binding(get: { s.max_run_seconds }, set: { saveSettings(["max_run_seconds": .number(Double($0))]) }),
                    in: 30...900, step: 30) {
                LabeledContent("Max time per run", value: "\(s.max_run_seconds) s")
            }
            Stepper(value: Binding(get: { s.max_concurrent_runs }, set: { saveSettings(["max_concurrent_runs": .number(Double($0))]) }),
                    in: 1...4) {
                LabeledContent("Background concurrency", value: "\(s.max_concurrent_runs)")
            }
        }

        Section("Notifications") {
            TextField("Notification webhook URL", text: $notifyWebhookDraft,
                      prompt: Text("https://ntfy.sh/my-brazier-zot"))
                .textContentType(.URL)
            Text("Optional. When set, unattended Zot updates notify this webhook (for example ntfy, Pushover, or a custom endpoint).")
                .font(.caption).foregroundStyle(.secondary)
            HStack {
                if s.notify_webhook_url?.isEmpty == false {
                    Button("Clear") {
                        notifyWebhookDraft = ""
                        saveSettings(["notify_webhook_url": .null])
                    }
                    .controlSize(.small)
                }
                Spacer()
                Button("Save Webhook") {
                    let trimmed = notifyWebhookDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                    saveSettings(["notify_webhook_url": trimmed.isEmpty ? .null : .string(trimmed)])
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(notifyWebhookDraft.trimmingCharacters(in: .whitespacesAndNewlines) == (s.notify_webhook_url ?? ""))
            }
        }

        Section("Recent Activity") {
            HStack {
                Text("Background work recorded on \(overview.host_name).").font(.caption).foregroundStyle(.secondary)
                Spacer()
                Button("Refresh") { Task { await load() } }.controlSize(.small)
            }
            if overview.activity.isEmpty {
                Text("No automated runs yet.").foregroundStyle(.secondary)
            }
            ForEach(overview.activity) { entry in
                VStack(alignment: .leading, spacing: 3) {
                    HStack {
                        Text(entry.title).font(.subheadline.weight(.medium))
                        Text(entry.status.replacingOccurrences(of: "_", with: " ").capitalized)
                            .font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                            .background(.quaternary, in: Capsule())
                        Spacer()
                        if entry.status == "running" {
                            Button("Cancel", role: .destructive) {
                                mutate { try await client.cancelAutomationActivity(entry.id) }
                            }.controlSize(.small)
                        }
                    }
                    if !entry.summary.isEmpty {
                        Text(entry.summary).font(.caption).foregroundStyle(.secondary)
                    }
                    Text([entry.model, entry.tokens_used.map { "\($0) tok" },
                          entry.elapsed_ms.map { String(format: "%.1fs", Double($0) / 1000) },
                          formatLocalSQLiteTimestamp(entry.created_at)].compactMap { $0 }.joined(separator: " · "))
                        .font(.caption2).foregroundStyle(.tertiary)
                }
                .padding(.vertical, 2)
            }
        }

        if let admin = overview.admin_access {
            Section("Agent Access & Quotas (Admin)") {
                Toggle("Allow members to use Zot by default", isOn: Binding(
                    get: { admin.defaults.persistent_agent_allowed },
                    set: { on in
                        var next = admin.defaults
                        next.persistent_agent_allowed = on
                        mutate { _ = try await client.saveAgentAccessDefaults(next) }
                    }
                ))
                Toggle("Allow additional named agents by default", isOn: Binding(
                    get: { admin.defaults.additional_agents_allowed },
                    set: { on in
                        var next = admin.defaults
                        next.additional_agents_allowed = on
                        mutate { _ = try await client.saveAgentAccessDefaults(next) }
                    }
                ))
                Stepper(value: Binding(
                    get: { admin.defaults.max_additional_agents },
                    set: { cap in
                        var next = admin.defaults
                        next.max_additional_agents = cap
                        mutate { _ = try await client.saveAgentAccessDefaults(next) }
                    }
                ), in: 0...20) {
                    LabeledContent("Default additional-agent limit", value: "\(admin.defaults.max_additional_agents)")
                }
                ForEach(admin.users) { row in
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(row.user_name + (row.is_admin ? " (Admin)" : "")).font(.subheadline.weight(.medium))
                            Text("\(row.effective.active_additional_agents)/\(row.effective.max_additional_agents) extra agents · \(row.runs_today) runs today")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Toggle("Zot", isOn: Binding(
                            get: { row.effective.persistent_agent_allowed },
                            set: { on in
                                mutate {
                                    _ = try await client.updateUserAgentAccess(row.user_id, body: .object([
                                        "persistent_agent_allowed": .bool(on),
                                        "additional_agents_allowed": row.override_policy.additional_agents_allowed.map(JSONValue.bool) ?? .null,
                                        "max_additional_agents": row.override_policy.max_additional_agents.map { .number(Double($0)) } ?? .null
                                    ]))
                                }
                            }
                        ))
                        .toggleStyle(.switch).labelsHidden()
                        .disabled(row.is_admin)
                    }
                }
            }
        }
    }

    // MARK: - Sheets

    private var newAgentSheet: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("New Persistent Agent").font(.title2.bold())
            Form {
                TextField("Name", text: $newAgentName, prompt: Text("Research Watch"))
                TextField("Role", text: $newAgentRole, prompt: Text("Tracks updates on a topic"))
                TextField("Instructions", text: $newAgentInstructions, axis: .vertical).lineLimit(3...6)
                Picker("Model", selection: $newAgentModel) {
                    Text("Default chat model").tag("")
                    ForEach(chatModels) { Text($0.displayName).tag($0.id) }
                }
                Toggle("Allow access to shared chat memory", isOn: $newAgentSharedMemory)
            }.formStyle(.grouped)
            HStack {
                Spacer()
                Button("Cancel") { creatingAgent = false }.keyboardShortcut(.cancelAction)
                Button("Create") {
                    var body: [String: JSONValue] = [
                        "name": .string(newAgentName.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "is_primary": .bool(false),
                        "role_description": .string(newAgentRole),
                        "instructions": .string(newAgentInstructions),
                        "use_shared_memory": .bool(newAgentSharedMemory),
                        "allowed_tools": .array(Self.defaultWebTools.map(JSONValue.string))
                    ]
                    if !newAgentModel.isEmpty { body["model"] = .string(newAgentModel) }
                    creatingAgent = false
                    mutate { _ = try await client.createPersistentAgent(.object(body)) }
                }
                .buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction)
                .disabled(newAgentName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(20).frame(width: 460, height: 400)
    }

    private func newGoalSheet(for agent: PersistentAgent) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("New Goal for \(agent.name)").font(.title2.bold())
            Form {
                TextField("Title", text: $newGoalTitle, prompt: Text("Track local LLM releases"))
                TextField("Instructions", text: $newGoalInstructions, axis: .vertical).lineLimit(3...6)
                TextField("Success criteria", text: $newGoalCriteria, prompt: Text("Optional"), axis: .vertical).lineLimit(2...4)
                HStack {
                    Picker("Review every", selection: $newGoalCadence) {
                        ForEach(Self.cadenceSlots, id: \.self) { mins in
                            Text(cadenceLabel(mins)).tag(mins)
                        }
                    }
                    Stepper("", onIncrement: {
                        if let idx = Self.cadenceSlots.firstIndex(of: newGoalCadence), idx + 1 < Self.cadenceSlots.count {
                            newGoalCadence = Self.cadenceSlots[idx + 1]
                        }
                    }, onDecrement: {
                        if let idx = Self.cadenceSlots.firstIndex(of: newGoalCadence), idx > 0 {
                            newGoalCadence = Self.cadenceSlots[idx - 1]
                        }
                    })
                    .labelsHidden()
                }
            }.formStyle(.grouped)
            HStack {
                Spacer()
                Button("Cancel") { addingGoalFor = nil }.keyboardShortcut(.cancelAction)
                Button("Add Goal") {
                    let body: JSONValue = .object([
                        "title": .string(newGoalTitle.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "instructions": .string(newGoalInstructions),
                        "success_criteria": .string(newGoalCriteria),
                        "cadence_minutes": .number(Double(newGoalCadence))
                    ])
                    addingGoalFor = nil
                    mutate { _ = try await client.createPersistentGoal(agentID: agent.id, body: body) }
                }
                .buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction)
                .disabled(newGoalTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(20).frame(width: 460, height: 390)
    }

    private func steerGoalSheet(for goal: PersistentGoal) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Steer “\(goal.title)”").font(.title2.bold())
            Text("Your note is saved immediately and prioritized on the next review boundary.")
                .font(.callout).foregroundStyle(.secondary)
            TextEditor(text: $steeringNote)
                .frame(minHeight: 90)
                .padding(6)
                .background(.background, in: RoundedRectangle(cornerRadius: 6))
                .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.quaternary))
            HStack {
                Spacer()
                Button("Cancel") { steeringGoal = nil }.keyboardShortcut(.cancelAction)
                Button("Save Steering") {
                    let note = steeringNote.trimmingCharacters(in: .whitespacesAndNewlines)
                    steeringGoal = nil
                    mutate {
                        _ = try await client.steerPersistentGoal(goal.id, note: note)
                        activity.notice = "Steering saved for \(goal.title)."
                    }
                }
                .buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction)
                .disabled(steeringNote.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(20).frame(width: 440)
    }

    // MARK: - Helpers

    private func defaultDreamPrompt(for overview: AutomationsOverview?) -> String {
        let daemonDefault = overview?.default_dream_prompt?.trimmingCharacters(in: .whitespacesAndNewlines)
        return daemonDefault?.isEmpty == false ? daemonDefault! : MemoryDream.defaultPrompt
    }

    private func load() async {
        do {
            async let library = try? client.libraryModels()
            let loaded = try await client.automationsOverview()
            overview = loaded
            models = await library ?? []
            let savedPrompt = loaded.memory_preference.dream_prompt?.trimmingCharacters(in: .whitespacesAndNewlines)
            dreamPromptDraft = savedPrompt?.isEmpty == false ? savedPrompt! : defaultDreamPrompt(for: loaded)
            notifyWebhookDraft = loaded.settings.notify_webhook_url ?? ""
            store.memoryPreference = loaded.memory_preference
        } catch {
            activity.issue = error.localizedDescription
        }
    }

    private func mutate(_ label: String = "working", _ action: @escaping @MainActor () async throws -> Void) {
        activity(label) {
            try await action()
            await load()
        }
    }

    private func saveSettings(_ patch: [String: JSONValue]) {
        mutate { _ = try await client.saveAutomationSettings(.object(patch)) }
    }

    private func saveMemoryPref(_ current: MemoryPreference, _ edit: (inout MemoryPreference) -> Void) {
        var next = current
        edit(&next)
        mutate {
            let saved = try await client.saveMemoryPreference(next)
            store.memoryPreference = saved
        }
    }

    private func formatLocalSQLiteTimestamp(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let iso = trimmed.contains("T") ? trimmed : trimmed.replacingOccurrences(of: " ", with: "T") + "Z"
        if let date = ISO8601DateFormatter().date(from: iso) {
            return date.formatted(date: .abbreviated, time: .shortened)
        }
        return String(trimmed.prefix(16))
    }

    private func formatGiB(_ bytes: UInt64) -> String {
        String(format: "%.1f GiB", Double(bytes) / (1024.0 * 1024.0 * 1024.0))
    }

    private func cadenceLabel(_ minutes: Int) -> String {
        if minutes >= 10080 && minutes % 10080 == 0 {
            let weeks = minutes / 10080
            return "\(weeks) \(weeks == 1 ? "week" : "weeks")"
        }
        if minutes >= 1440 && minutes % 1440 == 0 {
            let days = minutes / 1440
            return "\(days) \(days == 1 ? "day" : "days")"
        }
        if minutes >= 60 && minutes % 60 == 0 {
            let hours = minutes / 60
            return "\(hours) \(hours == 1 ? "hour" : "hours")"
        }
        return "\(minutes) min"
    }

    private func scheduleSummary(_ job: ScheduledJob) -> String {
        let freq = switch job.schedule_kind {
        case "daily": String(format: "Daily at %02d:%02d", job.daily_hour ?? 9, job.daily_minute ?? 0)
        case "interval": "Every \(cadenceLabel(job.interval_minutes ?? 60))"
        default: "One-time"
        }
        if let next = job.next_run_at_ms, job.enabled {
            return "\(freq) · Next \(Date(timeIntervalSince1970: Double(next) / 1000).formatted(.relative(presentation: .named)))"
        }
        return job.enabled ? freq : "\(freq) · Off"
    }
}
