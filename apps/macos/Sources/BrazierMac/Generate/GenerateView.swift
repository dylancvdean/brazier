import AppKit
import AVKit
import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct GenerateView: View {
    let client: BrazierClient
    let store: AppStore
    @Binding var columns: NavigationSplitViewVisibility
    @Binding var showingConnections: Bool
    let downloads: () -> Void

    @State private var modality = GenerationModality.image
    @State private var models: [Model] = []
    @State private var model = ""
    @State private var catalog: [GenerationBundle] = []
    @State private var profiles: [String: GenerationDefaults] = [:]
    @State private var runtime: JSONValue?
    @State private var hardware: JSONValue?
    @State private var history: [GenerationEntry] = []
    @State private var selected: String?
    @State private var gallery: [Output] = []
    @State private var prompt = ""
    @State private var negative = ""
    @State private var values = GenerationParameters()
    @State private var activity: GenerationActivity?
    @State private var submitting = false
    @State private var stopping = false
    @State private var deleting: GenerationEntry?
    @State private var error: String?
    @State private var loading = true
    @State private var input: [Input: [Reference]] = [:]
    @State private var soundtracks: [String: Reference] = [:]
    @State private var draftEpoch = UUID()

    private struct Reference: Identifiable {
        let blob: Blob
        let lease: UUID
        var id: String { blob.id }
        var name: String { blob.name }
    }

    private struct Output: Identifiable {
        let id: String
        let blob: Blob
        let metadata: JSONValue
    }

    private enum Input: String, Hashable {
        case first = "First frame", last = "Last frame", images = "Reference images",
             videos = "Reference videos", audio = "Reference audio"

        var type: UTType { self == .audio ? .audio : self == .videos ? .movie : .image }
        var isFrame: Bool { self == .first || self == .last }
    }

    private var available: [Model] {
        models.filter { $0.operations?.contains(modality.rawValue) ?? $0.id.hasPrefix("sdcpp-\(modality.rawValue):") }
    }
    private var active: GenerationActivity.Job? { activity?.active }
    private var preferred: String? { runtime?["default_\(modality.rawValue)_gen_model"]?.string }
    private var bundle: GenerationBundle? { catalog.first { $0.model_id == model } }

    var body: some View {
        WorkspaceSplitView(store: store, columns: $columns, showingConnections: $showingConnections) {
            sidebar
        } content: {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    HStack(alignment: .center) {
                        SectionHeader(title: "Generate",
                                      summary: "Create images and videos with stable-diffusion.cpp on \(store.profile.name).")
                        HStack(spacing: 2) {
                            ForEach(GenerationModality.allCases) { item in
                                Button { modality = item } label: {
                                    Label(item.rawValue.capitalized, systemImage: item == .image ? "photo" : "video")
                                        .font(.system(size: 12, weight: modality == item ? .semibold : .regular))
                                        .foregroundStyle(modality == item ? Theme.accent : Theme.soft)
                                        .padding(.horizontal, 10).padding(.vertical, 4)
                                        .background(modality == item ? Theme.raised : .clear,
                                                    in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                        .contentShape(Rectangle())
                                }.buttonStyle(.plain)
                            }
                        }
                        .padding(2).emberCard(8, fill: Theme.bg)
                        .disabled(submitting)
                    }
                    if let active { generationActivity(active) }
                    else if activity?.waiting_for_other_user == true {
                        HStack {
                            Label("Waiting for another user’s job on this host.", systemImage: "person.2")
                            if submitting {
                                Spacer()
                                stopGenerationButton
                            }
                        }
                    }
                    if let error {
                        Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.red)
                            .textSelection(.enabled)
                    }
                    if loading {
                        ProgressView("Loading models…")
                    } else if available.isEmpty {
                        ContentUnavailableView {
                            Label("No \(modality.rawValue) models", systemImage: "square.and.arrow.down")
                        } description: {
                            Text("Install a compatible model on this host to start generating.")
                        } actions: {
                            Button("Open Downloads", action: downloads)
                            Button("Refresh") { Task { await load() } }
                        }
                    } else {
                        form
                    }
                    ForEach(gallery) { output in
                        GroupBox {
                            GeneratedMedia(client: client, blob: output.blob)
                        } label: {
                            HStack {
                                Label(metadataLabel(output.metadata), systemImage: "sparkles")
                                Spacer()
                                Button("Save…", systemImage: "square.and.arrow.down") {
                                    Task { await save(output.blob) }
                                }
                            }
                        }
                    }
                }
                .frame(maxWidth: 780, alignment: .leading)
                .padding(24)
                .frame(maxWidth: .infinity)
            }
        }
        .onChange(of: modality) {
            reset(clearPrompts: false)
            chooseModel()
            applyDefaults()
        }
        .onChange(of: model) { applyDefaults() }
        .onDisappear { discardReferences() }
        .task { await load() }
        .task {
            while !Task.isCancelled {
                let previous = active?.id
                if let update = try? await client.generationActivity() {
                    activity = update
                    if previous != nil && previous != update.active?.id { await loadHistory() }
                }
                do { try await Task.sleep(for: .seconds(1)) } catch { break }
            }
        }
        .confirmationDialog("Remove this item from generation history?", isPresented: Binding(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } }
        ), titleVisibility: .visible, presenting: deleting) { entry in
            Button("Remove from History", role: .destructive) { Task { await remove(entry) } }
        }
    }

    private var sidebar: some View {
        Section {
            ForEach(history.filter { $0.modality == modality }) { entry in
                Button {
                    if selected != entry.id { discardReferences() }
                    selected = entry.id
                    prompt = entry.prompt
                    negative = entry.negativePrompt
                    gallery = [.init(id: entry.id, blob: entry.blob, metadata: entry.metadata)]
                } label: {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(entry.prompt.isEmpty ? "Untitled generation" : entry.prompt).lineLimit(2)
                        Text(Date(timeIntervalSince1970: entry.created_at), style: .relative)
                            .font(.caption).foregroundStyle(.secondary)
                    }.frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
                }
                .buttonStyle(.plain).disabled(submitting)
                .foregroundStyle(selected == entry.id ? Theme.accent : Theme.text)
                .listRowBackground(selected == entry.id
                    ? RoundedRectangle(cornerRadius: 6).fill(Theme.accentDark).padding(.horizontal, 6) : nil)
                .contextMenu {
                    Button("Save…") { Task { await save(entry.blob) } }
                    Button("Remove from History…", role: .destructive) { deleting = entry }
                }
            }
        } header: {
            HStack {
                Text("Generation History")
                Spacer()
                Button("New generation", systemImage: "plus") { reset() }
                    .labelStyle(.iconOnly).buttonStyle(.plain).disabled(submitting)
            }
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("Model", selection: $model) {
                ForEach(available) { Text($0.id).tag($0.id) }
            }
            Text("Prompt").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted).textCase(.uppercase)
            TextEditor(text: $prompt).font(.system(size: 14))
                .scrollContentBackground(.hidden)
                .frame(minHeight: 75).padding(8)
                .emberCard(10, fill: Theme.bg, stroke: Theme.lineStrong)
                .accessibilityLabel("Prompt")
            TextField("Negative prompt (optional)", text: $negative)
            conditioning
            HStack {
                Text("Resolution").font(.subheadline)
                let resolutions = modality == .image
                    ? [(512, 512), (768, 768), (1024, 1024), (1024, 768), (768, 1024), (1280, 720)]
                    : [(512, 512), (640, 360), (832, 480), (480, 832), (1280, 720)]
                ForEach(resolutions.indices, id: \.self) { index in
                    let preset = resolutions[index]
                    Button("\(preset.0)×\(preset.1)") { values.width = preset.0; values.height = preset.1 }
                        .buttonStyle(EmberIconButtonStyle(active: values.width == preset.0 && values.height == preset.1, size: 22))
                        .font(.system(size: 11, design: .monospaced))
                }
            }.controlSize(.small)
            Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 8) {
                GridRow {
                    number("Width", $values.width)
                    number("Height", $values.height)
                    number("Steps", $values.steps)
                }
                GridRow {
                    VStack(alignment: .leading) {
                        Text("CFG scale")
                        TextField("CFG scale", value: $values.cfg, format: .number)
                    }
                    VStack(alignment: .leading) {
                        Text("Guidance")
                        TextField("Model default", text: $values.guidance)
                    }
                    VStack(alignment: .leading) {
                        Text("Seed")
                        HStack {
                            TextField("Random", text: $values.seed)
                                .onChange(of: values.seed) { if values.seed.isEmpty { values.seedLocked = false } }
                            Button(values.seedLocked ? "Unlock Seed" : "Lock Seed",
                                   systemImage: values.seedLocked ? "lock.fill" : "lock.open") {
                                if values.seedLocked { values.seed = ""; values.seedLocked = false }
                                else {
                                    if values.seed.isEmpty {
                                        values.seed = seedLabel(gallery.first?.metadata["seed"]) ?? Self.randomSeed()
                                    }
                                    values.seedLocked = true
                                }
                            }.labelStyle(.iconOnly)
                            Button("New Random Seed", systemImage: "dice") {
                                values.seed = Self.randomSeed()
                                values.seedLocked = true
                            }.labelStyle(.iconOnly)
                        }
                    }
                }
                if modality == .video {
                    GridRow { number("Frames", $values.frames); number("FPS", $values.fps) }
                }
            }.font(.subheadline)
            HStack {
                Button("Generate \(modality.rawValue.capitalized)", systemImage: "sparkles") {
                    Task { await generate() }
                }
                .buttonStyle(EmberPrimaryButtonStyle())
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || model.isEmpty)
                if submitting && active == nil { ProgressView().controlSize(.small) }
            }
        }
        .padding(16)
        .emberCard(12)
        .disabled(submitting)
    }

    private func number(_ label: String, _ value: Binding<Int>) -> some View {
        VStack(alignment: .leading) {
            Text(label)
            TextField(label, value: value, format: .number.grouping(.never))
        }
    }

    @ViewBuilder private var conditioning: some View {
        if modality == .video {
            switch bundle?.conditioning ?? available.first(where: { $0.id == model })?.conditioning {
            case "init_image": attachment(.first)
            case "first_last_frame": attachment(.first); attachment(.last)
            case "references": attachment(.images); attachment(.videos); attachment(.audio)
            default: EmptyView()
            }
        }
    }

    private func canAddReference(_ kind: Input, replacingSoundtrackFor video: String? = nil) -> Bool {
        if kind.isFrame { return true }
        let replacesSoundtrack = video.flatMap { soundtracks[$0] } != nil
        return GenerationReferenceLimits.allows(
            images: (input[.images]?.count ?? 0) + (kind == .images ? 1 : 0),
            videos: (input[.videos]?.count ?? 0) + (kind == .videos ? 1 : 0),
            audio: (input[.audio]?.count ?? 0) + soundtracks.count + (kind == .audio && !replacesSoundtrack ? 1 : 0)
        )
    }

    private func attachment(_ kind: Input) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Button(kind.rawValue, systemImage: "paperclip") {
                Task {
                    guard let file = await pick(type: kind.type) else { return }
                    guard canAddReference(kind) else {
                        release([file])
                        return
                    }
                    if kind.isFrame {
                        release(input[kind] ?? [])
                        input[kind] = [file]
                    } else if !(input[kind] ?? []).contains(where: { $0.id == file.id }) {
                        input[kind, default: []].append(file)
                    } else {
                        release([file])
                    }
                }
            }.disabled(!canAddReference(kind))
            ForEach(input[kind] ?? []) { file in
                HStack {
                    Text(file.name).lineLimit(1)
                    if kind == .videos {
                        Button(soundtracks[file.id]?.name ?? "Add Soundtrack…") {
                            Task {
                                guard let audio = await pick(type: .audio) else { return }
                                guard input[.videos]?.contains(where: { $0.lease == file.lease }) == true,
                                      canAddReference(.audio, replacingSoundtrackFor: file.id) else {
                                    release([audio])
                                    return
                                }
                                if let old = soundtracks.updateValue(audio, forKey: file.id) { release([old]) }
                            }
                        }.disabled(!canAddReference(.audio, replacingSoundtrackFor: file.id))
                        if soundtracks[file.id] != nil {
                            Button("Remove soundtrack", systemImage: "speaker.slash") {
                                if let old = soundtracks.removeValue(forKey: file.id) { release([old]) }
                            }.labelStyle(.iconOnly)
                        }
                    }
                    Button("Remove \(file.name)", systemImage: "xmark") {
                        input[kind]?.removeAll { $0.id == file.id }
                        release([file])
                        if kind == .videos, let old = soundtracks.removeValue(forKey: file.id) { release([old]) }
                    }.labelStyle(.iconOnly)
                }.font(.caption)
            }
        }
    }

    private var stopGenerationButton: some View {
        Button(stopping ? "Stopping…" : "Stop", systemImage: "stop.fill") {
            Task {
                stopping = true
                defer { stopping = false }
                do { try await client.cancelGeneration() }
                catch { self.error = error.localizedDescription }
            }
        }.disabled(stopping)
    }

    private func generationActivity(_ job: GenerationActivity.Job) -> some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("\(job.origin == "model" ? "The model is generating" : "Generating") a\(job.modality == .image ? "n image" : " video")")
                        .font(.headline)
                    Spacer()
                    stopGenerationButton
                }
                let progress = min(Double(job.current_step), Double(job.total_steps))
                ProgressView(value: progress, total: Double(max(1, job.total_steps)))
                Text("\(job.current_step > 0 ? "Step \(job.current_step) of \(job.total_steps)" : "Preparing · \(job.total_steps) steps") · \(job.elapsed_secs)s elapsed · timeout \(job.timeout_secs)s")
                    .font(.caption).foregroundStyle(.secondary)
                Text(job.prompt).textSelection(.enabled)
                if let negative = job.negative_prompt, !negative.isEmpty { Text("Avoiding: \(negative)") }
                Text(job.model_id).font(.caption).foregroundStyle(.secondary)
                if let hash = job.init_image_blob {
                    GeneratedMedia(client: client, hash: hash).frame(maxHeight: 100)
                }
            }
        }
    }

    private func chooseModel() {
        if available.contains(where: { $0.id == model }) { return }
        model = available.first(where: { $0.id == preferred })?.id ?? available.first?.id ?? ""
    }

    private func applyDefaults() {
        discardReferences()
        let integrated = hardware?["amd_apu"] == .bool(true) || hardware?["intel_igpu"] == .bool(true)
        let target = runtime?["target"]?.string == "auto" ? hardware?["recommended_target"]?.string : runtime?["target"]?.string
        values.apply(profile: profiles[model], catalog: bundle?.defaults, modality: modality,
                     integratedVulkan: integrated && (target == "vulkan" || target == "sycl"))
    }

    private func load() async {
        async let list = client.models()
        async let defaults = try? client.generationCatalog()
        async let configured = try? client.generationProfiles()
        async let settings: JSONValue? = try? client.request("/api/v1/runtime/settings")
        async let device: JSONValue? = try? client.request("/api/v1/hardware")
        do { models = try await list } catch { self.error = error.localizedDescription }
        (catalog, profiles, runtime, hardware) = (await defaults ?? [], await configured ?? [:], await settings, await device)
        chooseModel()
        applyDefaults()
        loading = false
        await loadHistory(showError: true)
    }

    private func loadHistory(showError: Bool = false) async {
        do { history = try await client.generationHistory() }
        catch { if showError { self.error = error.localizedDescription } }
    }

    private func reset(clearPrompts: Bool = true) {
        selected = nil
        gallery = []
        discardReferences()
        if clearPrompts { prompt = ""; negative = "" }
    }

    private func remove(_ entry: GenerationEntry) async {
        do {
            try await client.deleteGeneration(entry.id)
            if selected == entry.id { reset() }
            await loadHistory()
        } catch { self.error = error.localizedDescription }
    }

    private func generate() async {
        guard !submitting else { return }
        submitting = true
        error = nil
        defer { submitting = false }
        var conditioning: [String: JSONValue] = [:]
        if let blob = input[.first]?.first { conditioning["init_image_blob"] = .string(blob.id) }
        if let blob = input[.last]?.first { conditioning["end_image_blob"] = .string(blob.id) }
        for (kind, key) in [(Input.images, "ref_image_blobs"), (.videos, "ref_video_blobs"), (.audio, "ref_audio_blobs")] {
            if let files = input[kind], !files.isEmpty { conditioning[key] = .array(files.map { .string($0.id) }) }
        }
        if !soundtracks.isEmpty {
            let videos = input[.videos] ?? []
            let ordered = videos.compactMap { soundtracks[$0.id] }
            guard zip(videos, ordered).allSatisfy({ soundtracks[$0.0.id]?.id == $0.1.id }) else {
                error = "Attach soundtracks in video order, starting at the first reference."
                return
            }
            conditioning["ref_video_audio_blobs"] = .array(ordered.map { .string($0.id) })
        }
        do {
            let body = try values.body(modality: modality, model: model, prompt: prompt, negative: negative,
                                       conditioning: conditioning)
            let output = try await client.generate(modality, body: body)
            selected = output.history_id
            gallery.insert(.init(id: output.history_id ?? UUID().uuidString, blob: output.blob, metadata: output.metadata), at: 0)
            await loadHistory()
        } catch {
            if !error.localizedDescription.localizedCaseInsensitiveContains("generation cancelled"),
               error.localizedDescription != "generation stopped by the user before it started" {
                self.error = error.localizedDescription
            }
        }
    }

    private func discardReferences() {
        draftEpoch = UUID()
        let references = input.values.flatMap { $0 } + Array(soundtracks.values)
        input = [:]
        soundtracks = [:]
        release(references)
    }

    private func release(_ references: [Reference]) {
        let client = client
        for reference in references {
            Task { try? await client.releaseBlobDraft(reference.lease) }
        }
    }

    private func pick(type: UTType) async -> Reference? {
        let epoch = draftEpoch
        let lease = UUID()
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [type]
        guard await panel.begin() == .OK, let url = panel.url, epoch == draftEpoch else { return nil }
        do {
            let bytes = try await Task.detached {
                let limit = 50 * 1024 * 1024
                let tooLarge = BrazierError.response("Generation attachments cannot exceed 50 MiB.")
                let size = try url.resourceValues(forKeys: [.fileSizeKey]).fileSize
                if let size, size > limit { throw tooLarge }
                let data = try Data(contentsOf: url)
                guard data.count <= limit else { throw tooLarge }
                return data
            }.value
            let mime = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? "application/octet-stream"
            guard epoch == draftEpoch else { return nil }
            let blob = try await client.upload(bytes, name: url.lastPathComponent, mimeType: mime, draft: lease)
            let reference = Reference(blob: blob, lease: lease)
            guard epoch == draftEpoch else {
                release([reference])
                return nil
            }
            return reference
        } catch {
            try? await client.releaseBlobDraft(lease)
            if epoch == draftEpoch { self.error = error.localizedDescription }
            return nil
        }
    }

    private func save(_ blob: Blob) async {
        let panel = NSSavePanel()
        let type = UTType(mimeType: blob.mime_type)
        panel.allowedContentTypes = type.map { [$0] } ?? []
        panel.nameFieldStringValue = blob.original_name ?? "generated.\(type?.preferredFilenameExtension ?? "data")"
        guard await panel.begin() == .OK, let url = panel.url else { return }
        do {
            let bytes = try await client.blob(blob.id)
            try await Task.detached { try bytes.write(to: url, options: .atomic) }.value
        } catch { self.error = error.localizedDescription }
    }

    private static func randomSeed() -> String { String(Int.random(in: 0..<Int(Int32.max))) }

    private func seedLabel(_ value: JSONValue?) -> String? {
        if case .number(let number) = value, let integer = Int64(exactly: number) { return String(integer) }
        return value?.string
    }

    private func metadataLabel(_ meta: JSONValue) -> String {
        let dimensions = (seedLabel(meta["width"]) ?? "") + "×" + (seedLabel(meta["height"]) ?? "")
        return [dimensions == "×" ? "Generated media" : dimensions,
                seedLabel(meta["steps"]).map { "\($0) steps" },
                seedLabel(meta["seed"]).map { "Seed \($0)" }].compactMap { $0 }.joined(separator: " · ")
    }
}
