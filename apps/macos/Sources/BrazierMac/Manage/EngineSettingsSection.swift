import BrazierKit
import SwiftUI

struct EngineSettingsSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var settings: JSONValue = .object([:])
    @State private var saved: JSONValue = .object([:])
    @State private var targets: [BrazierClient.Hardware.Target] = []

    static let groups: [(String, [ModelSettingField])] = [
        ("Hardware", [
            .init("gpu_layers", "GPU layers", .integer, "Layers offloaded to the GPU. 0 runs on the CPU only."),
            .init("threads", "CPU threads", .integer, "Blank picks automatically."),
            .init("flash_attention", "Flash attention", .toggle)
        ]),
        ("Context", [
            .init("context_size", "Context size", .integer, "Tokens a chat model keeps in memory."),
            .init("batch_size", "Batch size", .integer),
            .init("kv_cache_type_k", "K cache type", .choice(["f16", "q8_0", "q4_0"])),
            .init("kv_cache_type_v", "V cache type", .choice(["f16", "q8_0", "q4_0"]))
        ]),
        ("Sampling", [
            .init("temperature", "Temperature", .decimal),
            .init("top_p", "Top P", .decimal),
            .init("max_tokens", "Max response tokens", .integer),
            .init("enable_reasoning", "Reasoning", .toggle),
            .init("drop_reasoning_between_turns", "Drop reasoning between turns", .toggle),
            .init("reasoning_budget_tokens", "Reasoning budget", .integer),
            .init("max_tool_rounds", "Max tool rounds", .integer)
        ]),
        ("Loading", [
            .init("jit_loading", "Load models on first use", .toggle),
            .init("generation_memory_policy", "Generation memory", .choice(["auto", "coresident", "exclusive"]),
                  "Whether image and video generation share memory with the chat model."),
            .init("generation_memory_headroom_mb", "Memory headroom (MB)", .integer),
            .init("reload_llm_after_generation", "Reload chat model after generation", .toggle),
            .init("llama_release_channel", "llama.cpp releases", .choice(["stable", "nightly"])),
            .init("whisper_release_channel", "whisper.cpp releases", .choice(["stable", "nightly"])),
            .init("build_jobs", "Source build jobs", .integer)
        ])
    ]

    static let nullable: Set<String> = ["threads", "max_tokens", "reasoning_budget_tokens", "max_tool_rounds"]

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Engine Settings", summary: "Defaults for every model on this host. Model Library settings override them per model.")
                Picker("Target", selection: Binding(get: { settings["target"]?.string ?? "auto" }, set: { settings = settings.setting("target", .string($0)) })) {
                    Text("Auto").tag("auto")
                    ForEach(targets.filter(\.available)) { target in Text(target.name).tag(target.id) }
                }
                if settings["gpu_layers"]?.int != 0 {
                    Button("Use CPU Only") { settings = settings.setting("gpu_layers", .number(0)) }
                        .help("Run models without GPU offload, for hosts whose GPU can’t run Metal or CUDA.")
                }
            }
            ForEach(Self.groups, id: \.0) { title, fields in
                Section(title) {
                    ForEach(fields) { field in
                        SettingFieldRow(field: field, optional: Self.nullable.contains(field.key), value: Binding(
                            get: { settings[field.key] }, set: { settings = settings.setting(field.key, $0 ?? .null) }))
                    }
                }
            }
            Section {
                HStack {
                    Button("Revert") { settings = saved }.disabled(settings == saved)
                    Spacer()
                    Button("Save") {
                        activity {
                            let changed = settings.fields.filter { saved[$0.key] != $0.value }
                            saved = try await client.saveRuntimeSettings(.object(changed))
                            settings = saved
                            activity.notice = "Saved."
                        }
                    }
                    .buttonStyle(.borderedProminent).disabled(settings == saved)
                }
                ActivityFooter(activity: activity)
            }
        }
        .formStyle(.grouped)
        .task {
            activity {
                async let system = try? client.hardware()
                saved = try await client.runtimeSettings()
                settings = saved
                targets = await system?.targets ?? []
            }
        }
    }
}
