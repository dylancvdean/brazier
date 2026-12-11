import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct AgentWorkspace: View {
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool

    var body: some View {
        if let client = store.client {
            AgentWorkspaceContent(client: client, store: store, columns: $columns, showingConnections: $showingConnections)
                .id(store.info?.boot_id)
        } else {
            WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
                EmptyView()
            } content: {
                ContentUnavailableView("Agent", systemImage: "cpu", description: Text("Connect to a Brazier host to start."))
            }
        }
    }
}

private struct AgentWorkspaceContent: View {
    let client: BrazierClient
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool
    @State private var sessions: [AgentSession] = []
    @State private var selected: AgentSession?
    @State private var messages: [AgentMessage] = []
    @State private var followRevision = 0
    @State private var run: AgentRun?
    @State private var activity: [AgentRunKey: AgentRunActivity] = [:]
    @State private var childMessages: [AgentRunKey: [AgentMessage]] = [:]
    @State private var draft = ""
    @State private var worktree = false
    @State private var workspace = ""
    @State private var model = ""
    @State private var mode = "default"
    @State private var permission = "ask"
    @State private var catalog: [JSONValue] = []
    @State private var toolPreferences: AgentToolPreferences?
    @State private var enabledTools: Set<String>?
    @State private var pendingToolOverrides: [String: Bool] = [:]
    @State private var issue: String?
    @State private var notice: String?
    @State private var updating = false
    @State private var approvalInFlight = false
    @State private var confirmApply = false
    @State private var confirmDelete = false
    @State private var discardUnapplied = false
    @State private var editingTitle = false
    @State private var newTitle = ""
    @State private var chooseWorkspace = false
    @State private var chooseImages = false
    @State private var attachments: [AttachedImage] = []
    @State private var inferenceConnections: [AgentInferenceConnection] = []
    @State private var inferenceConnection = ""

    private struct AttachedImage: Identifiable {
        let id = UUID()
        let name: String
        let dataURL: String
        let count: Int
    }

    private var blocked: Bool { run?.live == true || run?.status == "interrupted" }
    private var effectiveModel: String { model.isEmpty ? store.model : model }
    private var activeActivity: AgentRunActivity? { run.flatMap { activity[$0.key] } }

