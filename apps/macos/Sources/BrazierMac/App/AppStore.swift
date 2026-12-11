import BrazierKit
import Combine
import Foundation
import Observation
import UniformTypeIdentifiers

enum Surface: String, CaseIterable, Identifiable {
    case chat = "Chat", zots = "Zots", generate = "Generate", voice = "Voice", agent = "Agent", computer = "Computer", manage = "Manage"

    var id: Self { self }
    static let shortcutOrder: [Self] = [.chat, .zots, .agent, .generate, .voice, .computer].filter { $0 != .voice || BuildFeatures.voice }
    var icon: String {
        switch self {
        case .chat: "bubble.left.and.bubble.right"
        case .zots: "bolt.circle"
        case .generate: "sparkles"
        case .voice: "waveform"
        case .agent: "cpu"
        case .computer: "desktopcomputer"
        case .manage: "slider.horizontal.3"
        }
    }
}

@MainActor @Observable
final class AppStore {
    var surface: Surface = .chat {
        didSet { if surface == .voice && !BuildFeatures.voice { surface = .chat } }
    }
    let workspaceWillClose = PassthroughSubject<Void, Never>()
    var query = ""
    var sidebarRevision = 0
    var searchRevision = 0
    var modelPickerRevision = 0
    var conversations: [Conversation] = []
    var selection: String?
    var messages: [Message] = []
    var leaf: String?
    var models: [Model] = []
    var model = UserDefaults.standard.string(forKey: "chatModel") ?? ""
    var downloads: [DownloadJob] = []
    var setups: [RecommendationSetup] = []
    var workspaceModes: [String: Bool] = [:]
    var enabledSurfaces: [Surface] {
        Surface.shortcutOrder.filter { workspaceModes[$0.rawValue.lowercased()] != false }
    }
    var draft = ""
    var attachments: [Blob] = []
    var incognito = false
    var confirmingDiscard = false
    var confirmingConnectionDiscard = false
    var editing: Message?
    var partial = ""
    var reasoning = ""
    var trace: [TraceStep] = []
    var loadingMessage = ""
    var busy = false
    var savingPrompt = false
    var connecting = false
    var issue: String?
    var profiles = [ConnectionProfile.local]
    var profile = ConnectionProfile.local
    var info: DaemonInfo?
    var client: BrazierClient?
    var hostTools: [HostTool] = []
    var enabledTools: Set<String> = []
    var memoryPreference: MemoryPreference?
    var dreamPromptOpen = false
    var dreamStatus: String?
    var dreaming = false
    var memoriesRevision = 0
    var residency: ModelResidency?
    var loadedModelID: String?
    var preparingModel = false
    var prepareStatus: String?
    var unloadingModel = false
    @ObservationIgnored private let daemon: LocalDaemon
    @ObservationIgnored private let connections = ConnectionStore()
    @ObservationIgnored private var generation: Task<Void, Never>?
    @ObservationIgnored private var prepareTask: Task<Void, Never>?
    @ObservationIgnored private var dreamTimer: Task<Void, Never>?
    @ObservationIgnored private var dreamTask: Task<Void, Never>?
    @ObservationIgnored private var dreamDismissTask: Task<Void, Never>?
    @ObservationIgnored private var lastDreamAtMs: Double = 0
    @ObservationIgnored private var selectionRevision = 0
    @ObservationIgnored private var connectionRevision = 0
    @ObservationIgnored private var downloadRefreshRevision = 0
    @ObservationIgnored private var unsavedBlobs: Set<String> = []
    @ObservationIgnored private var manuallyRenamedConversations: Set<String> = []
    @ObservationIgnored private var draftBeforeEdit: String?
    @ObservationIgnored private var connectionDiscardDecision: CheckedContinuation<Bool, Never>?

    init(daemon: LocalDaemon) {
        self.daemon = daemon
        do { profiles += try connections.saved() }
        catch { issue = error.localizedDescription }
        profile = profiles.first { $0.id == UserDefaults.standard.string(forKey: "selectedProfile") } ?? .local
    }

