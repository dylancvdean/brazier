import BrazierKit
import SwiftUI

struct WelcomeView: View {
    @Environment(\.dismiss) private var dismiss
    @AppStorage("finishedWelcome") private var finished = false
    @State private var step = 0
    @State private var selected: Set<String> = ["text"]
    @State private var customRuntimes = false
    @State private var token = ""
    @State private var tokenConfigured = false
    @State private var hardware: BrazierClient.Hardware?
    @State private var toolchain: BrazierClient.Toolchain?
    @State private var recommendations: BrazierClient.Recommendations?
    @State private var queued: Set<String> = []
    @State private var working = false
    @State private var issue: String?
    let store: AppStore
    let openConnections: () -> Void
    let openDownloads: () -> Void

    private static let features = [("text", "Chat"), ("agent", "Agent"), ("image", "Image Generation"),
                                   ("video", "Video Generation"), ("voice", "Voice"), ("computer_use", "Computer Use")]
    private var needs: [String: Bool] {
        ["custom_runtimes": customRuntimes, "voice": selected.contains("voice"),
         "computer_use": selected.contains("computer_use"), "video": selected.contains("video")]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Label("Step \(step + 1) of 4", systemImage: "flame.fill").foregroundStyle(Color.accentColor)
            Text(["Welcome to Brazier Native", "Hugging Face", "Host Prerequisites", "Recommended Models"][step])
                .font(.largeTitle.bold())
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    switch step {
                    case 0:
                        Text("Choose what you want to set up on this host.")
                        ForEach(Self.features, id: \.0) { key, label in
                            Toggle(label, isOn: Binding(get: { selected.contains(key) }, set: {
                                if $0 { selected.insert(key) } else { selected.remove(key) }
                            }))
                        }
                        Toggle("Custom runtimes (advanced)", isOn: $customRuntimes)
                    case 1:
                        Text(tokenConfigured ? "This host already has a token." :
                                "A token is optional but needed for some models. The host stores it, not this app.")
                        SecureField("Hugging Face access token", text: $token)
                        Link("Manage Hugging Face tokens", destination: URL(string: "https://huggingface.co/settings/tokens")!)
                    case 2:
                        if let hardware {
                            LabeledContent("Host", value: "\(hardware.os) · \(hardware.architecture)")
                            if let bytes = hardware.memory_bytes {
                                LabeledContent("Memory", value: ByteCountFormatter.string(fromByteCount: bytes, countStyle: .memory))
                            }
                            LabeledContent("Recommended runtime target", value: hardware.recommended_target)
                        }
                        if let toolchain {
                            if toolchain.tools.isEmpty { Label("No additional tools required", systemImage: "checkmark.circle") }
                            ForEach(toolchain.tools) { tool in
                                VStack(alignment: .leading) {
                                    Label(tool.label, systemImage: tool.available ? "checkmark.circle" : "exclamationmark.circle")
                                    if !tool.available, let hint = tool.install_hint { Text(hint).foregroundStyle(.secondary) }
                                }
                            }
                            if toolchain.tools.contains(where: { !$0.available }) {
                                Button("Install Host Prerequisites") {
                                    perform { self.toolchain = try await $0.toolchain(needs, install: true) }
                                }
                            }
                            Button("Check Again") { checkHost() }
                        }
                    default:
                        if let recommendations {
                            if let tier = recommendations.tier_gb { Text("Recommendations for the \(tier) GB tier").foregroundStyle(.secondary) }
                            ForEach(Self.features.filter { selected.contains($0.0) }, id: \.0) { key, label in
                                if key == "voice", let voice = recommendations.voice {
                                    ForEach(voice.models) { model in
                                        installRow(label: model.label, key: model.id,
                                                   detail: model.gated ? "Requires a Hugging Face token and access approval." : nil,
                                                   available: !model.gated || tokenConfigured) { try await $0.installVoiceModel(model) }
                                    }
                                } else if let model = recommendations.categories[key] {
                                    installRow(label: "\(label): \(model.label)", key: key,
                                               detail: model.unresolved ?? model.summary,
                                               available: model.canInstall && (model.gated != true || tokenConfigured)) {
                                        try await $0.installRecommendation(model, category: key)
                                    }
                                } else {
                                    Text("No \(label) recommendation for this host.").foregroundStyle(.secondary)
                                }
                            }
                        } else if !working {
                            Button("Retry Recommendations") { loadRecommendations() }
                        }
                    }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(height: 245)
            if working { ProgressView().controlSize(.small) }
            if let issue { Label(issue, systemImage: "exclamationmark.circle").foregroundStyle(.orange) }
            Divider()
            HStack {
                if step == 0 {
                    Button("Connect to a Host…") { openConnections() }
                    Button("Skip Setup") { finish() }
                } else {
                    Button("Back") { step -= 1; issue = nil }.disabled(working)
                }
                Spacer()
                if step == 3, !queued.isEmpty {
                    Button("View Activity…") { finish(showActivity: true) }
                }
                Button(step == 3 ? "Done" : "Continue") { advance() }
                    .buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction)
                    .disabled(working || (step == 0 && (selected.isEmpty || store.client == nil)))
            }
        }
        .padding(26)
        .frame(width: 540)
        .interactiveDismissDisabled(working)
    }

    private func installRow(label: String, key: String, detail: String?, available: Bool,
                            install: @escaping (BrazierClient) async throws -> Void) -> some View {
        HStack {
            VStack(alignment: .leading) {
                Text(label).font(.headline)
                if let detail { Text(detail).foregroundStyle(.secondary) }
            }
            Spacer()
            Button(queued.contains(key) ? "Queued" : "Install") {
                perform { client in
                    try await install(client)
                    queued.insert(key)
                    await store.refreshDownloads()
                }
            }.disabled(working || !available || queued.contains(key))
        }
    }

    private func advance() {
        switch step {
        case 0:
            step = 1
            perform { tokenConfigured = try await $0.hasHuggingFaceToken() }
        case 1:
            if token.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { step = 2; checkHost() }
            else {
                perform { client in
                    try await client.saveHuggingFaceToken(token.trimmingCharacters(in: .whitespacesAndNewlines))
                    token = ""
                    tokenConfigured = true
                    step = 2
                    try await fetchHost(client)
                }
            }
        case 2:
            step = 3
            loadRecommendations()
        default: finish()
        }
    }

    private func checkHost() { perform { try await fetchHost($0) } }

    private func fetchHost(_ client: BrazierClient) async throws {
        async let system = client.hardware()
        async let tools = client.toolchain(needs)
        (hardware, toolchain) = try await (system, tools)
    }

    private func loadRecommendations() { perform { recommendations = try await $0.recommendations() } }

    private func finish(showActivity: Bool = false) {
        if step == 3, let client = store.client {
            let modes = ["chat": selected.contains("text"), "agent": selected.contains("agent"),
                         "generate": selected.contains("image") || selected.contains("video"),
                         "voice": selected.contains("voice"), "computer": selected.contains("computer_use")]
            perform { _ in
                try await client.saveWorkspaceModes(modes)
                store.workspaceModes = modes
                close(showActivity: showActivity)
            }
        } else { close(showActivity: showActivity) }
    }

    private func close(showActivity: Bool) {
        finished = true
        if showActivity { openDownloads() } else { dismiss() }
    }

    private func perform(_ action: @escaping (BrazierClient) async throws -> Void) {
        guard !working, let client = store.client else { return }
        working = true
        issue = nil
        Task {
            defer { working = false }
            do { try await action(client) } catch { issue = error.localizedDescription }
        }
    }
}
