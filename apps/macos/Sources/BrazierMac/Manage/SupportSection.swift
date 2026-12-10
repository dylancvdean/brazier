import AppKit
import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct SupportSection: View {
    let store: AppStore
    @State private var activity = Activity()
    @State private var savedURL: URL?

    private var appVersion: String {
        let info = Bundle.main.infoDictionary
        let semver = (info?["BrazierVersion"] as? String)
            ?? (info?["CFBundleShortVersionString"] as? String)
            ?? "development"
        if let build = info?["CFBundleVersion"] as? String, !build.isEmpty {
            return "\(semver) (build \(build))"
        }
        return semver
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
                SectionHeader(title: "Support", summary: "Create a redacted diagnostic archive you can inspect before sharing.")
            }
            Section("Redacted Support Bundle") {
                Text("Includes engine, runtime, hardware and toolchain details only. Conversations, prompts, responses, attachments, credentials and logs are left out; home paths, URL credentials and secret fields are removed.")
                    .font(.callout).foregroundStyle(.secondary)
                HStack {
                    Button {
                        downloadBundle()
                    } label: {
                        if activity.isRunning("bundle") {
                            HStack(spacing: 6) {
                                ProgressView().controlSize(.small)
                                Text("Creating Bundle…")
                            }
                        } else {
                            Label("Download Support Bundle…", systemImage: "arrow.down.doc")
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(store.client == nil || activity.running != nil)
                    if let savedURL {
                        Button("Reveal in Finder", systemImage: "folder") {
                            NSWorkspace.shared.activateFileViewerSelecting([savedURL])
                        }
                    }
                }
                if let savedURL {
                    Text("Saved to \(savedURL.path)").font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                }
            }
            Section("Report a Problem") {
                Text("Attach the support bundle above when reporting a problem.")
                    .foregroundStyle(.secondary)
                HStack {
                    if let url = URL(string: "https://github.com/dylancvdean/brazier/issues") {
                        Link(destination: url) { Label("Report an Issue on GitHub", systemImage: "arrow.up.right.square") }
                    }
                    Spacer()
                    Button("Copy Version Summary", systemImage: "doc.on.doc") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(diagnostics, forType: .string)
                        activity.notice = "Copied version summary."
                    }
                }
            }
            Section("About") {
                LabeledContent("App", value: "Brazier Native \(appVersion)")
                LabeledContent("Host", value: store.info?.version ?? "Not connected")
                LabeledContent("Connection", value: store.profile.name)
                if store.profile.origin == nil {
                    Button("Show Data Folder in Finder", systemImage: "folder") {
                        NSWorkspace.shared.activateFileViewerSelecting([LocalDaemon.defaultDirectory])
                    }
                }
            }
            if activity.issue != nil || activity.notice != nil {
                Section { ActivityFooter(activity: activity) }
            }
        }
        .formStyle(.grouped)
    }

    private func downloadBundle() {
        guard let client = store.client else { return }
        savedURL = nil
        activity("bundle") {
            let zip = try await client.supportBundle()
            let panel = NSSavePanel()
            panel.allowedContentTypes = [.zip]
            panel.nameFieldStringValue = "brazier-support.zip"
            guard panel.runModal() == .OK, let destination = panel.url else { return }
            try zip.write(to: destination, options: .atomic)
            savedURL = destination
        }
    }
}
