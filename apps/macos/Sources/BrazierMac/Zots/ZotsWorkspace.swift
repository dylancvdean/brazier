import BrazierKit
import SwiftUI

/// Dedicated Zots workspace where the sidebar lists the user's Primary Zot
/// (with optional custom name) and any additional named Zots allowed by host policy,
/// replacing the chat list.
struct ZotsWorkspace: View {
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool

    var body: some View {
        if let client = store.client {
            ZotsWorkspaceContent(client: client, store: store, columns: $columns, showingConnections: $showingConnections)
                .id(store.info?.boot_id)
        } else {
            WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
                EmptyView()
            } content: {
                ContentUnavailableView("Zots", systemImage: "bolt.circle", description: Text("Connect to a Brazier host to manage your Zots."))
            }
        }
    }
}

private struct ZotsWorkspaceContent: View {
    let client: BrazierClient
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool

    @State private var overview: AutomationsOverview?
    @State private var models: [LocalModel] = []
    @State private var selectedAgentID: String?
    @State private var activity = Activity()

    // Onboarding primary Zot optional name
    @State private var initialPrimaryName = ""

    // Rename sheet
    @State private var renamingAgent: PersistentAgent?
    @State private var renameDraft = ""

    // New named Zot sheet
    @State private var creatingAgent = false
    @State private var newAgentName = ""
    @State private var newAgentRole = ""
    @State private var newAgentInstructions = ""
    @State private var newAgentModel = ""
    @State private var newAgentSharedMemory = true

    // Goal sheets
    @State private var addingGoalFor: PersistentAgent?
    @State private var newGoalTitle = ""
    @State private var newGoalInstructions = ""
    @State private var newGoalCriteria = ""
    @State private var newGoalCadence = 360

    @State private var steeringGoal: PersistentGoal?
    @State private var steeringNote = ""

    // Inline identity editor drafts (synced to selectedAgent)
    @State private var editRole = ""
    @State private var editInstructions = ""
    @State private var editModel = ""
    @State private var editSharedMemory = true
    @State private var expandedActivityIDs: Set<String> = []

    private var chatModels: [LocalModel] { models.filter { $0.kind == .text } }

    private var activeAgents: [PersistentAgent] {
        (overview?.agents ?? [])
            .filter { $0.status != "retired" }
            .sorted { lhs, rhs in
                if lhs.is_primary != rhs.is_primary { return lhs.is_primary }
                return lhs.created_at < rhs.created_at
            }
    }

    private var retiredAgents: [PersistentAgent] {
        (overview?.agents ?? []).filter { $0.status == "retired" }
    }

    private var selectedAgent: PersistentAgent? {
        if let id = selectedAgentID, let match = (overview?.agents ?? []).first(where: { $0.id == id }) {
            return match
        }
        return activeAgents.first
    }

