import AppKit
import BrazierKit
import Sparkle
import SwiftUI

/// Loads the host's runtime settings and saves one key at a time.
@MainActor @Observable
final class RuntimeSettingsModel {
    var settings: JSONValue = .object([:])
    var models: [LocalModel] = []
    var kinds: [String: ModelKind] = [:]
    var loaded = false

    func load(_ client: BrazierClient) async throws {
        async let library = try? client.libraryModels()
        async let profiles = try? client.modelSettings()
        settings = try await client.runtimeSettings()
        models = await library ?? []
        kinds = await profiles?.kinds ?? [:]
        loaded = true
    }

    func models(of kind: ModelKind) -> [LocalModel] { models.filter { (kinds[$0.id] ?? $0.kind) == kind } }
}

struct DefaultModelPicker: View {
    let label: String
    let key: String
    let kind: ModelKind
    let model: RuntimeSettingsModel
    let save: (String, JSONValue) -> Void

    var body: some View {
        Picker(label, selection: Binding(get: { model.settings[key]?.string ?? "" },
                                         set: { save(key, $0.isEmpty ? .null : .string($0)) })) {
            Text("None").tag("")
            ForEach(model.models(of: kind)) { Text($0.displayName).tag($0.id) }
            if let current = model.settings[key]?.string, !model.models.contains(where: { $0.id == current }) {
                Text(current).tag(current)
            }
        }
    }
}

struct GenerateSettingsSection: View {
    let client: BrazierClient
    @State private var model = RuntimeSettingsModel()
    @State private var activity = Activity()
    @State private var timeout = ""

