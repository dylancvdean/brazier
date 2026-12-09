import BrazierKit
import SwiftUI

struct ChatMemorySection: View {
    let store: AppStore
    let client: BrazierClient
    let openAutomations: () -> Void
    @State private var activity = Activity()
    @State private var preference = MemoryPreference()
    @State private var loaded = false
    @State private var memories: [Memory] = []
    @State private var filter = ""
    @State private var newText = ""
    @State private var editing: Memory?
    @State private var editText = ""
    @State private var deleting: Memory?
    @State private var defaults = RuntimeSettingsModel()

    init(store: AppStore, client: BrazierClient, openAutomations: @escaping () -> Void = {}) {
        self.store = store
        self.client = client
        self.openAutomations = openAutomations
    }

    private var visible: [Memory] {
        let needle = filter.trimmingCharacters(in: .whitespaces)
        guard !needle.isEmpty else { return memories }
        return memories.filter { $0.text.localizedCaseInsensitiveContains(needle) ||
            $0.tags.contains { $0.localizedCaseInsensitiveContains(needle) } }
    }

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Chat", summary: "The default chat model, and what the model remembers between conversations. Incognito chats never read or write memory.")
            }
            Section("Default Model") {
                DefaultModelPicker(label: "Chat and agent model", key: "default_chat_model", kind: .text, model: defaults) { key, value in
                    defaults.settings = defaults.settings.setting(key, value)
                    activity { defaults.settings = try await client.saveRuntimeSettings(.object([key: value])) }
                }
                Text("Used when no model is selected. It loads on the first message.").font(.caption).foregroundStyle(.secondary)
            }
            Section("Chat Memory") {
                Toggle("Remember across conversations", isOn: Binding(get: { preference.enabled }, set: { value in
                    update { $0.enabled = value }
                }))
                Stepper(value: Binding(get: { preference.recall_count }, set: { value in update { $0.recall_count = value } }),
                        in: 0...100) {
                    LabeledContent("Memories recalled per turn", value: "\(preference.recall_count)")
                }.disabled(!preference.enabled)
                Stepper(value: Binding(get: { preference.recall_chars }, set: { value in update { $0.recall_chars = value } }),
                        in: 0...40000, step: 200) {
                    LabeledContent("Recalled characters per turn", value: "\(preference.recall_chars)")
                }.disabled(!preference.enabled)
            }
            .disabled(!loaded)
            Section("Automated Consolidation") {
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Dreaming: \(preference.dreamingMode.label)").font(.subheadline.weight(.medium))
                        Text("Schedule, model, prompt, change history and Zot background agents live together in Automations.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Manage in Automations…", action: openAutomations)
                }
            }
            Section("Memories") {
                Text("Pinned memories are never pruned by dreaming.").font(.caption).foregroundStyle(.secondary)
                HStack {
                    TextField("Add a memory", text: $newText).onSubmit(add)
                    Button("Add", action: add).disabled(newText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                if memories.count > 6 { TextField("Filter memories", text: $filter) }
                if memories.isEmpty {
                    Text("No memories yet. The model saves them as you chat, or add one above.").foregroundStyle(.secondary)
                } else if visible.isEmpty {
                    Text("No matches").foregroundStyle(.secondary)
                }
                ForEach(visible) { memory in
                    row(memory)
                }
            }
            if activity.issue != nil || activity.notice != nil {
                Section { ActivityFooter(activity: activity) }
            }
        }
        .formStyle(.grouped)
        .task { await load() }
        .onChange(of: store.memoriesRevision) {
            Task { try? await reload() }
        }
        .alert("Delete this memory?", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
            Button("Delete", role: .destructive) {
                if let deleting { activity { try await client.deleteMemory(deleting.id); try await reload() } }
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text(deleting?.text ?? "") }
    }

    @ViewBuilder private func row(_ memory: Memory) -> some View {
        if editing?.id == memory.id {
            VStack(alignment: .leading) {
                TextField("Memory", text: $editText, axis: .vertical).lineLimit(2...6)
                HStack {
                    Spacer()
                    Button("Cancel") { editing = nil }
                    Button("Save") {
                        let text = editText.trimmingCharacters(in: .whitespacesAndNewlines)
                        activity {
                            try await client.updateMemory(memory.id, text: text)
                            editing = nil
                            try await reload()
                        }
                    }.disabled(editText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty).keyboardShortcut(.defaultAction)
                }
            }
        } else {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(memory.text).textSelection(.enabled)
                    HStack(spacing: 6) {
                        if let kind = memory.kind, !kind.isEmpty { Text(kind) }
                        if let day = memory.updated_at?.prefix(10) { Text("Updated \(day)") }
                        ForEach(memory.tags, id: \.self) { Text("#\($0)") }
                    }.font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Button { activity { try await client.updateMemory(memory.id, pinned: !memory.pinned); try await reload() } } label: {
                    Image(systemName: memory.pinned ? "pin.fill" : "pin")
                }.help(memory.pinned ? "Unpin" : "Pin so it is never pruned").buttonStyle(.borderless)
                Button { editing = memory; editText = memory.text } label: { Image(systemName: "pencil") }
                    .help("Edit").buttonStyle(.borderless)
                Button { deleting = memory } label: { Image(systemName: "trash") }
                    .help("Delete").buttonStyle(.borderless)
            }
        }
    }

    private func load() async {
        try? await defaults.load(client)
        do {
            preference = try await client.memoryPreference()
            loaded = true
        } catch { activity.issue = error.localizedDescription }
        memories = (try? await client.memories()) ?? []
    }

    private func reload() async throws { memories = try await client.memories() }

    private func add() {
        let text = newText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        activity {
            try await client.createMemory(text)
            newText = ""
            try await reload()
        }
    }

    private func update(_ change: (inout MemoryPreference) -> Void) {
        var next = preference
        change(&next)
        preference = next
        activity {
            let saved = try await client.saveMemoryPreference(next)
            preference = saved
            store.memoryPreference = saved
        }
    }
}
