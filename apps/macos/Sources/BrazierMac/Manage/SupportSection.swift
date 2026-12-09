import AppKit
import BrazierKit
import SwiftUI

struct SupportSection: View {
    let store: AppStore

    private var appVersion: String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "development"
        return short
    }

    private var diagnostics: String {
        [
            "Brazier Native \(appVersion)",
            "macOS \(ProcessInfo.processInfo.operatingSystemVersionString)",
            "Host: \(store.info?.version ?? "not connected") (\(store.profile.origin == nil ? "this Mac" : "remote"))"
        ].joined(separator: "\n")
    }

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Support", summary: "Report a problem and collect the details that help fix it.")
            }
            Section("About") {
                LabeledContent("App", value: "Brazier Native \(appVersion)")
                LabeledContent("Host", value: store.info?.version ?? "Not connected")
                LabeledContent("Connection", value: store.profile.name)
            }
            Section("Report a Problem") {
                Text("Include the diagnostics below. They contain only versions, never conversations, prompts or credentials.")
                    .foregroundStyle(.secondary)
                HStack {
                    Button("Copy Diagnostics", systemImage: "doc.on.doc") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(diagnostics, forType: .string)
                    }
                    if let url = URL(string: "https://github.com/dylancvdean/brazier/issues") {
                        Link(destination: url) { Label("Open GitHub Issues", systemImage: "arrow.up.right.square") }
                    }
                }
            }
            if store.profile.origin == nil {
                Section("Data") {
                    Button("Show Data Folder in Finder", systemImage: "folder") {
                        NSWorkspace.shared.activateFileViewerSelecting([LocalDaemon.defaultDirectory])
                    }
                }
            }
        }
        .formStyle(.grouped)
    }
}
