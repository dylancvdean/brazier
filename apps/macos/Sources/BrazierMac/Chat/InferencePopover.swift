import BrazierKit
import SwiftUI

/// Sampling, context, reasoning defaults and live residency for the active chat model.
struct InferencePopover: View {
    let store: AppStore
    let client: BrazierClient
    let onOpenModelSettings: (() -> Void)?
    @State private var settings: JSONValue = .object([:])
    @State private var loaded = false
    @State private var issue: String?
    @State private var maxTokens = ""
    @State private var toolRounds = ""

    init(store: AppStore, client: BrazierClient, onOpenModelSettings: (() -> Void)? = nil) {
        self.store = store
        self.client = client
        self.onOpenModelSettings = onOpenModelSettings
    }

    private struct Preset { let name: String; let temperature: Double; let topP: Double }
    private static let presets = [
        Preset(name: "Coding", temperature: 0.15, topP: 0.9),
        Preset(name: "Balanced", temperature: 0.7, topP: 0.95),
        Preset(name: "Creative", temperature: 1.0, topP: 0.98),
        Preset(name: "Greedy", temperature: 0, topP: 1)
    ]

    private var capabilities: Model.Capabilities? { store.models.first { $0.id == store.model }?.capabilities }
    private var temperature: Double { number("temperature") ?? 0.7 }
    private var topP: Double { number("top_p") ?? 0.95 }
    private var contextSize: Int { Int(number("context_size") ?? 8192) }

    private var contextOptions: [Int] {
        var options = [2048, 4096, 8192, 16384, 32768, 65536, 131072]
        if let limit = capabilities?.max_context_length {
            options = options.filter { $0 <= limit }
            if !options.contains(limit) { options.append(limit) }
        }
        if !options.contains(contextSize) { options.append(contextSize) }
        return options.sorted()
    }

    private var preset: String {
        Self.presets.first { abs($0.temperature - temperature) < 0.005 && abs($0.topP - topP) < 0.005 }?.name ?? "Custom"
    }

