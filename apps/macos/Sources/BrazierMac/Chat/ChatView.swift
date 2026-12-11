import AppKit
import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct ChatView: View {
    @Bindable var store: AppStore
    let openDownloads: () -> Void
    @State private var importing = false
    @State private var choosingModel = false
    @State private var choosingTools = false
    @State private var tuning = false
    @State private var hovering: String?
    @State private var editingModel: (model: LocalModel, kind: ModelKind, profile: JSONValue)?
    @FocusState private var composerFocused: Bool

    var body: some View {
        VStack(spacing: 0) {
            if store.connecting && store.client == nil {
                Spacer()
                ProgressView("Connecting to Brazier…")
                Spacer()
            } else if store.path.isEmpty && !store.busy {
                Spacer()
                emptyChat
                Spacer()
            } else {
                transcript
            }
            if let issue = store.issue {
                HStack {
                    Label(issue, systemImage: "exclamationmark.circle").foregroundStyle(.orange)
                    Spacer()
                    if store.client == nil {
                        Button("Reconnect") { Task { await store.connect() } }
                    }
                    Button { store.issue = nil } label: { Image(systemName: "xmark") }
                        .buttonStyle(.borderless)
                }
                .font(.callout).padding(10)
            }
            composer
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.data], allowsMultipleSelection: true) { choice in
            switch choice {
            case .success(let urls): Task { for url in urls { await store.attach(url) } }
            case .failure(let error): store.report(error)
            }
        }
        .dropDestination(for: URL.self) { urls, _ in
            let files = urls.filter(\.isFileURL)
            guard !files.isEmpty, !store.busy, store.client != nil else { return false }
            Task { for file in files { await store.attach(file) } }
            return true
        }
        .onChange(of: store.modelPickerRevision) { if !store.busy && !store.models.isEmpty { choosingModel = true } }
        .sheet(isPresented: Binding(get: { editingModel != nil }, set: { if !$0 { editingModel = nil } })) {
            if let editing = editingModel, let client = store.client {
                ModelSettingsSheet(client: client, model: editing.model, kind: editing.kind, profile: editing.profile) {
                    Task { await store.refreshModels() }
                }
            }
        }
    }

    private var emptyChat: some View {
        VStack(spacing: 14) {
            Image(systemName: store.incognito ? "eye.slash" : "flame")
                .font(.system(size: 26, weight: .medium))
                .foregroundStyle(Theme.accent)
                .frame(width: 58, height: 58)
                .emberCard(14, fill: Theme.accentDark, stroke: Theme.accent.opacity(0.3))
                .shadow(color: Theme.accent.opacity(0.18), radius: 22)
            Text(store.incognito ? "Incognito chat" : "What’s on your mind?")
                .font(.system(size: 24, weight: .semibold))
            Text(store.incognito ? "This conversation won’t appear in your history."
                 : "Chat with your models on this Mac or a connected host.")
                .foregroundStyle(.secondary)
            if store.models.isEmpty && store.client != nil {
                Button("Set Up a Model…", action: openDownloads)
                    .buttonStyle(EmberPrimaryButtonStyle()).controlSize(.large).padding(.top, 5)
            }
        }
        .multilineTextAlignment(.center)
        .padding(24)
    }

    private var transcript: some View {
        let graph = MessageGraph(store.messages)
        let path = store.path
        return ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 26) {
                    ForEach(ChatDisplayItem.build(path: path, graph: graph)) { item in
                        message(item, graph: graph, canRetry: path.last?.id == item.id)
                    }
                    if store.busy {
                        HStack(alignment: .top, spacing: 12) {
                        ChatAvatar(user: false, active: true)
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Brazier").font(.system(size: 13, weight: .semibold)).frame(height: 26)
                            if !store.trace.isEmpty {
                                traceView(store.trace + (store.reasoning.isEmpty ? [] : [.reasoning(store.reasoning)]), streaming: true)
                            } else if !store.reasoning.isEmpty {
                                ReasoningView(text: store.reasoning, streaming: true)
                                .foregroundStyle(.secondary)
                            }
                            if !store.partial.isEmpty {
                                MessageContentView(text: store.partial)
                            } else {
                                HStack {
                                    ProgressView().controlSize(.small)
                                    Text(store.loadingMessage).foregroundStyle(Theme.muted)
                                }
                            }
                        }
                        }
                    }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .frame(maxWidth: 780)
                .padding(.horizontal, 28).padding(.vertical, 22)
                .frame(maxWidth: .infinity)
            }
            .onChange(of: store.leaf, initial: true) { proxy.scrollTo("bottom", anchor: .bottom) }
            .onChange(of: store.partial) { proxy.scrollTo("bottom", anchor: .bottom) }
        }
    }

    private func message(_ displayed: ChatDisplayItem, graph: MessageGraph, canRetry: Bool) -> some View {
        let item = displayed.message
        let root = graph.turnRoot(of: item)
        let siblings = graph.siblings(of: root)
        let index = siblings.firstIndex(where: { $0.id == root.id })
        return HStack(alignment: .top, spacing: 12) {
          ChatAvatar(user: item.role == "user")
          VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Text(item.role == "user" ? "You" : "Brazier").font(.system(size: 13, weight: .semibold))
                if let model = item.model, item.role != "user", !model.isEmpty {
                    Text(model).font(.system(size: 11)).foregroundStyle(Theme.muted).lineLimit(1)
                }
                Spacer()
                if let index, siblings.count > 1 {
                    Button { store.follow(siblings[index - 1]) } label: { Image(systemName: "chevron.left") }
                        .disabled(index == 0 || store.busy)
                        .help("Previous branch")
                    Text("\(index + 1) of \(siblings.count)").monospacedDigit()
                        .font(.system(size: 11)).foregroundStyle(Theme.muted)
                    Button { store.follow(siblings[index + 1]) } label: { Image(systemName: "chevron.right") }
                        .disabled(index + 1 >= siblings.count || store.busy)
                        .help("Next branch")
                }
                HStack(spacing: 8) {
                    Button {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(displayed.answer, forType: .string)
                    } label: { Image(systemName: "doc.on.doc") }
                    .help("Copy")
                    if item.role == "user" {
                        Button {
                            store.startEdit(item)
                            composerFocused = true
                        } label: { Image(systemName: "pencil") }
                        .disabled(store.busy)
                        .help("Edit as a new branch")
                        if canRetry {
                            Button { store.regenerate(item) } label: { Image(systemName: "arrow.clockwise") }
                                .disabled(store.busy || store.model.isEmpty)
                                .help("Ask again")
                        }
                    } else {
                        Button { store.regenerate(item) } label: { Image(systemName: "arrow.clockwise") }
                            .disabled(store.busy || store.model.isEmpty)
                            .help("Regenerate as a new branch")
                    }
                }
                .opacity(hovering == item.id || canRetry ? 1 : 0)
            }
            .buttonStyle(.borderless)
            .foregroundStyle(Theme.muted)
            .frame(minHeight: 26)
            if displayed.trace.count == 1, case .reasoning(let reasoning) = displayed.trace[0] {
                ReasoningView(text: reasoning)
                    .foregroundStyle(.secondary)
            } else if !displayed.trace.isEmpty {
                traceView(displayed.trace)
            }
            MessageContentView(text: displayed.answer)
            if item.role == "user" { attachmentViews(item.attachments) }
          }
        }
        .contentShape(Rectangle())
        .onHover { inside in
            if inside { hovering = item.id } else if hovering == item.id { hovering = nil }
        }
    }

    private func traceView(_ trace: [TraceStep], streaming: Bool = false) -> some View {
        DisclosureGroup {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(Array(trace.enumerated()), id: \.offset) { _, step in
                    switch step {
                    case .reasoning(let text), .text(let text): MessageContentView(text: text)
                    case .tool(let call):
                        DisclosureGroup {
                            VStack(alignment: .leading, spacing: 8) {
                                if !call.arguments.isEmpty {
                                    ScrollView(.horizontal) {
                                        Text(call.arguments).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                                    }
                                }
                                if !call.output.isEmpty { MessageContentView(text: call.output) }
                                if let client = store.client {
                                    ForEach(call.media ?? [], id: \.sha256) { file in
                                        AttachmentView(hash: file.sha256, name: file.name ?? file.sha256,
                                                       image: file.mime_type.hasPrefix("image/"), client: client)
                                    }
                                }
                            }
                        } label: {
                            Label(call.name, systemImage: call.is_error ? "exclamationmark.triangle" : "wrench.adjustable")
                                .font(.system(size: 12, design: .monospaced))
                                .foregroundStyle(call.is_error ? Color.orange : Theme.text)
                                .padding(.horizontal, 8).padding(.vertical, 3)
                                .emberCard(7, fill: Theme.raised)
                        }
                    case .media(let files): attachmentViews(files)
                    }
                }
            }.padding(.top, 4)
        } label: {
            Label(streaming ? "Working…" : "Reasoning and tool activity", systemImage: "list.bullet.rectangle")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.soft)
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        .emberCard(9)
    }

    private func attachmentViews(_ files: [JSONValue]) -> some View {
        ForEach(Array(files.enumerated()), id: \.offset) { _, file in
            if let hash = file["sha256"]?.string, let client = store.client {
                AttachmentView(hash: hash, name: file["name"]?.string ?? hash,
                               image: file["mime_type"]?.string?.hasPrefix("image/") == true, client: client)
            }
        }
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 8) {
            if store.editing != nil {
                HStack {
                    Label("Editing as a new branch", systemImage: "pencil")
                    Spacer()
                    Button("Cancel Edit", action: store.cancelEdit).disabled(store.savingPrompt)
                }.font(.callout)
            }
            if !store.attachments.isEmpty {
                ScrollView(.horizontal) {
                    HStack {
                        ForEach(store.attachments) { file in
                            HStack {
                                Label(file.name, systemImage: "doc")
                                Button { store.detach(file) } label: { Image(systemName: "xmark") }
                                    .buttonStyle(.plain).help("Remove attachment").disabled(store.savingPrompt)
                            }
                            .font(.system(size: 12))
                            .padding(.horizontal, 8).padding(.vertical, 4)
                            .emberCard(7, fill: Theme.raised)
                        }
                    }
                }.scrollIndicators(.hidden)
            }
            ZStack(alignment: .topLeading) {
                TextEditor(text: $store.draft)
                    .disabled(store.savingPrompt)
                    .font(.system(size: 14))
                    .scrollContentBackground(.hidden)
                    .focused($composerFocused)
                    .frame(minHeight: 53, maxHeight: 98)
                    .onKeyPress(keys: [.return]) { press in
                        guard press.modifiers.isEmpty else { return .ignored }
                        store.send()
                        return .handled
                    }
                if store.draft.isEmpty {
                    Text(store.path.isEmpty ? "Message Brazier…" : "Continue this branch…").foregroundStyle(Theme.muted)
                        .padding(.leading, 5).padding(.top, 2).allowsHitTesting(false)
                }
            }
            HStack(spacing: 12) {
                Menu {
                    Button("Choose Files…") { importing = true }
                    Button("Paste Image") {
                        guard let image = NSImage(pasteboard: .general),
                              let tiff = image.tiffRepresentation,
                              let bytes = NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:]) else { return }
                        Task { await store.pasteImage(bytes) }
                    }
                } label: { Image(systemName: "paperclip") }
                .menuStyle(.button)
                .buttonStyle(EmberIconButtonStyle())
                .menuIndicator(.hidden)
                .fixedSize()
                .help("Attach files").disabled(store.busy || store.client == nil)
                if !store.hostTools.isEmpty || store.memoryPreference != nil {
                    Button { choosingTools.toggle() } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "wrench.adjustable")
                            Text(store.enabledTools.isEmpty ? "Tools" : "\(store.enabledTools.count)")
                                .font(.system(size: 11.5, weight: .semibold)).monospacedDigit()
                        }.padding(.horizontal, 7)
                    }
                    .buttonStyle(EmberIconButtonStyle(active: !store.enabledTools.isEmpty))
                    .help("Tools and memory")
                    .popover(isPresented: $choosingTools) { ToolsPopover(store: store) }
                    .disabled(store.busy)
                }
                if store.models.isEmpty {
                    Button("No Model Selected", action: openDownloads)
                } else {
                    ViewThatFits(in: .horizontal) {
                        modelPickerButton(store.model).fixedSize()
                        modelPickerButton("Choose Model…")
                    }
                    .popover(isPresented: $choosingModel) {
                        ChatModelPicker(store: store) { choosingModel = false }
                    }
                    .frame(maxWidth: 280)
                    .disabled(store.busy)
                }
                if let client = store.client {
                    Button { tuning.toggle() } label: { Image(systemName: "slider.horizontal.3") }
                        .buttonStyle(EmberIconButtonStyle(active: tuning))
                        .help("Generation settings")
                        .popover(isPresented: $tuning) {
                            InferencePopover(store: store, client: client) {
                                tuning = false
                                openActiveModelSettings(client: client)
                            }
                        }
                }
                Spacer()
                Button {
                    store.newChat(privateMode: !store.incognito)
                } label: {
                    Image(systemName: store.incognito ? "eye.slash.fill" : "eye.slash")
                }
                .buttonStyle(EmberIconButtonStyle(active: store.incognito))
                .help(store.incognito ? "Exit incognito" : "New incognito chat").disabled(store.busy)
                if store.busy {
                    Button { store.stop() } label: { Image(systemName: "stop.fill") }
                        .buttonStyle(EmberIconButtonStyle(active: true))
                        .help("Stop (⌘.)")
                } else {
                    Button(action: store.send) { Image(systemName: "arrow.up") }
                        .buttonStyle(EmberPrimaryButtonStyle())
                        .help("Send (⏎)")
                        .keyboardShortcut(.return, modifiers: .command)
                        .disabled(store.client == nil || store.connecting || store.selecting || store.model.isEmpty ||
                                  (store.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
                                   store.attachments.isEmpty && store.editing?.attachments.isEmpty != false))
                }
            }
        }
        .padding(.horizontal, 14).padding(.vertical, 12)
        .emberCard(14, fill: Theme.panel, stroke: composerFocused ? Theme.accent.opacity(0.45) : Theme.lineStrong)
        .shadow(color: .black.opacity(0.5), radius: 18, y: 6)
        .frame(maxWidth: 780)
        .padding(.horizontal, 22).padding(.top, 8)
        .overlay(alignment: .bottom) {
            Text(store.incognito ? "Incognito: this chat is not saved to history."
                 : "Local models can be inaccurate. Verify important information.")
                .font(.system(size: 10.5)).foregroundStyle(Theme.muted)
                .offset(y: 17)
        }
        .padding(.bottom, 26)
    }

    private func modelPickerButton(_ title: String) -> some View {
        Button { choosingModel.toggle() } label: {
            HStack(spacing: 6) {
                Image(systemName: "cube").foregroundStyle(Theme.accent)
                if store.preparingModel {
                    ProgressView().controlSize(.mini)
                } else if let residency = store.activeResidency {
                    Circle()
                        .fill(residency.placement == "gpu" ? Color.green : residency.placement == "cpu_offload" ? .orange : .secondary)
                        .frame(width: 7, height: 7)
                }
                Text(title).lineLimit(1).font(.system(size: 12, weight: .medium)).foregroundStyle(Theme.text)
                Image(systemName: "chevron.up.chevron.down").font(.system(size: 9)).foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 9).frame(height: 28)
            .emberCard(7, fill: choosingModel ? Theme.raised : Theme.panel)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(store.activeResidency?.description ?? store.model)
        .accessibilityLabel("Choose Model")
        .accessibilityValue(store.model)
        .pointingHandCursor()
    }

    private func openActiveModelSettings(client: BrazierClient) {
        let targetID = store.model
        guard !targetID.isEmpty else { return }
        Task {
            do {
                async let library = client.libraryModels()
                async let settings = client.modelSettings()
                let (models, profiles) = try await (library, settings)
                guard let found = models.first(where: { $0.id == targetID }) else { return }
                editingModel = (found, profiles.kinds?[found.id] ?? found.kind, profiles.models[found.id] ?? .object([:]))
            } catch { store.report(error) }
        }
    }
}

