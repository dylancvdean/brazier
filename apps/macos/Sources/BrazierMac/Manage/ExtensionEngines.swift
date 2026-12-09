import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

/// Recipes come from the selected host, so paths and compatibility refer to that host.
struct ExtensionEngines: View {
    let client: BrazierClient
    let downloads: Bool
    @State private var recipes: [JSONValue] = []
    @State private var installed: [JSONValue] = []
    @State private var importingRecipe = false
    @State private var engine = ""
    @State private var activity = Activity()

    private var options: [JSONValue] {
        downloads ? installed.filter { !($0["models"]?["catalog"]?.elements ?? []).isEmpty } : recipes
    }

    var body: some View {
        Section(downloads ? "Recipe Model Downloads" : "Extension Engines") {
            if !downloads { Button("Open Engine Manifest…") { importingRecipe = true } }
            if let recipe = options.first(where: { $0["id"]?.string == engine }) ?? options.first {
                Picker("Engine", selection: Binding(get: { recipe["id"]?.string ?? "" }, set: { engine = $0 })) {
                    ForEach(options, id: \.engineID) { item in
                        Text(item["display_name"]?.string ?? item.engineID).tag(item.engineID)
                    }
                }
                if downloads {
                    RecipeDownload(client: client, recipe: recipe).id(recipe.engineID)
                } else if installed.contains(where: { $0.engineID == recipe.engineID }) {
                    InstalledRecipe(client: client, recipe: recipe, reload: reload).id(recipe.engineID)
                } else {
                    RecipeInstall(client: client, recipe: recipe, reload: reload).id(recipe.engineID)
                }
            }
            ActivityFooter(activity: activity)
        }
        .fileImporter(isPresented: $importingRecipe, allowedContentTypes: [.json]) { result in
            do {
                let url = try result.get()
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                var candidate = try JSONDecoder().decode(JSONValue.self, from: Data(contentsOf: url))
                guard case .object(var manifest) = candidate, !candidate.engineID.isEmpty,
                      candidate["display_name"]?.string != nil, candidate["install"] != nil,
                      case .array? = candidate["launch"]?["argv"]
                else {
                    activity.issue = "Expected an engine manifest."
                    return
                }
                if manifest["models"] == nil { manifest["models"] = .object(["catalog": .array([])]) }
                candidate = .object(manifest)
                recipes.removeAll { $0.engineID == candidate.engineID }
                recipes.append(candidate)
                engine = candidate.engineID
            } catch { activity.issue = error.localizedDescription }
        }
        .task { do { try await reload() } catch { activity.issue = error.localizedDescription } }
    }

    private func reload() async throws {
        let status: JSONValue = try await client.request("/api/v1/engines")
        guard let items = status["extensions"] else { return }
        installed = items.elements.compactMap { $0["request"]?["manifest"] }
        if downloads {
            var result: [JSONValue] = []
            for case .object(var manifest) in installed {
                guard let id=manifest["id"]?.string else {continue}
                manifest["models"] = try await client.request("/api/v1/engines/\(id)/models/catalog")
                result.append(.object(manifest))
            }
            installed = result
        } else {
            let available: JSONValue = try await client.request("/api/v1/engines/recipes")
            let listed = available["recipes"]?.elements ?? []
            let listedIDs = Set(listed.map(\.engineID))
            recipes = listed + installed.filter { !listedIDs.contains($0.engineID) }
        }
    }
}

private extension JSONValue {
    var engineID: String { self["id"]?.string ?? "" }
    var reviewText: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? String(decoding: encoder.encode(self), as: UTF8.self)) ?? ""
    }
    var int: Int { if case .number(let n) = self { return Int(n) }; return 0 }
}

private struct InstalledRecipe: View {
    let client: BrazierClient
    let recipe: JSONValue
    let reload: () async throws -> Void
    @State private var values: [String: JSONValue] = [:]
    @State private var properties: [String: JSONValue] = [:]
    @State private var activity = Activity()
    @State private var confirmRemoval = false
    private var route: String { "/api/v1/engines/\(recipe.engineID)" }

    var body: some View {
        Group {
            ForEach(properties.keys.sorted(), id: \.self) { name in
                if let property = properties[name] { field(name, property) }
            }
            if !properties.isEmpty {
                Button("Save Engine Settings") {
                    activity {
                        try await client.data(route + "/settings", method: "PUT", body: .object(values))
                        activity.notice = "Settings saved."
                    }
                }
            }
            Button("Restore Previous Version") {
                activity {
                    try await client.data(route + "/rollback", method: "POST", body: .object([:]))
                    try await reload()
                    try await loadSettings()
                    activity.notice = "Previous version restored."
                }
            }
            Button("Remove Engine", role: .destructive) { confirmRemoval = true }
                .confirmationDialog("Remove this engine registration?", isPresented: $confirmRemoval) {
                    Button("Remove Engine", role: .destructive) {
                        activity {
                            try await client.data(route, method: "DELETE")
                            try await reload()
                        }
                    }
                } message: { Text("Downloaded models stay in the library.") }
            ActivityFooter(activity: activity)
        }
        .disabled(activity.running != nil)
        .task { do { try await loadSettings() } catch { activity.issue = error.localizedDescription } }
    }

