import AppKit
import BrazierKit
import SwiftUI
import Sparkle

enum ManageSection: String, CaseIterable, Identifiable {
    case library = "Model Library", recommended = "Recommended", discover = "Download Models",
         runtimes = "Runtimes", engine = "Engine Settings",
         modes = "Workspace Modes", automations = "Automations", chat = "Chat", agent = "Agent", computer = "Computer Use", generate = "Generate", voice = "Voice", websearch = "Web Search", knowledge = "Knowledge", mcp = "MCP Servers", server = "OpenAI Server",
         remote = "Remote Servers", pairing = "Pairing", users = "Users & Devices",
         connections = "Connections", customization = "Customization", support = "Support"

    var id: Self { self }

    var icon: String {
        switch self {
        case .library: "books.vertical"
        case .recommended: "star"
        case .discover: "arrow.down.circle"
        case .runtimes: "shippingbox"
        case .engine: "gearshape.2"
        case .modes: "square.grid.2x2"
        case .automations: "clock.arrow.2.circlepath"
        case .chat: "bubble.left.and.text.bubble.right"
        case .agent: "cpu"
        case .computer: "desktopcomputer"
        case .generate: "sparkles"
        case .voice: "waveform"
        case .customization: "paintpalette"
        case .support: "lifepreserver"
        case .server: "key"
        case .websearch: "globe"
        case .knowledge: "book.closed"
        case .mcp: "puzzlepiece.extension"
        case .remote: "cloud"
        case .pairing: "qrcode"
        case .users: "person.2"
        case .connections: "point.3.connected.trianglepath.dotted"
        }
    }

    static let groups: [(String, [ManageSection])] = [
        ("Models & Engine", [.library, .recommended, .discover, .runtimes, .engine]),
        ("Workspace Modes", [.modes, .automations, .chat, .agent, .computer, .generate, .voice]),
        ("Integrations & API", [.websearch, .knowledge, .mcp, .remote, .server]),
        ("Access", [.pairing, .users, .connections]),
        ("App", [.customization, .support])
    ].map { ($0.0, $0.1.filter { $0 != .voice || BuildFeatures.voice }) }
}

@MainActor enum UpdaterHolder {
    static var updater: SPUUpdater?
}

struct ManageView: View {
    let store: AppStore
    /// When the workspace sidebar already lists the sections, show only the detail.
    var embeddedInSidebar = false
    @AppStorage("manageSection") private var section: ManageSection = .library

