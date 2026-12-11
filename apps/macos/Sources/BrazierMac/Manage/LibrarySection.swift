import AppKit
import BrazierKit
import SwiftUI

struct LibrarySection: View {
    private enum SortOrder: String, CaseIterable, Identifiable {
        case name = "Name", largest = "Largest", smallest = "Smallest"
        var id: Self { self }
    }

    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var models: [LocalModel] = []
    @State private var kinds: [String: ModelKind] = [:]
    @State private var profiles: [String: JSONValue] = [:]
    @State private var bindings: [String: String] = [:]
    @State private var runtimes: [RuntimeEntry] = []
    @State private var adapters: [Adapter] = []
    @State private var libraryPaths: [String] = []
    @State private var suggestions: [ModelLibraryPathSuggestion] = []
    @State private var query = ""
    @State private var sortOrder: SortOrder = .name
    @State private var editing: LocalModel?
    @State private var deleting: LocalModel?
    @State private var adapterKind = "lora"

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Model Library", summary: "Models installed on \(store.info?.daemon.display_name ?? "this host"). Per-model settings override the engine defaults.")
                HStack {
                    TextField("Filter models", text: $query)
                    Picker("Sort", selection: $sortOrder) {
                        ForEach(SortOrder.allCases) { Text($0.rawValue).tag($0) }
                    }
                    .labelsHidden()
                    .frame(width: 110)
                }
                if !models.isEmpty {
                    let disk = LocalModel.totalDiskBytes(for: models)
                    Text("\(models.count) \(models.count == 1 ? "model" : "models") · \(bytes(disk)) on disk")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            Section("Installed Models") {
                if models.isEmpty {
                    Text(activity.running == nil ? "No models yet. Open Recommended or Download Models to add one." : "Loading…")
                        .foregroundStyle(.secondary)
                }
                ForEach(filtered) { model in row(model) }
            }
            Section("Adapters") {
                Text("LoRA and ControlNet files that image and chat models can load.").foregroundStyle(.secondary)
                if adapters.isEmpty { Text("No adapters").foregroundStyle(.secondary) }
                ForEach(adapters) { adapter in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(adapter.name)
                            Text("\(adapter.kind == "lora" ? "LoRA" : "ControlNet") · \(adapter.engines.joined(separator: ", ")) · \(bytes(adapter.size_bytes))")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button(adapter.external ? "Forget" : "Delete", role: .destructive) {
                            activity { try await client.removeAdapter(adapter); try await reload() }
                        }
                    }
                }
                Picker("Kind", selection: $adapterKind) {
                    Text("LoRA").tag("lora")
                    Text("ControlNet").tag("controlnet")
                }
                Button("Register Adapter File…") {
                    guard let path = choosePath(types: ["safetensors", "gguf", "bin", "ckpt"]) else { return }
                    activity { try await client.registerAdapter(kind: adapterKind, path: path, name: nil); try await reload() }
                }
            }
            Section("Library Folders") {
                Text("Brazier also lists GGUF and MLX models it finds in these folders. It never deletes files it did not download.")
                    .foregroundStyle(.secondary)
                ForEach(libraryPaths, id: \.self) { path in
                    HStack {
                        Text(path).lineLimit(1).truncationMode(.middle)
                        Spacer()
                        Button("Remove") { saveLibrary(libraryPaths.filter { $0 != path }) }
                    }
                }
                Button("Add Folder…") {
                    if let path = choosePath(directories: true, files: false), !libraryPaths.contains(path) {
                        saveLibrary(libraryPaths + [path])
                    }
                }
                let availableSuggestions = suggestions.filter { $0.exists && !$0.configured && !libraryPaths.contains($0.path) }
                if !availableSuggestions.isEmpty {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Detected on this host").font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                        ForEach(availableSuggestions) { suggestion in
                            HStack {
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(suggestion.label)
                                    Text("\(suggestion.modelCountSummary) · \(suggestion.path)")
                                        .font(.caption).foregroundStyle(.secondary)
                                        .lineLimit(1).truncationMode(.middle)
                                }
                                Spacer()
                                Button("Add") { saveLibrary(libraryPaths + [suggestion.path]) }.controlSize(.small)
                            }
                        }
                    }
                    .padding(.top, 4)
                }
            }
            Section {
                HStack {
                    Button("Refresh") { activity { try await reload() } }
                    if activity.running != nil { ProgressView().controlSize(.small) }
                }
                ActivityFooter(activity: activity)
            }
        }
        .emberForm()
        .task { activity { try await reload() } }
        .sheet(item: $editing) { model in
            ModelSettingsSheet(client: client, model: model, kind: kinds[model.id] ?? model.kind,
                               profile: profiles[model.id] ?? .object([:])) { activity { try await reload() } }
        }
        .confirmationDialog("Delete \(deleting?.displayName ?? "model")?", isPresented: Binding(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
            Button("Delete from Disk", role: .destructive) {
                guard let model = deleting else { return }
                activity { try await client.deleteModel(model.id); try await reload(); await store.refreshModels() }
            }
        } message: { Text("The files are removed from this host. Downloading the model again restores it.") }
    }

    private var filtered: [LocalModel] {
        let needle = query.trimmingCharacters(in: .whitespaces).lowercased()
        let matching = needle.isEmpty ? models : models.filter { model in
            [model.id, model.displayName, model.engine, model.repo_id, model.library_label]
                .compactMap { $0 }.joined(separator: " ").lowercased().contains(needle)
        }
        return matching.sorted { left, right in
            switch sortOrder {
            case .name:
                return left.displayName.localizedStandardCompare(right.displayName) == .orderedAscending
            case .largest:
                if left.footprintBytes != right.footprintBytes { return left.footprintBytes > right.footprintBytes }
                return left.displayName.localizedStandardCompare(right.displayName) == .orderedAscending
            case .smallest:
                if left.footprintBytes != right.footprintBytes { return left.footprintBytes < right.footprintBytes }
                return left.displayName.localizedStandardCompare(right.displayName) == .orderedAscending
            }
        }
    }

    @ViewBuilder private func row(_ model: LocalModel) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(model.displayName).font(.headline)
                        .fixedSize(horizontal: false, vertical: true)
                    Text([model.engine, model.repo_id, model.library_label, bytes(model.size_bytes)].compactMap { $0 }.joined(separator: " · "))
                        .font(.caption).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer()
                if profiles[model.id].map({ !$0.fields.isEmpty }) == true {
                    Text("Customized").font(.caption).foregroundStyle(.secondary)
                }
                Menu {
                    if (kinds[model.id] ?? model.kind) == .text {
                        Button("Use in Chat") { store.model = model.id; store.surface = .chat }
                    }
                    Button("Settings…") { editing = model }
                    Button("Copy Model ID") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(model.id, forType: .string)
                        activity.notice = "Copied \(model.id)."
                    }
                    if store.profile.origin == nil,
                       let path = model.resolvePath(dataDir: LocalDaemon.defaultDirectory.path, extraLibraryPaths: libraryPaths),
                       FileManager.default.fileExists(atPath: path) {
                        Button("Show in Finder") {
                            NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: path)])
                        }
                    }
                    if (model.engine ?? "").hasPrefix("llama") || model.id.hasPrefix("gguf:") {
                        Button("Attach Vision Projector…") {
                            guard let path = choosePath(types: ["gguf"]) else { return }
                            activity { try await client.attachProjector(to: model.id, from: path); try await reload() }
                        }
                    }
                    Divider()
                    Button("Delete…", role: .destructive) { deleting = model }.disabled(model.read_only == true)
                } label: { Image(systemName: "ellipsis.circle") }
                .menuStyle(.borderlessButton).fixedSize()
            }
            CapabilityBadges(badges: model.capabilityBadges)
            let choices = runtimes.filter { $0.engine == (model.engine ?? "llama.cpp") }
            if choices.count > 1 {
                Picker("Runtime", selection: Binding(get: { bindings[model.id] ?? "" }, set: { runtime in
                    activity { try await client.bind(model.id, runtime: runtime.isEmpty ? nil : runtime); try await reload() }
                })) {
                    Text("Active runtime").tag("")
                    ForEach(choices) { Text($0.label).tag($0.id) }
                }
                .controlSize(.small)
            }
            ForEach(model.projectors ?? [], id: \.filename) { projector in
                HStack {
                    Label(projector.filename, systemImage: "eye").font(.caption)
                    Spacer()
                    Button("Remove", role: .destructive) {
                        activity { try await client.deleteProjector(of: model.id, filename: projector.filename); try await reload() }
                    }.controlSize(.small)
                }
            }
        }
        .padding(.vertical, 3)
    }

    private func saveLibrary(_ paths: [String]) {
        activity {
            try await client.saveRuntimeSettings(.object(["extra_model_library_paths": .array(paths.map(JSONValue.string))]))
            try await reload()
            await store.refreshModels()
        }
    }

    private func reload() async throws {
        async let library = client.libraryModels()
        async let settings = client.modelSettings()
        async let bound = client.modelBindings()
        async let installed = try? client.runtimes()
        async let files = try? client.adapters()
        async let runtime = client.runtimeSettings()
        async let folderSuggestions = try? client.libraryPathSuggestions()
        let (loaded, profileSettings) = try await (library, settings)
        models = loaded
        kinds = profileSettings.kinds ?? [:]
        profiles = profileSettings.models
        bindings = try await bound
        runtimes = await installed?.data ?? []
        adapters = await files ?? []
        libraryPaths = try await runtime["extra_model_library_paths"]?.elements.compactMap(\.string) ?? []
        suggestions = await folderSuggestions?.suggestions ?? []
    }
}

