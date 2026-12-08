import AppKit
import BrazierKit
import SwiftUI

struct WorkspaceRoot: View {
    @State private var store: AppStore
    @Binding var showingPalette: Bool
    @Binding var showingWelcome: Bool
    @Binding var showingConnections: Bool
    @Binding var showingDownloads: Bool
    @FocusState private var focusSearch: Bool
    @State private var rename: Conversation?
    @State private var name = ""

    init(daemon: LocalDaemon, showingPalette: Binding<Bool>, showingWelcome: Binding<Bool>,
         showingConnections: Binding<Bool>, showingDownloads: Binding<Bool>) {
        _store = State(initialValue: AppStore(daemon: daemon))
        _showingPalette = showingPalette
        _showingWelcome = showingWelcome
        _showingConnections = showingConnections
        _showingDownloads = showingDownloads
    }

    var body: some View {
        @Bindable var store = store
        NavigationSplitView {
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
                        ForEach(Surface.allCases) { surface in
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
                    Section("Conversations") {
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
                                Button("Delete", role: .destructive) { Task { await store.delete(conversation) } }
                            }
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
                if store.surface == .chat {
                    ChatView(store: store) { showingDownloads = true }
                } else {
                    ContentUnavailableView(store.surface.rawValue, systemImage: store.surface.icon,
                                           description: Text("This workspace will be available in a future native update."))
                }
            }
            .navigationTitle(store.surface == .chat
                ? (store.incognito ? "Incognito" : store.conversations.first { $0.id == store.selection }?.title ?? "Chat")
                : store.surface.rawValue)
            .toolbar {
                ToolbarItemGroup(placement: .primaryAction) {
                    Button { showingPalette = true } label: { Image(systemName: "command") }
                        .help("Command Palette (⌘K)")
                    Button { showingDownloads = true } label: {
                        Image(systemName: store.downloads.contains { ["queued", "running"].contains($0.status) }
                              ? "arrow.down.circle.fill" : "arrow.down.circle")
                    }
                    .help("Downloads (⌘J)")
                }
            }
        }
        .focusedSceneValue(\.workspace, store)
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
            CommandPalette(store: store) {
                showingPalette = false
                focusSearch = true
            }
        }
        .sheet(isPresented: $showingWelcome) {
            WelcomeView {
                showingWelcome = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { showingConnections = true }
            }
        }
        .sheet(isPresented: $showingConnections) { ConnectionsView(store: store) }
        .sheet(isPresented: $showingDownloads) { DownloadsView(store: store) }
        .alert("Rename Conversation", isPresented: Binding(get: { rename != nil }, set: { if !$0 { rename = nil } })) {
            TextField("Title", text: $name)
            Button("Rename") {
                if let rename { Task { await store.rename(rename, to: name) } }
            }
            Button("Cancel", role: .cancel) {}
        }
        .confirmationDialog("Discard this incognito chat?", isPresented: $store.confirmingDiscard, titleVisibility: .visible) {
            Button("Discard Chat", role: .destructive) { store.discardPrivateChat() }
            Button("Keep Chat", role: .cancel) {}
        } message: {
            Text("Its messages are not saved in conversation history.")
        }
    }
}

private struct CommandPalette: View {
    @Environment(\.dismiss) private var dismiss
    @State private var query = ""
    let store: AppStore
    let search: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            TextField("Find a command", text: $query).textFieldStyle(.roundedBorder)
            let choices = ["New Chat", "New Incognito Chat", "Search Conversations"] + Surface.allCases.map(\.rawValue)
            VStack(alignment: .leading, spacing: 3) {
                ForEach(choices.filter { query.isEmpty || $0.localizedCaseInsensitiveContains(query) }, id: \.self) { choice in
                    Button {
                        dismiss()
                        switch choice {
                        case "New Chat": store.newChat()
                        case "New Incognito Chat": store.newChat(privateMode: true)
                        case "Search Conversations": search()
                        default: if let surface = Surface(rawValue: choice) { store.surface = surface }
                        }
                    } label: {
                        Text(choice).frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 5)
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(20)
        .frame(width: 390)
    }
}