    var body: some View {
        WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
            sidebar
        } content: { detail }
        .task {
            await refreshSessions()
            inferenceConnections = (try? await client.agentInferenceConnections()) ?? []
        }
        .task(id: selected?.id) { await loadSelection(selected?.id) }
        .task(id: Subscription(key: run?.key, revision: followRevision)) {
            guard let run else { return }
            await follow(run.key)
        }
        .confirmationDialog("Apply worktree changes to the source checkout?", isPresented: $confirmApply,
                            titleVisibility: .visible) {
            Button("Apply Changes") { perform(applyWorktree) }
        } message: {
            Text("The changes will be copied into the source checkout on \(store.profile.name). Review them before applying.")
        }
        .confirmationDialog("Delete this agent session?", isPresented: $confirmDelete, titleVisibility: .visible) {
            Button(discardUnapplied ? "Discard Worktree Changes and Delete" : "Delete Session", role: .destructive) {
                perform(deleteSession)
            }
        } message: {
            if discardUnapplied { Text("Unapplied changes in this task's worktree will be removed.") }
        }
        .alert("Rename Session", isPresented: $editingTitle) {
            TextField("Title", text: $newTitle)
            Button("Rename") { perform(renameSession) }
            Button("Cancel", role: .cancel) {}
        }
        .fileImporter(isPresented: $chooseWorkspace, allowedContentTypes: [.folder]) { result in
            if case .success(let url) = result { workspace = url.path }
        }
        .fileImporter(isPresented: $chooseImages, allowedContentTypes: [.png, .jpeg, .webP, .gif],
                      allowsMultipleSelection: true) { result in
            do {
                for url in try result.get() { try attach(url) }
            } catch { issue = error.localizedDescription }
        }
    }

    private struct Subscription: Equatable {
        let key: AgentRunKey?
        let revision: Int
    }

    private var detail: some View {
        VStack(spacing: 0) {
            header
                .background(Theme.bg.opacity(0.6))
            Rectangle().fill(Theme.line).frame(height: 1)
            transcript
            composer
        }
    }

    private var newSession: some View {
        Button("New Agent Session", systemImage: "square.and.pencil") { select(nil) }
            .disabled(updating)
    }

    private var sidebar: some View {
        Section {
            ForEach(sessions) { session in
                Button {
                    select(session)
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(session.title).lineLimit(1)
                        if session.last_run_status != "idle" {
                            Text(session.last_run_status.capitalized)
                                .font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.vertical, 3).contentShape(Rectangle())
                }
                .buttonStyle(.plain).disabled(updating)
                .foregroundStyle(selected?.id == session.id ? Theme.accent : Theme.text)
                .listRowBackground(selected?.id == session.id
                    ? RoundedRectangle(cornerRadius: 6).fill(Theme.accentDark).padding(.horizontal, 6) : nil)
            }
        } header: {
            HStack {
                Text("Agent Sessions")
                Spacer()
                newSession.labelStyle(.iconOnly).buttonStyle(.plain)
            }
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label(selected?.title ?? "New Agent Session", systemImage: "cpu")
                    .font(.system(size: 14, weight: .semibold)).lineLimit(1)
                if let run {
                    EmberTag(text: run.status.replacingOccurrences(of: "-", with: " ").capitalized,
                             tint: run.live ? Theme.accent : Theme.muted)
                }
                Spacer()
                if let selected {
                    Menu {
                        Button("Rename…") { newTitle = selected.title; editingTitle = true }
                        Button("Compact Context") { perform(compact) }.disabled(blocked)
                        if selected.runtime_metadata?["worktree"]?["path"]?.string != nil {
                            Button("Apply Worktree Changes…") { confirmApply = true }.disabled(blocked)
                        }
                        Button("Delete Session…", role: .destructive) { perform(inspectBeforeDelete) }.disabled(blocked)
                    } label: { Image(systemName: "ellipsis.circle") }
                    .menuStyle(.borderlessButton).fixedSize().disabled(updating)
                }
                if run?.status == "interrupted", run?.canResume == true {
                    Button("Resume") { perform(resume) }.disabled(updating)
                }
                if blocked {
                    Button(run?.live == true ? "Stop" : "Discard Run") { perform(cancel) }
                        .disabled(updating)
                }
            }
            if let selected {
                Text([selected.model, selected.runtime_id.capitalized, selected.permission_mode,
                      selected.workspace_path].compactMap { $0 }.joined(separator: "  •  "))
                    .font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.muted).textSelection(.enabled)
            } else {
                HStack {
                    Picker("Model", selection: $model) {
                        Text(store.model.isEmpty ? "Select a model" : store.model).tag("")
                        ForEach(store.models.filter { $0.id != store.model }) { Text($0.id).tag($0.id) }
                    }
                    Picker("Mode", selection: $mode) {
                        Text("Default").tag("default")
                        Text("Simple").tag("simple")
                        Text("Powerful").tag("powerful")
                    }
                    .fixedSize()
                }
                ViewThatFits(in: .horizontal) {
                    HStack {
                        workspacePath.frame(minWidth: 230)
                        workspaceActions
                    }
                    VStack(alignment: .leading) {
                        workspacePath
                        workspaceActions
                    }
                }
            }
            HStack {
                Picker("Permissions", selection: $permission) {
                    Text("Ask before actions").tag("ask")
                    Text("Approve for me").tag("approve-for-me")
                    Text("Sandbox only").tag("sandbox-only")
                }
                .fixedSize().disabled(blocked || updating)
                .onChange(of: permission) { _, value in
                    guard let selected, selected.permission_mode != value else { return }
                    perform {
                        do { self.selected = try await client.updateAgentSession(selected.id,
                                  settings: .object(["permission_mode": .string(value)])) }
                        catch { permission = selected.permission_mode; throw error }
                    }
                }
                Button("Tools…") { perform(loadTools) }
                    .popover(isPresented: $showTools) { toolsPopover }
                    .disabled(updating)
                Spacer()
                if let run {
                    Text(activity.contains(where: { $0.value.approval != nil }) && run.live
                         ? "Awaiting Approval" : run.status.replacingOccurrences(of: "-", with: " ").capitalized)
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            if !inferenceConnections.isEmpty {
                Picker("Inference", selection: $inferenceConnection) {
                    Text("Use session model host").tag("")
                    ForEach(inferenceConnections) { Text($0.label).tag($0.id) }
                }.disabled(blocked || updating)
                Text("Tools and approvals stay on \(store.profile.name).").font(.caption).foregroundStyle(.secondary)
            }
        }
        .padding(14)
    }

    private var workspacePath: some View {
        TextField("Workspace path on \(store.profile.name) (optional)", text: $workspace)
            .help("Workspace path on \(store.profile.name) (optional)")
    }

    private var workspaceActions: some View {
        HStack {
            if store.profile.id == ConnectionProfile.local.id {
                Button("Choose…") { chooseWorkspace = true }
            }
            Toggle("Git worktree", isOn: $worktree).disabled(workspace.isEmpty)
        }
        .fixedSize()
    }

    @State private var showTools = false

    private var toolRuntime: String {
        selected?.runtime_id ?? (mode == "default" ? toolPreferences?.default_runtime_id ?? "simple" : mode)
    }

    private var effectiveEnabledTools: Set<String> {
        let defaults = enabledTools ?? toolPreferences?.defaultTools(in: catalog, runtime: toolRuntime) ?? []
        return AgentToolPreferences.applyingOverrides(pendingToolOverrides, to: defaults, offered: availableTools)
    }

    private var availableTools: [JSONValue] {
        let existing = Set(selected?.enabled_tools ?? [])
        return catalog.filter { AgentToolPreferences.isAvailable($0, runtime: toolRuntime, existing: existing) }
    }

    private var toolsPopover: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Tools on \(store.profile.name)").font(.headline)
            Text("Tool execution is governed by this host's policy.").font(.caption).foregroundStyle(.secondary)
            List {
                ForEach(availableTools.compactMap { entry in
                    entry["name"]?.string.map { name in (name, entry) }
                }, id: \.0) { name, entry in
                    Toggle(isOn: Binding(get: { effectiveEnabledTools.contains(name) }, set: { enabled in
                        var next = effectiveEnabledTools
                        if enabled { next.insert(name) } else { next.remove(name) }
                        if let selected {
                            perform {
                                self.selected = try await client.updateAgentSession(selected.id,
                                    settings: .object(["enabled_tools": .array(next.sorted().map(JSONValue.string))]))
                                enabledTools = next
                                pendingToolOverrides = [:]
                            }
                        } else { pendingToolOverrides[name] = enabled }
                    })) {
                        VStack(alignment: .leading) {
                            Text(name)
                            if let description = entry["description"]?.string {
                                Text(description).font(.caption).foregroundStyle(.secondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                    }
                    .disabled(blocked || updating)
                }
            }
            .scrollContentBackground(.hidden)
        }
        .padding(12).frame(width: 370, height: 340)
        .emberPopover()
    }

    private var transcript: some View {
        ScrollViewReader { scroll in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 18) {
                    if messages.isEmpty && run == nil {
                        ContentUnavailableView("What should the agent work on?", systemImage: "sparkles",
                                               description: Text("Choose a model and enter a task. The agent runs on \(store.profile.name)."))
                            .frame(minHeight: 230)
                    }
                    ForEach(messages) { message in
                        if message.role != "system" {
                            messageRow(message)
                        }
                    }
                    if let run, let state = activity[run.key] {
                        activityRows(state)
                        ForEach(state.children, id: \.self) { child in
                            if let childState = activity[child] {
                                DisclosureGroup("Subagent · \(child.run.prefix(8))") {
                                    ForEach(childMessages[child] ?? []) { message in
                                        if message.role != "system" { messageRow(message) }
                                    }
                                    activityRows(childState)
                                }
                            }
                        }
                    }
                    if let error = run?.error { Label(error, systemImage: "exclamationmark.circle").foregroundStyle(.red) }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .frame(maxWidth: 820)
                .padding(.horizontal, 24).padding(.vertical, 20)
                .frame(maxWidth: .infinity)
            }
            .onChange(of: messages.count) { scroll.scrollTo("bottom", anchor: .bottom) }
            .onChange(of: activeActivity?.cursor) {
                if run?.live == true { scroll.scrollTo("bottom", anchor: .bottom) }
            }
        }
    }

    @ViewBuilder
    private func messageRow(_ message: AgentMessage) -> some View {
        let payload = message.payload
        let content = payload["text"]?.text ?? payload["content"]?.text ?? payload["output"]?.text ?? ""
        if !content.isEmpty || payload["reasoning"]?.string != nil {
            HStack(alignment: .top, spacing: 12) {
                ChatAvatar(user: message.role == "user", symbol: "cpu")
                VStack(alignment: .leading, spacing: 7) {
                    Text(message.role == "user" ? "You" : message.role == "assistant" ? "Agent" : message.role.capitalized)
                        .font(.system(size: 13, weight: .semibold)).frame(minHeight: 26)
                    if let reasoning = payload["reasoning"]?.string, !reasoning.isEmpty {
                        DisclosureGroup("Reasoning") { Text(reasoning).foregroundStyle(Theme.soft).textSelection(.enabled) }
                            .font(.system(size: 12)).padding(.horizontal, 10).padding(.vertical, 7).emberCard(9)
                    }
                    if message.role == "assistant" { MessageContentView(text: content) }
                    else { Text(content).font(.system(size: 14)).textSelection(.enabled) }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder
    private func activityRows(_ state: AgentRunActivity) -> some View {
        if let progress = state.progress {
            Label(progress, systemImage: "hourglass").font(.caption).foregroundStyle(.secondary)
        }
        if !state.tools.isEmpty {
            DisclosureGroup {
                ForEach(state.tools, id: \.sequence) { event in
                    VStack(alignment: .leading, spacing: 3) {
                        Text([event.payload["tool"]?.string, event.type].compactMap { $0 }
                             .joined(separator: " · ")).font(.caption.bold())
                        if let value = ["output", "chunk", "error", "reason", "summary", "prompt"]
                            .compactMap({ event.payload[$0]?.string }).first, !value.isEmpty {
                            Text(value).font(.caption.monospaced()).textSelection(.enabled)
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 2)
                }
            } label: {
                Label("Run activity · \(state.tools.count) events", systemImage: "wrench.adjustable")
                    .font(.system(size: 12, weight: .medium)).foregroundStyle(Theme.soft)
            }
            .padding(.horizontal, 10).padding(.vertical, 7).emberCard(9)
        }
        if !state.reasoning.isEmpty {
            DisclosureGroup("Reasoning") { Text(state.reasoning).foregroundStyle(Theme.soft).textSelection(.enabled) }
                .font(.system(size: 12)).padding(.horizontal, 10).padding(.vertical, 7).emberCard(9)
        }
        if !state.text.isEmpty { MessageContentView(text: state.text) }
        if let approval = state.approval, state.outcome == nil {
            approvalCard(approval, run: state.key)
        }
    }

    private func approvalCard(_ approval: RunApproval, run key: AgentRunKey) -> some View {
        EmberNotice {
            Label("Approval Required", systemImage: "exclamationmark.shield").font(.headline).foregroundStyle(.orange)
            Text(approval.summary).textSelection(.enabled)
            Text(executionHostLabel(approval.location)).font(.caption).textSelection(.enabled)
            if let environment = approval.details["environment"]?.string,
               let risk = approval.details["risk"]?.string {
                Text("Environment: \(environment)  ·  Risk: \(risk)").font(.caption)
            }
            if let note = approval.details["sandbox"]?["backend"]?.string {
                Text("Isolation backend: \(note)").font(.caption)
            }
            if let command = approval.details["elevation"]?["proposed_command"]?.string {
                Text(command).font(.caption.monospaced()).textSelection(.enabled)
            }
            HStack {
                Button("Deny") { decide(key, approval: approval, approve: false) }
                Spacer()
                if approval.allowsSession {
                    Button("Allow for Session") { decide(key, approval: approval, approve: true, forSession: true) }
                }
                Button("Allow Once") { decide(key, approval: approval, approve: true) }
                    .buttonStyle(EmberPrimaryButtonStyle())
            }.disabled(approvalInFlight || !blocked)
        }
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 7) {
            if let issue { Label(issue, systemImage: "exclamationmark.triangle").font(.caption).foregroundStyle(.red) }
            if let notice { Text(notice).font(.caption).foregroundStyle(.secondary) }
            if !attachments.isEmpty {
                HStack {
                    ForEach(attachments) { item in
                        Button("\(item.name) ×") { attachments.removeAll { $0.id == item.id } }
                            .font(.caption).lineLimit(1)
                    }
                }
            }
            HStack(alignment: .bottom) {
                TextField("Describe a task…", text: $draft, axis: .vertical)
                    .textFieldStyle(.plain).font(.system(size: 14))
                    .lineLimit(2...7)
                Button { chooseImages = true } label: { Image(systemName: "paperclip") }
                    .buttonStyle(EmberIconButtonStyle())
                    .help("Attach an image").disabled(updating || blocked)
                Button { perform(send) } label: { Label("Run", systemImage: "arrow.up") }
                    .buttonStyle(EmberPrimaryButtonStyle())
                    .keyboardShortcut(.return, modifiers: [.command])
                    .disabled(blocked || updating || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ||
                              (selected == nil && effectiveModel.isEmpty))
            }
        }
        .emberComposer()
        .frame(maxWidth: 820)
        .padding(.horizontal, 22).padding(.top, 6).padding(.bottom, 16)
    }

    private func refreshSessions() async {
        do { sessions = try await client.agentSessions() }
        catch { if !Task.isCancelled { issue = error.localizedDescription } }
    }

    private func select(_ session: AgentSession?) {
        if selected?.id == session?.id, session != nil { return }
        messages = []
        run = nil
        activity = [:]
        childMessages = [:]
        selected = session
        draft = ""
        attachments = []
        notice = nil
        issue = nil
        permission = session?.permission_mode ?? "ask"
        enabledTools = session?.enabled_tools.map(Set.init)
        pendingToolOverrides = [:]
    }

    private func loadSelection(_ id: String?) async {
        guard let id else { return }
        do {
            async let transcript = client.agentMessages(id)
            async let history = client.agentRuns(id)
            let result = try await (transcript, history)
            guard !Task.isCancelled, selected?.id == id else { return }
            messages = result.0
            if run == nil { run = result.1.first }
        } catch { if !Task.isCancelled, selected?.id == id { issue = error.localizedDescription } }
    }

    private func follow(_ key: AgentRunKey) async {
        var failures = 0
        while !Task.isCancelled, selected?.id == key.session {
            do {
                try await consume(key, asChild: false)
                guard !Task.isCancelled, run?.key == key else { return }
                let latest = try await client.agentRun(key)
                guard !Task.isCancelled, run?.key == key else { return }
                run = latest
                if !latest.live {
                    await refreshSessions()
                    return
                }
                failures = 0
            } catch {
                if Task.isCancelled || run?.key != key { return }
                failures += 1
                issue = "Run stream reconnecting: \(error.localizedDescription)"
            }
            do { try await Task.sleep(for: .seconds(min(8, 1 + failures))) } catch { return }
        }
    }

    private func consume(_ key: AgentRunKey, asChild: Bool) async throws {
        try await withThrowingTaskGroup(of: Void.self) { children in
            var following: Set<AgentRunKey> = []
            for child in activity[key]?.children ?? [] {
                following.insert(child)
                children.addTask { try await followChild(child, parent: key) }
            }
            let cursor = activity[key]?.cursor ?? 0
            for try await frame in client.agentEventFrames(key, after: cursor) {
                try Task.checkCancellation()
                let event = try JSONDecoder().decode(AgentRunEvent.self, from: Data(frame.utf8))
                var state = activity[key] ?? AgentRunActivity(key: key)
                guard state.apply(event) else { continue }
                if ["message-committed", "compacted", "run-completed", "run-failed",
                              "run-interrupted", "run-cancelled"].contains(event.type) {
                    let transcript = try await client.agentMessages(key.session)
                    try Task.checkCancellation()
                    if asChild { childMessages[key] = transcript }
                    else {
                        guard run?.key == key else { return }
                        messages = transcript
                    }
                }
                activity[key] = state
                if issue?.hasPrefix("Run stream reconnecting:") == true { issue = nil }
                for child in state.children where following.insert(child).inserted {
                    children.addTask { try await followChild(child, parent: key) }
                }
            }
            children.cancelAll()
        }
    }

    private func followChild(_ child: AgentRunKey, parent: AgentRunKey) async throws {
        while !Task.isCancelled, run?.key == parent {
            do {
                try await consume(child, asChild: true)
                if try await !client.agentRun(child).live { return }
            } catch { if Task.isCancelled { return } }
            try await Task.sleep(for: .seconds(2))
        }
    }

    private func perform(_ operation: @escaping @MainActor () async throws -> Void) {
        guard !updating else { return }
        updating = true
        issue = nil
        Task {
            defer { updating = false }
            do { try await operation() }
            catch { issue = error.localizedDescription }
        }
    }

    private func send() async throws {
        let prompt = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !prompt.isEmpty, !blocked else { return }
        var session: AgentSession
        if let selected { session = selected }
        else {
            var settings: [String: JSONValue] = [
                "title": .string(String(prompt.prefix(70))), "model": .string(effectiveModel),
                "permission_mode": .string(permission)
            ]
            if mode != "default" || !pendingToolOverrides.isEmpty { settings["runtime_id"] = .string(toolRuntime) }
            if !workspace.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                settings["workspace_path"] = .string(workspace.trimmingCharacters(in: .whitespacesAndNewlines))
                settings["confine_to_worktree"] = .bool(worktree)
            }
            if !pendingToolOverrides.isEmpty, toolPreferences?.power_tools != nil {
                settings["enabled_tools"] = .array(effectiveEnabledTools.sorted().map(JSONValue.string))
            }
            session = try await client.createAgentSession(.object(settings))
            if settings["enabled_tools"] != nil {
                pendingToolOverrides = [:]
            }
            selected = session
            enabledTools = session.enabled_tools.map(Set.init)
            sessions.insert(session, at: 0)
        }
        if !pendingToolOverrides.isEmpty {
            guard let hostTools = session.enabled_tools else {
                throw BrazierError.response("The host did not report the session’s enabled tools.")
            }
            let tools = effectiveEnabledTools
            if tools != Set(hostTools) {
                session = try await client.updateAgentSession(session.id,
                    settings: .object(["enabled_tools": .array(tools.sorted().map(JSONValue.string))]))
                selected = session
                enabledTools = session.enabled_tools.map(Set.init)
                if let index = sessions.firstIndex(where: { $0.id == session.id }) { sessions[index] = session }
            }
            pendingToolOverrides = [:]
        }
        let key = AgentRunKey(session: session.id, run: UUID().uuidString)
        do {
            run = try await client.startAgentRun(key, prompt: prompt, images: attachments.map(\.dataURL),
                                                inferenceConnection: inferenceConnection.isEmpty ? nil : inferenceConnection)
        }
        catch {
            guard let recovered = try? await client.agentRun(key) else { throw error }
            run = recovered
        }
        draft = ""
        attachments = []
    }

    private func cancel() async throws {
        if let run { self.run = try await client.cancelAgentRun(run.key) }
    }

    private func resume() async throws {
        if let run {
            self.run = try await client.resumeAgentRun(run.key)
            followRevision += 1
        }
    }

    private func compact() async throws {
        if let selected {
            run = try await client.compactAgentSession(selected.id,
                inferenceConnection: inferenceConnection.isEmpty ? nil : inferenceConnection)
        }
    }

    private func decide(_ key: AgentRunKey, approval: RunApproval, approve: Bool, forSession: Bool = false) {
        guard !approvalInFlight, activity[key]?.approval?.id == approval.id else { return }
        approvalInFlight = true
        issue = nil
        Task {
            defer { approvalInFlight = false }
            do { try await client.decideAgentApproval(key, approval: approval, approve: approve, forSession: forSession) }
            catch { issue = error.localizedDescription }
        }
    }

    private func applyWorktree() async throws {
        guard let selected else { return }
        let applied = try await client.applyAgentWorktree(selected.id)
        notice = applied["already_up_to_date"] == .bool(true) ? "The source checkout is already up to date."
            : "Applied \(applied["changed_paths"]?.elements.count ?? 0) changes to the source checkout."
    }

    private func renameSession() async throws {
        guard let selected, !newTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        self.selected = try await client.updateAgentSession(selected.id, settings: .object(["title": .string(newTitle)]))
        await refreshSessions()
    }

    private func deleteSession() async throws {
        guard let selected else { return }
        try await client.deleteAgentSession(selected.id, discardUnapplied: discardUnapplied)
        select(nil)
        await refreshSessions()
    }

    private func inspectBeforeDelete() async throws {
        guard let selected else { return }
        let status = try await client.agentWorktree(selected.id)
        discardUnapplied = status["worktree"]?["has_discardable_changes"] == .bool(true)
        confirmDelete = true
    }

    private func loadTools() async throws {
        async let definitions = client.agentToolCatalog()
        async let preferences = client.agentToolPreferences()
        let (result, settings) = try await (definitions, preferences)
        catalog = result["data"]?.elements ?? result["tools"]?.elements ?? result.elements
        toolPreferences = settings
        showTools = true
    }

    private func attach(_ url: URL) throws {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let values = try url.resourceValues(forKeys: [.fileSizeKey, .contentTypeKey])
        guard let mime = values.contentType?.preferredMIMEType,
              ["image/png", "image/jpeg", "image/webp", "image/gif"].contains(mime),
              let size = values.fileSize, attachments.count < 8,
              size + attachments.reduce(0, { $0 + $1.count }) <= 14 * 1_024 * 1_024 else {
            throw BrazierError.response("Attach up to eight PNG, JPEG, WebP or GIF images (14 MiB total).")
        }
        let data = try Data(contentsOf: url)
        attachments.append(AttachedImage(name: url.lastPathComponent,
                                         dataURL: "data:\(mime);base64,\(data.base64EncodedString())", count: data.count))
    }
}

func executionHostLabel(_ location: JSONValue) -> String {
    let host = location["daemon_display_name"]?.string ?? "Daemon"
    let platform = [location["platform"]?.string, location["arch"]?.string].compactMap { $0 }.joined(separator: " ")
    let id = location["daemon_instance_id"]?.string ?? ""
    return [host, platform, id].filter { !$0.isEmpty }.joined(separator: " · ")
}