    /// The certificate pin invitations from this Mac's own daemon carry.
    var localCertificate: String? { profile.origin == nil ? daemon.certificateSha256 : nil }

    var path: [Message] { MessageGraph(messages).path(to: leaf) }
    var selectedConversation: Conversation?
    var selecting = false

    func report(_ error: Error) {
        if !(error is CancellationError) { issue = error.localizedDescription }
    }

    func connect(to next: ConnectionProfile? = nil) async {
        guard !busy, !connecting else { return }
        connecting = true
        defer { connecting = false }
        let next = next ?? profile
        do {
            let connected: BrazierClient
            if let origin = next.origin {
                connected = BrazierClient(origin: origin, apiKey: try connections.key(id: next.id),
                                          certificateSha256: next.certificateSha256)
            } else {
                connected = try await daemon.connection()
            }
            let host = try await connected.info(expectedIdentity: next.instanceID)
            let changed = connectionChanged(to: next, host: host)
            guard await confirmConnectionChange(if: changed) else { return }
            await activate(next, host: host, client: connected, changed: changed)
        } catch { report(error) }
    }

    func refreshConnectionProfiles() {
        do { profiles = [.local] + (try connections.saved()) }
        catch { report(error) }
    }

    private func connectionChanged(to next: ConnectionProfile, host: DaemonInfo) -> Bool {
        if next.id != profile.id || next.origin != profile.origin { return true }
        guard let info else { return false }
        return host.daemon.instance_id != info.daemon.instance_id || host.boot_id != info.boot_id ||
            host.user?.id != info.user?.id
    }

    private func confirmConnectionChange(if changed: Bool) async -> Bool {
        guard changed, incognito, !messages.isEmpty || !draft.isEmpty || !attachments.isEmpty else { return true }
        return await withCheckedContinuation { decision in
            connectionDiscardDecision = decision
            confirmingConnectionDiscard = true
        }
    }

    func resolveConnectionDiscard(_ discard: Bool) {
        let decision = connectionDiscardDecision
        connectionDiscardDecision = nil
        confirmingConnectionDiscard = false
        decision?.resume(returning: discard)
    }

    private func activate(_ next: ConnectionProfile, host: DaemonInfo, client: BrazierClient, changed: Bool) async {
        connectionRevision += 1
        if changed {
            clearChat()
            conversations = []
            models = []
            downloads = []
            setups = []
            hostTools = []
            enabledTools = []
            memoryPreference = nil
            cancelDream()
            lastDreamAtMs = 0
            prepareTask?.cancel()
            prepareTask = nil
            preparingModel = false
            prepareStatus = nil
            residency = nil
            loadedModelID = nil
            workspaceModes = [:]
            manuallyRenamedConversations = []
        }
        issue = nil
        info = host
        self.client = client
        profile = next
        UserDefaults.standard.set(next.id, forKey: "selectedProfile")
        async let savedModes = try? client.workspaceModes()
        let revision = connectionRevision
        await refresh()
        if let modes = await savedModes, revision == connectionRevision { workspaceModes = modes }
    }

    func saveRemote(name: String, address: String, key: String?, pin: String?, identity: String? = nil,
                    replacing previous: ConnectionProfile? = nil,
                    claiming claim: (() async throws -> String)? = nil) async throws -> Bool {
        guard !busy, !connecting else { return false }
        connecting = true
        defer { connecting = false }
        let origin = try ConnectionProfile.remoteOrigin(address)
        let sameOrigin = previous?.origin == origin
        let storedKey = try previous.flatMap { try connections.key(id: $0.id) }
        if !sameOrigin, key == nil, storedKey != nil {
            throw BrazierError.response("Enter the API key again when changing the host address.")
        }
        let credential: String?
        if let claim {
            guard await confirmConnectionChange(if: true) else { return false }
            credential = try await claim()
        } else {
            credential = key ?? (sameOrigin ? storedKey : nil)
        }
        let client = BrazierClient(origin: origin, apiKey: credential, certificateSha256: pin)
        let host = try await client.info(expectedIdentity: identity ?? previous?.instanceID)
        let entry = ConnectionProfile(id: previous?.id ?? UUID().uuidString,
                                      name: name.isEmpty ? host.daemon.display_name : name, origin: origin,
                                      certificateSha256: pin, instanceID: host.daemon.instance_id)
        let changed = connectionChanged(to: entry, host: host)
        if claim == nil {
            guard await confirmConnectionChange(if: changed) else { return false }
        }
        try connections.save(entry, key: claim == nil ? key : credential)
        profiles = [.local] + (try connections.saved())
        await activate(entry, host: host, client: client, changed: changed)
        return true
    }

