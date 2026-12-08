import AppKit
import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct ChatView: View {
    @Bindable var store: AppStore
    let openDownloads: () -> Void
    @State private var importing = false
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
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 22) {
                    ForEach(store.path.filter { ["user", "assistant"].contains($0.role) }) { item in
                        message(item)
                    }
                    if store.busy {
                        VStack(alignment: .leading, spacing: 9) {
                            Label("Brazier", systemImage: "sparkle")
                                .font(.headline).foregroundStyle(Color.accentColor)
                            if !store.reasoning.isEmpty {
                                DisclosureGroup("Reasoning") {
                                    MessageContentView(text: store.reasoning)
                                }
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

    private func message(_ item: Message) -> some View {
        let siblings = MessageGraph(store.messages).siblings(of: item)
        let index = siblings.firstIndex(where: { $0.id == item.id }) ?? 0
        return VStack(alignment: .leading, spacing: 9) {
            HStack {
                Label(item.role == "user" ? "You" : "Brazier", systemImage: item.role == "user" ? "person.crop.circle" : "sparkle")
                    .font(.headline)
                Spacer()
                if siblings.count > 1 {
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
                    NSPasteboard.general.setString(item.content.text, forType: .string)
                } label: { Image(systemName: "doc.on.doc") }
                .help("Copy")
                if item.role == "user" {
                    Button {
                        store.editing = item
                        store.draft = item.content.text
                        composerFocused = true
                    } label: { Image(systemName: "pencil") }
                    .disabled(store.busy)
                    .help("Edit as a new branch")
                } else {
                    Button { store.regenerate(item) } label: { Image(systemName: "arrow.clockwise") }
                        .disabled(store.busy || store.model.isEmpty)
                        .help("Regenerate as a new branch")
                }
            }
            .buttonStyle(.borderless)
            if let reasoning = item.reasoning, !reasoning.isEmpty {
                DisclosureGroup("Reasoning") { MessageContentView(text: reasoning) }
                    .foregroundStyle(.secondary)
            }
            MessageContentView(text: item.content.text)
            ForEach(Array(item.attachments.enumerated()), id: \.offset) { _, file in
                if let hash = file["sha256"]?.string, let client = store.client {
                    AttachmentView(hash: hash, name: file["name"]?.string ?? hash,
                                   image: file["mime_type"]?.string?.hasPrefix("image/") == true, client: client)
                }
            }
        }
        .padding(item.role == "user" ? 14 : 0)
        .background(item.role == "user" ? Color.secondary.opacity(0.08) : Color.clear, in: RoundedRectangle(cornerRadius: 12))
    }

    private var composer: some View {
        VStack(alignment: .leading, spacing: 8) {
            if store.editing != nil {
                HStack {
                    Label("Editing as a new branch", systemImage: "pencil")
                    Spacer()
                    Button("Cancel Edit") { store.editing = nil; store.draft = "" }
                }.font(.callout)
            }
            if !store.attachments.isEmpty {
                ScrollView(.horizontal) {
                    HStack {
                        ForEach(store.attachments) { file in
                            HStack {
                                Label(file.name, systemImage: "doc")
                                Button { store.detach(file) } label: { Image(systemName: "xmark") }
                                    .buttonStyle(.plain).help("Remove attachment")
                            }
                            .padding(6).background(.quaternary, in: Capsule())
                        }
                    }
                }.scrollIndicators(.hidden)
            }
            ZStack(alignment: .topLeading) {
                TextEditor(text: $store.draft)
                    .font(.body)
                    .scrollContentBackground(.hidden)
                    .focused($composerFocused)
                    .frame(minHeight: 53, maxHeight: 98)
                if store.draft.isEmpty {
                    Text("Message Brazier…").foregroundStyle(.tertiary)
                        .padding(.leading, 5).padding(.top, 2).allowsHitTesting(false)
                }
            }
            HStack(spacing: 12) {
                Button { importing = true } label: { Image(systemName: "paperclip") }
                    .help("Attach files").disabled(store.busy || store.client == nil)
                if store.models.isEmpty {
                    Button("No Model Selected", action: openDownloads)
                } else {
                    Picker("Model", selection: $store.model) {
                        ForEach(store.models) { model in Text(model.id).tag(model.id) }
                    }
                    .labelsHidden()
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
                        .disabled(store.client == nil || store.model.isEmpty ||
                                  (store.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && store.attachments.isEmpty))
                }
            }
        }
        .padding(12)
        .background(.background, in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary))
        .frame(maxWidth: 740)
        .padding(.horizontal, 22).padding(.bottom, 18).padding(.top, 8)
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
