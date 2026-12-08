import AppKit
import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct ChatView: View {
    @Bindable var store: AppStore
    let openDownloads: () -> Void
    @State private var importing = false
    @State private var choosingModel = false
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
    }

    private var emptyChat: some View {
        VStack(spacing: 14) {
            Image(systemName: store.incognito ? "eye.slash" : "bubble.left.and.sparkles")
                .font(.system(size: 44, weight: .light))
                .foregroundStyle(Color.accentColor)
            Text(store.incognito ? "Incognito chat" : "What’s on your mind?")
                .font(.system(.largeTitle, design: .rounded, weight: .semibold))
            Text(store.incognito ? "This conversation won’t appear in your history."
                 : "Chat with your models on this Mac or a connected host.")
                .foregroundStyle(.secondary)
            if store.models.isEmpty && store.client != nil {
                Button("Set Up a Model…", action: openDownloads).controlSize(.large).padding(.top, 5)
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
                LazyVStack(alignment: .leading, spacing: 22) {
                    ForEach(ChatDisplayItem.build(path: path, graph: graph)) { item in
                        message(item, graph: graph, canRetry: path.last?.id == item.id)
                    }
                    if store.busy {
                        VStack(alignment: .leading, spacing: 9) {
                            Label("Brazier", systemImage: "sparkle")
                                .font(.headline).foregroundStyle(Color.accentColor)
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
                                    Text(store.loadingMessage).foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                    Color.clear.frame(height: 1).id("bottom")
                }
                .frame(maxWidth: 740)
                .padding(28)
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
        return VStack(alignment: .leading, spacing: 9) {
            HStack {
                Label(item.role == "user" ? "You" : "Brazier", systemImage: item.role == "user" ? "person.crop.circle" : "sparkle")
                    .font(.headline)
                Spacer()
                if let index, siblings.count > 1 {
                    Button { store.follow(siblings[index - 1]) } label: { Image(systemName: "chevron.left") }
                        .disabled(index == 0 || store.busy)
                        .help("Previous branch")
                    Text("\(index + 1) of \(siblings.count)").monospacedDigit()
                    Button { store.follow(siblings[index + 1]) } label: { Image(systemName: "chevron.right") }
                        .disabled(index + 1 >= siblings.count || store.busy)
                        .help("Next branch")
                }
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
            .buttonStyle(.borderless)
            if displayed.trace.count == 1, case .reasoning(let reasoning) = displayed.trace[0] {
                ReasoningView(text: reasoning)
                    .foregroundStyle(.secondary)
            } else if !displayed.trace.isEmpty {
                traceView(displayed.trace)
            }
            MessageContentView(text: displayed.answer)
            if item.role == "user" { attachmentViews(item.attachments) }
        }
        .padding(item.role == "user" ? 14 : 0)
        .background(item.role == "user" ? Color.secondary.opacity(0.08) : Color.clear, in: RoundedRectangle(cornerRadius: 12))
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
                            Label(call.name, systemImage: call.is_error ? "exclamationmark.triangle" : "wrench.and.screwdriver")
                        }
                    case .media(let files): attachmentViews(files)
                    }
                }
            }.padding(.top, 4)
        } label: {
            Label(streaming ? "Working…" : "Reasoning and tool activity", systemImage: "list.bullet.rectangle")
                .foregroundStyle(.secondary)
        }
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
                            .padding(6).background(.quaternary, in: Capsule())
                        }
                    }
                }.scrollIndicators(.hidden)
            }
            ZStack(alignment: .topLeading) {
                TextEditor(text: $store.draft)
                    .disabled(store.savingPrompt)
                    .font(.body)
                    .scrollContentBackground(.hidden)
                    .focused($composerFocused)
                    .frame(minHeight: 53, maxHeight: 98)
                    .onKeyPress(keys: [.return]) { press in
                        guard press.modifiers.isEmpty else { return .ignored }
                        store.send()
                        return .handled
                    }
                if store.draft.isEmpty {
                    Text("Message Brazier…").foregroundStyle(.tertiary)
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
                .menuIndicator(.hidden)
                .help("Attach files").disabled(store.busy || store.client == nil)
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
                Spacer()
                Button {
                    store.newChat(privateMode: !store.incognito)
                } label: {
                    Image(systemName: store.incognito ? "eye.slash.fill" : "eye.slash")
                        .foregroundStyle(store.incognito ? Color.accentColor : Color.secondary)
                }.help(store.incognito ? "Exit incognito" : "New incognito chat").disabled(store.busy)
                if store.busy {
                    Button("Stop", systemImage: "stop.fill") { store.stop() }
                } else {
                    Button("Send", systemImage: "arrow.up", action: store.send)
                        .buttonStyle(.borderedProminent)
                        .keyboardShortcut(.return, modifiers: .command)
                        .disabled(store.client == nil || store.connecting || store.selecting || store.model.isEmpty ||
                                  (store.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
                                   store.attachments.isEmpty && store.editing?.attachments.isEmpty != false))
                }
            }
        }
        .padding(12)
        .background(.background, in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary))
        .frame(maxWidth: 740)
        .padding(.horizontal, 22).padding(.bottom, 18).padding(.top, 8)
    }

    private func modelPickerButton(_ title: String) -> some View {
        Button(title, systemImage: "chevron.up.chevron.down") { choosingModel.toggle() }
            .help(store.model)
            .accessibilityLabel("Choose Model")
            .accessibilityValue(store.model)
    }
}

private struct ChatModelPicker: View {
    let store: AppStore
    let dismiss: () -> Void
    @State private var query = ""

    var body: some View {
        VStack(alignment: .leading) {
            TextField("Search models", text: $query).textFieldStyle(.roundedBorder)
            List(store.models.filter { query.isEmpty || $0.id.localizedCaseInsensitiveContains(query) ||
                $0.engine?.localizedCaseInsensitiveContains(query) == true }) { model in
                Button {
                    store.model = model.id
                    dismiss()
                } label: {
                    HStack {
                        VStack(alignment: .leading) {
                            Text(model.id)
                            if let engine = model.engine { Text(engine).font(.caption).foregroundStyle(.secondary) }
                        }
                        Spacer()
                        if store.model == model.id { Image(systemName: "checkmark") }
                    }.contentShape(Rectangle())
                }.buttonStyle(.plain)
            }.listStyle(.plain)
        }.padding(12).frame(width: 390, height: 250)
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
            VStack(alignment: .leading) {
                Text(streaming ? "Thinking…" : "Reasoning")
                if !(expanded ?? streaming) {
                    Text(text).lineLimit(1).font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }
}

private struct AttachmentView: View {
    let hash: String
    let name: String
    let image: Bool
    let client: BrazierClient
    @State private var thumbnail: NSImage?

    var body: some View {
        VStack(alignment: .leading) {
            if let thumbnail {
                Image(nsImage: thumbnail).resizable().scaledToFit().frame(maxWidth: 340, maxHeight: 220)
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
            }
            .buttonStyle(.borderless)
        }
        .task(id: hash) {
            guard image, let bytes = try? await client.blob(hash) else { return }
            thumbnail = NSImage(data: bytes)
        }
    }
}
