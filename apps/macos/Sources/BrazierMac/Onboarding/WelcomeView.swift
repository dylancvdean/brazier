import BrazierKit
import SwiftUI

/// The first-launch walkthrough: what to use Brazier for, an optional Hugging Face token,
/// only the host tools those choices need, then one recommended model per choice.
struct WelcomeView: View {
    enum Stage: Int { case features, token, checklist, models }

    @Environment(\.dismiss) private var dismiss
    @AppStorage("finishedWelcome") private var finished = false
    @State private var stage = Stage.features
    @State private var wanted: [String] = ["text"]
    @State private var computerUse = false
    @State private var customRuntimes = false
    @State private var token = ""
    @State private var tokenSource = "none"
    @State private var hardware: BrazierClient.Hardware?
    @State private var toolchain: BrazierClient.Toolchain?
    @State private var recommendations: BrazierClient.Recommendations?
    @State private var setupOutput: String?
    @State private var activity = Activity()
    let store: AppStore
    let openConnections: () -> Void
    let openDownloads: () -> Void

    static let features = [("text", "Chat", "Talk with a model running on this machine."),
                           ("agent", "Agent", "Let a model edit files and run commands in a folder you choose."),
                           ("image", "Image", "Make images from a prompt."),
                           ("video", "Video", "Make short clips from a prompt."),
                           ("voice", "Voice (alpha)", "Speak with a model in real time.")].filter { $0.0 != "voice" || BuildFeatures.voice }

    private var computerUseUnavailable: Bool { hardware?.os == "windows" }
    private var needs: [String: Bool] {
        ["custom_runtimes": customRuntimes, "voice": wanted.contains("voice"),
         "computer_use": computerUse, "video": wanted.contains("video")]
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 12) {
                Image(systemName: "flame.fill")
                    .font(.system(size: 20, weight: .semibold)).foregroundStyle(Theme.accent)
                    .frame(width: 46, height: 46)
                    .emberCard(12, fill: Theme.accentDark, stroke: Theme.accent.opacity(0.3))
                VStack(alignment: .leading, spacing: 3) {
                    Text("Step \(stage.rawValue + 1) of 4")
                        .font(.system(size: 10.5, weight: .semibold)).foregroundStyle(Theme.muted)
                    Text(["Welcome to Brazier", "Connect Hugging Face", "Check this machine", "Recommended for this machine"][stage.rawValue])
                        .font(.system(size: 24, weight: .semibold)).foregroundStyle(Theme.text)
                }
            }
            Text(["What do you want to use it for? You can change this later.",
                  "Optional. A free token unlocks license-gated models, including image models.",
                  "Only the tools your choices need.", "Downloads run in the background."][stage.rawValue])
                .font(.system(size: 12.5)).foregroundStyle(Theme.muted)
            Group {
                switch stage {
                case .features: features
                case .token: tokenStage
                case .checklist: checklist
                case .models: models
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            ActivityFooter(activity: activity)
            Rectangle().fill(Theme.line).frame(height: 1)
            footer
        }
        .padding(24)
        .frame(width: 640, height: 500)
        .emberModal()
        .interactiveDismissDisabled(activity.running != nil)
        .task {
            guard let client = store.client else { return }
            tokenSource = (try? await client.huggingFaceTokenSource()) ?? "none"
            hardware = try? await client.hardware()
        }
    }

