import BrazierKit
import SwiftUI

/// Dedicated Zots workspace where the sidebar lists the user's Primary Zot
/// (with optional custom name) and any additional named Zots allowed by host policy.
/// The primary interface for each Zot is a live chat window where Zot responds,
/// uses its own task tools (`add_task`, `list_tasks`, `update_task`), and posts
/// proactive updates from background runs; Tasks and Settings live right beside Chat.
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
                ContentUnavailableView("Zots", systemImage: "bolt.circle", description: Text("Connect to a Brazier host to chat with your Zots."))
            }
        }
    }
}

private struct ZotsWorkspaceContent: View {
    private enum Pane: String, CaseIterable, Identifiable {
        case chat = "Chat", tasks = "Tasks", settings = "Settings"
        var id: Self { self }
    }

    let client: BrazierClient
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool

    @State private var overview: AutomationsOverview?
    @State private var models: [LocalModel] = []
    @State private var availableTools: [HostTool] = []
    @State private var selectedAgentID: String?
    @State private var pane: Pane = .chat
    @State private var activity = Activity()

    // Chat state for the currently selected Zot
    @State private var messages: [ZotMessage] = []
    @State private var draft = ""
    @State private var sending = false
    @State private var streamingText = ""
    @State private var streamingTools: [ZotToolEvent] = []
    @State private var streamTask: Task<Void, Never>?
    @State private var confirmingClearChat = false

    // Onboarding primary Zot optional name
    @State private var initialPrimaryName = ""

    // Rename alert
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
    @State private var newGoalCadence = 720

    @State private var steeringGoal: PersistentGoal?
    @State private var steeringNote = ""

    // Inline identity editor drafts (synced to selectedAgent)
    @State private var editRole = ""
    @State private var editInstructions = ""
    @State private var editModel = ""
    @State private var editSharedMemory = true
    @State private var editAllowedTools: Set<String> = []
    @State private var expandedActivityIDs: Set<String> = []

    private static let defaultWebTools: [String] = ["web_search", "fetch_url", "get_current_time", "calculator"]