    func removeRemote(_ entry: ConnectionProfile) async {
        guard entry.origin != nil else { return }
        if entry.id == profile.id {
            await connect(to: .local)
            if entry.id == profile.id { return }
        }
        do {
            try connections.remove(id: entry.id)
            profiles = [.local] + (try connections.saved())
        } catch { report(error) }
    }

    var canRestartLocalHost: Bool { profile.origin == nil && daemon.ownsHost && !busy && !connecting }

    /// Relaunches this Mac's host so new listener settings apply, then reconnects.
    func restartLocalHost() async throws {
        guard !busy, !connecting else { throw BrazierError.response("Wait for the current reply to finish.") }
        connecting = true
        defer { connecting = false }
        guard await confirmConnectionChange(if: true) else { return }
        let fresh = try await daemon.restart()
        let host = try await fresh.info()
        await activate(.local, host: host, client: fresh, changed: true)
    }

    func openModelPicker() {
        surface = .chat
        Task { @MainActor in
            await Task.yield()
            modelPickerRevision += 1
        }
    }

    func refresh() async {
        await reloadConversations()
        await refreshModels()
        await refreshDownloads()
        await refreshTools()
    }

    private var toolsKey: String { "enabledTools.\(profile.id)" }

    func refreshTools() async {
        guard let client else { return }
        let revision = connectionRevision
        let tools = (try? await client.tools()) ?? []
        let preference = try? await client.memoryPreference()
        guard revision == connectionRevision else { return }
        hostTools = tools
        memoryPreference = preference
        let saved = Set(UserDefaults.standard.stringArray(forKey: toolsKey) ?? [])
        enabledTools = saved.intersection(tools.map(\.name))
    }

    func setTool(_ name: String, enabled: Bool) { setTools([name], enabled: enabled) }

    func setTools(_ names: [String], enabled: Bool) {
        if enabled { enabledTools.formUnion(names) } else { enabledTools.subtract(names) }
        UserDefaults.standard.set(Array(enabledTools).sorted(), forKey: toolsKey)
    }

    var memoryActive: Bool { (memoryPreference?.enabled ?? false) && !incognito }

    func reloadConversations() async {
        guard let client else { return }
        let requested = query
        let revision = connectionRevision
        do {
            let found = try await client.conversations(matching: requested)
            guard !Task.isCancelled, query == requested, revision == connectionRevision else { return }
            conversations = found
        } catch { report(error) }
    }

    func refreshModels() async {
        guard let client else { return }
        let revision = connectionRevision
        do {
            let updated = try await client.models().filter {
                $0.operations?.contains("chat") ?? $0.capabilities?.output_modalities.contains("text") ?? true
            }
            guard revision == connectionRevision else { return }
            models = updated
            if !models.contains(where: { $0.id == model }) {
                let preferred = try? await client.runtimeSettings()["default_chat_model"]?.string
                guard revision == connectionRevision, !models.contains(where: { $0.id == model }) else { return }
                model = models.first { $0.id == preferred }?.id ?? models.first?.id ?? ""
            }
        } catch { report(error) }
    }

    func refreshDownloads() async {
        guard let client else { return }
        let connection = connectionRevision
        downloadRefreshRevision += 1
        let request = downloadRefreshRevision
        async let setupList = try? client.recommendationSetups()
        let updated = try? await client.downloads()
        let currentSetups = await setupList
        guard !Task.isCancelled, connection == connectionRevision, request == downloadRefreshRevision else { return }
        setups = currentSetups ?? []
        guard let updated else {
            downloads = []
            return
        }
        let installed = updated.contains { job in
            job.status == "completed" && !downloads.contains { $0.id == job.id && $0.status == "completed" }
        }
        downloads = updated
        if installed { await refreshModels() }
    }