    private func loadSettings() async throws {
        let response: JSONValue = try await client.request(route + "/settings")
        if case .object(let fields) = response["schema"]?["engine"]?["properties"] { properties = fields }
        if case .object(let saved) = response["values"] { values = saved }
    }

    @ViewBuilder
    private func field(_ name: String, _ property: JSONValue) -> some View {
        let title = property["title"]?.string ?? name
        let value = values[name] ?? property["default"]
        let choices = property["enum"]?.elements ?? []
        if !choices.isEmpty {
            Picker(title, selection: Binding(get: { choices.firstIndex(where: { $0 == value }) ?? -1 }, set: { index in
                values[name] = choices.indices.contains(index) ? choices[index] : nil
            })) {
                Text("Default").tag(-1)
                ForEach(choices.indices, id: \.self) { i in Text(choices[i].string ?? choices[i].reviewText).tag(i) }
            }
        } else if property["type"]?.string == "boolean" {
            Toggle(title, isOn: Binding(get: { value == .bool(true) }, set: { values[name] = .bool($0) }))
        } else if ["integer", "number"].contains(property["type"]?.string ?? "") {
            TextField(title, value: Binding<Double?>(get: {
                if case .number(let number) = value { return number }
                return nil
            }, set: { values[name] = $0.map(JSONValue.number) }), format: .number)
        } else if property["type"]?.string == "array" {
            TextField(title, text: Binding(get: { value?.elements.compactMap(\.string).joined(separator: "\n") ?? "" },
                set: { values[name] = .array($0.components(separatedBy: "\n").filter { !$0.isEmpty }.map(JSONValue.string)) }), axis: .vertical)
        } else {
            TextField(title, text: Binding(get: { value?.string ?? "" }, set: { values[name] = .string($0) }))
        }
    }
}

private struct RecipeInstall: View {
    let client: BrazierClient
    let recipe: JSONValue
    let reload: () async throws -> Void
    @State private var executable = ""
    @State private var checkout = ""
    @State private var native = ""
    private var needsNative: Bool { recipe["launch"]?["argv"]?.elements.contains(.string("{native_executable}")) == true }
    @State private var model = ""
    @State private var path = ""
    @State private var plan: JSONValue?
    @State private var activity = Activity()

    private var needsCheckout: Bool { recipe["install"]?["requires_checkout"] == .bool(true) }
    private var managed: Bool { recipe["install"]?["method"]?.string == "recipe" }

    var body: some View {
        Group {
            if managed {
                Text("Downloads the pinned engine source and sets up an isolated environment on the inference host. Requires uv and Git; Strata also needs Command Line Tools. Model weights are available in Downloads after setup.")
                DisclosureGroup("Source and Setup") {
                    Text(recipe["install"]?["repository"]?.string ?? "")
                    Text(recipe["install"]?["source_revision"]?.string ?? "").font(.caption.monospaced())
                    Text("This engine runs with access to your account and network.")
                }
            } else {
            TextField(recipe["install"]?["method"]?.string == "local-binary" ? "Executable to copy from host" : "Executable on host", text: $executable)
            if needsNative { TextField("Native engine binary on host", text: $native) }
            if needsCheckout { TextField("Pinned checkout on host", text: $checkout) }
            TextField("Local model name", text: $model)
            TextField("Model path or prepared config on host", text: $path)
            }
            if let plan {
                if managed {
                    Text("Setting up the engine. This can take several minutes.")
                } else {
                Text(plan["warning"]?.string ?? "")
                DisclosureGroup("Install plan") {
                    Text(plan.reviewText).font(.caption.monospaced()).textSelection(.enabled)
                }
                }
            }
            Button(managed ? "Download and Set Up" : plan == nil ? "Review Installation" : "Confirm Installation") {
                activity {
                    if managed {
                        let reviewed: JSONValue = try await client.request("/api/v1/engines/install-plan", method: "POST",
                            body: .object(["manifest": recipe, "models": .array([])]))
                        plan = reviewed
                        guard let request = reviewed["package"]?["request"], let hash = reviewed["plan_hash"] else {
                            throw CocoaError(.coderReadCorrupt)
                        }
                        try await client.data("/api/v1/engines/install", method: "POST",
                            body: .object(["request": request, "plan_hash": hash]), timeout: 14_400)
                        self.plan = nil
                        try await reload()
                    } else if let plan, let request = plan["package"]?["request"], let hash = plan["plan_hash"] {
                        try await client.data("/api/v1/engines/install", method: "POST",
                            body: .object(["request": request, "plan_hash": hash]))
                        self.plan = nil
                        try await reload()
                    } else {
                        let models: [JSONValue] = model.isEmpty ? [] : [.object(["model_ref": .string(model), "path": .string(path)])]
                        plan = try await client.request("/api/v1/engines/install-plan", method: "POST",
                            body: .object(["manifest": recipe, "executable": .string(executable),
                                           "native_executable": native.isEmpty ? .null : .string(native),
                                           "engine_dir": checkout.isEmpty ? .null : .string(checkout), "models": .array(models)]))
                    }
                }
            }
            .disabled(!managed && (executable.isEmpty || (needsNative && native.isEmpty) || model.isEmpty != path.isEmpty || (needsCheckout && checkout.isEmpty)))
            ActivityFooter(activity: activity)
        }
        .disabled(activity.running != nil)
        .onChange(of: [executable, checkout, native, model, path]) { plan = nil }
    }
}

