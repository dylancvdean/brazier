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
    @AppStorage("manageSection") private var manageSection: ManageSection = .library

    var body: some View {
        @Bindable var store = store
        NavigationSplitView(columnVisibility: $columns) {
            VStack(alignment: .leading, spacing: 10) {
                if store.surface == .chat || store.surface == .voice {
                    Button { store.newChat() } label: {
                        Label("New chat", systemImage: "plus")
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .buttonStyle(EmberSidebarButtonStyle())
                    .help("New Chat (⌘N)").disabled(store.busy)
                    .padding(.horizontal, 10).padding(.top, 10)
                    HStack(spacing: 6) {
                        Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
                        TextField("Search conversations", text: $store.query)
                            .textFieldStyle(.plain).focused($focusSearch)
                    }
                    .font(.system(size: 12))
                    .padding(.horizontal, 9).padding(.vertical, 6)
                    .emberCard(7, fill: Theme.bg, stroke: focusSearch ? Theme.accent.opacity(0.5) : Theme.line)
                    .padding(.horizontal, 10)
                }
                List(selection: Binding(get: {
                    if store.surface == .manage { return "manage:\(manageSection.rawValue)" }
                    return store.surface == .chat && store.selection != nil
                        ? "chat:\(store.selection ?? "")" : "surface:\(store.surface.rawValue)"
                }, set: { value in
                    guard let value else { return }
                    if value.hasPrefix("surface:"), let next = Surface(rawValue: String(value.dropFirst(8))) {
                        store.surface = next
                    } else if value.hasPrefix("manage:"), let next = ManageSection(rawValue: String(value.dropFirst(7))) {
                        manageSection = next
                    } else if value.hasPrefix("chat:"),
                              let chat = store.conversations.first(where: { $0.id == String(value.dropFirst(5)) }) {
                        Task { await store.select(chat) }
                    }
                })) {
                    history()
                }
                .listStyle(.sidebar)
                .scrollContentBackground(.hidden)
                Rectangle().fill(Theme.line).frame(height: 1)
                Button {
                    store.refreshConnectionProfiles()
                    connectionError = nil
                    showingHosts.toggle()
                } label: {
                    HStack(spacing: 9) {
                        Circle().fill(store.info == nil ? Theme.muted : .green).frame(width: 7, height: 7)
                            .shadow(color: store.info == nil ? .clear : .green.opacity(0.6), radius: 3)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(store.profile.name).lineLimit(1).foregroundStyle(Theme.text)
                            Text(store.info == nil ? (store.connecting ? "Connecting…" : "Offline") : "Connected")
                                .font(.system(size: 10.5)).foregroundStyle(Theme.muted)
                        }
                        Spacer()
                        Image(systemName: "chevron.up.chevron.down").foregroundStyle(Theme.muted)
                    }
                    .font(.system(size: 12))
                    .padding(.horizontal, 10).padding(.vertical, 7)
                    .emberCard(8)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain).help("Switch host").padding(.horizontal, 10).padding(.bottom, 10)
                .popover(isPresented: $showingHosts, arrowEdge: .trailing) { hostSelector }
            }
            .background(Theme.sidebar)
            .navigationSplitViewColumnWidth(min: 220, ideal: 248, max: 320)
        } detail: {
            content()
                .background(Theme.glow)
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
        .emberPopover()
    }
}