private struct ToolsPopover: View {
    let store: AppStore

    private var groups: [(String, [HostTool])] {
        var order: [String] = []
        var byGroup: [String: [HostTool]] = [:]
        for tool in store.hostTools {
            if byGroup[tool.group] == nil { order.append(tool.group) }
            byGroup[tool.group, default: []].append(tool)
        }
        return order.sorted { ($0 == "Built-in" ? 0 : 1, $0) < ($1 == "Built-in" ? 0 : 1, $1) }.map { ($0, byGroup[$0] ?? []) }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Tools").font(.headline)
                Spacer()
                let all = store.hostTools.map(\.name)
                let allOn = !all.isEmpty && all.allSatisfy(store.enabledTools.contains)
                Button(allOn ? "Turn All Off" : "Turn All On") { store.setTools(all, enabled: !allOn) }
                    .buttonStyle(.link).disabled(all.isEmpty)
            }
            if let preference = store.memoryPreference {
                Label {
                    Text(store.incognito ? "Memory is off in incognito chats."
                         : preference.enabled ? "Memory is on. Change it in Manage → Chat."
                         : "Memory is off. Turn it on in Manage → Chat.")
                } icon: { Image(systemName: "brain") }
                .font(.caption).foregroundStyle(.secondary)
            }
            if store.hostTools.isEmpty {
                Text("This host offers no tools.").foregroundStyle(.secondary)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 12) {
                        ForEach(groups, id: \.0) { name, tools in
                            VStack(alignment: .leading, spacing: 4) {
                                Text(name).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                                ForEach(tools) { tool in
                                    Toggle(isOn: Binding(get: { store.enabledTools.contains(tool.name) },
                                                         set: { store.setTool(tool.name, enabled: $0) })) {
                                        VStack(alignment: .leading, spacing: 1) {
                                            HStack(spacing: 4) {
                                                Text(tool.displayTitle)
                                                if tool.network == true {
                                                    Image(systemName: "globe").font(.caption).foregroundStyle(.secondary)
                                                        .help("Uses the network")
                                                }
                                            }
                                            if let detail = tool.description, !detail.isEmpty {
                                                Text(detail).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                                            }
                                        }
                                    }.toggleStyle(.checkbox)
                                }
                            }
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
        .padding(14).frame(width: 340, height: min(CGFloat(120 + store.hostTools.count * 38), 420))
        .emberPopover()
    }
}

private struct ChatModelPicker: View {
    let store: AppStore
    let dismiss: () -> Void
    @State private var query = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            TextField("Search models", text: $query).textFieldStyle(.roundedBorder)
            List(store.models.filter { query.isEmpty || $0.id.localizedCaseInsensitiveContains(query) ||
                $0.engine?.localizedCaseInsensitiveContains(query) == true }) { model in
                Button {
                    store.model = model.id
                    dismiss()
                } label: {
                    HStack(spacing: 8) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(model.id).lineLimit(1)
                            HStack(spacing: 6) {
                                if let engine = model.engine { Text(engine).font(.caption).foregroundStyle(.secondary) }
                                ForEach(model.capabilities?.capabilityBadges ?? [], id: \.self) { badge in
                                    Image(systemName: CapabilityBadges.icon(badge))
                                        .font(.caption2).foregroundStyle(.secondary)
                                        .help(badge.capitalized)
                                }
                            }
                        }
                        Spacer()
                        if store.loadedModelID == model.id && store.residency != nil {
                            Circle().fill(store.residency?.placement == "gpu" ? Color.green : .orange)
                                .frame(width: 6, height: 6)
                                .help(store.residency?.description ?? "Loaded")
                        }
                        if store.model == model.id { Image(systemName: "checkmark") }
                    }.contentShape(Rectangle())
                }.buttonStyle(.plain)
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            if !store.model.isEmpty {
                Divider()
                HStack {
                    if store.activeResidency != nil {
                        Button("Unload Model", systemImage: "eject") {
                            store.unloadCurrentModel()
                            dismiss()
                        }
                        .controlSize(.small)
                        .disabled(store.busy || store.unloadingModel)
                    } else {
                        Button("Load Now", systemImage: "bolt") {
                            store.prepareCurrentModel()
                            dismiss()
                        }
                        .controlSize(.small)
                        .disabled(store.busy || store.preparingModel)
                    }
                    Spacer()
                    Text("\(store.models.count) available").font(.caption).foregroundStyle(.secondary)
                }
            }
        }.padding(12).frame(width: 410, height: 290)
        .emberPopover()
    }
}

