import BrazierKit
import SwiftUI

struct ChatMemorySection: View {
    let store: AppStore
    let client: BrazierClient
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
    @State private var dreamPromptDraft = MemoryDream.defaultPrompt

    private var visible: [Memory] {
        let needle = filter.trimmingCharacters(in: .whitespaces)
        guard !needle.isEmpty else { return memories }
        return memories.filter { $0.text.localizedCaseInsensitiveContains(needle) ||
            $0.tags.contains { $0.localizedCaseInsensitiveContains(needle) } }
    }

    private var promptDirty: Bool {
        let saved = preference.dream_prompt?.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveSaved = saved?.isEmpty == false ? saved! : MemoryDream.defaultPrompt
        let current = dreamPromptDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveCurrent = current.isEmpty ? MemoryDream.defaultPrompt : current
        return effectiveCurrent != effectiveSaved
    }

    private var isCustomPrompt: Bool {
        let saved = preference.dream_prompt?.trimmingCharacters(in: .whitespacesAndNewlines)
        return saved?.isEmpty == false && saved != MemoryDream.defaultPrompt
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
            dreamingSection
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
            Section { ActivityFooter(activity: activity) }
        }
        .formStyle(.grouped)
        .task { await load() }
        .onChange(of: store.memoriesRevision) {
            Task { try? await reload() }
        }
        .onChange(of: store.memoryPreference?.last_dream_at) { _, updated in
            if let updated { preference.last_dream_at = updated }
        }
        .alert("Delete this memory?", isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
            Button("Delete", role: .destructive) {
                if let deleting { activity { try await client.deleteMemory(deleting.id); try await reload() } }
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text(deleting?.text ?? "") }
    }

    private var dreamingSection: some View {
        Section("Dreaming") {
            Text("Reviews recent conversations while idle, then merges, prunes and adds memories.")
                .font(.caption).foregroundStyle(.secondary)
            Picker("Schedule", selection: Binding(get: { preference.dreamingMode }, set: { mode in
                update { $0.dreamingMode = mode }
            })) {
                ForEach(DreamingMode.allCases) { mode in
                    Text(mode.label).tag(mode)
                }
            }
            .pickerStyle(.segmented)
            Text(preference.dreamingMode.summary).font(.caption).foregroundStyle(.secondary)
            Stepper(value: Binding(get: { max(1, preference.dream_interval_days) }, set: { value in
                update { $0.dream_interval_days = max(1, value) }
            }), in: 1...365) {
                let days = max(1, preference.dream_interval_days)
                LabeledContent("Dream every", value: "\(days) \(days == 1 ? "day" : "days")")
            }
            .disabled(preference.dreamingMode == .off)
            if let last = preference.last_dream_at, last > 0 {
                LabeledContent("Last dreamed",
                               value: Date(timeIntervalSince1970: last / 1000).formatted(date: .abbreviated, time: .shortened))
            }
            DisclosureGroup("Dreaming prompt") {
                VStack(alignment: .leading, spacing: 8) {
                    Text("The system prompt for each dreaming pass.").font(.caption).foregroundStyle(.secondary)
                    TextEditor(text: $dreamPromptDraft)
                        .font(.system(.callout, design: .monospaced))
                        .frame(minHeight: 150, maxHeight: 240)
                        .padding(6)
                        .background(.background, in: RoundedRectangle(cornerRadius: 6))
                        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.quaternary))
                    HStack {
                        Button("Reset to Default") {
                            dreamPromptDraft = MemoryDream.defaultPrompt
                            update { $0.dream_prompt = nil }
                        }
                        .disabled(!isCustomPrompt && !promptDirty)
                        Spacer()
                        Button("Save Prompt") { saveDreamPrompt() }
                            .buttonStyle(.borderedProminent)
                            .disabled(!promptDirty)
                    }
                }
                .padding(.top, 4)
            }
            HStack {
                if store.dreaming {
                    ProgressView().controlSize(.small)
                    Text(store.dreamStatus ?? "Dreaming…").foregroundStyle(.secondary)
                    Spacer()
                    Button("Stop") { store.cancelDream() }
                } else {
                    Button("Run Dreaming Now", systemImage: "brain") { store.runDream() }
                        .disabled(store.model.isEmpty || store.busy)
                    Spacer()
                    Text(store.model.isEmpty ? "Choose a chat model first" : "Uses \(store.model)")
                        .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
        }
        .disabled(!loaded)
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
            let saved = preference.dream_prompt?.trimmingCharacters(in: .whitespacesAndNewlines)
            dreamPromptDraft = saved?.isEmpty == false ? saved! : MemoryDream.defaultPrompt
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

    private func saveDreamPrompt() {
        let trimmed = dreamPromptDraft.trimmingCharacters(in: .whitespacesAndNewlines)
        let custom = trimmed.isEmpty || trimmed == MemoryDream.defaultPrompt ? nil : trimmed
        if custom == nil { dreamPromptDraft = MemoryDream.defaultPrompt }
        update { $0.dream_prompt = custom }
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
