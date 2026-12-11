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
    @State private var rename: Conversation?
    @State private var name = ""
    @State private var deleting: Conversation?
    @State private var importing = false
    @State private var columns: NavigationSplitViewVisibility = .all

    var body: some View {
        @Bindable var store = store
        VStack(spacing: 0) {
            dreamBanner
            workspace
        }
            .background(Theme.glow)
            .toolbar {
                ToolbarItem(placement: .navigation) {
                    ModeSwitcher(surfaces: store.enabledSurfaces, selection: Binding(
                        get: { store.surface }, set: { store.surface = $0 }))
                }
                .emberToolbarItemBackground()
                ToolbarItem(placement: .primaryAction) {
                    HStack(spacing: 2) {
                        let downloading = store.downloads.contains { ["pending", "queued", "running", "downloading"].contains($0.status) }
                        Button { showingPalette = true } label: { Image(systemName: "command") }
                            .buttonStyle(EmberToolbarIconButtonStyle())
                            .help("Command Palette (⌘K)")
                        Button { showingDownloads = true } label: {
                            Image(systemName: downloading ? "arrow.down.circle.fill" : "arrow.down.circle")
                        }
                        .buttonStyle(EmberToolbarIconButtonStyle(active: downloading))
                        .help("Downloads (⌘J)")
                        Button { store.surface = store.surface == .manage ? .chat : .manage } label: {
                            Image(systemName: "slider.horizontal.3")
                        }
                        .buttonStyle(EmberToolbarIconButtonStyle(active: store.surface == .manage))
                        .help("Manage (⌘,)")
                    }
                    .padding(2)
                    .emberControlGroup()
                }
                .emberToolbarItemBackground()
            }
            .emberToolbarBackground()
        .focusedSceneValue(\.workspace, store)
        .onReceive(store.workspaceWillClose) { store.resolveConnectionDiscard(false) }
        .onDisappear { store.resolveConnectionDiscard(false) }
        .onChange(of: store.sidebarRevision) { toggleSidebar() }
        .onChange(of: store.searchRevision) {
            store.surface = .chat
            columns = .all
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
        .overlay {
            if showingPalette {
                DismissibleCommandOverlay(isPresented: $showingPalette) { commandPalette }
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
        .alert("Discard this incognito chat?", isPresented: Binding(
            get: { store.confirmingConnectionDiscard && !showingConnections },
            set: { store.confirmingConnectionDiscard = $0 }
        )) {
            Button("Keep Chat", role: .cancel) { store.resolveConnectionDiscard(false) }
            Button("Discard and Connect", role: .destructive) { store.resolveConnectionDiscard(true) }
        } message: {
            Text("Switching the connection will clear your unsaved incognito messages and attachments.")
        }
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

    @ViewBuilder private var dreamBanner: some View {
        if store.dreamPromptOpen {
            HStack(spacing: 10) {
                Image(systemName: "brain").foregroundStyle(Color.accentColor)
                Text("Dream with \(store.model)? It merges and prunes memories from recent chats.")
                    .lineLimit(2)
                Spacer()
                Button("Dream") { store.runDream() }
                    .buttonStyle(EmberPrimaryButtonStyle()).controlSize(.small)
                Button("Not Now") { store.declineDream() }
                    .controlSize(.small)
            }
            .font(.callout)
            .padding(.horizontal, 14).padding(.vertical, 8)
            .background(Theme.accentDark.opacity(0.6))
            Rectangle().fill(Theme.line).frame(height: 1)
        } else if let status = store.dreamStatus {
            HStack(spacing: 10) {
                if store.dreaming {
                    ProgressView().controlSize(.small)
                } else {
                    Image(systemName: "brain").foregroundStyle(Color.accentColor)
                }
                Text(status).lineLimit(1)
                Spacer()
                if store.dreaming {
                    Button("Stop") { store.cancelDream() }.controlSize(.small)
                } else {
                    Button { store.dismissDreamStatus() } label: { Image(systemName: "xmark") }
                        .buttonStyle(.borderless)
                        .help("Dismiss")
                }
            }
            .font(.callout)
            .padding(.horizontal, 14).padding(.vertical, 8)
            .background(Theme.panel)
            Rectangle().fill(Theme.line).frame(height: 1)
        }
    }

    @ViewBuilder private var workspace: some View {
        switch store.surface {
        case .zots:
            ZotsWorkspace(store: store, columns: $columns, showingConnections: $showingConnections)
                .id(store.profile.id)
        case .agent:
            AgentWorkspace(store: store, columns: $columns, showingConnections: $showingConnections)
                .id(store.profile.id)
        case .computer:
            ComputerWorkspace(store: store, columns: $columns, showingConnections: $showingConnections)
                .id(store.profile.id)
        case .generate:
            if let client = store.client {
                GenerateView(client: client, store: store, columns: $columns, showingConnections: $showingConnections) {
                    showingDownloads = true
                }.id(store.profile.id)
            } else {
                WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
                    EmptyView()
                } content: { disconnected }
            }
        case .chat, .voice, .manage:
            WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
                if store.surface == .manage { ManageSidebarSections() } else { conversationHistory }
            } content: {
                switch store.surface {
                case .chat: ChatView(store: store) { showingDownloads = true }
                case .voice:
                    #if BRAZIER_VOICE
                    if let client = store.client {
                        VoiceView(store: store, client: client) { showingDownloads = true }.id(store.profile.id)
                    } else { disconnected }
                    #else
                    ChatView(store: store) { showingDownloads = true }
                    #endif
                default: ManageView(store: store, embeddedInSidebar: columns != .detailOnly)
                }
            }
        }
    }

    @ViewBuilder private var disconnected: some View {
        if store.connecting { ProgressView("Connecting to Brazier…") }
        else {
            ContentUnavailableView {
                Label("No Host Connected", systemImage: "network.slash")
            } description: {
                Text(store.issue ?? "Connect to a Brazier host to continue.")
            } actions: {
                Button("Reconnect") { Task { await store.connect() } }
            }
        }
    }

    private var conversationHistory: some View {
        Section {
            if store.conversations.isEmpty {
                Text(store.query.isEmpty ? "No saved chats yet" : "No matches")
                    .font(.subheadline).foregroundStyle(.secondary)
            }
            ForEach(store.conversations) { conversation in
                Text(conversation.title)
                    .lineLimit(1)
                    .padding(.vertical, 1)
                    .tag("chat:\(conversation.id)")
                    .selectionDisabled(store.busy)
                    .contextMenu {
                        Button("Rename…") { rename = conversation; name = conversation.title }
                        Button("Export…") { export(conversation) }
                        Divider()
                        Button("Delete…", role: .destructive) { deleting = conversation }
                    }
            }
        } header: {
            HStack {
                Text("Recent")
                Spacer()
                Button("Import Chat", systemImage: "square.and.arrow.up") { importing = true }
                    .labelStyle(.iconOnly).buttonStyle(.plain)
                    .disabled(store.client == nil || store.busy || store.incognito)
            }
        }
    }

    private var commandPalette: some View {
        CommandPalette(store: store) { entry in
            showingPalette = false
            entry.action()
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
                },
                .init(title: "Run Dreaming Now", detail: "Consolidate chat memories") { store.runDream() },
                .init(title: "Unload Loaded Model", detail: "Free GPU / system memory") { store.unloadCurrentModel() }
            ]
        }
    }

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
                                    Text(entry.title).fixedSize(horizontal: false, vertical: true)
                                    Spacer()
                                    Text(entry.detail).foregroundStyle(.secondary).fixedSize()
                                }
                                .padding(.horizontal, 8).padding(.vertical, 6).contentShape(Rectangle())
                                .background(index == selected ? Theme.accentDark : .clear, in: RoundedRectangle(cornerRadius: 6))
                                .foregroundStyle(index == selected ? Theme.accent : Theme.text)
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
        .emberPopover()
        .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(Theme.lineStrong))
        .shadow(color: .black.opacity(0.5), radius: 24, y: 10)
        .onAppear { searchFocused = true }
        .onChange(of: query) { selected = 0 }
    }
}
