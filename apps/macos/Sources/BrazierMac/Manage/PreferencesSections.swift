import BrazierKit
import SwiftUI

struct WorkspaceModesSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var modes: [String: Bool] = [:]
    @State private var settings: JSONValue = .object([:])
    @State private var models: [LocalModel] = []
    @State private var kinds: [String: ModelKind] = [:]

    static let modes = [("chat", "Chat", "Talk with a local model."), ("agent", "Agent", "Let a model edit files and run commands in a folder you choose."),
                        ("computer", "Computer", "Let a model operate a browser or desktop (beta)."),
                        ("generate", "Generate", "Make images and short clips."), ("voice", "Voice", "Speak with a model in real time (alpha).")]

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Workspace Modes", summary: "Choose which workspaces appear in the toolbar, and the model each starts with.")
            }
            Section("Modes") {
                ForEach(Self.modes, id: \.0) { key, label, help in
                    Toggle(isOn: Binding(get: { modes[key] ?? (key == "chat") }, set: { on in
                        var next = modes
                        next[key] = on
                        guard next.values.contains(true) else { activity.issue = "Keep at least one workspace mode enabled."; return }
                        activity {
                            try await client.saveWorkspaceModes(next)
                            modes = next
                            store.workspaceModes = next
                        }
                    })) {
                        VStack(alignment: .leading) { Text(label); Text(help).font(.caption).foregroundStyle(.secondary) }
                    }
                }
            }
            Section("Default Models") {
                modelPicker("Chat and Agent", key: "default_chat_model", kind: .text)
                modelPicker("Image", key: "default_image_gen_model", kind: .image)
                modelPicker("Video", key: "default_video_gen_model", kind: .video)
                modelPicker("Voice", key: "default_voice_model", kind: .voice)
                HStack {
                    TextField("Voice persona", text: textBinding("default_voice_persona"), prompt: Text("Default"))
                        .onSubmit(savePersona)
                    Button("Save", action: savePersona)
                }
            }
            Section("Generated Media") {
                Toggle("Show generated images to the chat model", isOn: toggle("show_generated_images_to_model"))
                Toggle("Show generated video to the chat model", isOn: toggle("show_generated_video_to_model"))
            }
            Section { ActivityFooter(activity: activity) }
        }
        .formStyle(.grouped)
        .task {
            activity {
                async let library = try? client.libraryModels()
                async let profiles = try? client.modelSettings()
                modes = try await client.workspaceModes()
                settings = try await client.runtimeSettings()
                models = await library ?? []
                kinds = await profiles?.kinds ?? [:]
            }
        }
    }

    private func modelPicker(_ label: String, key: String, kind: ModelKind) -> some View {
        Picker(label, selection: Binding(get: { settings[key]?.string ?? "" }, set: { save(key, $0.isEmpty ? .null : .string($0)) })) {
            Text("Automatic").tag("")
            ForEach(models.filter { (kinds[$0.id] ?? $0.kind) == kind }) { Text($0.displayName).tag($0.id) }
            if let current = settings[key]?.string, !models.contains(where: { $0.id == current }) { Text(current).tag(current) }
        }
    }

    private func toggle(_ key: String) -> Binding<Bool> {
        Binding(get: { settings[key]?.bool ?? false }, set: { save(key, .bool($0)) })
    }

    private func textBinding(_ key: String) -> Binding<String> {
        Binding(get: { settings[key]?.string ?? "" }, set: { settings = settings.setting(key, $0.isEmpty ? .null : .string($0)) })
    }

    private func savePersona() { save("default_voice_persona", settings["default_voice_persona"] ?? .null) }

    private func save(_ key: String, _ value: JSONValue) {
        settings = settings.setting(key, value)
        activity { settings = try await client.saveRuntimeSettings(.object([key: value])) }
    }
}

struct WebSearchSection: View {
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var provider = "duckduckgo"
    @State private var braveKey = ""
    @State private var hasBraveKey = false
    @State private var safesearch = "moderate"
    @State private var region = ""

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Web Search", summary: "The search backend chat and agent tools use.")
                Picker("Provider", selection: $provider) {
                    Text("DuckDuckGo (no key)").tag("duckduckgo")
                    Text("Brave Search API").tag("brave")
                }
                if provider == "brave" {
                    SecureField("Brave API key", text: $braveKey, prompt: Text(hasBraveKey ? "Saved. Paste a new key to replace it" : "Required"))
                    Link("Get a Brave Search API key", destination: URL(string: "https://brave.com/search/api/")!)
                }
                Picker("SafeSearch", selection: $safesearch) {
                    Text("Moderate").tag("moderate")
                    Text("Strict").tag("strict")
                    Text("Off").tag("off")
                }
                TextField("Region", text: $region, prompt: Text("e.g. us-en (blank for worldwide)"))
            }
            Section {
                HStack {
                    Spacer()
                    Button("Save") {
                        activity {
                            var patch: [String: JSONValue] = [
                                "web_search_provider": .string(provider), "web_safesearch": .string(safesearch),
                                "web_search_region": region.isEmpty ? .null : .string(region)
                            ]
                            if !braveKey.isEmpty { patch["brave_api_key"] = .string(braveKey) }
                            apply(try await client.saveRuntimeSettings(.object(patch)))
                            braveKey = ""
                            activity.notice = "Saved."
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(provider == "brave" && !hasBraveKey && braveKey.isEmpty)
                }
                ActivityFooter(activity: activity)
            }
        }
        .formStyle(.grouped)
        .task { activity { apply(try await client.runtimeSettings()) } }
    }

    private func apply(_ settings: JSONValue) {
        provider = settings["web_search_provider"]?.string ?? "duckduckgo"
        safesearch = settings["web_safesearch"]?.string ?? "moderate"
        region = settings["web_search_region"]?.string ?? ""
        hasBraveKey = settings["brave_api_key"].map { !$0.isNull } ?? false
    }
}
