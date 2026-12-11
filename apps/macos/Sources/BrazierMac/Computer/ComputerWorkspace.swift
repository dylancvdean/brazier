import AppKit
import BrazierKit
import SwiftUI

struct ComputerWorkspace: View {
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool

    var body: some View {
        if let client = store.client {
            ComputerWorkspaceContent(store: store, client: client, columns: $columns, showingConnections: $showingConnections)
                .id(store.info?.boot_id)
        } else {
            WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
                EmptyView()
            } content: {
                ContentUnavailableView("Computer", systemImage: "desktopcomputer",
                                       description: Text("Connect to a Brazier host to start."))
            }
        }
    }
}

private struct ComputerWorkspaceContent: View {
    let store: AppStore
    let client: BrazierClient
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool
    @State private var sessions: [ComputerSession] = []
    @State private var selected: ComputerSession?
    @State private var target = ComputerTarget.browser
    @State private var model = ""
    @State private var steps: [ComputerStep] = []
    @State private var permissions: ComputerPermissions?
    @State private var preview: NSImage?
    @State private var draft = ""
    @State private var issue: String?
    @State private var thinking = ""
    @State private var pause: ComputerPause?
    @State private var turn: Task<Void, Never>?
    @State private var screenshotLimit = 3
    @State private var consent: (() -> Void)?
    @State private var showConsent = false
    @State private var showDelete = false
    @State private var operationID: UUID?
    @State private var hasDesktopLease = false
    @State private var browserAddress = ""
    @State private var manualApproval: String?
    @State private var questionBeforeManualApproval: ComputerPause?
    @State private var stoppedSessions: Set<String> = []
    @State private var stopping = false

    private var activeTarget: ComputerTarget { selected?.target ?? target }
    private var visionModels: [Model] { store.models.filter { $0.capabilities?.input_modalities?.contains("image") != false } }
    private var defaultVisionModel: String {
        visionModels.first(where: { $0.id == store.model })?.id ?? visionModels.first?.id ?? ""
    }
    private var effectiveModel: String { selected?.model_id ?? (model.isEmpty ? defaultVisionModel : model) }
    private var busy: Bool { operationID != nil || stopping }
    private var canInteractWithBrowser: Bool {
        guard let selected, selected.target == .browser else { return false }
        return ComputerPause.allowsBrowserInteraction(pause, busy: busy, stopped: stoppedSessions.contains(selected.id))
    }
    private var desktopReady: Bool {
        client.hasLocalControl && permissions?.screen_capture == "granted" && permissions?.input_injection == "granted"
    }