    var body: some View {
        Form {
            Section { SectionHeader(title: "Generate", summary: "Default models for image and video, and how long a job may run.") }
            Section("Default Models") {
                DefaultModelPicker(label: "Image model", key: "default_image_gen_model", kind: .image, model: model, save: save)
                DefaultModelPicker(label: "Video model", key: "default_video_gen_model", kind: .video, model: model, save: save)
                Text("Used when no model is chosen, and by the image and video tools in chat.").font(.caption).foregroundStyle(.secondary)
            }
            Section("Generated Media") {
                Toggle("Show generated images to the chat model", isOn: toggle("show_generated_images_to_model"))
                Toggle("Show generated video to the chat model", isOn: toggle("show_generated_video_to_model"))
            }
            Section("Timeout") {
                TextField("Generation timeout (seconds)", text: $timeout, prompt: Text("0 = automatic"))
                    .onSubmit { save("generation_timeout_secs", .number(Double(max(0, min(86400, Int(timeout) ?? 0))))) }
                Text("0 picks a limit from the frames and steps requested. Raise it if a slow host is cut off mid-render.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section { ActivityFooter(activity: activity) }
        }
        .emberForm()
        .task {
            activity {
                try await model.load(client)
                timeout = String(Int(model.settings["generation_timeout_secs"]?.number ?? 0))
            }
        }
    }

    private func toggle(_ key: String) -> Binding<Bool> {
        Binding(get: { model.settings[key]?.bool ?? false }, set: { save(key, .bool($0)) })
    }

    private func save(_ key: String, _ value: JSONValue) {
        model.settings = model.settings.setting(key, value)
        activity { model.settings = try await client.saveRuntimeSettings(.object([key: value])) }
    }
}

struct VoiceSettingsSection: View {
    let client: BrazierClient
    @State private var model = RuntimeSettingsModel()
    @State private var activity = Activity()
    @State private var persona = ""

    var body: some View {
        Form {
            Section { SectionHeader(title: "Voice", summary: "The default voice model and how it introduces itself.") }
            Section("Default Model & Persona") {
                DefaultModelPicker(label: "Voice model", key: "default_voice_model", kind: .voice, model: model, save: save)
                TextField("Persona", text: $persona, prompt: Text("You are a helpful assistant."), axis: .vertical)
                    .lineLimit(1...4)
                    .onSubmit { save("default_voice_persona", persona.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? .null : .string(persona.trimmingCharacters(in: .whitespacesAndNewlines))) }
                Text("Press Return to save the persona.").font(.caption).foregroundStyle(.secondary)
            }
            Section { ActivityFooter(activity: activity) }
        }
        .emberForm()
        .task {
            activity {
                try await model.load(client)
                persona = model.settings["default_voice_persona"]?.string ?? ""
            }
        }
    }

    private func save(_ key: String, _ value: JSONValue) {
        model.settings = model.settings.setting(key, value)
        activity { model.settings = try await client.saveRuntimeSettings(.object([key: value])) }
    }
}

struct AgentSettingsSection: View {
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var runtimes: [JSONValue] = []
    @State private var selected = "simple"
    @State private var catalog: [JSONValue] = []
    @State private var powerTools: Set<String> = []
    @State private var loaded = false

    private var powerCatalog: [JSONValue] { catalog.filter { $0["power_tool"] == .bool(true) } }

    var body: some View {
        Form {
            Section { SectionHeader(title: "Agent", summary: "Simple has the standard tools. Powerful adds the ones enabled below.") }
            Section("Agent Mode") {
                ForEach(Array(runtimes.enumerated()), id: \.offset) { _, runtime in
                    let id = runtime["id"]?.string ?? ""
                    let unavailable = runtime["available"] == .bool(false)
                    Button {
                        selected = id
                        persist()
                    } label: {
                        HStack(alignment: .top) {
                            Image(systemName: selected == id ? "largecircle.fill.circle" : "circle")
                                .foregroundStyle(selected == id ? Color.accentColor : .secondary)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(runtime["name"]?.string ?? id)
                                Text(id == "simple" ? "Lightweight, for small tasks or models with little context"
                                     : "More tools, for longer and more involved work")
                                    .font(.caption).foregroundStyle(.secondary)
                                if unavailable, let reason = runtime["unavailable_reason"]?.string {
                                    Text(reason).font(.caption).foregroundStyle(.orange)
                                }
                            }
                            Spacer()
                        }.contentShape(Rectangle())
                    }
                    .buttonStyle(.plain).disabled(unavailable || !loaded)
                }
            }
            Section("Powerful Mode Tools") {
                Text("Defaults for new Powerful tasks. Each task can change its own set from its Tools menu.")
                    .font(.caption).foregroundStyle(.secondary)
                if selected != "powerful" {
                    Text("Switch to Powerful mode above to use these tools.").font(.caption).foregroundStyle(.secondary)
                }
                if powerCatalog.isEmpty { Text("No extra tools in this build.").foregroundStyle(.secondary) }
                ForEach(Array(powerCatalog.enumerated()), id: \.offset) { _, tool in
                    let name = tool["name"]?.string ?? ""
                    Toggle(isOn: Binding(get: { powerTools.contains(name) }, set: { on in
                        if on { powerTools.insert(name) } else { powerTools.remove(name) }
                        persist()
                    })) {
                        VStack(alignment: .leading) {
                            Text(tool["label"]?.string ?? name)
                            if let detail = tool["description"]?.string { Text(detail).font(.caption).foregroundStyle(.secondary) }
                        }
                    }.disabled(!loaded)
                }
            }
            Section("Trust Boundary") {
                Text("Agent tools run through the host, which sandboxes them when it can and ties each approval to the exact tool arguments.")
                    .foregroundStyle(.secondary)
            }
            Section { ActivityFooter(activity: activity) }
        }
        .emberForm()
        .task {
            activity {
                async let capabilities: JSONValue = client.request("/api/v1/agent/capabilities")
                async let preference: JSONValue = client.request("/api/v1/preferences/agent")
                async let tools = client.agentToolCatalog()
                let (caps, pref, toolList) = try await (capabilities, preference, tools)
                runtimes = caps["runtimes"]?.elements ?? []
                catalog = toolList["data"]?.elements ?? toolList["tools"]?.elements ?? toolList.elements
                selected = pref["default_runtime_id"]?.string ?? caps["default_runtime_id"]?.string ?? "simple"
                if let saved = pref["power_tools"]?.elements { powerTools = Set(saved.compactMap(\.string)) }
                else { powerTools = Set(powerCatalog.compactMap { $0["name"]?.string }) }
                loaded = true
            }
        }
    }

    private func persist() {
        let body: JSONValue = .object(["default_runtime_id": .string(selected),
                                       "power_tools": .array(powerTools.sorted().map(JSONValue.string))])
        activity {
            let saved: JSONValue = try await client.request("/api/v1/preferences/agent", method: "PUT", body: body)
            selected = saved["default_runtime_id"]?.string ?? selected
            activity.notice = selected == "powerful" ? "New agent tasks will use Powerful mode." : "New agent tasks will use Simple mode."
        }
    }
}

struct ComputerSettingsSection: View {
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var settleDelay = 750
    @State private var screenshots = 3
    @State private var permissions: JSONValue?
    @State private var loaded = false

