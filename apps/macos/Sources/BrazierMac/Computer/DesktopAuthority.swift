import AppKit
import BrazierKit
import Carbon.HIToolbox
import Darwin

@MainActor
final class DesktopAuthority {
    static let shared = DesktopAuthority()

    private var panel: NSPanel?
    private var hotKey: EventHotKeyRef?
    private var eventHandler: EventHandlerRef?
    private var marker: URL?
    private var granted: (client: BrazierClient, session: String)?
    private var generation = 0
    private var stopHandler: (() -> Void)?
    private var cleanup: Task<Void, Never>?
    private var activation: Task<Void, Error>?

    var active: Bool { granted != nil || panel != nil }

    static func chromiumExecutable() -> String? {
        for id in ["com.google.Chrome", "org.chromium.Chromium"] {
            if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: id),
               let executable = Bundle(url: url)?.executablePath,
               FileManager.default.isExecutableFile(atPath: executable) { return executable }
        }
        return nil
    }

    func begin(client: BrazierClient, session: String, emergencyStop: @escaping () -> Void) async throws {
        guard !active else { throw BrazierError.response("A desktop control session is already active.") }
        guard client.hasLocalControl else {
            throw BrazierError.response("Open Brazier on the daemon host to control its desktop.")
        }
        generation += 1
        let epoch = generation
        stopHandler = emergencyStop
        do {
            try establishIndicator()
            try writeMarker()
            granted = (client, session)
            let activation = Task { try await client.setComputerAuthority(session, active: true) }
            self.activation = activation
            try await activation.value
            if generation != epoch {
                throw CancellationError()
            }
            try Task.checkCancellation()
        } catch {
            if generation == epoch { await end() }
            throw error
        }
    }

    func end(emergency: Bool = false) async {
        if let cleanup { await cleanup.value; return }
        let revoke = granted
        let activation = self.activation
        let handler = stopHandler
        generation += 1
        stopHandler = nil
        if emergency { handler?() }
        if let marker {
            try? FileManager.default.removeItem(at: marker)
            self.marker = nil
        }
        let task = Task {
            if let revoke {
                _ = await activation?.result
                if emergency { try? await revoke.client.stopComputerSession(revoke.session) }
                do { try await revoke.client.setComputerAuthority(revoke.session, active: false) }
                catch { try? await revoke.client.revokeDesktopAuthority() }
            }
        }
        cleanup = task
        await task.value
        cleanup = nil
        self.activation = nil
        granted = nil
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let eventHandler { RemoveEventHandler(eventHandler) }
        hotKey = nil
        eventHandler = nil
        panel?.orderOut(nil)
        panel = nil
    }

    private func establishIndicator() throws {
        var event = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let target = GetApplicationEventTarget()
        let context = Unmanaged.passUnretained(self).toOpaque()
        let handlerStatus = InstallEventHandler(target, { _, _, context in
            guard let context else { return OSStatus(eventNotHandledErr) }
            MainActor.assumeIsolated {
                let safety = Unmanaged<DesktopAuthority>.fromOpaque(context).takeUnretainedValue()
                Task { await safety.end(emergency: true) }
            }
            return noErr
        }, 1, &event, context, &eventHandler)
        guard handlerStatus == noErr,
              RegisterEventHotKey(UInt32(kVK_Escape), 0, EventHotKeyID(signature: 0x42525A52, id: 1),
                                  target, 0, &hotKey) == noErr else {
            throw BrazierError.response("Could not reserve Esc for emergency stop. Desktop control was not started.")
        }
        guard let screen = NSScreen.main else { throw BrazierError.response("No macOS display is available.") }
        let width: CGFloat = 285
        let height: CGFloat = 44
        let frame = NSRect(x: screen.visibleFrame.midX - width / 2, y: screen.visibleFrame.maxY - height - 10,
                           width: width, height: height)
        let panel = NSPanel(contentRect: frame, styleMask: [.borderless, .nonactivatingPanel],
                            backing: .buffered, defer: false)
        panel.level = .screenSaver
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        panel.hidesOnDeactivate = false
        panel.ignoresMouseEvents = true
        panel.backgroundColor = .systemOrange
        let label = NSTextField(labelWithString: "Computer Use active  ·  Esc to stop")
        label.alignment = .center
        label.font = .boldSystemFont(ofSize: 14)
        label.textColor = .black
        label.frame = NSRect(x: 0, y: 12, width: width, height: 22)
        panel.contentView?.addSubview(label)
        panel.orderFrontRegardless()
        self.panel = panel
    }

    private func writeMarker() throws {
        let url = LocalDaemon.defaultDirectory.appending(path: "computer-safety-overlay.ready")
        let descriptor = open(url.path, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, S_IRUSR | S_IWUSR)
        guard descriptor >= 0 else {
            throw BrazierError.response("The safety indicator could not be registered. Stop desktop control in the other Brazier app, or revoke local authority and retry.")
        }
        close(descriptor)
        marker = url
    }
}
