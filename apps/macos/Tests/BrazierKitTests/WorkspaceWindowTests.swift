import AppKit
import XCTest
@testable import BrazierMac

final class WorkspaceWindowTests: XCTestCase {
    func testCloseOrdersOutAndReopenRestoresTheSameWindow() async {
        await MainActor.run {
            _ = NSApplication.shared
            let delegate = DesktopDelegate()
            let window = TestWindow()
            delegate.workspaceWindow.attach(window)
            var closeCount = 0
            let observations = delegate.store.workspaceWillClose.sink { closeCount += 1 }

            XCTAssertFalse(delegate.applicationShouldTerminateAfterLastWindowClosed(.shared))
            window.performClose(nil)
            XCTAssertFalse(window.isVisible)
            XCTAssertEqual(closeCount, 1)
            XCTAssertEqual(delegate.applicationShouldTerminate(.shared), .terminateNow)

            XCTAssertFalse(delegate.applicationShouldHandleReopen(.shared, hasVisibleWindows: false))
            XCTAssertTrue(window.isVisible)
            XCTAssertTrue(delegate.applicationShouldHandleReopen(.shared, hasVisibleWindows: true))
            withExtendedLifetime(observations) {}
        }
    }

    func testPreservesOriginalWindowDelegate() async {
        await MainActor.run {
            _ = NSApplication.shared
            let window = TestWindow()
            let original = OriginalDelegate()
            window.delegate = original
            let workspace = WorkspaceWindow()
            workspace.attach(window)

            window.performClose(nil)
            XCTAssertTrue(window.isVisible)
            window.delegate?.windowDidResize?(Notification(name: NSWindow.didResizeNotification, object: window))
            XCTAssertTrue(original.resized)
        }
    }
}

private final class TestWindow: NSWindow {
    private var orderedIn = true
    override var isVisible: Bool { orderedIn }
    override func orderOut(_ sender: Any?) { orderedIn = false }
    override func makeKeyAndOrderFront(_ sender: Any?) { orderedIn = true }

    init() {
        super.init(contentRect: .zero, styleMask: [.titled, .closable], backing: .buffered, defer: true)
    }
}

private final class OriginalDelegate: NSObject, NSWindowDelegate {
    var resized = false
    func windowShouldClose(_ sender: NSWindow) -> Bool { false }
    func windowDidResize(_ notification: Notification) { resized = true }
}