    var body: some View {
        Form {
            Section { SectionHeader(title: "Computer Use", summary: "How the model observes and acts on a browser or this Mac (beta).") }
            Section("Pacing") {
                Stepper(value: Binding(get: { settleDelay }, set: { settleDelay = $0; persist() }), in: 0...10000, step: 250) {
                    LabeledContent("Wait after each action", value: "\(settleDelay) ms")
                }.disabled(!loaded)
                Stepper(value: Binding(get: { screenshots }, set: { screenshots = $0; persist() }), in: 1...20) {
                    LabeledContent("Screenshots kept in context", value: "\(screenshots)")
                }.disabled(!loaded)
                Text("Slower pages need a longer wait. Keeping fewer screenshots uses less context.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Desktop Access") {
                if let permissions {
                    LabeledContent("Screen capture", value: label(permissions["screen_capture"]))
                    LabeledContent("Input control", value: label(permissions["input_injection"]))
                    if let detail = permissions["detail"]?.string { Text(detail).font(.caption).foregroundStyle(.secondary) }
                } else {
                    Text("Permission status is unavailable on this host.").foregroundStyle(.secondary)
                }
                HStack {
                    Button("Request Access") {
                        activity { permissions = try await client.request("/api/v1/computer/permissions", method: "POST") }
                    }
                    Button("Open Privacy Settings") {
                        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy") {
                            NSWorkspace.shared.open(url)
                        }
                    }
                }
            }
            Section { ActivityFooter(activity: activity) }
        }
        .emberForm()
        .task {
            permissions = try? await client.request("/api/v1/computer/permissions")
            activity {
                let preference: JSONValue = try await client.request("/api/v1/preferences/computer")
                settleDelay = Int(preference["action_settle_delay_ms"]?.number ?? 750)
                screenshots = Int(preference["max_screenshots_kept"]?.number ?? 3)
                loaded = true
            }
        }
    }

    private func label(_ state: JSONValue?) -> String {
        (state?.string ?? "unknown").replacingOccurrences(of: "_", with: " ").capitalized
    }

    private func persist() {
        let body: JSONValue = .object(["action_settle_delay_ms": .number(Double(settleDelay)),
                                       "max_screenshots_kept": .number(Double(screenshots))])
        activity { _ = try await client.request("/api/v1/preferences/computer", method: "PUT", body: body) as JSONValue }
    }
}

struct CustomizationSection: View {
    let updater: SPUUpdater?
    @AppStorage("chatTitleMode") private var titleMode = "always"
    @State private var checksAutomatically = false
    @State private var downloadsAutomatically = false

    private var installedVersionLabel: String {
        let info = Bundle.main.infoDictionary
        let semver = (info?["BrazierVersion"] as? String)
            ?? (info?["CFBundleShortVersionString"] as? String)
            ?? "development"
        if let build = info?["CFBundleVersion"] as? String, !build.isEmpty {
            return "\(semver) (build \(build))"
        }
        return semver
    }

    var body: some View {
        @Bindable var accents = AccentSettings.shared
        Form {
            Section { SectionHeader(title: "Customization", summary: "Appearance, chat naming, and app updates for Brazier Native.") }
            Section("Appearance") {
                HStack(spacing: 10) {
                    Text("Accent color")
                    Spacer()
                    ForEach(AccentColorOption.all) { option in
                        Button { accents.selection = option.id } label: {
                            ZStack {
                                Circle().fill(option.dynamicColor(\.color))
                                if accents.selection == option.id {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 10, weight: .bold))
                                        .foregroundStyle(option.dynamicColor(\.onColor))
                                }
                            }
                            .frame(width: 24, height: 24)
                            .overlay(Circle().strokeBorder(accents.selection == option.id ? option.dynamicColor(\.color) : Theme.line))
                            .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .pointingHandCursor()
                        .help(option.name)
                        .accessibilityLabel(option.name)
                        .accessibilityAddTraits(accents.selection == option.id ? .isSelected : [])
                    }
                }
                Text("\(accents.option.name) is used for buttons, selections, links, and active indicators. Ember is the default.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Section("Chats") {
                Picker("Name chats automatically", selection: $titleMode) {
                    Text("Always").tag("always")
                    Text("When faster than 20 tok/s").tag("fast")
                    Text("Never").tag("never")
                }
                Text("The model writes a short title after the first reply.").font(.caption).foregroundStyle(.secondary)
            }
            Section("App Updates") {
                LabeledContent("Installed version", value: installedVersionLabel)
                if let updater {
                    Toggle("Check for updates automatically", isOn: Binding(get: { checksAutomatically }, set: {
                        checksAutomatically = $0
                        updater.automaticallyChecksForUpdates = $0
                    }))
                    Toggle("Download updates automatically", isOn: Binding(get: { downloadsAutomatically }, set: {
                        downloadsAutomatically = $0
                        updater.automaticallyDownloadsUpdates = $0
                    })).disabled(!checksAutomatically)
                    HStack {
                        Button("Check for Updates…") { updater.checkForUpdates() }
                        if let last = updater.lastUpdateCheckDate {
                            Text("Last checked \(last.formatted(.relative(presentation: .named)))")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                    }
                } else {
                    Text("Updates are not enabled for this build.").foregroundStyle(.secondary)
                }
            }
        }
        .emberForm()
        .onAppear {
            checksAutomatically = updater?.automaticallyChecksForUpdates ?? false
            downloadsAutomatically = updater?.automaticallyDownloadsUpdates ?? false
        }
    }
}
