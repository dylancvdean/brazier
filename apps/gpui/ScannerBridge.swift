import AppKit
import SwiftUI

// The NSWindow owns the scanner until the sheet ends. Camera frames stay in
// the shared Swift scanner. GPUI receives only the text to put in its form.
@MainActor @_cdecl("brazier_scan_pairing")
func scanPairing(_ completion: @escaping @convention(c) (UnsafePointer<CChar>?) -> Void) {
    guard let parent = NSApp.keyWindow, parent.attachedSheet == nil else {
        completion(nil)
        return
    }
    let sheet = NSWindow(contentRect: .zero, styleMask: [.titled], backing: .buffered, defer: false)
    var scanned: String?
    let finish: (String?) -> Void = { [weak sheet] code in
        guard let sheet, let parent = sheet.sheetParent else { return }
        scanned = code
        parent.endSheet(sheet)
    }
    let scanner = PairingScanner(onCancel: { finish(nil) }, onCode: { finish($0) })
    let view = NSHostingController(rootView: scanner)
    sheet.contentViewController = view
    sheet.setContentSize(view.view.fittingSize)
    parent.beginSheet(sheet) { _ in
        if let scanned, !scanned.utf8.contains(0) {
            scanned.withCString { completion($0) }
        } else {
            completion(nil)
        }
    }
}
