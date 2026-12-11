import AppKit
import BrazierKit
import SwiftUI

struct DiscoverSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var source = "huggingface"

    var body: some View {
        VStack(spacing: 0) {
            Picker("Model source", selection: $source) {
                Text("Hugging Face").tag("huggingface")
                Text("Pirate Face").tag("pirateface")
            }.pickerStyle(.segmented).padding()
            if source == "pirateface" { PirateFaceSection(client: client, store: store) }
            else { HuggingFaceDiscoverSection(store: store, client: client) }
        }
    }
}

private struct HuggingFaceDiscoverSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var engine: DiscoverEngine = .llama
    @State private var query = ""
    @State private var results: [HubModel] = []
    @State private var expanded: String?
    @State private var files: [String: HubFiles] = [:]
    @State private var trust: [String: ModelTrust] = [:]
    @State private var descriptions: [String: String] = [:]
    @State private var acknowledged: Set<String> = []
    @State private var tokenSource = "none"
    @State private var token = ""
    @State private var requests: [HuggingFaceAccessRequest] = []
    @State private var memory: Int64?
    @State private var platform = ""
    @State private var queued: Set<String> = []
    @State private var bundles: [SdcppBundle] = []
    @State private var showAllBundles = false
    @State private var installingBundles: [String: ProgressEvent] = [:]
    @State private var consenting: SdcppBundle?

    var body: some View {
        Form {
            ExtensionEngines(client: client, downloads: true)
            Section {
                SectionHeader(title: "Download Models", summary: engine.help)
                Picker("Model type", selection: $engine) {
                    ForEach(DiscoverEngine.allCases) { Text($0.label).tag($0) }
                }
                .onChange(of: engine) { results = []; expanded = nil }
                if engine.appleSiliconOnly, !platform.isEmpty, platform != "macos-arm64" {
                    WarningBox(text: "MLX models need an Apple Silicon Mac.")
                }
                HStack {
                    TextField("Search Hugging Face", text: $query).onSubmit(search)
                    Button("Search", action: search).disabled(query.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
            if engine == .diffusion, !bundles.isEmpty {
                curatedBundlesSection
            }
            if !results.isEmpty {
                Section("Results") {
                    ForEach(results) { model in result(model) }
                }
            }
            Section("Hugging Face Token") {
                Text(tokenSource == "environment" ? "Using HF_TOKEN from the host's environment." :
                        tokenSource == "stored" ? "A token is saved on this host." :
                        "Optional. A free token unlocks license-gated models. It is kept on the host and sent only to Hugging Face.")
                    .foregroundStyle(.secondary)
                HStack {
                    SecureField("Access token", text: $token, prompt: Text(tokenSource == "stored" ? "Paste a new token to replace it" : "hf_…"))
                    Button("Save") {
                        activity {
                            try await client.saveHuggingFaceToken(token.trimmingCharacters(in: .whitespacesAndNewlines))
                            token = ""
                            try await loadAccount()
                        }
                    }.disabled(token.trimmingCharacters(in: .whitespaces).isEmpty)
                    if tokenSource == "stored" {
                        Button("Remove", role: .destructive) { activity { try await client.clearHuggingFaceToken(); try await loadAccount() } }
                    }
                }
                Link("Get a token", destination: URL(string: "https://huggingface.co/settings/tokens")!)
            }
            if !requests.isEmpty {
                Section("Gated Model Access") {
                    ForEach(requests) { request in
                        LabeledContent(request.repo_id, value: request.granted ? "Granted" :
                                        request.expired ? "Stopped checking" : "Waiting (\(request.checks_left) checks left)")
                    }
                }
            }
            Section("Download Queue") { DownloadQueue(store: store) }
            Section { ActivityFooter(activity: activity) }
        }
        .emberForm()
        .task {
            activity {
                try await loadAccount()
                async let catalog = try? client.sdcppBundles()
                let hardware = try await client.hardware()
                memory = hardware.usable_model_memory_bytes ?? hardware.memory_bytes
                platform = hardware.platform
                bundles = await catalog ?? []
            }
        }
        .sheet(item: $consenting) { bundle in
            BundleConsentSheet(bundle: bundle) {
                consenting = nil
                acceptAndInstall(bundle)
            } onCancel: {
                consenting = nil
            }
        }
    }

    private var curatedBundlesSection: some View {
        let visible = showAllBundles ? bundles : bundles.filter { $0.featured != false || $0.installed }
        return Section("Curated Image & Video Bundles") {
            Text("Complete bundles with weights, VAE and text encoders pre-matched for stable-diffusion.cpp.")
                .font(.caption).foregroundStyle(.secondary)
            ForEach(visible) { bundle in
                HStack(alignment: .top, spacing: 10) {
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            Text(bundle.label).font(.headline)
                            Text(bundle.modality.capitalized)
                                .font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                                .background(.quaternary, in: Capsule())
                            if bundle.installed {
                                Text("Installed")
                                    .font(.caption2).padding(.horizontal, 6).padding(.vertical, 1)
                                    .background(Color.green.opacity(0.18), in: Capsule())
                            }
                        }
                        Text(bundle.summary).font(.caption).foregroundStyle(.secondary).lineLimit(3)
                        Text([bundle.approx_bytes.map { "~\(bytes($0))" }, bundle.license, bundle.gated ? "Gated" : nil]
                            .compactMap { $0 }.joined(separator: " · "))
                            .font(.caption2).foregroundStyle(.tertiary)
                    }
                    Spacer()
                    if let progress = installingBundles[bundle.id] {
                        ProgressRow(event: progress).frame(width: 170)
                    } else if bundle.installed {
                        Button("Reinstall") { startBundleInstall(bundle) }.controlSize(.small)
                            .disabled(bundle.gated && tokenSource == "none")
                    } else {
                        Button(bundle.needsConsent ? "Review License…" : "Install") { startBundleInstall(bundle) }
                            .buttonStyle(.borderedProminent).controlSize(.small)
                            .disabled(bundle.gated && tokenSource == "none")
                    }
                }
                .padding(.vertical, 2)
            }
            if bundles.count > visible.count || showAllBundles {
                Button(showAllBundles ? "Show Featured Only" : "Show All \(bundles.count) Bundles") {
                    showAllBundles.toggle()
                }
                .buttonStyle(.link)
            }
        }
    }

    private func startBundleInstall(_ bundle: SdcppBundle) {
        if bundle.needsConsent {
            consenting = bundle
        } else {
            installBundle(bundle)
        }
    }

    private func acceptAndInstall(_ bundle: SdcppBundle) {
        Task {
            do {
                try await client.acceptSdcppLicense(bundleID: bundle.id)
                bundles = (try? await client.sdcppBundles()) ?? bundles
                installBundle(bundle)
            } catch { activity.issue = error.localizedDescription }
        }
    }

    private func installBundle(_ bundle: SdcppBundle) {
        installingBundles[bundle.id] = ProgressEvent(phase: "starting")
        activity.issue = nil
        Task {
            defer { installingBundles[bundle.id] = nil }
            do {
                for try await event in client.installSdcppBundle(id: bundle.id) {
                    installingBundles[bundle.id] = event
                }
                bundles = (try? await client.sdcppBundles()) ?? bundles
                await store.refreshModels()
                activity.notice = "Installed \(bundle.label)."
            } catch { activity.issue = error.localizedDescription }
        }
    }

    @ViewBuilder private func result(_ model: HubModel) -> some View {
        DisclosureGroup(isExpanded: Binding(get: { expanded == model.id }, set: { open in
            expanded = open ? model.id : nil
            if open { load(model.id) }
        })) {
            VStack(alignment: .leading, spacing: 8) {
                if let description = descriptions[model.id], !description.isEmpty {
                    Text(description).font(.callout).foregroundStyle(.secondary).lineLimit(6)
                }
                if let trust = trust[model.id], trust.requires_acknowledgement {
                    VStack(alignment: .leading, spacing: 6) {
                        if let license = trust.license { Text("License: \(license)") }
                        if trust.remote_code {
                            Text("This repository includes non-GGUF artifacts (Transformers / Python). You are downloading weights only; do not execute untrusted code from the Hub.")
                        }
                        if trust.gated && tokenSource == "none" {
                            Text("A Hugging Face token is required for this gated model. Accept the license on the model page, then save a token above.")
                        }
                        Toggle("I understand and want to download from this repository.", isOn: Binding(
                            get: { acknowledged.contains(model.id) },
                            set: { if $0 { acknowledged.insert(model.id) } else { acknowledged.remove(model.id) } }))
                    }
                    .padding(10).background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
                }
                if trust[model.id]?.gated == true || model.isGated {
                    HStack {
                        Link("Open model page", destination: URL(string: "https://huggingface.co/\(model.id)")!)
                        Button("Wait for Access") { activity { try await client.requestAccess(model.id); try await loadAccount() } }
                            .help("Brazier checks for approval and starts no download until access is granted.")
                    }
                }
                if engine.downloadsFiles {
                    if let listing = files[model.id] {
                        let choices = QuantChoice.rank(listing.data, preferred: listing.preferred_filename, memoryBytes: memory)
                        if choices.isEmpty { Text("No downloadable files for this engine.").foregroundStyle(.secondary) }
                        ForEach(choices) { choice in fileRow(model.id, choice) }
                    } else { ProgressView().controlSize(.small) }
                } else {
                    Button(queued.contains(model.id) ? "Queued" : "Download Snapshot") { download(model.id, file: nil) }
                        .disabled(!allowed(model.id) || queued.contains(model.id))
                }
            }
        } label: {
            HStack {
                VStack(alignment: .leading) {
                    Text(model.id).font(.headline)
                    Text("\(model.downloads ?? 0) downloads · \(model.likes ?? 0) likes").font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                if model.isGated { Label("Gated", systemImage: "lock").font(.caption).foregroundStyle(.secondary) }
            }
        }
    }

    private func fileRow(_ repo: String, _ choice: QuantChoice) -> some View {
        HStack {
            VStack(alignment: .leading) {
                Text(choice.file.path.split(separator: "/").last.map(String.init) ?? choice.file.path).lineLimit(1)
                Text([choice.quantization, bytes(choice.file.size), fitLabel(choice.fit), choice.preferred ? "Suggested" : nil]
                    .compactMap { $0 }.joined(separator: " · "))
                    .font(.caption).foregroundStyle(choice.fit == .tooLarge ? .orange : .secondary)
            }
            Spacer()
            let key = "\(repo)/\(choice.file.path)"
            Button(queued.contains(key) ? "Queued" : "Download") { download(repo, file: choice.file.path) }
                .disabled(!allowed(repo) || queued.contains(key))
        }
    }

    private func fitLabel(_ fit: QuantChoice.Fit?) -> String? {
        switch fit {
        case .comfortable: "Fits"
        case .tight: "Tight fit"
        case .tooLarge: "Too large for this host"
        case nil: nil
        }
    }

    private func allowed(_ repo: String) -> Bool {
        trust[repo]?.requires_acknowledgement != true || acknowledged.contains(repo)
    }

    private func search() {
        let text = query.trimmingCharacters(in: .whitespaces)
        guard !text.isEmpty else { return }
        let selected = engine
        activity("search") {
            let found = try await client.searchHub(text, engine: selected)
            if selected == engine { results = found; expanded = nil }
        }
    }

    private func load(_ repo: String) {
        let selected = engine
        Task {
            async let trustInfo = try? client.hubTrust(repo)
            async let text = try? client.hubDescription(repo)
            if selected.downloadsFiles, files[repo] == nil {
                do { files[repo] = try await client.hubFiles(repo, engine: selected) }
                catch { activity.issue = error.localizedDescription }
            }
            trust[repo] = await trustInfo
            descriptions[repo] = await text
        }
    }

    private func download(_ repo: String, file: String?) {
        let selected = engine
        activity {
            try await client.queue(repo, file: file, engine: selected)
            queued.insert(file.map { "\(repo)/\($0)" } ?? repo)
            await store.refreshDownloads()
        }
    }

    private func loadAccount() async throws {
        tokenSource = try await client.huggingFaceTokenSource()
        requests = (try? await client.accessRequests()) ?? []
    }
}

/// The host's downloads, setups and builds, with their resumable controls.
struct DownloadQueue: View {
    let store: AppStore
    @State private var activity = Activity()

    var body: some View {
        Group {
            if store.downloads.isEmpty && store.setups.isEmpty {
                Text("No downloads").foregroundStyle(.secondary)
            }
            ForEach(store.setups) { setup in
                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        Text("\(setup.categories.joined(separator: ", ").capitalized) setup").font(.headline)
                        Spacer()
                        Text(setup.status.capitalized).foregroundStyle(.secondary)
                        if setup.active {
                            Button("Cancel", role: .destructive) {
                                activity { try await store.client?.cancelSetup(setup.id); await store.refreshDownloads() }
                            }.controlSize(.small)
                        }
                    }
                    ForEach(Array(setup.steps.enumerated()), id: \.offset) { _, step in
                        LabeledContent(step.label, value: step.status.capitalized).font(.caption)
                    }
                    if let error = setup.error { Text(error).font(.caption).foregroundStyle(.orange) }
                }
            }
            ForEach(store.downloads) { job in
                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        Text(job.label ?? job.filename).lineLimit(1)
                        Spacer()
                        Text(job.status.capitalized).font(.caption).foregroundStyle(.secondary)
                        controls(job)
                    }
                    if let progress = job.progress, job.status != "completed" {
                        ProgressView(value: progress)
                        Text("\(bytes(job.bytes_downloaded)) of \(bytes(job.total_bytes))").font(.caption).foregroundStyle(.secondary)
                    }
                    if let error = job.error { Text(error).font(.caption).foregroundStyle(.orange) }
                }
            }
            HStack {
                Button("Clear Finished") { activity { try await store.client?.clearFinishedDownloads(); await store.refreshDownloads() } }
                    .disabled(!store.downloads.contains { ["completed", "failed", "cancelled"].contains($0.status) })
                Button("Refresh") { Task { await store.refreshDownloads() } }
            }
            ActivityFooter(activity: activity)
        }
        .task {
            while !Task.isCancelled {
                await store.refreshDownloads()
                try? await Task.sleep(for: .seconds(store.downloads.contains { ["pending", "queued", "running", "downloading"].contains($0.status) } ? 1.5 : 6))
            }
        }
    }

    @ViewBuilder private func controls(_ job: DownloadJob) -> some View {
        let active = ["pending", "queued", "running", "downloading"].contains(job.status)
        if active, job.kind != "runtime-build" { action("Pause", .pause, job) }
        if active || job.status == "paused" { action("Cancel", .cancel, job) }
        if job.kind != "runtime-build", ["paused", "failed", "cancelled"].contains(job.status) { action("Resume", .resume, job) }
        if ["completed", "failed", "cancelled"].contains(job.status) { action("Dismiss", .dismiss, job) }
    }

    private func action(_ title: String, _ kind: BrazierClient.DownloadAction, _ job: DownloadJob) -> some View {
        Button(title) {
            activity {
                if job.kind == "runtime-build", kind == .cancel { try await store.client?.cancelRuntimeBuild(job.id) }
                else { try await store.client?.updateDownload(job.id, kind) }
                await store.refreshDownloads()
            }
        }.controlSize(.small)
    }
}

private struct BundleConsentSheet: View {
    let bundle: SdcppBundle
    let onAccept: () -> Void
    let onCancel: () -> Void
    @State private var agreed = false

    private var licenseURL: URL? {
        (bundle.consent?.url ?? bundle.license_url).flatMap(URL.init(string:))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("License Agreement").font(.title2.bold())
            Text(bundle.consent?.label ?? bundle.license ?? bundle.label).font(.headline)
            if let summary = bundle.consent?.summary ?? bundle.license_summary {
                Text(summary).foregroundStyle(.secondary)
            }
            if let licenseURL {
                Link("Read full license terms", destination: licenseURL)
            }
            Toggle("I have read and accept these license terms.", isOn: $agreed)
            HStack {
                Spacer()
                Button("Cancel", action: onCancel).keyboardShortcut(.cancelAction)
                Button("Accept and Install", action: onAccept)
                    .buttonStyle(.borderedProminent)
                    .disabled(!agreed)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 440)
        .emberModal()
    }
}
