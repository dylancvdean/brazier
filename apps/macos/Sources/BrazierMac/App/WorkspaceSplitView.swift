import BrazierKit
import SwiftUI

/// Each workspace supplies its own history and detail inside the same shell.
struct WorkspaceSplitView<History: View, Content: View>: View {
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool
    @ViewBuilder let history: () -> History
    @ViewBuilder let content: () -> Content
    @FocusState private var focusSearch: Bool
    @State private var showingHosts = false
    @State private var connectionError: String?

    var body: some View {
        @Bindable var store = store
        NavigationSplitView(columnVisibility: $columns) {
            VStack(alignment: .leading, spacing: 9) {
                if store.surface == .chat || store.surface == .voice {
                    HStack {
                        TextField("Search conversations", text: $store.query)
                            .textFieldStyle(.roundedBorder).focused($focusSearch)
                        Button { store.newChat() } label: { Image(systemName: "square.and.pencil") }
                            .help("New Chat (⌘N)").disabled(store.busy)
                    }
                    .padding(.horizontal, 12).padding(.top, 12)
                }
                List(selection: Binding(get: {
                    store.surface == .chat && store.selection != nil
                        ? "chat:\(store.selection ?? "")" : "surface:\(store.surface.rawValue)"
                }, set: { value in
                    guard let value else { return }
                    if value.hasPrefix("surface:"), let next = Surface(rawValue: String(value.dropFirst(8))) {
                        store.surface = next
                    } else if value.hasPrefix("chat:"),
                              let chat = store.conversations.first(where: { $0.id == String(value.dropFirst(5)) }) {
                        Task { await store.select(chat) }
                    }
                })) {
                    Section("Workspace") {
                        ForEach(store.enabledSurfaces + [.manage]) { surface in
                            Label(surface.rawValue, systemImage: surface.icon)
                                .padding(.vertical, 2)
                                .tag("surface:\(surface.rawValue)")
                        }
                    }
                    history()
                }
                .listStyle(.sidebar)
                Divider()
                Button {
                    store.refreshConnectionProfiles()
                    connectionError = nil
                    showingHosts.toggle()
                } label: {
                    HStack(spacing: 9) {
                        Circle().fill(store.info == nil ? Color.secondary : .green).frame(width: 7, height: 7)
                        Text(store.profile.name).lineLimit(1)
                        Spacer()
                        Image(systemName: "chevron.up.chevron.down").foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8).contentShape(Rectangle())
                }
                .buttonStyle(.plain).help("Switch host").padding(.bottom, 7)
                .popover(isPresented: $showingHosts, arrowEdge: .trailing) { hostSelector }
            }
            .navigationSplitViewColumnWidth(min: 220, ideal: 240, max: 320)
        } detail: {
            content()
                .navigationTitle(store.surface == .chat
                    ? (store.incognito ? "Incognito" : store.selectedConversation?.title ?? "Chat")
                    : store.surface.rawValue)
        }
        .onChange(of: store.searchRevision, initial: true) {
            if store.searchRevision > 0 { focusSearch = true }
        }
    }

    private var hostSelector: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Hosts").font(.headline).padding(.horizontal, 6)
            ScrollView {
                VStack(spacing: 2) {
                    ForEach(store.profiles) { profile in
                        Button {
                            showingHosts = false
                            Task {
                                await store.connect(to: profile)
                                if let issue = store.issue {
                                    connectionError = issue
                                    showingHosts = true
                                }
                            }
                        } label: {
                            HStack(spacing: 8) {
                                Image(systemName: profile.origin == nil ? "desktopcomputer" : "network")
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(profile.name).lineLimit(1)
                                    if let origin = profile.origin {
                                        Text(origin.host() ?? origin.absoluteString)
                                            .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                                    }
                                }
                                Spacer()
                                if profile.id == store.profile.id { Image(systemName: "checkmark") }
                            }
                            .frame(maxWidth: .infinity, minHeight: 30, alignment: .leading)
                            .padding(6).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain).disabled(store.busy || store.connecting)
                    }
                }
            }
            .frame(height: min(CGFloat(store.profiles.count) * 48, 280))
            if let connectionError {
                Text(connectionError).font(.caption).foregroundStyle(.orange).textSelection(.enabled)
            }
            Divider()
            Button("Manage Connections…", systemImage: "gearshape") {
                showingHosts = false
                DispatchQueue.main.async { showingConnections = true }
            }
            .buttonStyle(.plain).padding(6)
        }
        .padding(10).frame(width: 260)
    }
}