    var body: some View {
        WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
            sidebar
        } content: {
            detail
        }
        .task { await load() }
        .onChange(of: selectedAgent?.id) { syncDrafts() }
        .sheet(isPresented: $creatingAgent) { newAgentSheet }
        .sheet(item: $addingGoalFor) { agent in newGoalSheet(for: agent) }
        .sheet(item: $steeringGoal) { goal in steerGoalSheet(for: goal) }
        .alert("Rename Zot", isPresented: Binding(get: { renamingAgent != nil }, set: { if !$0 { renamingAgent = nil } })) {
            TextField("Name (leave blank for Zot)", text: $renameDraft)
            Button("Save") {
                guard let agent = renamingAgent else { return }
                let trimmed = renameDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                let finalName = trimmed.isEmpty && agent.is_primary ? "Zot" : trimmed
                guard !finalName.isEmpty else { return }
                mutate {
                    _ = try await client.updatePersistentAgent(agent.id, body: .object(["name": .string(finalName)]))
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(renamingAgent?.is_primary == true
                 ? "Give your primary Zot a custom name, or leave it blank to use “Zot”."
                 : "Choose a name for this Zot.")
        }
    }

    // MARK: - Sidebar (replaces Chats list)

    @ViewBuilder private var sidebar: some View {
        Section {
            if activeAgents.isEmpty {
                Text(overview?.settings.persistent_agent_enabled == true
                     ? "No active Zots"
                     : "Zot is not enabled yet")
                    .font(.subheadline).foregroundStyle(.secondary)
            } else {
                ForEach(activeAgents) { agent in
                    let isSelected = selectedAgent?.id == agent.id
                    let goalCount = (overview?.goals ?? []).filter { $0.agent_id == agent.id && $0.status == "active" }.count
                    Button {
                        selectedAgentID = agent.id
                    } label: {
                        HStack(spacing: 8) {
                            Circle()
                                .fill(agent.status == "active" ? Color.green : Color.orange)
                                .frame(width: 7, height: 7)
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 5) {
                                    Text(agent.name).lineLimit(1).fontWeight(isSelected ? .semibold : .regular)
                                    if agent.is_primary {
                                        Text("Primary")
                                            .font(.caption2)
                                            .padding(.horizontal, 5).padding(.vertical, 1)
                                            .background(Color.accentColor.opacity(0.16), in: Capsule())
                                    }
                                }
                                Text(goalCount == 0
                                     ? (agent.status == "paused" ? "Paused" : "Ready")
                                     : "\(goalCount) active \(goalCount == 1 ? "goal" : "goals")")
                                    .font(.caption2).foregroundStyle(.secondary)
                            }
                            Spacer()
                        }
                        .padding(.vertical, 3)
                        .padding(.horizontal, 4)
                        .background(isSelected ? Color.accentColor.opacity(0.14) : .clear,
                                    in: RoundedRectangle(cornerRadius: 6))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .contextMenu {
                        Button("Rename…") { renamingAgent = agent; renameDraft = agent.name }
                        if agent.status == "active" {
                            Button("Pause") { mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "pause") } }
                        } else {
                            Button("Resume") { mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "resume") } }
                        }
                        if !agent.is_primary {
                            Divider()
                            Button("Retire", role: .destructive) {
                                mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "retire") }
                            }
                        }
                    }
                }
            }
        } header: {
            HStack {
                Text("Zots")
                if let access = overview?.access, access.additional_agents_allowed {
                    Text("\(access.active_additional_agents)/\(access.max_additional_agents)")
                        .font(.caption2).foregroundStyle(.secondary)
                }
                Spacer()
                if let access = overview?.access,
                   overview?.settings.persistent_agent_enabled == true,
                   access.additional_agents_allowed,
                   access.available_additional_slots > 0,
                   !access.over_quota {
                    Button("New Zot", systemImage: "plus") { creatingAgent = true }
                        .labelStyle(.iconOnly).buttonStyle(.plain)
                        .help("New Named Zot")
                }
            }
        }

        if !retiredAgents.isEmpty {
            Section("Retired") {
                ForEach(retiredAgents) { agent in
                    HStack {
                        Text(agent.name).lineLimit(1).foregroundStyle(.secondary)
                        Spacer()
                        Button("Restore") {
                            mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "restore") }
                        }
                        .buttonStyle(.borderless).font(.caption)
                    }
                }
            }
        }
    }

    // MARK: - Detail Pane

    @ViewBuilder private var detail: some View {
        if let overview {
            if !overview.settings.persistent_agent_enabled {
                enableZotView(overview)
            } else if let agent = selectedAgent {
                agentDetailView(agent, overview: overview)
            } else {
                ContentUnavailableView("No Zot Selected", systemImage: "bolt.circle",
                                       description: Text("Select a Zot in the sidebar or enable your primary Zot."))
            }
        } else if activity.running != nil {
            ProgressView("Loading Zots…").frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ContentUnavailableView {
                Label("Could Not Load Zots", systemImage: "exclamationmark.triangle")
            } description: {
                Text(activity.issue ?? "Check your host connection.")
            } actions: {
                Button("Retry") { Task { await load() } }
            }
        }
    }

    private func enableZotView(_ overview: AutomationsOverview) -> some View {
        VStack(spacing: 18) {
            Image(systemName: "bolt.circle.fill")
                .font(.system(size: 46))
                .foregroundStyle(Color.accentColor)
            Text("Meet Zot")
                .font(.title.weight(.semibold))
            Text("Give your personal persistent agent ongoing responsibilities on \(overview.host_name). Zot checks in on a schedule, works in the background when host resources allow, and stays quiet when nothing has changed.")
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
                .frame(maxWidth: 460)

            if overview.access.persistent_agent_allowed {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Optional custom name for your primary Zot")
                        .font(.caption).foregroundStyle(.secondary)
                    TextField("Zot", text: $initialPrimaryName)
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 280)
                }
                Button("Enable Zot on \(overview.host_name)") {
                    enablePrimaryZot()
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
            } else {
                WarningBox(text: overview.access.reason ?? "An administrator has not enabled Zot for this account.")
                    .frame(maxWidth: 460)
            }

            Button("Open Automations Settings…") { openAutomationsSettings() }
                .buttonStyle(.link)
        }
        .padding(32)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func agentDetailView(_ agent: PersistentAgent, overview: AutomationsOverview) -> some View {
        let goals = overview.goals.filter { $0.agent_id == agent.id }
        let entries = overview.activity.filter { $0.agent_id == agent.id }

        return VStack(spacing: 0) {
            // Top bar
            HStack(spacing: 10) {
                Circle()
                    .fill(agent.status == "active" ? Color.green : Color.orange)
                    .frame(width: 9, height: 9)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(agent.name).font(.title3.weight(.semibold))
                        if agent.is_primary {
                            Text("Primary Zot")
                                .font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                                .background(Color.accentColor.opacity(0.16), in: Capsule())
                        }
                        Text(agent.status.capitalized)
                            .font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                            .background(.quaternary, in: Capsule())
                    }
                    Text(agent.role_description.isEmpty
                         ? "Persistent agent on \(overview.host_name)"
                         : agent.role_description)
                        .font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Button("Rename…") { renamingAgent = agent; renameDraft = agent.name }
                    .controlSize(.small)
                if agent.status == "active" {
                    Button("Pause") { mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "pause") } }
                        .controlSize(.small)
                } else if agent.status == "paused" {
                    Button("Resume") { mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "resume") } }
                        .buttonStyle(.borderedProminent).controlSize(.small)
                }
                Button("Automations…") { openAutomationsSettings() }
                    .controlSize(.small)
            }
            .padding(.horizontal, 18).padding(.vertical, 12)
            .background(.bar)
            Divider()

            Form {
                if !overview.settings.enabled || overview.settings.paused || overview.settings.isStopped {
                    Section {
                        HStack {
                            Image(systemName: "pause.circle.fill").foregroundStyle(.orange)
                            Text(overview.settings.isStopped
                                 ? "All background work is stopped on \(overview.host_name)."
                                 : overview.settings.paused
                                 ? "Scheduled execution is paused on \(overview.host_name)."
                                 : "Background execution is currently turned off on \(overview.host_name).")
                                .font(.callout)
                            Spacer()
                            Button("Enable / Resume") {
                                mutate {
                                    _ = try await client.saveAutomationSettings(.object([
                                        "enabled": .bool(true),
                                        "paused": .bool(false)
                                    ]))
                                }
                            }
                            .buttonStyle(.borderedProminent).controlSize(.small)
                        }
                    }
                } else if let blocked = overview.host_resources?.launch_blocked_reason {
                    Section {
                        WarningBox(text: blocked)
                    }
                }

                // Responsibilities / Goals
                Section {
                    if goals.isEmpty {
                        HStack {
                            VStack(alignment: .leading, spacing: 3) {
                                Text("No ongoing responsibilities yet")
                                    .font(.subheadline.weight(.medium))
                                Text("Give \(agent.name) something to monitor, research, or prepare on a cadence.")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button("Add Responsibility…") { addingGoalFor = agent }
                                .buttonStyle(.borderedProminent)
                        }
                        .padding(.vertical, 4)
                    } else {
                        ForEach(goals) { goal in
                            goalCard(goal)
                        }
                    }
                } header: {
                    HStack {
                        Text("Responsibilities (\(goals.count))")
                        Spacer()
                        Button("Add Responsibility…", systemImage: "plus") { addingGoalFor = agent }
                            .controlSize(.small)
                    }
                }

                // Identity & Model Configuration
                Section("Configuration") {
                    TextField("Role", text: $editRole, prompt: Text("What this Zot focuses on"))
                    TextField("Standing instructions", text: $editInstructions,
                              prompt: Text("How this Zot should think and report"), axis: .vertical)
                        .lineLimit(2...5)
                    Picker("Model", selection: $editModel) {
                        Text("Host default chat model").tag("")
                        ForEach(chatModels) { Text($0.id).tag($0.id) }
                    }
                    Toggle("Allow reading shared chat memories", isOn: $editSharedMemory)
                    HStack {
                        if let policy = policyLabel(overview.settings.model_selection_policy) {
                            Text("Resource policy: \(policy)")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Save Changes") {
                            mutate {
                                _ = try await client.updatePersistentAgent(agent.id, body: .object([
                                    "role_description": .string(editRole.trimmingCharacters(in: .whitespacesAndNewlines)),
                                    "instructions": .string(editInstructions.trimmingCharacters(in: .whitespacesAndNewlines)),
                                    "model": editModel.isEmpty ? .null : .string(editModel),
                                    "use_shared_memory": .bool(editSharedMemory)
                                ]))
                                activity.notice = "Saved \(agent.name) configuration."
                            }
                        }
                        .buttonStyle(.borderedProminent)
                    }
                }

                // Activity feed for this Zot
                Section {
                    if entries.isEmpty {
                        Text("No updates from \(agent.name) yet.").foregroundStyle(.secondary)
                    } else {
                        ForEach(entries) { entry in
                            activityRow(entry)
                        }
                    }
                } header: {
                    HStack {
                        Text("Recent Updates")
                        Spacer()
                        Button("Refresh") { Task { await load() } }.controlSize(.small)
                    }
                }

                if activity.issue != nil || activity.notice != nil {
                    Section { ActivityFooter(activity: activity) }
                }
            }
            .formStyle(.grouped)
        }
    }

    private func goalCard(_ goal: PersistentGoal) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(goal.title).font(.headline)
                Text(goal.status.replacingOccurrences(of: "_", with: " ").capitalized)
                    .font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(statusColor(goal.status).opacity(0.16), in: Capsule())
                    .foregroundStyle(statusColor(goal.status))
                Spacer()
                Button("Run Now") {
                    mutate {
                        _ = try await client.runPersistentGoal(goal.id)
                        activity.notice = "Completed review for “\(goal.title)”."
                    }
                }
                .controlSize(.small)
                Button("Steer…") {
                    steeringGoal = goal
                    steeringNote = goal.steering_note ?? ""
                }
                .controlSize(.small)
                Button(goal.status == "paused" ? "Resume" : "Pause") {
                    mutate {
                        _ = try await client.updatePersistentGoal(goal.id, body: .object([
                            "status": .string(goal.status == "paused" ? "active" : "paused"),
                            "expected_revision": .number(Double(goal.revision))
                        ]))
                    }
                }
                .controlSize(.small)
                Button("Delete", role: .destructive) {
                    mutate { try await client.deletePersistentGoal(goal.id) }
                }
                .controlSize(.small)
            }
            if !goal.instructions.isEmpty {
                Text(goal.instructions).font(.callout).foregroundStyle(.secondary)
            }
            if !goal.progress_summary.isEmpty {
                Text(goal.progress_summary).font(.caption).foregroundStyle(.primary)
            }
            if let note = goal.steering_note, !note.isEmpty {
                Label("Steering: \(note)", systemImage: "arrow.turn.down.right")
                    .font(.caption).foregroundStyle(Color.accentColor)
            }
            Text("Reviews every \(cadenceLabel(goal.cadence_minutes))")
                .font(.caption2).foregroundStyle(.tertiary)
        }
        .padding(.vertical, 4)
    }

    private func activityRow(_ entry: AutomationActivity) -> some View {
        let expanded = expandedActivityIDs.contains(entry.id)
        return VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(entry.title).font(.subheadline.weight(.medium))
                Text(entry.status.replacingOccurrences(of: "_", with: " ").capitalized)
                    .font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                    .background(.quaternary, in: Capsule())
                Spacer()
                if entry.detail != nil {
                    Button(expanded ? "Hide Report" : "View Report") {
                        if expanded { expandedActivityIDs.remove(entry.id) }
                        else { expandedActivityIDs.insert(entry.id) }
                    }
                    .controlSize(.small)
                }
                if entry.status == "running" {
                    Button("Cancel", role: .destructive) {
                        mutate { try await client.cancelAutomationActivity(entry.id) }
                    }
                    .controlSize(.small)
                }
            }
            if !entry.summary.isEmpty {
                Text(entry.summary).font(.caption).foregroundStyle(.secondary)
            }
            if expanded, let detail = entry.detail, !detail.isEmpty {
                Text(detail)
                    .font(.caption)
                    .textSelection(.enabled)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 6))
            }
            Text([entry.model, entry.tokens_used.map { "\($0) tok" },
                  entry.elapsed_ms.map { String(format: "%.1fs", Double($0) / 1000) },
                  String(entry.created_at.prefix(16))].compactMap { $0 }.joined(separator: " · "))
                .font(.caption2).foregroundStyle(.tertiary)
        }
        .padding(.vertical, 3)
    }

    // MARK: - Sheets

    private var newAgentSheet: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("New Named Zot").font(.headline)
            Form {
                TextField("Name", text: $newAgentName, prompt: Text("Research Scout"))
                TextField("Role", text: $newAgentRole, prompt: Text("Follows local AI papers and release notes"))
                TextField("Instructions", text: $newAgentInstructions,
                          prompt: Text("Optional standing instructions"), axis: .vertical).lineLimit(2...5)
                Picker("Model", selection: $newAgentModel) {
                    Text("Host default chat model").tag("")
                    ForEach(chatModels) { Text($0.id).tag($0.id) }
                }
                Toggle("Allow reading shared chat memories", isOn: $newAgentSharedMemory)
            }
            .formStyle(.grouped)
            HStack {
                Spacer()
                Button("Cancel") { creatingAgent = false }
                Button("Create Zot") {
                    var body: [String: JSONValue] = [
                        "name": .string(newAgentName.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "is_primary": .bool(false),
                        "role_description": .string(newAgentRole.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "instructions": .string(newAgentInstructions.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "use_shared_memory": .bool(newAgentSharedMemory)
                    ]
                    if !newAgentModel.isEmpty { body["model"] = .string(newAgentModel) }
                    creatingAgent = false
                    mutate {
                        let created = try await client.createPersistentAgent(.object(body))
                        selectedAgentID = created.id
                        newAgentName = ""; newAgentRole = ""; newAgentInstructions = ""; newAgentModel = ""
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(newAgentName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(18).frame(width: 460)
    }

    private func newGoalSheet(for agent: PersistentAgent) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("New Responsibility for \(agent.name)").font(.headline)
            Form {
                TextField("Title", text: $newGoalTitle, prompt: Text("Weekly release notes digest"))
                TextField("Instructions", text: $newGoalInstructions,
                          prompt: Text("What should this Zot work on or watch for?"), axis: .vertical).lineLimit(3...6)
                TextField("Success criteria", text: $newGoalCriteria,
                          prompt: Text("Optional definition of done"))
                Stepper("Review every \(cadenceLabel(newGoalCadence))", value: $newGoalCadence, in: 15...10080, step: 30)
            }
            .formStyle(.grouped)
            HStack {
                Spacer()
                Button("Cancel") { addingGoalFor = nil }
                Button("Add Responsibility") {
                    let body: JSONValue = .object([
                        "title": .string(newGoalTitle.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "instructions": .string(newGoalInstructions.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "success_criteria": .string(newGoalCriteria.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "cadence_minutes": .number(Double(newGoalCadence))
                    ])
                    addingGoalFor = nil
                    mutate {
                        _ = try await client.createPersistentGoal(agentID: agent.id, body: body)
                        newGoalTitle = ""; newGoalInstructions = ""; newGoalCriteria = ""
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(newGoalTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(18).frame(width: 480)
    }

    private func steerGoalSheet(for goal: PersistentGoal) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Steer “\(goal.title)”").font(.headline)
            Text("Your note is persisted and applied cleanly at the next review without interrupting an active turn.")
                .font(.caption).foregroundStyle(.secondary)
            TextField("Steering note", text: $steeringNote,
                      prompt: Text("Focus on Apple Silicon benchmarks; skip older posts"), axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(3...6)
            HStack {
                Spacer()
                Button("Cancel") { steeringGoal = nil }
                Button("Save Steering Note") {
                    let note = steeringNote.trimmingCharacters(in: .whitespacesAndNewlines)
                    steeringGoal = nil
                    mutate {
                        _ = try await client.steerPersistentGoal(goal.id, note: note)
                        activity.notice = "Saved steering note for “\(goal.title)”."
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(steeringNote.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(18).frame(width: 440)
    }

    // MARK: - Helpers

    private func enablePrimaryZot() {
        let customName = initialPrimaryName.trimmingCharacters(in: .whitespacesAndNewlines)
        mutate {
            _ = try await client.saveAutomationSettings(.object([
                "enabled": .bool(true),
                "paused": .bool(false),
                "persistent_agent_enabled": .bool(true),
                "onboarding_completed": .bool(true),
                "timezone": .string(TimeZone.current.identifier),
                "utc_offset_minutes": .number(Double(TimeZone.current.secondsFromGMT() / 60))
            ]))
            let loaded = try await client.automationsOverview()
            if !customName.isEmpty, let primary = loaded.agents.first(where: { $0.is_primary && $0.status != "retired" }) {
                _ = try await client.updatePersistentAgent(primary.id, body: .object(["name": .string(customName)]))
            }
        }
    }

    private func openAutomationsSettings() {
        UserDefaults.standard.set("Automations", forKey: "manageSection")
        store.surface = .manage
    }

    private func load() async {
        activity.issue = nil
        activity.running = "Loading…"
        defer { activity.running = nil }
        do {
            async let ov = client.automationsOverview()
            async let mods = (try? client.libraryModels()) ?? []
            overview = try await ov
            models = await mods
            if selectedAgentID == nil || !(overview?.agents.contains { $0.id == selectedAgentID } ?? false) {
                selectedAgentID = activeAgents.first?.id
            }
            syncDrafts()
        } catch {
            activity.issue = error.localizedDescription
        }
    }

    private func syncDrafts() {
        guard let agent = selectedAgent else { return }
        editRole = agent.role_description
        editInstructions = agent.instructions
        editModel = agent.model ?? ""
        editSharedMemory = agent.use_shared_memory
    }

    private func mutate(_ operation: @escaping @MainActor () async throws -> Void) {
        Task {
            activity.issue = nil
            activity.notice = nil
            activity.running = "Saving…"
            defer { activity.running = nil }
            do {
                try await operation()
                overview = try await client.automationsOverview()
                if selectedAgentID == nil || !(overview?.agents.contains { $0.id == selectedAgentID } ?? false) {
                    selectedAgentID = activeAgents.first?.id
                }
                syncDrafts()
            } catch {
                activity.issue = error.localizedDescription
            }
        }
    }

    private func statusColor(_ status: String) -> Color {
        switch status {
        case "active": .green
        case "paused": .orange
        case "needs_input": .yellow
        case "completed": .blue
        default: .secondary
        }
    }

    private func policyLabel(_ policy: String) -> String? {
        switch policy {
        case "prefer_loaded": "Prefer loaded model"
        case "auto_fit_fallback": "Auto-fit smaller local model"
        default: "Configured model only"
        }
    }

    private func cadenceLabel(_ minutes: Int) -> String {
        if minutes < 60 { return "\(minutes)m" }
        if minutes % 1440 == 0 {
            let days = minutes / 1440
            return days == 1 ? "day" : "\(days) days"
        }
        if minutes % 60 == 0 {
            let hours = minutes / 60
            return hours == 1 ? "hour" : "\(hours) hours"
        }
        return "\(minutes / 60)h \(minutes % 60)m"
    }
}