    var body: some View {
        GeometryReader { geometry in
            let compact = geometry.size.width < 780
            let layout = compact ? AnyLayout(VStackLayout(spacing: 0)) : AnyLayout(HStackLayout(spacing: 0))
            layout {
                if !embeddedInSidebar {
                    if compact { sectionPicker } else { sidebar }
                    Rectangle()
                        .fill(Theme.line)
                        .frame(width: compact ? nil : 1, height: compact ? 1 : nil)
                }
                Group {
                    if section == .customization {
                        CustomizationSection(updater: UpdaterHolder.updater)
                    } else if let client = store.client {
                        detail(client).id("\(store.profile.id)-\(section.rawValue)")
                    } else {
                        ContentUnavailableView("Not Connected", systemImage: "bolt.horizontal.circle",
                                               description: Text(store.issue ?? "Connect to a Brazier host to manage it."))
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }

    private var sidebar: some View {
        List {
            ForEach(ManageSection.groups, id: \.0) { title, sections in
                Section(title) {
                    ForEach(sections) { item in
                        ManageSidebarRow(item: item, selection: $section)
                    }
                }
            }
        }
        .listStyle(.sidebar)
        .scrollContentBackground(.hidden)
        .background(Theme.sidebar)
        .frame(width: 210)
    }

    private var sectionPicker: some View {
        HStack {
            Picker("Manage section", selection: $section) {
                ForEach(ManageSection.groups, id: \.0) { title, sections in
                    Section(title) {
                        ForEach(sections) { item in Label(item.rawValue, systemImage: item.icon).tag(item) }
                    }
                }
            }
            .pickerStyle(.menu)
            .labelsHidden()
            Spacer()
        }
        .padding(.horizontal, 20)
        .padding(.vertical, 8)
    }

    @ViewBuilder private func detail(_ client: BrazierClient) -> some View {
        switch section {
        case .library: LibrarySection(store: store, client: client)
        case .recommended: RecommendedSection(store: store, client: client)
        case .discover: DiscoverSection(store: store, client: client)
        case .runtimes: RuntimesSection(store: store, client: client)
        case .engine: EngineSettingsSection(store: store, client: client)
        case .modes: WorkspaceModesSection(store: store, client: client)
        case .automations: AutomationsSection(store: store, client: client)
        case .chat: ChatMemorySection(store: store, client: client) { section = .automations }
        case .agent: AgentSettingsSection(client: client)
        case .computer: ComputerSettingsSection(client: client)
        case .generate: GenerateSettingsSection(client: client)
        case .voice:
            #if BRAZIER_VOICE
            VoiceSettingsSection(client: client)
            #else
            ChatMemorySection(store: store, client: client) { section = .automations }
            #endif
        case .customization: CustomizationSection(updater: UpdaterHolder.updater)
        case .support: SupportSection(store: store)
        case .server: ServerSection(store: store)
        case .websearch: WebSearchSection(client: client)
        case .knowledge: KnowledgeSection(client: client)
        case .mcp: MCPSection(client: client)
        case .remote: RemoteServersSection(store: store, client: client)
        case .pairing: InviteHostView(store: store)
        case .users: UsersSection(store: store, client: client)
        case .connections: ConnectionsView(store: store, embedded: true)
        }
    }
}

/// Runs one host action at a time and keeps its error for the section to show.
@MainActor @Observable
final class Activity {
    var running: String?
    var issue: String?
    var notice: String?

    func callAsFunction(_ label: String = "working", _ action: @escaping @MainActor () async throws -> Void) {
        guard running == nil else { return }
        running = label
        issue = nil
        notice = nil
        Task { @MainActor in
            defer { running = nil }
            do { try await action() } catch is CancellationError {} catch { issue = error.localizedDescription }
        }
    }

    func isRunning(_ label: String) -> Bool { running == label }
}

struct ActivityFooter: View {
    let activity: Activity

    var body: some View {
        if let issue = activity.issue {
            Label(issue, systemImage: "exclamationmark.triangle").foregroundStyle(.orange).textSelection(.enabled)
        }
        if let notice = activity.notice {
            Label(notice, systemImage: "checkmark.circle").foregroundStyle(.secondary)
        }
    }
}

struct SectionHeader: View {
    let title: String
    let summary: String
    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(title).font(.system(size: 18, weight: .semibold)).foregroundStyle(Theme.text)
            Text(summary).font(.system(size: 12)).foregroundStyle(Theme.muted)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Manage's section list, shown in the workspace sidebar instead of a second column.
struct ManageSidebarSections: View {
    @AppStorage("manageSection") private var section: ManageSection = .library

    var body: some View {
        ForEach(ManageSection.groups, id: \.0) { title, sections in
            Section(title) {
                ForEach(sections) { item in
                    ManageSidebarRow(item: item, selection: $section)
                }
            }
        }
    }
}

/// Draw the selection ourselves: AppKit's sidebar selection material otherwise
/// paints over listRowBackground using the system accent rather than our choice.
private struct ManageSidebarRow: View {
    let item: ManageSection
    @Binding var selection: ManageSection
    @State private var hovering = false

    var body: some View {
        let active = selection == item
        Button { selection = item } label: {
            HStack(spacing: 9) {
                Image(systemName: item.icon).frame(width: 16).foregroundStyle(Theme.accent)
                Text(item.rawValue).lineLimit(1)
                Spacer(minLength: 0)
            }
            .font(.system(size: 12.5, weight: active ? .semibold : .regular))
            .foregroundStyle(active ? Theme.accent : hovering ? Theme.text : Theme.soft)
            .padding(.horizontal, 9).padding(.vertical, 7)
            .background(active ? Theme.accentDark : hovering ? Theme.hover : .clear,
                        in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .pointingHandCursor()
        .onHover { hovering = $0 }
        .accessibilityAddTraits(active ? .isSelected : [])
        .selectionDisabled()
        .listRowInsets(EdgeInsets(top: 1, leading: 6, bottom: 1, trailing: 6))
        .listRowBackground(Color.clear)
    }
}

struct ProgressRow: View {
    let event: ProgressEvent
    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            if let fraction = event.fraction { ProgressView(value: fraction) } else { ProgressView().controlSize(.small) }
            Text(event.message ?? event.phase.replacingOccurrences(of: "_", with: " ").capitalized)
                .font(.caption).foregroundStyle(.secondary).lineLimit(2)
        }
    }
}

struct WarningBox: View {
    let text: String
    var body: some View {
        Label { Text(text) } icon: { Image(systemName: "exclamationmark.shield").foregroundStyle(.orange) }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.orange.opacity(0.08), in: RoundedRectangle(cornerRadius: 8))
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.orange.opacity(0.25)))
    }
}

func bytes(_ value: Int64?) -> String {
    value.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) } ?? "Unknown size"
}

@MainActor func choosePath(directories: Bool = false, files: Bool = true, types: [String] = []) -> String? {
    let panel = NSOpenPanel()
    panel.canChooseDirectories = directories
    panel.canChooseFiles = files
    panel.allowsMultipleSelection = false
    if !types.isEmpty { panel.allowedContentTypes = types.compactMap { .init(filenameExtension: $0) } }
    return panel.runModal() == .OK ? panel.url?.path : nil
}
