import AppKit
import Sparkle
import SwiftUI

@MainActor
final class DesktopDelegate: NSObject, NSApplicationDelegate {
    let daemon = LocalDaemon()
    private(set) lazy var store = AppStore(daemon: daemon)
    let workspaceWindow = WorkspaceWindow()
    private var finishingCleanup = false

    override init() {
        super.init()
        workspaceWindow.onClose = { [weak self] in
            self?.store.workspaceWillClose.send()
        }
    }

    func applicationWillFinishLaunching(_ notification: Notification) {
        // The ember palette is designed for true black; sheets and popovers follow.
        NSApp.appearance = NSAppearance(named: .darkAqua)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        !workspaceWindow.reopenIfHidden()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if finishingCleanup { return .terminateLater }
        let cleanup = store.takeAttachmentCleanup()
        guard cleanup != nil || DesktopAuthority.shared.active else { return .terminateNow }
        finishingCleanup = true
        let timeout = Task {
            try? await Task.sleep(for: .seconds(3))
            if !Task.isCancelled { finishTermination(sender) }
        }
        Task {
            await DesktopAuthority.shared.end(emergency: true)
            await cleanup?()
            timeout.cancel()
            finishTermination(sender)
        }
        return .terminateLater
    }

    private func finishTermination(_ sender: NSApplication) {
        guard finishingCleanup else { return }
        finishingCleanup = false
        sender.reply(toApplicationShouldTerminate: true)
    }

    func applicationWillTerminate(_ notification: Notification) {
        daemon.shutdown()
    }
}

@main
struct BrazierApp: App {
    @NSApplicationDelegateAdaptor(DesktopDelegate.self) private var delegate
    @State private var showingPalette = false
    @State private var showingWelcome = false
    @State private var showingConnections = false
    @State private var showingDownloads = false
    @AppStorage("finishedWelcome") private var finishedWelcome = false

    private let updaterDelegate = BrazierUpdaterUserDriverDelegate()
    private let updater: SPUStandardUpdaterController?

    init() {
        if let key = Bundle.main.object(forInfoDictionaryKey: "SUPublicEDKey") as? String, !key.isEmpty {
            updater = SPUStandardUpdaterController(
                startingUpdater: true,
                updaterDelegate: nil,
                userDriverDelegate: updaterDelegate
            )
        } else {
            updater = nil
        }
    }

    var body: some Scene {
        Window("Brazier Native", id: "main") {
            WorkspaceRoot(store: delegate.store, showingPalette: $showingPalette, showingWelcome: $showingWelcome,
                          showingConnections: $showingConnections, showingDownloads: $showingDownloads)
                .frame(minWidth: 820, minHeight: 560)
                .preferredColorScheme(.dark)
                .tint(Theme.accent)
                .groupBoxStyle(EmberGroupBoxStyle())
                .background(WorkspaceWindowReader(workspace: delegate.workspaceWindow))
                .onAppear {
                    UpdaterHolder.updater = updater?.updater
                    if !finishedWelcome { showingWelcome = true }
                }
        }
        .defaultSize(width: 1080, height: 720)
        .commands {
            WorkspaceCommands(showingPalette: $showingPalette, showingWelcome: $showingWelcome,
                              showingConnections: $showingConnections, showingDownloads: $showingDownloads,
                              workspaceWindow: delegate.workspaceWindow, updater: updater)
        }
    }
}

struct WorkspaceCommands: Commands {
    @FocusedValue(\.workspace) private var store
    @Binding var showingPalette: Bool
    @Binding var showingWelcome: Bool
    @Binding var showingConnections: Bool
    @Binding var showingDownloads: Bool
    let workspaceWindow: WorkspaceWindow
    let updater: SPUStandardUpdaterController?