struct CapabilityBadges: View {
    let badges: [String]
    var body: some View {
        if !badges.isEmpty {
            HStack(spacing: 4) {
                ForEach(badges, id: \.self) { badge in
                    Label(badge.capitalized, systemImage: Self.icon(badge))
                        .font(.caption2).padding(.horizontal, 6).padding(.vertical, 2)
                        .background(.quaternary, in: Capsule())
                }
            }
        }
    }

    static func icon(_ badge: String) -> String {
        switch badge {
        case "vision": "eye"
        case "tools": "wrench.and.screwdriver"
        case "reasoning": "brain"
        case "audio": "waveform"
        case "computer use": "cursorarrow.click"
        case "image": "photo"
        case "video": "film"
        default: "circle"
        }
    }
}

/// Edits one model's profile; empty fields inherit the engine settings.
struct ModelSettingsSheet: View {
    @Environment(\.dismiss) private var dismiss
    let client: BrazierClient
    let model: LocalModel
    let kind: ModelKind
    @State var profile: JSONValue
    let saved: () -> Void
    @State private var activity = Activity()

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 3) {
                Text(model.displayName).font(.title2.bold())
                Text("Blank fields use the engine defaults.").foregroundStyle(.secondary)
            }.padding(20)
            Form {
                ForEach(ModelSettingField.groups(for: kind), id: \.title) { group in
                    Section(group.title) {
                        ForEach(group.fields) { field in
                            SettingFieldRow(field: field, optional: true, value: Binding(
                                get: { profile[field.key] }, set: { profile = profile.setting(field.key, $0) }))
                        }
                    }
                }
                if activity.issue != nil { Section { ActivityFooter(activity: activity) } }
            }.emberForm()
            HStack {
                Button("Reset to Defaults", role: .destructive) {
                    activity { try await client.resetModelProfile(model.id); saved(); dismiss() }
                }
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Save") {
                    activity {
                        var fields = profile.fields.filter { $0.value != .null }
                        fields["kind"] = .string(kind.rawValue)
                        try await client.saveModelProfile(model.id, profile: .object(fields))
                        saved()
                        dismiss()
                    }
                }.buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction)
            }.padding(16)
        }
        .frame(width: 600, height: 500)
        .emberModal()
        .disabled(activity.running != nil)
    }
}