    var body: some View {
        WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
            sidebar
        } content: { detail }
        .task { await reload() }
        .task(id: selected?.id) { await loadHistory(selected?.id) }
        .task(id: PreviewIdentity(session: selected?.id, idle: !busy)) { await livePreview() }
        .onDisappear { interrupt() }
        .onReceive(store.workspaceWillClose) { interrupt() }
        .confirmationDialog("Allow this session to control this Mac?", isPresented: $showConsent,
                            titleVisibility: .visible) {
            Button("Allow Desktop Control") { consent?(); consent = nil }
            Button("Cancel", role: .cancel) { consent = nil }
        } message: {
            Text("The model can see your display and request mouse and keyboard actions. The orange safety indicator stays visible until control is released. Press Esc anywhere to stop.")
        }
        .confirmationDialog("Delete this Computer session?", isPresented: $showDelete, titleVisibility: .visible) {
            Button("Delete Session", role: .destructive) { launch { try await delete() } }
        }
    }

    private struct PreviewIdentity: Equatable {
        let session: String?
        let idle: Bool
    }

    private var detail: some View {
        VStack(spacing: 0) {
            header
                .background(Theme.bg.opacity(0.6))
            Rectangle().fill(Theme.line).frame(height: 1)
            if activeTarget == .desktop && !desktopReady { permissionBanner.padding([.horizontal, .top], 14) }
            viewport
                .padding(.horizontal, 14).padding(.top, 12)
            history
            composer
        }
    }

    private var newSession: some View {
        Button("New Computer Session", systemImage: "square.and.pencil") { select(nil) }
            .disabled(busy)
    }

    private var sidebar: some View {
        Section {
            ForEach(sessions) { session in
                Button { select(session) } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(session.title).lineLimit(1)
                        Label(session.target == .browser ? "Browser" : "Desktop",
                              systemImage: session.target == .browser ? "globe" : "desktopcomputer")
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.vertical, 3).contentShape(Rectangle())
                }.buttonStyle(.plain).disabled(busy)
                    .foregroundStyle(selected?.id == session.id ? Theme.accent : Theme.text)
                    .listRowBackground(selected?.id == session.id
                        ? RoundedRectangle(cornerRadius: 6).fill(Theme.accentDark).padding(.horizontal, 6) : nil)
            }
        } header: {
            HStack {
                Text("Computer Sessions")
                Spacer()
                newSession.labelStyle(.iconOnly).buttonStyle(.plain)
            }
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label(selected?.title ?? "New Computer Session", systemImage: "desktopcomputer")
                    .font(.system(size: 14, weight: .semibold)).lineLimit(1)
                if busy { EmberTag(text: "Running", tint: Theme.accent) }
                Spacer()
                if busy || pause != nil { Button("Stop", role: .destructive) { stop() } }
                if selected != nil {
                    Menu {
                        Button("Delete Session…", role: .destructive) { showDelete = true }
                    } label: { Image(systemName: "ellipsis.circle") }
                        .menuStyle(.borderlessButton).fixedSize().disabled(busy)
                }
            }
            HStack {
                if selected == nil {
                    Picker("Target", selection: $target) {
                        Text("Browser").tag(ComputerTarget.browser)
                        if client.hasLocalControl { Text("This Mac").tag(ComputerTarget.desktop) }
                    }.fixedSize()
                    Picker("Model", selection: $model) {
                        Text(defaultVisionModel.isEmpty ? "Select a vision model" : defaultVisionModel).tag("")
                        ForEach(visionModels.filter { $0.id != defaultVisionModel }) { Text($0.id).tag($0.id) }
                    }
                } else {
                    Text([effectiveModel, activeTarget == .browser ? "Browser" : "Desktop", store.profile.name]
                        .joined(separator: "  •  ")).font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.muted)
                }
                Spacer()
                if activeTarget == .desktop, client.hasLocalControl {
                    Button("Revoke Desktop Access") { revoke() }
                        .help("Stop all desktop control on this daemon")
                }
            }
        }.padding(12)
    }

    private var permissionBanner: some View {
        EmberNotice {
            Label("Desktop permissions", systemImage: "lock.shield").font(.headline).foregroundStyle(.orange)
            if client.hasLocalControl {
                Text("Screen Recording: \(permissions?.screen_capture ?? "checking")  ·  Accessibility: \(permissions?.input_injection ?? "checking")")
                    .font(.caption)
                if let detail = permissions?.detail { Text(detail).font(.caption).foregroundStyle(.secondary) }
                HStack {
                    Button("Request Access") { launch { permissions = try await client.requestComputerPermissions() } }
                    Button("System Settings…") {
                        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture") {
                            NSWorkspace.shared.open(url)
                        }
                    }
                    Button("Check Again") { launch { permissions = try await client.computerPermissions() } }
                }.disabled(busy)
            } else {
                Text("Desktop control must be authorized on the daemon host. Remote profiles can start browser sessions.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private var viewport: some View {
        VStack(spacing: 5) {
            if activeTarget == .browser, selected != nil {
                HStack(spacing: 8) {
                    Image(systemName: "globe").foregroundStyle(Theme.muted)
                    TextField("https://", text: $browserAddress).textFieldStyle(.plain)
                        .font(.system(size: 12, design: .monospaced)).onSubmit(navigate)
                    Button(action: navigate) { Image(systemName: "arrow.right") }
                        .buttonStyle(EmberIconButtonStyle(size: 22))
                }
                .padding(.horizontal, 10).padding(.vertical, 5)
                .background(Theme.raised)
                .disabled(!canInteractWithBrowser)
            }
            if let preview {
                GeometryReader { proxy in
                    let width = min(proxy.size.width, proxy.size.height * preview.size.width / max(1, preview.size.height))
                    let height = width * preview.size.height / max(1, preview.size.width)
                    Image(nsImage: preview)
                        .resizable().frame(width: width, height: height)
                        .accessibilityLabel("Computer viewport")
                        .gesture(SpatialTapGesture().onEnded { tap in
                            guard canInteractWithBrowser, let selected, width > 0, height > 0 else { return }
                            manual(selected, action: .object([
                                "type": .string("left_click"), "x": .number(tap.location.x / width * 1000),
                                "y": .number(tap.location.y / height * 1000)
                            ]))
                        })
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            } else {
                VStack(spacing: 7) {
                    Image(systemName: activeTarget == .browser ? "globe" : "desktopcomputer")
                        .font(.system(size: 22)).foregroundStyle(Theme.accent)
                        .frame(width: 50, height: 50)
                        .emberCard(12, fill: Theme.accentDark, stroke: Theme.accent.opacity(0.3))
                    Text(activeTarget == .browser ? "Isolated browser on \(store.profile.name)" : "Desktop on \(store.profile.name)")
                        .font(.headline)
                    Text(selected == nil ? "Send a request to start a session." : "Waiting for a screenshot.")
                        .font(.caption)
                }.foregroundStyle(.secondary).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .frame(minHeight: 155, idealHeight: 240, maxHeight: 330)
        .background(Theme.panel)
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.line))
    }

    private var history: some View {
        ScrollViewReader { scroll in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 8) {
                    ForEach(steps) { step in
                        VStack(alignment: .leading, spacing: 3) {
                            HStack(spacing: 6) {
                                Circle().fill(step.role == "user" ? Theme.soft : Theme.accent).frame(width: 5, height: 5)
                                Text(step.role == "user" ? "You" : (step.action?["type"]?.string ?? step.role).capitalized)
                                    .font(.system(size: 11, weight: .semibold, design: step.role == "user" ? .default : .monospaced))
                                    .foregroundStyle(step.role == "user" ? Theme.text : Theme.accent)
                            }
                            if let text = step.result?.message ?? (step.content.isEmpty ? nil : step.content) {
                                Text(text).textSelection(.enabled)
                            }
                            if let thought = step.thought, !thought.isEmpty {
                                DisclosureGroup("Reasoning") { Text(thought).textSelection(.enabled) }
                            }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                    }
                    if busy && !thinking.isEmpty {
                        DisclosureGroup("Model activity") { Text(thinking).textSelection(.enabled) }
                    }
                    Color.clear.frame(height: 1).id("bottom")
                }.padding(.horizontal, 18).padding(.vertical, 12)
            }.onChange(of: steps.count) { scroll.scrollTo("bottom", anchor: .bottom) }
        }.frame(minHeight: 90)
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 7) {
            if let issue { Label(issue, systemImage: "exclamationmark.triangle").font(.caption).foregroundStyle(.red) }
            if case .question(let question) = pause {
                Label(question, systemImage: "questionmark.bubble").padding(.vertical, 3)
            }
            if case .approval(let pending, let action) = pause {
                approvalCard(pending, action: action)
            }
            HStack {
                TextField("What should the computer do?", text: $draft, axis: .vertical)
                    .textFieldStyle(.plain).font(.system(size: 14)).lineLimit(2...5)
                Button { send() } label: { Label("Run", systemImage: "arrow.up") }
                    .buttonStyle(EmberPrimaryButtonStyle()).keyboardShortcut(.return, modifiers: [.command])
                    .disabled(!canSend)
            }
        }
        .emberComposer()
        .padding(.horizontal, 14).padding(.top, 4).padding(.bottom, 14)
    }

    private var canSend: Bool {
        if case .approval = pause { return false }
        return !busy && !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            !effectiveModel.isEmpty && (activeTarget == .browser || desktopReady)
    }

    private func approvalCard(_ pending: ComputerResult, action: JSONValue?) -> some View {
        EmberNotice {
            Label("Approval Required", systemImage: "exclamationmark.shield").font(.headline).foregroundStyle(.orange)
            Text(pending.message ?? "The model requested a computer action.")
            if let action, let data = try? JSONEncoder().encode(action) {
                Text(String(decoding: data, as: UTF8.self)).font(.caption.monospaced()).textSelection(.enabled)
            }
            if let location = pending.execution_location {
                Text(executionHostLabel(location)).font(.caption).textSelection(.enabled)
            }
            HStack {
                Button("Deny") { decide(pending, approve: false) }
                Spacer()
                Button("Allow Once") { decide(pending, approve: true) }
                    .buttonStyle(EmberPrimaryButtonStyle())
                    .disabled(activeTarget == .desktop && !desktopReady)
            }.disabled(busy || pending.execution_location == nil)
        }
    }

    private func reload() async {
        do { sessions = try await client.computerSessions() }
        catch { if !Task.isCancelled { issue = error.localizedDescription } }
        if client.hasLocalControl { permissions = try? await client.computerPermissions() }
        screenshotLimit = (try? await client.computerHistoryLimit()) ?? 3
    }

    private func loadHistory(_ id: String?) async {
        guard let id, !busy else { return }
        do {
            try await sync(id)
            guard !Task.isCancelled, selected?.id == id, !busy else { return }
            pause = ComputerPause.restore(from: steps)
        } catch { if !Task.isCancelled, selected?.id == id { issue = error.localizedDescription } }
    }

    private func sync(_ id: String) async throws {
        let history = try await client.computerSteps(id)
        try Task.checkCancellation()
        guard selected?.id == id else { throw CancellationError() }
        steps = history
        if let image = history.reversed().lazy.compactMap({ $0.result?.screenshot }).first {
            preview = NSImage(data: image)
        }
        if let url = history.reversed().lazy.compactMap({ $0.result?.url }).first {
            browserAddress = url
        }
    }

    private func livePreview() async {
        guard !busy, let selected, selected.target == .browser else { return }
        do {
            for try await frame in client.computerViewport(selected.id) {
                try Task.checkCancellation()
                guard self.selected?.id == selected.id, !busy else { return }
                if let data = Data(base64Encoded: frame), let image = NSImage(data: data) { preview = image }
            }
        } catch {}
    }

    private func select(_ session: ComputerSession?) {
        selected = session
        steps = []
        preview = nil
        pause = nil
        manualApproval = nil
        questionBeforeManualApproval = nil
        issue = nil
        draft = ""
        browserAddress = ""
    }

    private func launch(_ work: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        let id = UUID()
        operationID = id
        thinking = ""
        issue = nil
        turn = Task {
            do { try await work() }
            catch { if !Task.isCancelled, operationID == id { issue = error.localizedDescription } }
            if hasDesktopLease {
                await DesktopAuthority.shared.end()
                hasDesktopLease = false
            }
            if operationID == id {
                turn = nil
                operationID = nil
            }
        }
    }

    private func withConsent(for target: ComputerTarget, action: @escaping () -> Void) {
        if target == .desktop {
            consent = action
            showConsent = true
        } else { action() }
    }

    private func send() {
        guard canSend else { return }
        let prompt = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        let target = activeTarget
        withConsent(for: target) {
            launch {
                let session: ComputerSession
                if let selected { session = selected }
                else {
                    session = try await client.createComputerSession(title: String(prompt.prefix(65)),
                                                                     target: target, model: effectiveModel)
                    try Task.checkCancellation()
                    selected = session
                    sessions.insert(session, at: 0)
                }
                try await acquireAuthority(session)
                try await client.appendComputerStep(session.id, role: "user", content: prompt)
                try Task.checkCancellation()
                stoppedSessions.remove(session.id)
                draft = ""
                pause = nil
                let initial = try await client.computerScreenshot(session.id)
                guard initial.status == "ok" else {
                    throw BrazierError.response(initial.message ?? "Could not capture the computer viewport.")
                }
                try await modelLoop(session)
            }
        }
    }

    private func acquireAuthority(_ session: ComputerSession) async throws {
        try Task.checkCancellation()
        guard session.target == .desktop else { return }
        try await DesktopAuthority.shared.begin(client: client, session: session.id) {
            turn?.cancel()
            pause = nil
            issue = "Desktop control stopped."
        }
        hasDesktopLease = true
    }

    private func modelLoop(_ session: ComputerSession) async throws {
        let chosen = session.model_id ?? effectiveModel
        let useFara = chosen.lowercased().contains("fara")
        let useTools = !useFara && store.models.first { $0.id == chosen }?.capabilities?.tools != false
        var sessionMemories = session.memories
        var repairCount = 0
        var repairMessage: JSONValue?
        var lastAction: JSONValue?
        var lastScreenChanged: Bool?
        var unchangedRepeatCount = 0

        for _ in 0..<24 {
            try Task.checkCancellation()
            try await sync(session.id)
            for step in steps {
                if step.action?["type"]?.string == "memorize",
                   step.result?.status == "ok",
                   let fact = step.action?["fact"]?.string?.trimmingCharacters(in: .whitespacesAndNewlines),
                   !fact.isEmpty,
                   !sessionMemories.contains(fact) {
                    sessionMemories.append(fact)
                }
            }
            let instructions = ComputerModel.instructions(target: session.target, memories: sessionMemories,
                                                          fara: useFara, useTools: useTools)
            let loopWarning: String? = unchangedRepeatCount >= 2
                ? "You repeated the same \(lastAction?["type"]?.string ?? "action") \(unchangedRepeatCount) times with no visible screen change. Try different coordinates, another action, or ask_user if blocked."
                : nil
            var history = ComputerHistory.messages(
                steps,
                system: instructions,
                screenshotLimit: screenshotLimit,
                screenChanged: lastScreenChanged,
                loopWarning: loopWarning
            )
            if let repairMessage { history.append(repairMessage) }
            var answer = ""
            var reasoning = ""
            var calls: [Int: (name: String, arguments: String)] = [:]
            let tool = useTools ? ComputerModel.tool(target: session.target) : nil
            for try await event in client.computerCompletion(history, model: chosen, tool: tool) {
                try Task.checkCancellation()
                switch event {
                case .text(let token): answer += token
                case .reasoning(let token): reasoning += token; thinking = reasoning
                case .tool(let index, let name, let arguments):
                    calls[index, default: ("", "")].name += name ?? ""
                    calls[index, default: ("", "")].arguments += arguments ?? ""
                }
            }
            let actions: [JSONValue]
            if !calls.isEmpty {
                actions = calls.keys.sorted().compactMap { index in
                    guard let call = calls[index], call.name == "computer_use" else { return nil }
                    return ComputerModel.parseAction(call.arguments, target: session.target)
                }
            } else if useFara && answer.contains("<tool_call>") {
                actions = try await client.parseComputerModelAction(answer)
            } else {
                actions = ComputerModel.parseAction(answer, target: session.target).map { [$0] } ?? []
            }
            try Task.checkCancellation()
            if !answer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !reasoning.isEmpty {
                try await client.appendComputerStep(session.id, role: "assistant", content: answer, thought: reasoning)
            }
            if actions.isEmpty {
                if ComputerActionArguments.shouldRepairMissingAction(
                    hasToolCalls: !calls.isEmpty,
                    expectsJSONAction: !useTools && !useFara,
                    expectsFaraXML: useFara,
                    reply: answer
                ) {
                    guard repairCount < 2 else {
                        throw BrazierError.response("The computer-use model did not produce a valid action. Try again or choose another model.")
                    }
                    repairCount += 1
                    let detail = invalidActionReason(calls: calls, answer: answer, target: session.target,
                                                     useFara: useFara, useTools: useTools)
                    let format = useFara ? "Return one valid Fara XML <tool_call>." :
                        (useTools ? "Call computer_use with one valid action." : "Return one valid JSON action object.")
                    repairMessage = .object([
                        "role": .string("user"),
                        "content": .string("Your computer action was invalid: \(detail) \(format)")
                    ])
                    continue
                }
                try await sync(session.id)
                return
            }
            repairCount = 0
            repairMessage = nil
            // Re-observe after each action; subsequent coordinates may refer to the previous frame.
            guard let action = actions.first else { return }
            let previousScreenshot = steps.reversed().lazy.compactMap { $0.result?.screenshot_base64 }.first
            let result = try await client.executeComputerAction(session.id, action: action)
            if result.status == "ok",
               action["type"]?.string == "memorize",
               let fact = action["fact"]?.string?.trimmingCharacters(in: .whitespacesAndNewlines),
               !fact.isEmpty,
               !sessionMemories.contains(fact) {
                sessionMemories.append(fact)
            }
            let changed: Bool?
            if let reported = result.screen_changed {
                changed = reported
            } else if let prev = previousScreenshot, let next = result.screenshot_base64 {
                changed = (prev != next)
            } else {
                changed = nil
            }
            lastScreenChanged = changed
            if action == lastAction && changed == false {
                unchangedRepeatCount += 1
            } else {
                lastAction = action
                unchangedRepeatCount = (changed == false) ? 1 : 0
            }
            try await sync(session.id)
            if try apply(result, action: action) { return }
        }
        throw BrazierError.response("The session reached its action limit. Review the history before continuing.")
    }

    private func invalidActionReason(
        calls: [Int: (name: String, arguments: String)],
        answer: String,
        target: ComputerTarget,
        useFara: Bool,
        useTools: Bool
    ) -> String {
        if !calls.isEmpty {
            let sorted = calls.keys.sorted().compactMap { calls[$0] }
            guard let call = sorted.first(where: { $0.name == "computer_use" }) else {
                let names = sorted.map(\.name).filter { !$0.isEmpty }.joined(separator: ", ")
                return names.isEmpty
                    ? "Tool call name was missing; call \"computer_use\"."
                    : "Unsupported tool \"\(names)\"; call \"computer_use\"."
            }
            guard let decoded = ComputerActionArguments.decode(call.arguments) else {
                return "Tool arguments could not be parsed as valid JSON."
            }
            return ComputerActionArguments.validationError(for: decoded, target: target)
                ?? "Tool arguments did not match the action schema."
        }
        if useFara {
            return "Malformed or unrecognized Fara XML <tool_call>."
        }
        guard let decoded = ComputerActionArguments.decode(answer) else {
            return useTools
                ? "Response did not include a valid computer_use tool call or action JSON."
                : "Response could not be parsed as a valid JSON action object."
        }
        return ComputerActionArguments.validationError(for: decoded, target: target)
            ?? "Action JSON did not match the action schema."
    }

    private func apply(_ result: ComputerResult, action: JSONValue?) throws -> Bool {
        switch result.status {
        case "needs_approval": pause = .approval(result, action: action); return true
        case "waiting_for_user": pause = .question(result.message ?? "The model asked for input."); return true
        case "finished": return true
        case "ok": return false
        default: throw BrazierError.response(result.message ?? "The computer action failed.")
        }
    }

    private func decide(_ pending: ComputerResult, approve: Bool) {
        guard let selected else { return }
        let proceed = {
            launch {
                if approve { try await acquireAuthority(selected) }
                let resume = manualApproval != pending.approval_id
                let result = try await client.decideComputerApproval(pending, approve: approve)
                pause = questionBeforeManualApproval
                manualApproval = nil
                questionBeforeManualApproval = nil
                try await sync(selected.id)
                if approve, let result, try !apply(result, action: nil), resume { try await modelLoop(selected) }
            }
        }
        if approve { withConsent(for: selected.target, action: proceed) } else { proceed() }
    }

    private func manual(_ selected: ComputerSession, action: JSONValue) {
        launch {
            let result = try await client.executeComputerAction(selected.id, action: action)
            try await sync(selected.id)
            if result.status == "needs_approval" {
                manualApproval = result.approval_id
                questionBeforeManualApproval = pause
            }
            _ = try apply(result, action: action)
        }
    }

    private func navigate() {
        guard canInteractWithBrowser, let selected else { return }
        let value = browserAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let address = value.contains("://") ? value : "https://\(value)"
        guard let url = URL(string: address), ["http", "https"].contains(url.scheme), url.host != nil else {
            issue = "Enter an HTTP or HTTPS address."
            return
        }
        manual(selected, action: .object(["type": .string("visit_url"), "url": .string(address)]))
    }

    private func stop() {
        guard let selected, !stopping else { return }
        stopping = true
        stoppedSessions.insert(selected.id)
        turn?.cancel()
        pause = nil
        manualApproval = nil
        questionBeforeManualApproval = nil
        Task {
            defer { stopping = false }
            if hasDesktopLease { await DesktopAuthority.shared.end(emergency: true) }
            do {
                try await client.stopComputerSession(selected.id)
                try await sync(selected.id)
            }
            catch { issue = error.localizedDescription }
        }
    }

    private func revoke() {
        if hasDesktopLease { stop() }
        Task {
            do { try await client.revokeDesktopAuthority() }
            catch { issue = error.localizedDescription }
        }
    }

    private func interrupt() {
        turn?.cancel()
        if busy { stop() }
    }

    private func delete() async throws {
        guard let selected else { return }
        try await client.deleteComputerSession(selected.id)
        select(nil)
        await reload()
    }
}
