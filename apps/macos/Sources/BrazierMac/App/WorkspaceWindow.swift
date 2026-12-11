import AppKit
import SwiftUI

@MainActor
final class WorkspaceWindow: NSObject, NSWindowDelegate {
    private weak var window: NSWindow?
    private weak var originalDelegate: NSWindowDelegate?
    var onClose: (() -> Void)?

    func attach(_ window: NSWindow) {
        guard window.delegate !== self else { return }
        if self.window?.delegate === self {
            self.window?.delegate = originalDelegate
        }
        self.window = window
        originalDelegate = window.delegate
        window.delegate = self
        window.titlebarAppearsTransparent = true
        window.backgroundColor = .black
        window.titleVisibility = .hidden
    }

    func show() {
        guard let window else { return }
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
    }

    func reopenIfHidden() -> Bool {
        guard let window, !window.isVisible else { return false }
        show()
        return true
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard sender.attachedSheet == nil,
              originalDelegate?.windowShouldClose?(sender) != false else { return false }
        // Ordering out preserves the SwiftUI workspace, including its view-local state.
        onClose?()
        sender.orderOut(nil)
        return false
    }

    nonisolated override func responds(to selector: Selector!) -> Bool {
        super.responds(to: selector) ||
            MainActor.assumeIsolated { originalDelegate?.responds(to: selector) == true }
    }

    nonisolated override func forwardingTarget(for selector: Selector!) -> Any? {
        MainActor.assumeIsolated { originalDelegate } ?? super.forwardingTarget(for: selector)
    }
}

struct WorkspaceWindowReader: NSViewRepresentable {
    let workspace: WorkspaceWindow

    func makeNSView(context: Context) -> WindowReader { WindowReader(workspace: workspace) }
    func updateNSView(_ nsView: WindowReader, context: Context) {}

    final class WindowReader: NSView {
        let workspace: WorkspaceWindow

        init(workspace: WorkspaceWindow) {
            self.workspace = workspace
            super.init(frame: .zero)
        }

        required init?(coder: NSCoder) { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let window { workspace.attach(window) }
        }
    }
}