    private func clearChat() {
        selectionRevision += 1
        leaf = nil
        messages = []
        selection = nil
        selectedConversation = nil
        selecting = false
        draft = ""
        attachments = []
        if let cleanup = takeAttachmentCleanup() { Task { await cleanup() } }
        editing = nil
        draftBeforeEdit = nil
    }

    func takeAttachmentCleanup() -> (@Sendable () async -> Void)? {
        let hashes = unsavedBlobs
        unsavedBlobs = []
        guard let client, !hashes.isEmpty else { return nil }
        return {
            await withTaskGroup(of: Void.self) { group in
                for hash in hashes {
                    group.addTask { try? await client.discardBlob(hash) }
                }
            }
        }
    }

    func newChat(privateMode: Bool = false) {
        guard !busy else { return }
        if incognito, (!messages.isEmpty || !draft.isEmpty || !attachments.isEmpty), !privateMode {
            confirmingDiscard = true
            return
        }
        clearChat()
        incognito = privateMode
        surface = .chat
    }

    func discardPrivateChat() {
        incognito = false
        newChat()
    }

    func select(_ conversation: Conversation) async {
        guard !busy, let client else { return }
        if incognito {
            newChat()
            if incognito { return }
        }
        if conversation.id != selection { clearChat() }
        surface = .chat
        selection = conversation.id
        selectedConversation = conversation
        selecting = true
        let revision = selectionRevision
        defer { if revision == selectionRevision { selecting = false } }
        do {
            let found = try await client.messages(in: conversation.id)
            guard selection == conversation.id, revision == selectionRevision else { return }
            messages = found
            if leaf == nil || !found.contains(where: { $0.id == leaf }) {
                leaf = found.last { $0.status != "superseded" }?.id
            }
        } catch { report(error) }
    }

    func rename(_ conversation: Conversation, to title: String) async {
        manuallyRenamedConversations.insert(conversation.id)
        await applyRename(conversation, to: title)
    }

    private func applyRename(_ conversation: Conversation, to title: String) async {
        do {
            try await client?.rename(conversation.id, title: title)
            await reloadConversations()
            if selection == conversation.id { selectedConversation = conversations.first { $0.id == conversation.id } ?? selectedConversation }
        } catch { report(error) }
    }

    func delete(_ conversation: Conversation) async {
        do {
            try await client?.deleteConversation(conversation.id)
            if selection == conversation.id { newChat() }
            await reloadConversations()
        } catch { report(error) }
    }

    func follow(_ message: Message) {
        guard !busy else { return }
        leaf = MessageGraph(messages).latestDescendant(of: message.id)
    }

    func startEdit(_ message: Message) {
        if editing == nil { draftBeforeEdit = draft }
        editing = message
        draft = message.content.text
    }

    func cancelEdit() {
        editing = nil
        draft = draftBeforeEdit ?? ""
        draftBeforeEdit = nil
    }

    func attach(_ url: URL) async {
        guard !busy, let client else { return }
        let revision = selectionRevision
        let mime = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? "application/octet-stream"
        do {
            let (bytes, name) = try await Task.detached {
                let accessing = url.startAccessingSecurityScopedResource()
                defer { if accessing { url.stopAccessingSecurityScopedResource() } }
                let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? 0
                guard size <= 20 * 1024 * 1024 else { throw BrazierError.response("Choose an attachment smaller than 20 MB.") }
                return (try Data(contentsOf: url), url.lastPathComponent)
            }.value
            try await attach(bytes, name: name, mime: mime, client: client, revision: revision)
        } catch { report(error) }
    }

    func pasteImage(_ bytes: Data) async {
        guard !busy, let client else { return }
        do { try await attach(bytes, name: "Clipboard.png", mime: "image/png", client: client, revision: selectionRevision) }
        catch { report(error) }
    }