    private var features: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 270), spacing: 8)], spacing: 8) {
                ForEach(Self.features, id: \.0) { key, label, blurb in
                    choice(label, blurb, on: wanted.contains(key)) {
                        if let index = wanted.firstIndex(of: key) { wanted.remove(at: index) } else { wanted.append(key) }
                    }
                }
                choice("Computer use (beta)", computerUseUnavailable ? "Not available on Windows yet." : "Let a model operate a browser or desktop.",
                       on: computerUse) { computerUse.toggle() }
                    .disabled(computerUseUnavailable)
                choice("Custom runtimes (advanced)", "Build llama.cpp, MLX, whisper.cpp, or vLLM from source.", on: customRuntimes) {
                    customRuntimes.toggle()
                }
            }
        }
    }

    private func choice(_ title: String, _ blurb: String, on: Bool, toggle: @escaping () -> Void) -> some View {
        Button(action: toggle) {
            HStack(spacing: 12) {
                Image(systemName: on ? "checkmark.circle.fill" : "circle")
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(on ? Theme.accent : Theme.muted)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(.system(size: 13, weight: .semibold)).foregroundStyle(Theme.text)
                    Text(blurb).font(.system(size: 12)).foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer()
            }
            .padding(11)
            .contentShape(Rectangle())
            .emberCard(9, fill: on ? Theme.accentDark : Theme.panel,
                       stroke: on ? Theme.accent.opacity(0.45) : Theme.line)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
    }

    private var tokenStage: some View {
        Form {
            HStack {
                SecureField("Access token", text: $token, prompt: Text(tokenSource == "environment" ? "Using HF_TOKEN from your environment" :
                                                                        tokenSource == "stored" ? "Saved. Paste a new one to replace it" : "hf_…"))
                Button("Save") {
                    run { client in
                        try await client.saveHuggingFaceToken(token.trimmingCharacters(in: .whitespacesAndNewlines))
                        token = ""
                        tokenSource = try await client.huggingFaceTokenSource()
                        recommendations = nil
                    }
                }.disabled(token.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            Text("Kept on the host and sent only to Hugging Face.").font(.caption).foregroundStyle(.secondary)
            Link("Get a token", destination: URL(string: "https://huggingface.co/settings/tokens")!)
            if tokenSource == "stored" { Label("Token saved", systemImage: "checkmark.circle").foregroundStyle(.green) }
            if tokenSource == "environment" { Label("Using HF_TOKEN from your environment", systemImage: "checkmark.circle").foregroundStyle(.green) }
            Text("You can change this later in Manage → Download Models.").font(.caption).foregroundStyle(.secondary)
        }
        .emberForm()
    }

    private var checklist: some View {
        Form {
            Section {
                ForEach(Self.platformLines(hardware: hardware, toolchain: toolchain), id: \.self) { Text($0) }
                if let hardware {
                    Text([hardware.architecture, hardware.gpu, hardware.recommended_target == "auto" ? nil : hardware.recommended_target.uppercased()]
                        .compactMap { $0 }.joined(separator: " · ")).font(.caption).foregroundStyle(.secondary)
                }
            }
            Section {
                if let toolchain {
                    let ready = toolchain.tools.filter(\.available).count
                    Text(toolchain.tools.isEmpty ? "Nothing extra to install." :
                            ready < toolchain.tools.count ? "\(ready) of \(toolchain.tools.count) found" : "All \(toolchain.tools.count) found")
                        .font(.headline)
                    ForEach(toolchain.tools) { tool in
                        HStack(alignment: .top) {
                            Image(systemName: tool.available ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                                .foregroundStyle(tool.available ? .green : .orange)
                            VStack(alignment: .leading, spacing: 2) {
                                HStack { Text(tool.label).bold(); Text(tool.available ? "Found" : "Missing").foregroundStyle(.secondary) }
                                if let reason = tool.required_for { Text(reason).font(.caption).foregroundStyle(.secondary) }
                                if !tool.available, let hint = tool.install_hint {
                                    Text(hint.replacingOccurrences(of: "`", with: "")).font(.caption.monospaced()).textSelection(.enabled)
                                }
                            }
                        }
                    }
                } else { ProgressView("Checking…") }
            } header: {
                HStack {
                    Label("Tools", systemImage: "wrench.and.screwdriver")
                    Spacer()
                    Button("Recheck") { check() }.controlSize(.small)
                }
            }
            if let setupOutput { Section { Text(setupOutput).font(.caption.monospaced()).textSelection(.enabled) } }
        }
        .emberForm()
        .task { check() }
    }

    @ViewBuilder private var models: some View {
        if let client = store.client, let recommendations {
            Form {
                RecommendationList(store: store, client: client, recommendations: recommendations,
                                   categories: wanted + (computerUse ? ["computer_use"] : []),
                                   tokenConfigured: tokenSource != "none", activity: activity)
                if wanted.contains("voice"), recommendations.voice == nil {
                    Label("Voice needs a Hugging Face token. Go back to add one.", systemImage: "exclamationmark.circle").foregroundStyle(.orange)
                }
                Text("Find more in Manage → Recommended.").font(.caption).foregroundStyle(.secondary)
            }
            .emberForm()
        } else if activity.running != nil {
            ProgressView("Finding models that fit…").frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            VStack {
                Text("Couldn’t load model recommendations.")
                Button("Retry", action: loadRecommendations)
            }.frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    @ViewBuilder private var footer: some View {
        HStack {
            switch stage {
            case .features:
                Button("Connect to a Host…") { openConnections() }
                Button("Skip Setup") { close() }
            default:
                Button("Back") { stage = Stage(rawValue: stage.rawValue - 1) ?? .features; activity.issue = nil }
            }
            Spacer()
            switch stage {
            case .features:
                Button("Continue") { stage = .token }
                    .disabled(wanted.isEmpty || store.client == nil)
                    .buttonStyle(EmberPrimaryButtonStyle()).keyboardShortcut(.defaultAction)
            case .token:
                Button(tokenSource == "none" ? "Skip for Now" : "Continue") { stage = .checklist }
                    .buttonStyle(EmberPrimaryButtonStyle()).keyboardShortcut(.defaultAction)
            case .checklist:
                if toolchain?.canInstallPrerequisites == true {
                    Button("Set Up for Me") {
                        run { client in
                            let status = try await client.toolchain(needs, install: true)
                            toolchain = status
                            setupOutput = status.output.flatMap { $0.isEmpty ? nil : $0 } ??
                                "Homebrew setup finished. If macOS is still installing Command Line Tools, recheck when it’s done."
                        }
                    }
                }
                Button("Open Runtimes") { openManage(.runtimes) }
                Button("Choose Models") { stage = .models; if recommendations == nil { loadRecommendations() } }
                    .buttonStyle(EmberPrimaryButtonStyle()).keyboardShortcut(.defaultAction)
            case .models:
                if !store.downloads.isEmpty { Button("View Activity…") { complete(showActivity: true) } }
                Button("Start Using Brazier") { complete() }
                    .buttonStyle(EmberPrimaryButtonStyle()).keyboardShortcut(.defaultAction)
            }
        }
        .disabled(activity.running != nil)
    }

    static func platformLines(hardware: BrazierClient.Hardware?, toolchain: BrazierClient.Toolchain?) -> [String] {
        let mlx = toolchain?.platforms?.mlx ?? false
        let streaming = toolchain?.platforms?.streaming_asr ?? true
        var lines: [String]
        if mlx { lines = ["Apple Silicon: llama.cpp, MLX, whisper.cpp, streaming speech, and video."] }
        else if hardware?.os == "macos" { lines = ["Intel Mac: llama.cpp, whisper.cpp, streaming speech, and video. MLX needs Apple Silicon."] }
        else if hardware?.os == "linux" || toolchain?.os.family == "linux" { lines = ["Linux: llama.cpp, whisper.cpp, streaming speech, and video."] }
        else if hardware?.os == "windows" || toolchain?.os.family == "windows" {
            lines = ["Windows: llama.cpp and whisper.cpp. Streaming speech and MLX aren’t available yet."]
        } else { lines = ["llama.cpp and whisper.cpp everywhere, MLX on Apple Silicon, streaming speech on macOS and Linux."] }
        if streaming && !mlx && toolchain?.tools.contains(where: { $0.id == "uv" }) == true {
            lines.append("Python engines need uv on your PATH.")
        }
        return lines
    }

    private func check() {
        run { client in
            async let system = try? client.hardware()
            toolchain = try await client.toolchain(needs)
            hardware = await system ?? hardware
        }
    }

    private func loadRecommendations() { run { recommendations = try await $0.recommendations() } }

    private func complete(showActivity: Bool = false) {
        run { client in
            if computerUse, !computerUseUnavailable, var modes = try? await client.workspaceModes(), modes["computer"] != true {
                modes["computer"] = true
                if (try? await client.saveWorkspaceModes(modes)) != nil { store.workspaceModes = modes }
            }
            try? await client.completeWelcome()
            close(showActivity: showActivity)
        }
    }

    private func openManage(_ section: ManageSection) {
        UserDefaults.standard.set(section.rawValue, forKey: "manageSection")
        store.surface = .manage
        close()
    }

    private func run(_ action: @escaping @MainActor (BrazierClient) async throws -> Void) {
        guard let client = store.client else { return }
        activity { try await action(client) }
    }

    private func close(showActivity: Bool = false) {
        finished = true
        if showActivity { openDownloads() } else { dismiss() }
    }
}