private struct ReasoningView: View {
    let text: String
    var streaming = false
    @State private var expanded: Bool?

    var body: some View {
        DisclosureGroup(isExpanded: Binding(get: { expanded ?? streaming }, set: { expanded = $0 })) {
            MessageContentView(text: text)
        } label: {
            VStack(alignment: .leading, spacing: 3) {
                Text(streaming ? "Thinking…" : "Reasoning").font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(streaming ? Theme.accent : Theme.soft)
                if !(expanded ?? streaming) {
                    Text(text).lineLimit(2).font(.system(size: 12)).foregroundStyle(Theme.muted)
                }
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 7)
        .frame(maxWidth: .infinity, alignment: .leading)
        .emberCard(9)
    }
}

private struct AttachmentView: View {
    let hash: String
    let name: String
    let image: Bool
    let client: BrazierClient
    @State private var thumbnail: NSImage?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let thumbnail {
                Image(nsImage: thumbnail).resizable().scaledToFit().frame(maxWidth: 340, maxHeight: 260)
            }
            Button {
                Task {
                    let panel = NSSavePanel()
                    panel.nameFieldStringValue = name
                    guard panel.runModal() == .OK, let url = panel.url else { return }
                    do { try await client.blob(hash).write(to: url, options: .atomic) }
                    catch { NSApp.presentError(error) }
                }
            } label: {
                Label(name, systemImage: "arrow.down.to.line")
                    .font(.system(size: 12)).foregroundStyle(Theme.soft).lineLimit(1)
                    .padding(.horizontal, 10).padding(.vertical, 7)
            }
            .buttonStyle(.borderless)
        }
        .fixedSize()
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .emberCard(10, fill: Theme.panel)
        .task(id: hash) {
            guard image, let bytes = try? await client.blob(hash) else { return }
            thumbnail = NSImage(data: bytes)
        }
    }
}