    private func attach(_ bytes: Data, name: String, mime: String, client: BrazierClient, revision: Int) async throws {
        guard bytes.count <= 20 * 1024 * 1024 else { throw BrazierError.response("Choose an attachment smaller than 20 MB.") }
        let blob = try await client.upload(bytes, name: name, mimeType: mime)
        guard revision == selectionRevision else {
            if blob.created == true { try? await client.discardBlob(blob.sha256) }
            return
        }
        if !attachments.contains(where: { $0.id == blob.id }) { attachments.append(blob) }
        if blob.created == true { unsavedBlobs.insert(blob.sha256) }
    }

    func detach(_ blob: Blob) {
        guard !savingPrompt else { return }
        attachments.removeAll { $0.id == blob.id }
        guard !messages.contains(where: { $0.attachments.contains { $0["sha256"]?.string == blob.sha256 } }),
              unsavedBlobs.remove(blob.sha256) != nil, let client else { return }
        Task { try? await client.discardBlob(blob.sha256) }
    }

    func send() {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !busy, !selecting, !connecting, !model.isEmpty, client != nil,
              !text.isEmpty || !attachments.isEmpty || editing?.attachments.isEmpty == false else { return }
        let files = attachments
        let edited = editing
        let parts = (text.isEmpty ? [] : [JSONValue.object(["type": .string("text"), "text": .string(text)])])
            + (edited?.content.elements.filter { $0["type"]?.string != "text" } ?? []) + files.map(\.part)
        let node = Message(parent: edited == nil ? leaf : edited?.parent_id, role: "user",
                           content: parts.isEmpty || (parts.count == 1 && parts.first?["type"]?.string == "text") ? .string(text) : .array(parts))
        beginReply(to: node, persistPrompt: true)
    }

    @discardableResult
    func sendVoice(_ transcript: String) -> Bool {
        guard !busy, !selecting, !connecting, !model.isEmpty, client != nil, !transcript.isEmpty else { return false }
        let node = Message(parent: leaf, role: "user", content: .string(transcript),
                           source: "user_voice", correlationID: UUID().uuidString.lowercased(), status: "final")
        beginReply(to: node, persistPrompt: true, preserveDraft: true)
        return true
    }

    func updateVoiceAgentMessage(_ message: Message, conversation: String, using client: BrazierClient) async throws -> Message {
        let saved = try await client.append(message, to: conversation)
        if selection == conversation {
            messages.append(saved)
            if leaf == message.parent_id { leaf = saved.id }
        }
        return saved
    }

    func regenerate(_ message: Message) {
        guard let parent = message.role == "user" ? message : MessageGraph(messages).prompt(for: message) else { return }
        beginReply(to: parent, persistPrompt: false)
    }

