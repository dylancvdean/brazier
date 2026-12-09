import AppKit
import BrazierKit
import SwiftUI

/// Serves this Mac's models to other apps over the OpenAI-compatible API.
struct ServerSection: View {
    let store: AppStore
    @State private var settings = ServerSettings.load()
    @State private var saved = ServerSettings.load()
    @State private var keyName = ""
    @State private var revealed: (name: String, value: String)?
    @State private var revealTask: Task<Void, Never>?
    @State private var activity = Activity()
    @State private var confirmingRestart = false

    private var dirty: Bool { settings != saved }
    private var keysMissing: Bool { settings.requiresKey && settings.keys.isEmpty && settings.enabled && !settings.localhostOnly }

    var body: some View {
        Form {
            Section { SectionHeader(title: "OpenAI Server", summary: "Serve local models to any app that speaks the OpenAI API.") }
            if store.profile.origin != nil {
                Section {
                    Label("\(store.profile.name) is remote. Change its listener, TLS and API keys on that host.", systemImage: "network")
                }
            } else {
                network
                authentication
                Section("Model Loading") {
                    Toggle("Load models on demand", isOn: $settings.jitLoading)
                    Text("API requests can load the selected model when it is not loaded.").font(.caption).foregroundStyle(.secondary)
                }
                Section {
                    LabeledContent("Base URL") {
                        Text(settings.baseURL).textSelection(.enabled).font(.body.monospaced())
                    }
                    HStack {
                        Button("Copy curl", systemImage: "terminal") { copyCurl() }.disabled(!settings.enabled)
                        Spacer()
                        if dirty { Button("Revert") { settings = saved } }
                        Button("Save and Restart…") { confirmingRestart = true }
                            .buttonStyle(.borderedProminent)
                            .disabled(!dirty || activity.running != nil || keysMissing || !store.canRestartLocalHost)
                    }
                    if !store.canRestartLocalHost && dirty {
                        Text(store.busy ? "Wait for the current reply to finish." : "Another Brazier app started this host, so it can’t be restarted from here.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    ActivityFooter(activity: activity)
                }
            }
        }
        .formStyle(.grouped)
        .onChange(of: settings.localhostOnly) { _, local in
            if local { settings.allowInsecureRemote = false } else { settings.apiKeyEnabled = true }
        }
        .confirmationDialog("Restart Brazier on this Mac?", isPresented: $confirmingRestart, titleVisibility: .visible) {
            Button("Save and Restart") { apply() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Brazier stops and starts again with these settings. Running replies, downloads and agent tasks on this Mac are interrupted.")
        }
        .onDisappear { revealTask?.cancel(); revealed = nil }
    }

    @ViewBuilder private var network: some View {
        Section("Network Access") {
            Toggle("Enable network server", isOn: $settings.enabled)
            Text("Serves the OpenAI-compatible API on the port below.").font(.caption).foregroundStyle(.secondary)
            TextField("Port", value: $settings.port, format: .number.grouping(.never)).disabled(!settings.enabled)
            Toggle("Listen on localhost only", isOn: $settings.localhostOnly).disabled(!settings.enabled)
            Text("Only this Mac can connect. Off listens on every network interface over HTTPS.")
                .font(.caption).foregroundStyle(.secondary)
            if settings.enabled && !settings.localhostOnly {
                Toggle("Also allow plaintext HTTP from other devices", isOn: $settings.allowInsecureRemote)
                if settings.allowInsecureRemote {
                    WarningBox(text: "Anyone on your network could read requests and keys sent over HTTP. Use this only on a network you fully trust.")
                }
            }
        }
    }

    @ViewBuilder private var authentication: some View {
        Section("Authentication") {
            Toggle("Require API key", isOn: $settings.apiKeyEnabled)
                .disabled(!settings.enabled || !settings.localhostOnly)
            Text("Keys are shown in full only once, when created, and are kept in Keychain.")
                .font(.caption).foregroundStyle(.secondary)
            ForEach(settings.keys) { key in
                HStack {
                    VStack(alignment: .leading) {
                        Text(key.name.isEmpty ? "Unnamed key" : key.name)
                        Text("Created \(key.createdAt.formatted(date: .abbreviated, time: .omitted))")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Revoke", role: .destructive) { revoke(key) }.disabled(!settings.apiKeyEnabled && settings.localhostOnly)
                }
            }
            HStack {
                TextField("New key name", text: $keyName, prompt: Text("e.g. VS Code extension")).onSubmit(addKey)
                Button("Generate Key", systemImage: "key", action: addKey).disabled(!settings.enabled || !settings.apiKeyEnabled)
            }
            if let revealed {
                VStack(alignment: .leading, spacing: 6) {
                    Text("Key “\(revealed.name)” — shown only once").font(.headline)
                    Text(revealed.value).font(.body.monospaced()).textSelection(.enabled)
                    HStack {
                        Button("Copy Key", systemImage: "doc.on.doc") { copy(revealed.value) }
                        Button("Hide") { self.revealed = nil }
                    }
                    Text("It disappears automatically after 30 seconds.").font(.caption).foregroundStyle(.secondary)
                }
                .padding(10).background(Color.accentColor.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
            }
            if settings.enabled && !settings.apiKeyEnabled {
                WarningBox(text: "Anyone who can reach this server can call Brazier, including agent and management APIs. Keep this off only on an isolated, trusted network.")
            }
            if keysMissing { WarningBox(text: "Add at least one API key before enabling the server with authentication.") }
        }
    }

    private func addKey() {
        let name = keyName.trimmingCharacters(in: .whitespacesAndNewlines)
        activity.issue = nil
        do {
            let key = ServerSettings.Key(id: UUID().uuidString, name: String(name.prefix(60)), createdAt: .now)
            let value = ServerKeychain.generate()
            try ServerKeychain.store(value, for: key.id)
            settings.keys.append(key)
            // Keys exist as soon as they're made; they reach the host at the next restart.
            saved.keys = settings.keys
            saved.save()
            keyName = ""
            revealed = (key.name.isEmpty ? "Unnamed key" : key.name, value)
            revealTask?.cancel()
            revealTask = Task {
                try? await Task.sleep(for: .seconds(30))
                if !Task.isCancelled { revealed = nil }
            }
        } catch { activity.issue = error.localizedDescription }
    }

    private func revoke(_ key: ServerSettings.Key) {
        ServerKeychain.remove(key.id)
        settings.keys.removeAll { $0.id == key.id }
        saved.keys = settings.keys
        saved.save()
        if revealed?.name == key.name { revealed = nil }
        activity.notice = "Revoked. The host stops accepting it after the next restart."
    }

    private func apply() {
        let next = settings
        activity("Restarting") {
            next.save()
            do {
                try await store.restartLocalHost()
                saved = next
                activity.notice = "Saved and applied. Brazier restarted on this Mac with these settings."
            } catch {
                // The old settings are still what the running host uses.
                saved.save()
                throw error
            }
        }
    }

    private func copyCurl() {
        let model = store.model.isEmpty ? "MODEL" : store.model
        let local = settings.localhostOnly
        let auth = settings.apiKeyEnabled || !local ? "  -H 'Authorization: Bearer YOUR_API_KEY' \\\n" : ""
        let base = settings.baseURL.replacingOccurrences(of: "<this-mac>", with: ProcessInfo.processInfo.hostName)
        copy("curl\(local ? "" : " --cacert <pinned-cert>") \(base)/chat/completions \\\n  -H 'Content-Type: application/json' \\\n\(auth)  -d '{\"model\": \"\(model)\", \"messages\": [{\"role\": \"user\", \"content\": \"Hello\"}]}'")
    }

    private func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }
}
