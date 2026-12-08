import AppKit
import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct WorkspaceRoot: View {
    let store: AppStore
    @Binding var showingPalette: Bool
    @Binding var showingWelcome: Bool
    @Binding var showingConnections: Bool
    @Binding var showingDownloads: Bool
    @FocusState private var focusSearch: Bool
    @State private var rename: Conversation?
    @State private var name = ""
    @State private var deleting: Conversation?
    @State private var importing = false
    @State private var columns: NavigationSplitViewVisibility = .all

    var body: some View {
        @Bindable var store = store
        NavigationSplitView(columnVisibility: $columns) {
            VStack(alignment: .leading, spacing: 9) {
                HStack {
                    TextField("Search conversations", text: $store.query)
                        .textFieldStyle(.roundedBorder)
                        .focused($focusSearch)
                    Button { store.newChat() } label: { Image(systemName: "square.and.pencil") }
                        .help("New Chat (⌘N)").disabled(store.busy)
                }
                .padding(.horizontal, 12)
                .padding(.top, 12)
                List {
                    Section("Workspace") {
                        ForEach(store.enabledSurfaces + [.manage]) { surface in
                            Button { store.surface = surface } label: {
                                Label(surface.rawValue, systemImage: surface.icon)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(.vertical, 4)
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .listRowBackground(store.surface == surface ? Color.accentColor.opacity(0.14) : Color.clear)
                        }
                    }
                    Section {
                        if store.conversations.isEmpty {
                            Text(store.query.isEmpty ? "No saved chats yet" : "No matches")
                                .font(.subheadline).foregroundStyle(.secondary)
                        }
                        ForEach(store.conversations) { conversation in
                            Button {
                                Task { await store.select(conversation) }
                            } label: {
                                Label(conversation.title, systemImage: "bubble.left")
                                    .lineLimit(1)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(.vertical, 4)
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .disabled(store.busy)
                            .listRowBackground(store.surface == .chat && store.selection == conversation.id
                                               ? Color.accentColor.opacity(0.14) : Color.clear)
                            .contextMenu {
                                Button("Rename…") { rename = conversation; name = conversation.title }
                                Button("Export…") { export(conversation) }
                                Button("Delete…", role: .destructive) { deleting = conversation }
                            }
                        }
                    } header: {
                        HStack {
                            Text("Conversations")
                            Spacer()
                            Button("Import Chat", systemImage: "square.and.arrow.up") { importing = true }
                                .labelStyle(.iconOnly).buttonStyle(.plain)
                                .disabled(store.client == nil || store.busy || store.incognito)
                        }
                    }
                }
                .listStyle(.sidebar)
                Divider()
                Button { showingConnections = true } label: {
                    HStack(spacing: 9) {
                        Circle().fill(store.info == nil ? Color.secondary : Color.green).frame(width: 7, height: 7)
                        Text(store.profile.name).lineLimit(1)
                        Spacer()
                        Image(systemName: "chevron.up.chevron.down").foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .padding(.bottom, 7)
            }
            .navigationSplitViewColumnWidth(min: 220, ideal: 240, max: 320)
        } detail: {
            Group {
                switch store.surface {
                case .chat:
                    ChatView(store: store) { showingDownloads = true }
                case .agent:
                    AgentWorkspace(store: store)
                        .id(store.profile.id)
                case .computer:
                    ComputerWorkspace(store: store)
                        .id(store.profile.id)
                case .generate, .voice:
                    if let client = store.client {
                        if store.surface == .generate {
                            GenerateView(client: client) { showingDownloads = true }
                                .id(store.profile.id)
                        } else {
                            VoiceView(store: store, client: client) { showingDownloads = true }
                                .id(store.profile.id)
                        }
                    } else if store.connecting {
                        ProgressView("Connecting to Brazier…")
                    } else {
                        ContentUnavailableView {
                            Label("No Host Connected", systemImage: "network.slash")
                        } description: {
                            Text(store.issue ?? "Connect to a Brazier host to continue.")
                        } actions: {
                            Button("Reconnect") { Task { await store.connect() } }
                        }
                    }
                case .manage:
                    ManageView(store: store)
                default:
                    ContentUnavailableView(store.surface.rawValue, systemImage: store.surface.icon,
                                           description: Text("This workspace will be available in a future native update."))
                }
            }
            .navigationTitle(store.surface == .chat
                ? (store.incognito ? "Incognito" : store.selectedConversation?.title ?? "Chat")
                : store.surface.rawValue)
            .toolbar {
                ToolbarItemGroup(placement: .primaryAction) {
                    Button { showingPalette = true } label: { Image(systemName: "command") }
                        .help("Command Palette (⌘K)")
                    Button { showingDownloads = true } label: {
                        Image(systemName: store.downloads.contains { ["pending", "queued", "running", "downloading"].contains($0.status) }
                              ? "arrow.down.circle.fill" : "arrow.down.circle")
                    }
                    .help("Downloads (⌘J)")
                }
            }
        }
        .focusedSceneValue(\.workspace, store)
        .onChange(of: store.sidebarRevision) { toggleSidebar() }
        .onChange(of: store.searchRevision) {
            columns = .all
            focusSearch = true
        }
        .task { await store.connect() }
        .task(id: store.query) {
            do {
                try await Task.sleep(for: .milliseconds(250))
                await store.reloadConversations()
            } catch {}
        }
        .task {
            while !Task.isCancelled {
                do { try await Task.sleep(for: .seconds(3)) } catch { break }
                await store.refreshDownloads()
            }
        }
        .sheet(isPresented: $showingPalette) {
            CommandPalette(store: store) { entry in
                showingPalette = false
                Task { @MainActor in
                    try? await Task.sleep(for: .milliseconds(220))
                    entry.action()
                }
            } extra: {
                [
                    .init(title: "Search Conversations", detail: "⌘F") { store.searchRevision += 1 },
                    .init(title: "Toggle Sidebar", detail: "⌘B", action: toggleSidebar),
                    .init(title: "Choose Model…", detail: "⇧⌘M") { store.openModelPicker() },
                    .init(title: "Manage", detail: "⌘,") { store.surface = .manage },
                    .init(title: "Connections…", detail: "Host profiles and pairing") { showingConnections = true },
                    .init(title: "Downloads…", detail: "⌘J") { showingDownloads = true },
                    .init(title: "Export Conversation…", detail: "Current Chat") {
                        if let chat = store.selectedConversation { export(chat) }
                    }
                ]
            }
        }
        .sheet(isPresented: $showingWelcome) {
            WelcomeView(store: store, openConnections: {
                showingWelcome = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { showingConnections = true }
            }, openDownloads: {
                showingWelcome = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { showingDownloads = true }
            })
        }
        .sheet(isPresented: $showingConnections) { ConnectionsView(store: store) }
        .sheet(isPresented: $showingDownloads) { DownloadsView(store: store) }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.json]) { result in
            Task {
                guard let client = store.client else { return }
                do {
                    let url = try result.get()
                    let access = url.startAccessingSecurityScopedResource()
                    defer { if access { url.stopAccessingSecurityScopedResource() } }
                    let chat = try await client.importConversation(Data(contentsOf: url))
                    await store.reloadConversations()
                    await store.select(chat)
                } catch { store.report(error) }
            }
        }
        .alert("Rename Conversation", isPresented: Binding(get: { rename != nil }, set: { if !$0 { rename = nil } })) {
            TextField("Title", text: $name)
            Button("Rename") {
                if let rename { Task { await store.rename(rename, to: name) } }
            }
            Button("Cancel", role: .cancel) {}
        }
        .alert("Delete this conversation?", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
            Button("Delete", role: .destructive) {
                if let deleting { Task { await store.delete(deleting) } }
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text("This cannot be undone.") }
        .confirmationDialog("Discard this incognito chat?", isPresented: $store.confirmingDiscard, titleVisibility: .visible) {
            Button("Discard Chat", role: .destructive) { store.discardPrivateChat() }
            Button("Keep Chat", role: .cancel) {}
        } message: {
            Text("Its messages are not saved in conversation history.")
        }
    }

    private func toggleSidebar() { columns = columns == .detailOnly ? .all : .detailOnly }

    private func export(_ conversation: Conversation) {
        guard let client = store.client else { return }
        let panel = NSSavePanel()
        panel.allowedContentTypes = [.json]
        panel.nameFieldStringValue = "Brazier Chat.json"
        guard panel.runModal() == .OK, let url = panel.url else { return }
        Task {
            do { try await client.exportConversation(conversation.id).write(to: url, options: .atomic) }
            catch { store.report(error) }
        }
    }
}

private struct CommandPalette: View {
    struct Entry {
        let title: String
        let detail: String
        let action: () -> Void
    }

    @State private var query = ""
    @State private var selected = 0
    @FocusState private var searchFocused: Bool
    let store: AppStore
    let run: (Entry) -> Void
    let extra: () -> [Entry]

    private var entries: [Entry] {
        let actions: [Entry] = [
            .init(title: "New Chat", detail: "⌘N") { store.newChat() },
            .init(title: store.incognito ? "Leave Incognito" : "Enter Incognito", detail: "⇧⌘I") {
                store.newChat(privateMode: !store.incognito)
            }
        ]
        return (actions + extra() + (store.enabledSurfaces + [.manage]).map { surface in
            Entry(title: surface.rawValue, detail: "Workspace") { store.surface = surface }
        } + store.models.map { model in
            Entry(title: model.id, detail: "Model") { if !store.busy { store.model = model.id; store.surface = .chat } }
        } + store.conversations.map { conversation in
            Entry(title: conversation.title, detail: "Conversation") { Task { await store.select(conversation) } }
        }).filter { query.isEmpty || "\($0.title) \($0.detail)".localizedCaseInsensitiveContains(query) }
    }

    var body: some View {
        let entries = entries
        VStack(alignment: .leading, spacing: 14) {
            TextField("Find a command", text: $query).textFieldStyle(.roundedBorder)
                .focused($searchFocused)
                .onSubmit { if entries.indices.contains(selected) { run(entries[selected]) } }
                .onKeyPress(.downArrow) { selected = min(selected + 1, max(0, entries.count - 1)); return .handled }
                .onKeyPress(.upArrow) { selected = max(0, selected - 1); return .handled }
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 3) {
                        ForEach(Array(entries.enumerated()), id: \.offset) { index, entry in
                            Button { run(entry) } label: {
                                HStack {
                                    Text(entry.title).lineLimit(1)
                                    Spacer()
                                    Text(entry.detail).foregroundStyle(.secondary)
                                }
                                .padding(6).contentShape(Rectangle())
                                .background(index == selected ? Color.accentColor.opacity(0.2) : .clear, in: RoundedRectangle(cornerRadius: 5))
                            }.buttonStyle(.plain)
                        }
                    }
                }
                .onChange(of: selected) { proxy.scrollTo(selected) }
            }
            .frame(height: 285)
        }
        .padding(20)
        .frame(width: 460)
        .onAppear { searchFocused = true }
        .onChange(of: query) { selected = 0 }
    }
}