    private func beginReply(to prompt: Message, persistPrompt: Bool, preserveDraft: Bool = false) {
        guard !busy, let client, !model.isEmpty else { return }
        cancelDreamTimer()
        dreamPromptOpen = false
        busy = true
        savingPrompt = persistPrompt
        issue = nil
        partial = ""
        reasoning = ""
        trace = []
        loadingMessage = "Preparing reply…"
        let selectedModel = model
        UserDefaults.standard.set(selectedModel, forKey: "chatModel")
        generation = Task {
            defer {
                busy = false
                savingPrompt = false
                partial = ""
                reasoning = ""
                trace = []
                loadingMessage = ""
                generation = nil
            }
            do {
                var user = prompt
                var startedConversation = false
                var initialConversationTitle: String?
                var firstToken: ContinuousClock.Instant?
                if persistPrompt {
                    if !incognito {
                        if selection == nil {
                            let title = String(prompt.content.text.prefix(72)).trimmingCharacters(in: .whitespacesAndNewlines)
                            let created = try await client.createConversation(title: title.isEmpty ? "New conversation" : title)
                            selection = created.id
                            selectedConversation = created
                            initialConversationTitle = created.title
                            startedConversation = true
                        }
                        if let selection { user = try await client.append(prompt, to: selection) }
                        for attachment in prompt.attachments {
                            if let hash = attachment["sha256"]?.string { unsavedBlobs.remove(hash) }
                        }
                    }
                    messages.append(user)
                    if !preserveDraft {
                        draft = ""
                        let submitted = Set(prompt.attachments.compactMap { $0["sha256"]?.string })
                        attachments.removeAll { submitted.contains($0.sha256) }
                        editing = nil
                        draftBeforeEdit = nil
                    }
                    savingPrompt = false
                }
                leaf = user.id
                let turn = selection.map { BrazierClient.HostTurn(conversation: $0, parent: user.id) }
                var requestMessages = path
                if memoryActive, let preference = memoryPreference,
                   !user.content.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    let selectedModelInfo = models.first { $0.id == selectedModel }
                    let recalled = await client.loadRelevantMemories(query: user.content.text, count: preference.recall_count)
                    if let context = MemoryDream.buildContext(
                        memories: recalled,
                        budgetChars: preference.recall_chars,
                        canUpdate: selectedModelInfo?.capabilities?.tools != false
                    ) {
                        requestMessages.insert(Message(parent: nil, role: "system", content: .string(context)), at: 0)
                    }
                }
                var saved: [Message]?
                for try await event in client.chat(requestMessages, model: selectedModel, turn: turn,
                                                   options: .init(tools: enabledTools.sorted(), memory: memoryActive)) {
                    switch event {
                    case .text(let token):
                        if firstToken == nil { firstToken = .now }
                        partial += token
                    case .reasoning(let token): reasoning += token
                    case .tool(let call):
                        if !reasoning.isEmpty { trace.append(.reasoning(reasoning)); reasoning = "" }
                        if !partial.isEmpty { trace.append(.text(partial)); partial = "" }
                        trace.append(.tool(call))
                    case .status(let status, _): loadingMessage = status
                    case .saved(let committed): saved = committed
                    }
                }
                if let saved {
                    let committed = Set(saved.map(\.id))
                    messages.removeAll { committed.contains($0.id) }
                    messages += saved
                    leaf = saved.last?.id ?? user.id
                } else if let selection {
                    messages = try await client.messages(in: selection)
                    leaf = MessageGraph(messages).latestDescendant(of: user.id)
                } else if !partial.isEmpty || !reasoning.isEmpty {
                    let reply = Message(parent: user.id, role: "assistant", content: .string(partial),
                                        model: selectedModel, reasoning: reasoning.isEmpty ? nil : reasoning)
                    messages.append(reply)
                    leaf = reply.id
                }
                if startedConversation, let selection, !incognito {
                    let seconds = firstToken.map { ContinuousClock.now - $0 }.map { Double($0.components.seconds) + Double($0.components.attoseconds) / 1e18 } ?? 0
                    let tokens = Double(max(partial.count, messages.last?.content.text.count ?? 0)) / 4
                    suggestTitle(for: selection, expectedTitle: initialConversationTitle, prompt: prompt.content.text,
                                 model: selectedModel, tokensPerSecond: seconds > 0 ? tokens / seconds : nil)
                }
                await reloadConversations()
                scheduleDream()
            } catch { report(error) }
        }
    }

    func runDream() {
        dreamPromptOpen = false
        guard !dreaming, let client else { return }
        guard !model.isEmpty else {
            issue = "Choose a chat model before running dreaming."
            return
        }
        cancelDreamTimer()
        dreamDismissTask?.cancel()
        dreamDismissTask = nil
        dreaming = true
        dreamStatus = "Dreaming…"
        let dreamModel = model
        let revision = connectionRevision
        let customPrompt = memoryPreference?.dream_prompt
        dreamTask = Task {
            defer {
                if revision == connectionRevision {
                    dreaming = false
                    dreamTask = nil
                }
            }
            do {
                // Prefer daemon-owned transactional dreaming; fall back to client-side pass on older hosts.
                do {
                    let record = try await client.runDaemonDream()
                    guard revision == connectionRevision else { return }
                    markDreamed()
                    dreamStatus = record.changedCount == 0
                        ? "Dreaming found nothing to change."
                        : "Dreaming done: \(record.summaryText)."
                    if record.changedCount > 0 { memoriesRevision += 1 }
                    scheduleDreamStatusDismiss()
                    return
                } catch BrazierError.response(let message) where message.contains("HTTP 404") {
                    // Older daemon without /api/v1/automations — fall through to client-side pass.
                }
                let recent = try await client.conversations(matching: "")
                let currentMemories = try await client.memories()
                let result = try await client.dream(model: dreamModel, memories: currentMemories,
                                                    conversations: Array(recent.prefix(10)), prompt: customPrompt) { status in
                    Task { @MainActor in
                        guard self.connectionRevision == revision, self.dreaming else { return }
                        self.dreamStatus = status
                    }
                }
                guard revision == connectionRevision else { return }
                markDreamed()
                dreamStatus = result.summaryText
                if result.changed > 0 { memoriesRevision += 1 }
                scheduleDreamStatusDismiss()
            } catch is CancellationError {
                if revision == connectionRevision { dreamStatus = nil }
            } catch {
                if revision == connectionRevision {
                    report(error)
                    scheduleDreamStatusDismiss()
                }
            }
        }
    }

    func declineDream() {
        dreamPromptOpen = false
        markDreamed()
    }

    func dismissDreamStatus() {
        dreamDismissTask?.cancel()
        dreamDismissTask = nil
        dreamStatus = nil
    }

    func cancelDream() {
        cancelDreamTimer()
        dreamTask?.cancel()
        dreamTask = nil
        dreamDismissTask?.cancel()
        dreamDismissTask = nil
        dreaming = false
        dreamPromptOpen = false
        dreamStatus = nil
    }

    private func cancelDreamTimer() {
        dreamTimer?.cancel()
        dreamTimer = nil
    }

    private func scheduleDreamStatusDismiss() {
        dreamDismissTask?.cancel()
        dreamDismissTask = Task {
            do {
                try await Task.sleep(for: .seconds(6))
                dreamDismissTask = nil
                if !dreaming { dreamStatus = nil }
            } catch {}
        }
    }

    private func markDreamed() {
        let nowMs = Date.now.timeIntervalSince1970 * 1000
        lastDreamAtMs = nowMs
        guard var next = memoryPreference, let client else { return }
        next.last_dream_at = nowMs
        memoryPreference = next
        let revision = connectionRevision
        Task {
            if let saved = try? await client.saveMemoryPreference(next), revision == connectionRevision {
                memoryPreference = saved
            }
        }
    }

    private func scheduleDream() {
        let nowMs = Date.now.timeIntervalSince1970 * 1000
        guard MemoryDream.shouldSchedule(preference: memoryPreference, incognito: incognito, model: model,
                                         nowMs: nowMs, fallbackLastDreamAtMs: lastDreamAtMs) else { return }
        cancelDreamTimer()
        let revision = connectionRevision
        dreamTimer = Task {
            do {
                try await Task.sleep(for: .seconds(MemoryDream.idleDelaySeconds))
            } catch { return }
            dreamTimer = nil
            guard revision == connectionRevision, !busy, !dreaming, !incognito, !model.isEmpty,
                  let mode = memoryPreference?.dreamingMode, mode != .off else { return }
            switch mode {
            case .auto: runDream()
            case .ask: dreamPromptOpen = true
            case .off: break
            }
        }
    }

    static func cleanSuggestedTitle(_ raw: String) -> String? {
        let stripped = MemoryDream.stripThinking(raw)
        let lines = stripped.components(separatedBy: .newlines)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty && !$0.hasPrefix("```") }
        guard var title = lines.first else { return nil }

        // Strip markdown bold/backticks first so "**Title:**" does not confuse bullet stripping.
        title = title.replacingOccurrences(of: "**", with: "")
        title = title.replacingOccurrences(of: "__", with: "")
        title = title.replacingOccurrences(of: "`", with: "")
        title = title.replacingOccurrences(of: #"^(?:#+\s*|[-*•]\s+)"#, with: "", options: .regularExpression)
        // Strip leading "Title:" label if present.
        title = title.replacingOccurrences(of: #"(?i)^title\s*:\s*"#, with: "", options: .regularExpression)

        let quoteAndSpace = CharacterSet.whitespacesAndNewlines.union(CharacterSet(charactersIn: "\"'“”‘’*`"))
        title = title.trimmingCharacters(in: quoteAndSpace)
        while title.hasSuffix(".") {
            title.removeLast()
        }
        title = title.trimmingCharacters(in: quoteAndSpace)
        guard !title.isEmpty else { return nil }
        let capped = String(title.prefix(72)).trimmingCharacters(in: .whitespacesAndNewlines)
        return capped.isEmpty ? nil : capped
    }

    /// Asks the model for a short title once the first reply has finished.
    private func suggestTitle(for conversation: String, expectedTitle: String?, prompt: String, model: String, tokensPerSecond: Double?) {
        let mode = UserDefaults.standard.string(forKey: "chatTitleMode") ?? "always"
        guard mode != "never", mode != "fast" || (tokensPerSecond ?? 0) >= 20, let client else { return }
        let reply = messages.last { $0.role == "assistant" }?.content.text ?? ""
        let revision = connectionRevision
        Task {
            let request = [
                Message(parent: nil, role: "system", content: .string("Write a concise title (3 to 6 words) for this conversation. Reply with only the title — no quotes, labels, markdown, or trailing punctuation.")),
                Message(parent: nil, role: "user", content: .string("User: \(prompt.prefix(600))\n\nAssistant: \(reply.prefix(600))"))
            ]
            var rawTitle = ""
            do {
                for try await event in client.chat(
                    request,
                    model: model,
                    turn: nil,
                    options: .init(toolChoice: "none", enableReasoning: false, maxTokens: 32)
                ) {
                    if case .text(let token) = event { rawTitle += token }
                    if rawTitle.count >= 256 { break }
                }
            } catch { return }
            guard revision == connectionRevision,
                  !manuallyRenamedConversations.contains(conversation),
                  let cleaned = Self.cleanSuggestedTitle(rawTitle),
                  let target = conversations.first(where: { $0.id == conversation }) else { return }
            if let expectedTitle, target.title != expectedTitle { return }
            if selection == conversation, let expectedTitle,
               let currentTitle = selectedConversation?.title, currentTitle != expectedTitle { return }
            await applyRename(target, to: cleaned)
        }
    }

    var activeResidency: ModelResidency? { loadedModelID == model ? residency : nil }

    func prepareCurrentModel() {
        guard !busy, !preparingModel, !unloadingModel, let client, !model.isEmpty else { return }
        let target = model
        let revision = connectionRevision
        preparingModel = true
        prepareStatus = "Loading \(target)…"
        issue = nil
        prepareTask?.cancel()
        prepareTask = Task {
            defer {
                if revision == connectionRevision {
                    preparingModel = false
                    prepareStatus = nil
                    prepareTask = nil
                }
            }
            do {
                let loaded = try await client.prepareModel(target, mode: surface == .agent ? "agent" : "chat") { status in
                    Task { @MainActor in
                        guard self.connectionRevision == revision, self.preparingModel else { return }
                        self.prepareStatus = status
                    }
                }
                guard revision == connectionRevision else { return }
                loadedModelID = target
                residency = loaded
            } catch is CancellationError {
            } catch {
                if revision == connectionRevision { report(error) }
            }
        }
    }

    func unloadCurrentModel() {
        guard !busy, !unloadingModel, let client else { return }
        prepareTask?.cancel()
        prepareTask = nil
        preparingModel = false
        prepareStatus = nil
        unloadingModel = true
        issue = nil
        let revision = connectionRevision
        Task {
            defer { if revision == connectionRevision { unloadingModel = false } }
            do {
                try await client.unloadModel()
                guard revision == connectionRevision else { return }
                residency = nil
                loadedModelID = nil
            } catch {
                if revision == connectionRevision { report(error) }
            }
        }
    }

    func stop() {
        if let selection, let client {
            Task {
                do { try await client.cancelTurn(in: selection) }
                catch { report(error) }
            }
        } else { generation?.cancel() }
    }
}