    private var reasoningMode: String {
        if settings["enable_reasoning"]?.bool == false { return "off" }
        return number("reasoning_budget_tokens") != nil ? "budget" : "on"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Generation settings").font(.headline)
                    Text(store.model).font(.caption).foregroundStyle(Theme.soft)
                        .lineLimit(1).truncationMode(.middle)
                }
                Spacer()
                if !store.model.isEmpty {
                    if store.preparingModel {
                        ProgressView().controlSize(.small)
                    } else if store.activeResidency != nil {
                        Button(store.unloadingModel ? "Unloading…" : "Unload") { store.unloadCurrentModel() }
                            .controlSize(.small)
                            .disabled(store.busy || store.unloadingModel)
                    } else {
                        Button("Load Now") { store.prepareCurrentModel() }
                            .controlSize(.small)
                            .disabled(store.busy || store.unloadingModel)
                    }
                }
            }
            residencyCard
            if !loaded {
                if let issue { Text(issue).foregroundStyle(.orange) } else { ProgressView().controlSize(.small) }
            } else {
                settingsGroup("Sampling") {
                    Picker("Preset", selection: Binding(get: { preset }, set: { name in
                        guard let chosen = Self.presets.first(where: { $0.name == name }) else { return }
                        save(["temperature": .number(chosen.temperature), "top_p": .number(chosen.topP)])
                    })) {
                        ForEach(Self.presets, id: \.name) { Text($0.name).tag($0.name) }
                        if preset == "Custom" { Text("Custom").tag("Custom") }
                    }
                    .pickerStyle(.segmented)
                    slider("Temperature", value: temperature, range: 0...2, key: "temperature")
                    slider("Top P", value: topP, range: 0...1, key: "top_p")
                }
                settingsGroup("Limits") {
                    Picker("Context length", selection: Binding(get: { contextSize }, set: { save("context_size", .number(Double($0))) })) {
                        ForEach(contextOptions, id: \.self) { Text($0.formatted()).tag($0) }
                    }
                    TextField("Max tokens", text: $maxTokens, prompt: Text("No limit"))
                        .onSubmit { saveLimit("max_tokens", input: maxTokens) }
                    TextField("Tool round limit", text: $toolRounds, prompt: Text("No limit"))
                        .onSubmit { saveLimit("max_tool_rounds", input: toolRounds) }
                }
                settingsGroup("Reasoning") {
                    if capabilities?.canReason == true {
                        Picker("Reasoning", selection: Binding(get: { reasoningMode }, set: setReasoning)) {
                            Text("Off").tag("off")
                            Text("On").tag("on")
                            Text("Budget").tag("budget")
                        }
                        if reasoningMode == "budget" {
                            Stepper(value: Binding(get: { Int(number("reasoning_budget_tokens") ?? 1024) },
                                                   set: { save("reasoning_budget_tokens", .number(Double($0))) }),
                                    in: 128...32768, step: 128) {
                                LabeledContent("Thinking budget", value: "\(Int(number("reasoning_budget_tokens") ?? 1024)) tokens")
                            }
                        }
                    }
                    Toggle("Drop earlier reasoning from new requests",
                           isOn: Binding(get: { settings["drop_reasoning_between_turns"]?.bool ?? false },
                                         set: { save("drop_reasoning_between_turns", .bool($0)) }))
                }
                HStack {
                    Text("Applies to every reply on \(store.profile.name).").font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    if let onOpenModelSettings, !store.model.isEmpty {
                        Button("Model Overrides…", action: onOpenModelSettings).buttonStyle(.link).font(.caption)
                    }
                }
                if let issue { Label(issue, systemImage: "exclamationmark.triangle").font(.caption).foregroundStyle(.orange) }
            }
        }
        .padding(14).frame(width: 414)
        .emberPopover()
        .task {
            do {
                settings = try await client.runtimeSettings()
                maxTokens = number("max_tokens").map { String(Int($0)) } ?? ""
                toolRounds = number("max_tool_rounds").map { String(Int($0)) } ?? ""
                loaded = true
            } catch { issue = error.localizedDescription }
        }
    }

    private func settingsGroup<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title.uppercased()).font(.system(size: 10, weight: .semibold))
                .tracking(0.8).foregroundStyle(Theme.soft)
            Form { content() }.formStyle(.columns).controlSize(.small)
        }
        .padding(10).frame(maxWidth: .infinity, alignment: .leading)
        .emberCard(9, fill: Theme.raised)
    }

    @ViewBuilder private var residencyCard: some View {
        if let status = store.prepareStatus {
            HStack(spacing: 6) {
                ProgressView().controlSize(.small)
                Text(status).font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            .padding(8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .emberCard(8, fill: Theme.raised)
        } else if let residency = store.activeResidency {
            let summary = residency.summary
            VStack(alignment: .leading, spacing: 5) {
                HStack(spacing: 6) {
                    Circle().fill(placementColor(summary.placement)).frame(width: 7, height: 7)
                    Text(summary.headline).font(.caption.weight(.medium)).lineLimit(2)
                }
                if let weights = summary.weightsFraction, let kv = summary.kvFraction {
                    GeometryReader { geo in
                        ZStack(alignment: .leading) {
                            Capsule().fill(Theme.raised)
                            HStack(spacing: 0) {
                                Rectangle().fill(Color.accentColor).frame(width: geo.size.width * weights)
                                Rectangle().fill(Color.accentColor.opacity(0.45)).frame(width: geo.size.width * kv)
                            }
                            .clipShape(Capsule())
                        }
                    }
                    .frame(height: 5)
                }
                if let detail = summary.detail {
                    Text(detail).font(.caption2).foregroundStyle(.secondary)
                }
            }
            .padding(8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .emberCard(8, fill: Theme.raised)
        }
    }

    private func placementColor(_ placement: String) -> Color {
        switch placement {
        case "gpu": .green
        case "cpu_offload": .orange
        default: .secondary
        }
    }

    private func slider(_ label: String, value: Double, range: ClosedRange<Double>, key: String) -> some View {
        LabeledContent(label) {
            HStack {
                Slider(value: Binding(get: { value }, set: { settings = settings.setting(key, .number(($0 * 100).rounded() / 100)) }),
                       in: range) { editing in
                    if !editing, let value = settings[key] { save(key, value) }
                }
                Text(value.formatted(.number.precision(.fractionLength(2)))).monospacedDigit().frame(width: 36)
            }
        }
    }

    private func saveLimit(_ key: String, input: String) {
        let value = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if value.isEmpty {
            save(key, .null)
        } else if let limit = Int(value), limit > 0 {
            save(key, .number(Double(limit)))
        } else {
            issue = "Enter a positive whole number or clear the field for no limit."
        }
    }

    private func setReasoning(_ mode: String) {
        switch mode {
        case "off": save(["enable_reasoning": .bool(false), "reasoning_budget_tokens": .null])
        case "budget": save(["enable_reasoning": .bool(true),
                             "reasoning_budget_tokens": .number(number("reasoning_budget_tokens") ?? 1024)])
        default: save(["enable_reasoning": .bool(true), "reasoning_budget_tokens": .null])
        }
    }

    private func number(_ key: String) -> Double? {
        if case .number(let value)? = settings[key] { return value }
        return nil
    }

    private func save(_ key: String, _ value: JSONValue) { save([key: value]) }

    private func save(_ patch: [String: JSONValue]) {
        for (key, value) in patch { settings = settings.setting(key, value) }
        issue = nil
        Task {
            do { settings = try await client.saveRuntimeSettings(.object(patch)) }
            catch { issue = error.localizedDescription }
        }
    }
}