    /// Ordered cadence slots (minutes): 2h steps 4h–12h (default 12h), 4h steps 12h–24h,
    /// daily up to 1 week, then weekly up to 4 weeks.
    private static let cadenceSlots: [Int] = [
        240, 360, 480, 600, 720,
        960, 1200, 1440,
        2880, 4320, 5760, 7200, 8640, 10080,
        20160, 30240, 40320
    ]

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
        .task(id: selectedAgent?.id) {
            await loadMessages(markRead: pane == .chat)
            syncDrafts()
        }
        .onChange(of: pane) {
            if pane == .chat {
                Task { await loadMessages(markRead: true) }
            }
        }
        // Poll lightly so proactive background messages appear live in the chat window.
        .task(id: selectedAgent?.id) {
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(8)) } catch { break }
                guard !sending else { continue }
                await pollSilently()
            }
        }
        .onDisappear {
            streamTask?.cancel()
            streamTask = nil
        }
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
        .confirmationDialog("Clear chat history with \(selectedAgent?.name ?? "this Zot")?",
                            isPresented: $confirmingClearChat, titleVisibility: .visible) {
            Button("Clear Chat", role: .destructive) {
                guard let id = selectedAgent?.id else { return }
                mutate {
                    try await client.clearZotMessages(agentID: id)
                    messages = []
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This removes chat messages for this Zot. Its saved tasks and settings are kept.")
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
                    let unread = overview?.unread_counts?[agent.id] ?? 0
                    Button {
                        selectedAgentID = agent.id
                    } label: {
                        HStack(spacing: 8) {
                            Circle()
                                .fill(agent.status == "active" ? Color.green : Color.orange)
                                .frame(width: 7, height: 7)
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 5) {
                                    Text(agent.name).lineLimit(1).fontWeight(isSelected || unread > 0 ? .semibold : .regular)
                                    if agent.is_primary {
                                        Text("Primary")
                                            .font(.caption2)
                                            .padding(.horizontal, 5).padding(.vertical, 1)
                                            .background(Theme.accent.opacity(0.16), in: Capsule())
                                    }
                                }
                                Text(goalCount == 0
                                     ? (agent.status == "paused" ? "Paused" : "Ready to chat")
                                     : "\(goalCount) active \(goalCount == 1 ? "task" : "tasks")")
                                    .font(.caption2).foregroundStyle(.secondary)
                            }
                            Spacer()
                            if unread > 0 {
                                Text("\(unread)")
                                    .font(.caption2.weight(.semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 6).padding(.vertical, 2)
                                    .background(Theme.accent, in: Capsule())
                            }
                        }
                        .padding(.vertical, 3)
                        .padding(.horizontal, 4)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(isSelected ? Theme.accent : Theme.text)
                    .listRowBackground(isSelected
                        ? RoundedRectangle(cornerRadius: 6).fill(Theme.accentDark).padding(.horizontal, 6) : nil)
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
                .foregroundStyle(Theme.accent)
            Text("Meet Zot")
                .font(.system(size: 24, weight: .semibold)).foregroundStyle(Theme.text)
            Text("Chat directly with your personal persistent agent on \(overview.host_name). Ask Zot to track ongoing tasks, and it will follow up proactively right in this window whenever something matters.")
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
                .buttonStyle(EmberPrimaryButtonStyle())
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
        let activeGoalCount = goals.filter { $0.status == "active" || $0.status == "needs_input" }.count
        let entries = overview.activity.filter { $0.agent_id == agent.id }

        return VStack(spacing: 0) {
            // Header with Chat | Tasks | Settings switcher
            HStack(spacing: 10) {
                Circle()
                    .fill(agent.status == "active" ? Color.green : Color.orange)
                    .frame(width: 9, height: 9)
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 6) {
                        Text(agent.name).font(.system(size: 14, weight: .semibold))
                        if agent.is_primary {
                            Text("Primary")
                                .font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Theme.accent.opacity(0.16), in: Capsule())
                        }
                        if agent.status != "active" {
                            Text(agent.status.capitalized)
                                .font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Color.orange.opacity(0.18), in: Capsule())
                        }
                    }
                    Text(agent.role_description.isEmpty
                         ? (agent.model ?? "Default chat model")
                         : agent.role_description)
                        .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
                Spacer()
                HStack(spacing: 2) {
                    ForEach([(Pane.chat, "Chat"), (Pane.tasks, activeGoalCount > 0 ? "Tasks (\(activeGoalCount))" : "Tasks"),
                             (Pane.settings, "Settings")], id: \.1) { item, title in
                        Button { pane = item } label: {
                            Text(title)
                                .font(.system(size: 12, weight: pane == item ? .semibold : .regular))
                                .foregroundStyle(pane == item ? Theme.accent : Theme.soft)
                                .padding(.horizontal, 10).padding(.vertical, 4)
                                .background(pane == item ? Theme.raised : .clear,
                                            in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                .contentShape(Rectangle())
                        }.buttonStyle(.plain)
                    }
                }
                .padding(2).emberCard(8, fill: Theme.bg)
            }
            .padding(.horizontal, 16).padding(.vertical, 10)
            .background(Theme.bg.opacity(0.6))
            Divider()

            if let banner = hostBanner(overview) {
                HStack(spacing: 10) {
                    Image(systemName: "pause.circle.fill").foregroundStyle(.orange)
                    Text(banner).font(.caption).lineLimit(2)
                    Spacer()
                    if !overview.settings.enabled || overview.settings.paused || overview.settings.isStopped {
                        Button("Enable / Resume") {
                            mutate {
                                _ = try await client.saveAutomationSettings(.object([
                                    "enabled": .bool(true),
                                    "paused": .bool(false)
                                ]))
                            }
                        }
                        .controlSize(.small)
                    } else {
                        Button("Automations…") { openAutomationsSettings() }
                            .controlSize(.small)
                    }
                }
                .padding(.horizontal, 16).padding(.vertical, 7)
                .background(Color.orange.opacity(0.10))
                Divider()
            }

            if agent.allowed_tools.isEmpty && pane != .settings {
                HStack(spacing: 10) {
                    Image(systemName: "globe").foregroundStyle(Theme.accent)
                    Text("\(agent.name) currently has no web or host tools enabled, so it cannot search the internet.")
                        .font(.caption).lineLimit(2)
                    Spacer()
                    Button("Enable Web Access") {
                        grantDefaultWebTools(for: agent)
                    }
                    .buttonStyle(EmberPrimaryButtonStyle()).controlSize(.small)
                    Button("Choose Tools…") { pane = .settings }
                        .controlSize(.small)
                }
                .padding(.horizontal, 16).padding(.vertical, 7)
                .background(Theme.accent.opacity(0.08))
                Divider()
            }

            switch pane {
            case .chat:
                chatPane(agent, goals: goals)
            case .tasks:
                tasksPane(agent, goals: goals, entries: entries)
            case .settings:
                settingsPane(agent, overview: overview)
            }
        }
    }

    private func hostBanner(_ overview: AutomationsOverview) -> String? {
        if overview.settings.isStopped {
            return "All background work is stopped on \(overview.host_name). You can still chat, or re-enable to resume proactive tasks."
        }
        if overview.settings.paused {
            return "Background execution is paused on \(overview.host_name)."
        }
        if !overview.settings.enabled {
            return "Background execution is turned off on \(overview.host_name). Enable it so Zot can run tasks proactively."
        }
        return overview.host_resources?.launch_blocked_reason
    }

    // MARK: - Primary Pane: Chat

    private func chatPane(_ agent: PersistentAgent, goals: [PersistentGoal]) -> some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 14) {
                        if messages.isEmpty && !sending {
                            chatEmptyState(agent, goals: goals)
                        } else {
                            ForEach(messages) { message in
                                messageBubble(message, agentName: agent.name, goals: goals)
                                    .id(message.id)
                            }
                            if sending {
                                streamingBubble(agentName: agent.name)
                                    .id("zot-streaming")
                            }
                        }
                    }
                    .frame(maxWidth: 820)
                    .padding(.horizontal, 24).padding(.vertical, 18)
                    .frame(maxWidth: .infinity)
                }
                .onChange(of: messages.count) {
                    if let last = messages.last {
                        withAnimation(.easeOut(duration: 0.2)) {
                            proxy.scrollTo(last.id, anchor: .bottom)
                        }
                    }
                }
                .onChange(of: streamingText) {
                    if sending {
                        proxy.scrollTo("zot-streaming", anchor: .bottom)
                    }
                }
            }

            if let issue = activity.issue {
                HStack {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.orange)
                    Text(issue).font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    Button { activity.issue = nil } label: { Image(systemName: "xmark") }
                        .buttonStyle(.borderless)
                }
                .padding(.horizontal, 16).padding(.vertical, 6)
                .background(Color.orange.opacity(0.08))
            }

            HStack(alignment: .bottom, spacing: 10) {
                TextField("Message \(agent.name)… (ask to add, modify, or remove tasks)", text: $draft, axis: .vertical)
                    .textFieldStyle(.plain)
                    .font(.system(size: 14))
                    .lineLimit(1...6)
                    .padding(.vertical, 5)
                    .onSubmit {
                        if !sending { sendCurrentDraft(to: agent) }
                    }
                if sending {
                    Button {
                        streamTask?.cancel()
                        streamTask = nil
                        sending = false
                        streamingText = ""
                        streamingTools = []
                    } label: {
                        Image(systemName: "stop.fill")
                    }
                    .buttonStyle(EmberIconButtonStyle(active: true))
                    .help("Stop")
                } else {
                    Button {
                        sendCurrentDraft(to: agent)
                    } label: {
                        Image(systemName: "arrow.up")
                    }
                    .buttonStyle(EmberPrimaryButtonStyle())
                    .disabled(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .help("Send")
                }
            }
            .emberComposer()
            .frame(maxWidth: 820)
            .padding(.horizontal, 22).padding(.top, 6).padding(.bottom, 16)
        }
    }

    private func chatEmptyState(_ agent: PersistentAgent, goals: [PersistentGoal]) -> some View {
        VStack(spacing: 14) {
            Image(systemName: "bolt.fill")
                .font(.system(size: 22, weight: .medium))
                .foregroundStyle(Theme.accent)
                .frame(width: 54, height: 54)
                .emberCard(14, fill: Theme.accentDark, stroke: Theme.accent.opacity(0.3))
                .shadow(color: Theme.accent.opacity(0.18), radius: 22)
            Text("Chat with \(agent.name)")
                .font(.system(size: 18, weight: .semibold)).foregroundStyle(Theme.text)
            Text("Message \(agent.name) directly, ask it to create or adjust ongoing tasks, and receive proactive updates right here whenever something changes.")
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
                .frame(maxWidth: 440)

            VStack(spacing: 8) {
                starterChip("Add a daily task to prepare a morning briefing on my active goals", agent: agent)
                starterChip(goals.isEmpty
                            ? "Help me set up my first ongoing task"
                            : "Summarize the tasks you are currently tracking", agent: agent)
            }
            .padding(.top, 4)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 48)
    }

    private func starterChip(_ prompt: String, agent: PersistentAgent) -> some View {
        Button {
            draft = prompt
            sendCurrentDraft(to: agent)
        } label: {
            Text(prompt)
                .font(.system(size: 12.5))
                .foregroundStyle(Theme.soft)
                .padding(.horizontal, 12).padding(.vertical, 7)
                .emberCard(8)
        }
        .buttonStyle(.plain)
    }

    private func messageBubble(_ message: ZotMessage, agentName: String, goals: [PersistentGoal]) -> some View {
        let isUser = message.role == "user"
        let linkedGoal = message.goal_id.flatMap { gid in goals.first { $0.id == gid } }
        let isPendingInput = message.kind == "needs_input" && linkedGoal?.status == "needs_input"
        let isResolvedInput = message.kind == "needs_input" && !isPendingInput
        return HStack(alignment: .top) {
            if isUser { Spacer(minLength: 60) }
            VStack(alignment: isUser ? .trailing : .leading, spacing: 6) {
                if !isUser {
                    HStack(spacing: 6) {
                        Image(systemName: message.isProactive ? "sparkles" : "bolt.circle.fill")
                            .font(.caption)
                            .foregroundStyle(isPendingInput ? Color.orange : Theme.accent)
                        Text(agentName).font(.caption.weight(.semibold))
                        if isPendingInput {
                            Text("Needs your input")
                                .font(.caption2.weight(.medium))
                                .padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Color.orange.opacity(0.18), in: Capsule())
                                .foregroundStyle(.orange)
                        } else if isResolvedInput {
                            Text("Input resolved")
                                .font(.caption2.weight(.medium))
                                .padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Theme.raised, in: Capsule())
                                .foregroundStyle(.secondary)
                        } else if message.isProactive {
                            Text("Proactive update")
                                .font(.caption2.weight(.medium))
                                .padding(.horizontal, 6).padding(.vertical, 1)
                                .background(Theme.accent.opacity(0.16), in: Capsule())
                                .foregroundStyle(Theme.accent)
                        }
                    }
                }

                if !message.tool_events.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(message.tool_events.enumerated()), id: \.offset) { _, ev in
                            HStack(spacing: 5) {
                                Image(systemName: ev.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                                    .foregroundStyle(ev.ok ? .green : .red)
                                Text(ev.summary)
                            }
                            .font(.caption)
                            .padding(.horizontal, 8).padding(.vertical, 4)
                            .background(Theme.raised, in: RoundedRectangle(cornerRadius: 6))
                        }
                    }
                }

                markdownText(message.content)
                    .textSelection(.enabled)
                    .padding(.horizontal, 12).padding(.vertical, 9)
                    .background(
                        isUser
                            ? Theme.accentDark
                            : (isPendingInput
                               ? Color.orange.opacity(0.08)
                               : (message.isProactive
                                  ? Theme.accent.opacity(0.08)
                                  : Theme.panel)),
                        in: RoundedRectangle(cornerRadius: 12)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: 12)
                            .strokeBorder(
                                isPendingInput
                                    ? Color.orange.opacity(0.55)
                                    : (isResolvedInput
                                       ? Color.secondary.opacity(0.22)
                                       : (message.isProactive ? Theme.accent.opacity(0.35)
                                          : isUser ? Theme.accent.opacity(0.25) : Theme.line)),
                                lineWidth: 1
                            )
                    )

                if isPendingInput, let goal = linkedGoal {
                    HStack(spacing: 8) {
                        Button("Respond & Resume…") {
                            steeringGoal = goal
                            steeringNote = goal.steering_note ?? ""
                        }
                        .buttonStyle(EmberPrimaryButtonStyle())
                        .controlSize(.small)

                        Button("Resume & Run Now") {
                            mutate {
                                _ = try await client.updatePersistentGoal(goal.id, body: .object([
                                    "status": .string("active"),
                                    "expected_revision": .number(Double(goal.revision))
                                ]))
                                _ = try await client.runPersistentGoal(goal.id)
                                await loadMessages(markRead: true)
                            }
                        }
                        .controlSize(.small)

                        Button("Open Settings") {
                            pane = .settings
                        }
                        .controlSize(.small)
                    }
                    .padding(.top, 2)
                }

                Text([message.model, formatLocalTimestamp(ms: message.created_at_ms)].compactMap { $0 }.joined(separator: " · "))
                    .font(.caption2).foregroundStyle(.tertiary)
            }
            if !isUser { Spacer(minLength: 40) }
        }
    }

    private func streamingBubble(agentName: String) -> some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.mini)
                    Text(agentName).font(.caption.weight(.semibold))
                }
                if !streamingTools.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(streamingTools.enumerated()), id: \.offset) { _, ev in
                            HStack(spacing: 5) {
                                Image(systemName: ev.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                                    .foregroundStyle(ev.ok ? .green : .red)
                                Text(ev.summary)
                            }
                            .font(.caption)
                            .padding(.horizontal, 8).padding(.vertical, 4)
                            .background(Theme.raised, in: RoundedRectangle(cornerRadius: 6))
                        }
                    }
                }
                if !streamingText.isEmpty {
                    markdownText(streamingText)
                        .padding(.horizontal, 12).padding(.vertical, 9)
                        .emberCard(12)
                }
            }
            Spacer(minLength: 40)
        }
    }

    private func markdownText(_ source: String) -> Text {
        if let attr = try? AttributedString(markdown: source, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)) {
            return Text(attr)
        }
        return Text(source)
    }

    // MARK: - Tasks Pane

    private func tasksPane(_ agent: PersistentAgent, goals: [PersistentGoal], entries: [AutomationActivity]) -> some View {
        Form {
            Section {
                if goals.isEmpty {
                    HStack {
                        VStack(alignment: .leading, spacing: 3) {
                            Text("No tasks yet").font(.subheadline.weight(.medium))
                            Text("Add a task here, or ask \(agent.name) in Chat to create one for itself.")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Add Task…") { addingGoalFor = agent }
                            .buttonStyle(EmberPrimaryButtonStyle())
                    }
                    .padding(.vertical, 4)
                } else {
                    ForEach(goals) { goal in goalCard(goal) }
                }
            } header: {
                HStack {
                    Text("Tasks (\(goals.count))")
                    Spacer()
                    Button("Add Task…", systemImage: "plus") { addingGoalFor = agent }
                        .controlSize(.small)
                }
            }

            Section {
                if entries.isEmpty {
                    Text("No background runs recorded for \(agent.name) yet.").foregroundStyle(.secondary)
                } else {
                    ForEach(entries) { entry in activityRow(entry) }
                }
            } header: {
                HStack {
                    Text("Background Activity")
                    Spacer()
                    Button("Refresh") { Task { await load() } }.controlSize(.small)
                }
            }

            if activity.issue != nil || activity.notice != nil {
                Section { ActivityFooter(activity: activity) }
            }
        }
        .emberForm()
    }

    // MARK: - Settings Pane

    private func settingsPane(_ agent: PersistentAgent, overview: AutomationsOverview) -> some View {
        Form {
            Section("Identity") {
                LabeledContent("Name") {
                    HStack {
                        Text(agent.name)
                        Button("Rename…") { renamingAgent = agent; renameDraft = agent.name }
                            .controlSize(.small)
                    }
                }
                TextField("Role", text: $editRole, prompt: Text("What this Zot focuses on"))
                TextField("Standing instructions", text: $editInstructions,
                          prompt: Text("How this Zot should think, act, and report"), axis: .vertical)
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
                                "use_shared_memory": .bool(editSharedMemory),
                                "allowed_tools": .array(editAllowedTools.sorted().map(JSONValue.string))
                            ]))
                            activity.notice = "Saved \(agent.name) settings."
                        }
                    }
                    .buttonStyle(EmberPrimaryButtonStyle())
                }
            }

            Section {
                HStack {
                    Text("Tools \(agent.name) can call during chat and background task reviews (in addition to its own task tools).")
                        .font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    Button("Enable Web Access") {
                        editAllowedTools.formUnion(Self.defaultWebTools)
                        saveTools(for: agent)
                    }
                    .controlSize(.small)
                    if !editAllowedTools.isEmpty {
                        Button("Clear All") {
                            editAllowedTools.removeAll()
                            saveTools(for: agent)
                        }
                        .controlSize(.small)
                    }
                }
                if availableTools.isEmpty {
                    Text("No host tools reported by \(overview.host_name).").font(.caption).foregroundStyle(.secondary)
                } else {
                    ForEach(availableTools) { tool in
                        Toggle(isOn: Binding(
                            get: { editAllowedTools.contains(tool.name) },
                            set: { on in
                                if on { editAllowedTools.insert(tool.name) }
                                else { editAllowedTools.remove(tool.name) }
                                saveTools(for: agent)
                            }
                        )) {
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 6) {
                                    Text(tool.displayTitle)
                                    if tool.network == true {
                                        Text("Web")
                                            .font(.caption2)
                                            .padding(.horizontal, 5).padding(.vertical, 1)
                                            .background(Theme.accent.opacity(0.15), in: Capsule())
                                    }
                                    if tool.isMCP {
                                        Text(tool.group)
                                            .font(.caption2)
                                            .padding(.horizontal, 5).padding(.vertical, 1)
                                            .background(Theme.raised, in: Capsule())
                                    }
                                }
                                if let desc = tool.description, !desc.isEmpty {
                                    Text(desc).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                                }
                            }
                        }
                    }
                }
            } header: {
                Text("Allowed Tools (\(editAllowedTools.count))")
            }

            Section("Lifecycle & Host Controls") {
                HStack {
                    if agent.status == "active" {
                        Button("Pause \(agent.name)") {
                            mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "pause") }
                        }
                    } else if agent.status == "paused" {
                        Button("Resume \(agent.name)") {
                            mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "resume") }
                        }
                        .buttonStyle(EmberPrimaryButtonStyle())
                    }
                    if !agent.is_primary {
                        Button("Retire \(agent.name)", role: .destructive) {
                            mutate { _ = try await client.transitionPersistentAgent(agent.id, action: "retire") }
                        }
                    }
                    Spacer()
                    Button("Clear Chat…", role: .destructive) { confirmingClearChat = true }
                }
                Button("Host Automations, Dreaming & Resource Policy…") { openAutomationsSettings() }
            }

            if activity.issue != nil || activity.notice != nil {
                Section { ActivityFooter(activity: activity) }
            }
        }
        .emberForm()
    }

    // MARK: - Cards

    private func goalCard(_ goal: PersistentGoal) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(goal.title).font(.headline)
                Text(goal.status.replacingOccurrences(of: "_", with: " ").capitalized)
                    .font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                    .background(statusColor(goal.status).opacity(0.16), in: Capsule())
                    .foregroundStyle(statusColor(goal.status))
                Spacer()
                if goal.status == "needs_input" {
                    Button("Respond & Resume…") {
                        steeringGoal = goal
                        steeringNote = goal.steering_note ?? ""
                    }
                    .buttonStyle(EmberPrimaryButtonStyle())
                    .controlSize(.small)
                } else {
                    Button("Steer…") {
                        steeringGoal = goal
                        steeringNote = goal.steering_note ?? ""
                    }
                    .controlSize(.small)
                }
                Button("Run Now") {
                    mutate {
                        _ = try await client.runPersistentGoal(goal.id)
                        await loadMessages(markRead: pane == .chat)
                        activity.notice = "Completed review for “\(goal.title)”."
                    }
                }
                .controlSize(.small)
                Button(goal.status == "paused" || goal.status == "needs_input" ? "Resume" : "Pause") {
                    mutate {
                        _ = try await client.updatePersistentGoal(goal.id, body: .object([
                            "status": .string(goal.status == "paused" || goal.status == "needs_input" ? "active" : "paused"),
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
                    .font(.caption).foregroundStyle(Theme.accent)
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
                    .background(Theme.raised, in: Capsule())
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
                    .background(Theme.raised, in: RoundedRectangle(cornerRadius: 6))
            }
            Text([entry.model, entry.tokens_used.map { "\($0) tok" },
                  entry.elapsed_ms.map { String(format: "%.1fs", Double($0) / 1000) },
                  formatLocalSQLiteTimestamp(entry.created_at)].compactMap { $0 }.joined(separator: " · "))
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
            .emberForm()
            HStack {
                Spacer()
                Button("Cancel") { creatingAgent = false }
                Button("Create Zot") {
                    var body: [String: JSONValue] = [
                        "name": .string(newAgentName.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "is_primary": .bool(false),
                        "role_description": .string(newAgentRole.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "instructions": .string(newAgentInstructions.trimmingCharacters(in: .whitespacesAndNewlines)),
                        "use_shared_memory": .bool(newAgentSharedMemory),
                        "allowed_tools": .array(Self.defaultWebTools.map(JSONValue.string))
                    ]
                    if !newAgentModel.isEmpty { body["model"] = .string(newAgentModel) }
                    creatingAgent = false
                    mutate {
                        let created = try await client.createPersistentAgent(.object(body))
                        selectedAgentID = created.id
                        pane = .chat
                        newAgentName = ""; newAgentRole = ""; newAgentInstructions = ""; newAgentModel = ""
                    }
                }
                .buttonStyle(EmberPrimaryButtonStyle())
                .disabled(newAgentName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(18).frame(width: 460)
        .emberModal()
    }

    private func newGoalSheet(for agent: PersistentAgent) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("New Task for \(agent.name)").font(.headline)
            Form {
                TextField("Title", text: $newGoalTitle, prompt: Text("Weekly release notes digest"))
                TextField("Instructions", text: $newGoalInstructions,
                          prompt: Text("What should this Zot work on or watch for?"), axis: .vertical).lineLimit(3...6)
                TextField("Success criteria", text: $newGoalCriteria,
                          prompt: Text("Optional definition of done"))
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
            }
            .emberForm()
            HStack {
                Spacer()
                Button("Cancel") { addingGoalFor = nil }
                Button("Add Task") {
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
                .buttonStyle(EmberPrimaryButtonStyle())
                .disabled(newGoalTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(18).frame(width: 480)
        .emberModal()
    }

    private func steerGoalSheet(for goal: PersistentGoal) -> some View {
        let awaitingInput = goal.status == "needs_input"
        return VStack(alignment: .leading, spacing: 14) {
            Text(awaitingInput ? "Respond to “\(goal.title)”" : "Steer “\(goal.title)”").font(.headline)
            Text(awaitingInput
                 ? "Your response will resume this task and trigger a fresh review right away."
                 : "Your note is persisted and applied cleanly at the next review without interrupting an active turn.")
                .font(.caption).foregroundStyle(.secondary)
            TextField(awaitingInput ? "Your response" : "Steering note", text: $steeringNote,
                      prompt: Text(awaitingInput ? "Proceed with web search enabled; focus on arXiv cs.LG" : "Focus on Apple Silicon benchmarks; skip older posts"),
                      axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(3...6)
            HStack {
                Spacer()
                Button("Cancel") { steeringGoal = nil }
                Button(awaitingInput ? "Send & Resume" : "Save Steering Note") {
                    let note = steeringNote.trimmingCharacters(in: .whitespacesAndNewlines)
                    steeringGoal = nil
                    mutate {
                        _ = try await client.steerPersistentGoal(goal.id, note: note)
                        activity.notice = awaitingInput
                            ? "Resumed “\(goal.title)” with your response."
                            : "Saved steering note for “\(goal.title)”."
                    }
                }
                .buttonStyle(EmberPrimaryButtonStyle())
                .disabled(steeringNote.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .padding(18).frame(width: 440)
        .emberModal()
    }

    // MARK: - Actions & Loading

    private func sendCurrentDraft(to agent: PersistentAgent) {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !sending else { return }
        draft = ""
        activity.issue = nil
        sending = true
        streamingText = ""
        streamingTools = []

        streamTask?.cancel()
        streamTask = Task { @MainActor in
            defer {
                sending = false
                streamingText = ""
                streamingTools = []
            }
            var sawTool = false
            do {
                for try await event in client.streamZotMessage(agentID: agent.id, content: text) {
                    if Task.isCancelled { break }
                    switch event {
                    case .userMessage(let msg):
                        if !messages.contains(where: { $0.id == msg.id }) {
                            messages.append(msg)
                        }
                    case .delta(let chunk):
                        streamingText += chunk
                    case .tool(let ev):
                        sawTool = true
                        streamingTools.append(ev)
                    case .assistantMessage(let msg):
                        if !messages.contains(where: { $0.id == msg.id }) {
                            messages.append(msg)
                        }
                    case .error(let err):
                        activity.issue = err
                    case .done:
                        break
                    }
                }
                if sawTool {
                    overview = try? await client.automationsOverview()
                }
            } catch {
                if !Task.isCancelled {
                    activity.issue = error.localizedDescription
                }
            }
        }
    }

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
            async let tools = (try? client.tools()) ?? []
            overview = try await ov
            models = await mods
            availableTools = await tools
            if selectedAgentID == nil || !(overview?.agents.contains { $0.id == selectedAgentID } ?? false) {
                selectedAgentID = activeAgents.first?.id
            }
            syncDrafts()
            await loadMessages(markRead: pane == .chat)
        } catch {
            activity.issue = error.localizedDescription
        }
    }

    private func loadMessages(markRead: Bool) async {
        guard let id = selectedAgent?.id else {
            messages = []
            return
        }
        if let fetched = try? await client.zotMessages(agentID: id, limit: 120) {
            messages = fetched
            if markRead, (overview?.unread_counts?[id] ?? 0) > 0 || fetched.contains(where: { $0.role == "assistant" && $0.read_at_ms == nil }) {
                try? await client.markZotMessagesRead(agentID: id)
                overview = try? await client.automationsOverview()
            }
        }
    }

    private func pollSilently() async {
        if let refreshed = try? await client.automationsOverview() {
            overview = refreshed
        }
        await loadMessages(markRead: pane == .chat)
    }

    private func syncDrafts() {
        guard let agent = selectedAgent else { return }
        editRole = agent.role_description
        editInstructions = agent.instructions
        editModel = agent.model ?? ""
        editSharedMemory = agent.use_shared_memory
        editAllowedTools = Set(agent.allowed_tools)
    }

    private func saveTools(for agent: PersistentAgent) {
        let sorted = editAllowedTools.sorted()
        mutate {
            _ = try await client.updatePersistentAgent(agent.id, body: .object([
                "allowed_tools": .array(sorted.map(JSONValue.string))
            ]))
        }
    }

    private func grantDefaultWebTools(for agent: PersistentAgent) {
        editAllowedTools.formUnion(Self.defaultWebTools)
        let sorted = editAllowedTools.sorted()
        mutate {
            _ = try await client.updatePersistentAgent(agent.id, body: .object([
                "allowed_tools": .array(sorted.map(JSONValue.string))
            ]))
            activity.notice = "Enabled web search & fetch for \(agent.name)."
        }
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

    private func formatLocalTimestamp(ms: Int64) -> String {
        Date(timeIntervalSince1970: Double(ms) / 1000.0)
            .formatted(date: .abbreviated, time: .shortened)
    }

    private func formatLocalSQLiteTimestamp(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let iso = trimmed.contains("T") ? trimmed : trimmed.replacingOccurrences(of: " ", with: "T") + "Z"
        if let date = ISO8601DateFormatter().date(from: iso) {
            return date.formatted(date: .abbreviated, time: .shortened)
        }
        return String(trimmed.prefix(16))
    }

    private func cadenceLabel(_ minutes: Int) -> String {
        if minutes >= 10080 && minutes % 10080 == 0 {
            let weeks = minutes / 10080
            return weeks == 1 ? "1 week" : "\(weeks) weeks"
        }
        if minutes >= 1440 && minutes % 1440 == 0 {
            let days = minutes / 1440
            return days == 1 ? "1 day" : "\(days) days"
        }
        if minutes >= 60 && minutes % 60 == 0 {
            let hours = minutes / 60
            return hours == 1 ? "1 hour" : "\(hours) hours"
        }
        return "\(minutes)m"
    }
}