    var body: some Commands {
        CommandGroup(after: .appInfo) {
            if let updater {
                Button("Check for Updates…") { updater.checkForUpdates(nil) }
            }
        }
        CommandGroup(replacing: .newItem) {
            Button("New Chat") { store?.newChat() }
                .keyboardShortcut("n")
                .disabled(store == nil)
            Button("New Incognito Chat") { store?.newChat(privateMode: true) }
                .keyboardShortcut("n", modifiers: [.command, .shift])
                .disabled(store == nil)
        }
        CommandGroup(after: .windowArrangement) {
            Button("Show Main Window") { workspaceWindow.show() }
        }
        CommandMenu("Workspace") {
            Button("Find Conversations") { store?.searchRevision += 1 }.keyboardShortcut("f").disabled(store == nil)
            Button("Toggle Sidebar") { store?.sidebarRevision += 1 }.keyboardShortcut("b").disabled(store == nil)
            Button("Choose Model…") {
                store?.openModelPicker()
            }.keyboardShortcut("m", modifiers: [.command, .shift])
                .disabled(store == nil)
            Button("Unload Loaded Model") {
                store?.unloadCurrentModel()
            }.disabled(store?.client == nil || store?.busy == true)
            Button("Toggle Incognito") {
                if let store { store.newChat(privateMode: !store.incognito) }
            }.keyboardShortcut("i", modifiers: [.command, .shift])
                .disabled(store == nil)
            Button("Command Palette…") { showingPalette = true }.keyboardShortcut("k").disabled(store == nil)
            Button("Manage") { store?.surface = .manage }.keyboardShortcut(",").disabled(store == nil)
            Button("Connections…") { showingConnections = true }.disabled(store == nil)
            Button("Downloads…") { showingDownloads = true }.keyboardShortcut("j").disabled(store == nil)
            Button("Stop Response") { store?.stop() }.keyboardShortcut(".").disabled(store?.busy != true)
            Divider()
            ForEach(Array((store?.enabledSurfaces ?? Surface.shortcutOrder).enumerated()), id: \.element) { index, surface in
                Button(surface.rawValue) { store?.surface = surface }
                    .keyboardShortcut(KeyEquivalent(Character(String(index + 1))))
                    .disabled(store == nil)
            }
        }
        CommandGroup(replacing: .help) {
            Button("Welcome to Brazier Native") {
                workspaceWindow.show()
                showingWelcome = true
            }
        }
    }
}

private final class BrazierUpdaterUserDriverDelegate: NSObject, SPUStandardUserDriverDelegate {
    private let versionDisplay = BrazierVersionDisplay()

    func standardUserDriverRequestsVersionDisplayer() -> (any SUVersionDisplay)? {
        versionDisplay
    }
}

/// Ensures Sparkle alerts show the full prerelease version from `BrazierVersion`
/// (e.g. `0.5.1-beta.4`) instead of the stripped numeric `CFBundleShortVersionString`.
private final class BrazierVersionDisplay: NSObject, SUVersionDisplay {
    private var installedDisplayVersion: String? {
        Bundle.main.object(forInfoDictionaryKey: "BrazierVersion") as? String
    }

    func formatUpdateVersion(
        fromUpdate update: SUAppcastItem,
        andBundleDisplayVersion inOutBundleDisplayVersion: AutoreleasingUnsafeMutablePointer<NSString>,
        withBundleVersion bundleVersion: String
    ) -> String {
        if let full = installedDisplayVersion, !full.isEmpty {
            inOutBundleDisplayVersion.pointee = full as NSString
        }
        return update.displayVersionString
    }

    func formatBundleDisplayVersion(
        _ bundleDisplayVersion: String,
        withBundleVersion bundleVersion: String,
        matchingUpdate: SUAppcastItem?
    ) -> String {
        if let full = installedDisplayVersion, !full.isEmpty {
            return full
        }
        return bundleDisplayVersion
    }
}

private struct WorkspaceFocus: FocusedValueKey { typealias Value = AppStore }
extension FocusedValues {
    var workspace: AppStore? {
        get { self[WorkspaceFocus.self] }
        set { self[WorkspaceFocus.self] = newValue }
    }
}