private struct RecipeDownload: View {
    let client: BrazierClient
    let recipe: JSONValue
    @State private var selected = ""
    private var entries: [JSONValue] { recipe["models"]?["catalog"]?.elements ?? [] }

    var body: some View {
        if let entry = entries.first(where: { $0.engineID == selected }) ?? entries.first {
            Picker("Model", selection: Binding(get: { entry.engineID }, set: { selected = $0 })) {
                ForEach(entries, id: \.engineID) { item in Text(item["label"]?.string ?? item.engineID).tag(item.engineID) }
            }
            RecipeSelection(client: client, engine: recipe.engineID, entry: entry).id(entry.engineID)
        }
    }
}

private struct RecipeSelection: View {
    let client: BrazierClient
    let engine: String
    let entry: JSONValue
    @State private var choices: [String: Set<String>] = [:]
    @State private var plan: JSONValue?
    @State private var activity = Activity()
    private var groups: [JSONValue] { entry["groups"]?.elements ?? [] }
    private var valid: Bool {
        groups.allSatisfy { group in
            let n = choices[group.engineID]?.count ?? 0
            return n >= (group["min"]?.int ?? 0) && n <= (group["max"]?.int ?? 0)
        }
    }

    var body: some View {
        Group {
            if let recommendation = entry["recommended"]?["label"]?.string { Text("Recommended for this host · \(recommendation)") }
            ForEach(groups, id: \.engineID) { group in
                Text(group["label"]?.string ?? group.engineID).font(.headline)
                ForEach(group["options"]?.elements ?? [], id: \.engineID) { option in
                    Toggle(option["label"]?.string ?? option.engineID, isOn: Binding(get: {
                        choices[group.engineID]?.contains(option.engineID) ?? false
                    }, set: { on in
                        if on && group["max"]?.int == 1 { choices[group.engineID] = [option.engineID] }
                        else if on { choices[group.engineID, default: []].insert(option.engineID) }
                        else { choices[group.engineID]?.remove(option.engineID) }
                        plan = nil
                    }))
                }
            }
            if let plan {
                let local = ByteCountFormatter.string(fromByteCount: Int64(plan["bytes_local"]?.int ?? 0), countStyle: .file)
                let fetch = ByteCountFormatter.string(fromByteCount: Int64(plan["bytes_to_fetch"]?.int ?? 0), countStyle: .file)
                Text("\(local) available locally · \(fetch) to download")
                DisclosureGroup("Selected files") {
                    Text((plan["bundle"]?["files"]?.elements ?? []).compactMap { file in
                        file["path"]?.string.map { path in file["source"]?.string.map { "\($0)/\(path)" } ?? path }
                    }.joined(separator: "\n"))
                        .font(.caption.monospaced()).textSelection(.enabled)
                }
            }
            Button(plan == nil ? "Review Download" : "Download Selected Files") {
                activity {
                    let selection: JSONValue = .object(["model": .string(entry.engineID),
                        "choices": .object(choices.mapValues { .array($0.sorted().map(JSONValue.string)) })])
                    let route = "/api/v1/engines/\(engine)/models/download"
                    if let hash = plan?["plan_hash"] {
                        try await client.data(route, method: "POST", body: .object(["selection": selection, "plan_hash": hash]))
                        self.plan = nil
                        activity.notice = "Download queued."
                    } else {
                        plan = try await client.request(route + "-plan", method: "POST", body: selection)
                    }
                }
            }.disabled(!valid)
            ActivityFooter(activity: activity)
        }
        .disabled(activity.running != nil)
        .onAppear {
            for group in groups {
                let options = group["options"]?.elements ?? []
                if let recommended = entry["recommended"]?["choices"]?[group.engineID] {
                    choices[group.engineID] = Set(recommended.elements.compactMap(\.string))
                } else if group["min"]?.int == options.count { choices[group.engineID] = Set(options.map(\.engineID)) }
            }
        }
    }
}