/// One setting. Optional fields can be cleared to inherit the default.
struct SettingFieldRow: View {
    let field: ModelSettingField
    let optional: Bool
    @Binding var value: JSONValue?

    var body: some View {
        switch field.kind {
        case .toggle:
            if optional {
                Picker(field.label, selection: Binding(get: { value?.bool.map { $0 ? 1 : 0 } ?? -1 }, set: {
                    value = $0 < 0 ? nil : .bool($0 == 1)
                })) {
                    Text("Default").tag(-1)
                    Text("On").tag(1)
                    Text("Off").tag(0)
                }
            } else {
                Toggle(field.label, isOn: Binding(get: { value?.bool ?? false }, set: { value = .bool($0) }))
            }
        case .choice(let options):
            Picker(field.label, selection: Binding(get: { value?.string ?? "" }, set: { value = $0.isEmpty ? (optional ? nil : .null) : .string($0) })) {
                Text(optional ? "Default" : "None").tag("")
                ForEach(options, id: \.self) { Text($0).tag($0) }
            }
        case .longText:
            VStack(alignment: .leading) {
                Text(field.label)
                TextEditor(text: Binding(get: { value?.string ?? "" }, set: { value = $0.isEmpty ? nil : .string($0) }))
                    .font(.body.monospaced()).frame(minHeight: 70)
                if let help = field.help { Text(help).font(.caption).foregroundStyle(.secondary) }
            }
        case .text, .integer, .decimal:
            TextField(field.label, text: Binding(get: { Self.text(value) }, set: { value = Self.parse($0, field.kind) }),
                      prompt: Text(optional ? "Default" : ""))
                .help(field.help ?? "")
        }
    }

    static func text(_ value: JSONValue?) -> String {
        switch value {
        case .string(let text): return text
        case .number(let number): return number.rounded() == number ? String(Int(number)) : String(format: "%g", number)
        default: return ""
        }
    }

    static func parse(_ text: String, _ kind: ModelSettingField.Kind) -> JSONValue? {
        let trimmed = text.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return nil }
        switch kind {
        case .integer: return Int(trimmed).map { .number(Double($0)) } ?? .string(trimmed)
        case .decimal: return Double(trimmed).map(JSONValue.number) ?? .string(trimmed)
        default: return .string(text)
        }
    }
}
