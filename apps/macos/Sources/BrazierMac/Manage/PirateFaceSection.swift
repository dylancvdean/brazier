import BrazierKit
import SwiftUI

private let pirateBase = "/api/v1/models/pirateface"

private struct PirateCatalogue: Decodable {
    struct Entry: Decodable, Identifiable {
        let repo: String; let infohash: String
        let fit: String; let fit_note: String; let estimated_weight_bytes: Int64?; let recommended: Bool
        let recommended_quant: String?
        var id: String { infohash }
        var fitLabel: String {
            switch fit {
            case "gpu": "Estimated to fit GPU memory"
            case "system": "Estimated to fit system memory"
            case "offload": "Estimated to fit with offload"
            case "none": "Likely too large for this host"
            case "unsupported": "Requires Apple Silicon"
            default: "Memory estimate unavailable"
            }
        }
    }
    let build: String?
    let count: Int
    let matches: Int
    let updating: Bool
    let error: String?
    let models: [Entry]
}

private struct PiratePreview: Decodable {
    struct Listing: Decodable {
        struct Quant: Decodable, Identifiable {
            struct File: Decodable { let path: String }
            let quant: String
            let files: [File]?
            var id: String { quant }
            var label: String { files?.first(where: { $0.path.hasSuffix(".gguf") })?.path ?? quant }
        }
        let repoId: String
        let revision: String
        let seeders: Int?
        let quants: [Quant]
    }
    struct File: Decodable, Identifiable { let path: String; let size: Int64; var id: String { path } }
    let listing: Listing
    let files: [File]
}

private struct PirateSettings: Decodable {
    var seeding_enabled: Bool?
    var download_kib = 0
    var upload_kib = 1024
    var seed_ratio = 1.0
    var body: JSONValue { .object(["download_kib": .number(Double(download_kib)), "upload_kib": .number(Double(upload_kib)), "seed_ratio": .number(seed_ratio), "seeding_enabled": seeding_enabled.map(JSONValue.bool) ?? .null]) }
}

private struct PirateSnapshot: Decodable {
    let settings: PirateSettings
    let torrents: [PirateTorrent]
}

private struct PirateTorrent: Decodable, Identifiable {
    struct Stats: Decodable {
        struct Live: Decodable {
            struct Speed: Decodable { let mbps: Double }
            struct Snapshot: Decodable {
                struct Peers: Decodable { let live: Int; let live_seeders: Int; let seen: Int }
                let peer_stats: Peers
            }
            let download_speed: Speed
            let upload_speed: Speed
            let snapshot: Snapshot
        }
        let state: String
        let finished: Bool
        let progress_bytes: Int64
        let total_bytes: Int64
        let uploaded_bytes: Int64
        let error: String?
        let live: Live?
    }
    struct Details: Decodable {
        struct File: Decodable, Identifiable {
            struct Attributes: Decodable { let padding: Bool }
            let name: String
            let length: Int64
            let included: Bool
            let attributes: Attributes
            var id: String { name }
        }
        let output_folder: String
        let files: [File]
    }
    let hash: String
    let repo: String
    let revision: String
    let engine: String
    let installed: Bool
    let seed_paused: Bool
    let http_fallback: Bool
    let error: String?
    let selected: [String]
    let stats: Stats?
    let details: Details?
    var id: String { hash }
    var status: String {
        if http_fallback { return "Downloading from Hugging Face" }
        if error != nil || stats?.error != nil { return "Error" }
        if seed_paused { return installed ? "Ready · seeding off" : stats?.finished == true ? "Verifying" : "Waiting for seeding choice" }
        if stats?.state == "paused" { return "Paused" }
        if stats?.finished == true { return installed ? "Ready · seeding" : "Verifying" }
        return stats?.state == "live" ? "Downloading" : "Checking files"
    }
    func path(_ name: String) -> String {
        if selected.contains(name) { return name }
        let rest = name.split(separator: "/", maxSplits: 1).dropFirst().joined(separator: "/")
        return selected.contains(rest) ? rest : name
    }
}

struct PirateFaceSection: View {
    let client: BrazierClient
    let store: AppStore
    @State private var query = ""
    @State private var catalogue: PirateCatalogue?
    @State private var torrents: [PirateTorrent] = []
    @State private var settings = PirateSettings()
    @State private var loadedSettings = false
    @State private var preview: PiratePreview?
    @State private var repo = ""
    @State private var quant = ""
    @State private var selected: Set<String> = []
    @State private var engine = "files"
    @State private var acknowledged = false
    @State private var busy = false
    @State private var issue: String?
    @State private var notice: String?
    @State private var key = ""
    @State private var fileEdits: [String: Set<String>] = [:]
    @State private var pendingDownload: (@MainActor () async throws -> Void)?
    @State private var showingSeedingChoice = false
    @State private var memory: Int64?

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Pirate Face", summary: "Browse the offline model index, download model torrents, and seed copies for others.")
                Text("Peers can see your public IP address. Downloading and seeding use disk and upload bandwidth. Transfers run while this host's Brazier daemon runs.")
                    .font(.caption).foregroundStyle(.secondary)
                if let issue { Text(issue).foregroundStyle(.orange).textSelection(.enabled) }
                if let notice { Text(notice).foregroundStyle(.secondary) }
                HStack {
                    Text("\(catalogue?.count ?? 0) models · \(catalogue?.build ?? "No index downloaded")")
                    Spacer()
                    Button(catalogue?.updating == true ? "Updating…" : catalogue?.build == nil ? "Download Model List" : "Update Model List") {
                        download { try await client.data("\(pirateBase)/catalogue", method: "POST") }
                    }.disabled(busy || !loadedSettings || catalogue?.updating == true)
                }
                if let error = catalogue?.error { Text("\(error) Previous catalogue retained.").foregroundStyle(.orange) }
                TextField("Search cached models or enter owner/model", text: $query)
                if query.split(separator: "/").count == 2 {
                    Button("Look Up \(query)") { open(query.trimmingCharacters(in: .whitespacesAndNewlines)) }.disabled(busy)
                }
                Text("\(catalogue?.matches ?? 0) matches. Best hardware fits first, with Brazier’s recommended models prioritized. Showing up to 100. Confirm size estimates when choosing files.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            if let catalogue, !catalogue.models.isEmpty {
                Section("Models") {
                    ForEach(catalogue.models) { entry in
                        HStack {
                            VStack(alignment: .leading) {
                                Text(entry.repo).textSelection(.enabled)
                                Text("\(entry.recommended ? "Brazier pick · " : "")\(entry.fitLabel)\(entry.estimated_weight_bytes.map { " · ~\(bytes($0))" } ?? "")")
                                    .font(.caption).foregroundStyle(.secondary)
                                Text(entry.fit_note).font(.caption2).foregroundStyle(.secondary)
                                if let quant = entry.recommended_quant { Text("Recommended quant: \(quant)").font(.caption2).foregroundStyle(Theme.accent) }
                            }
                            Spacer()
                            Button("Choose Files") { open(entry.repo) }.disabled(busy)
                        }
                    }
                }
            }
            if let preview { modelSection(preview) }
            Section("Torrent Limits") {
                Toggle("Seed completed downloads, including the model index", isOn: Binding(
                    get: { settings.seeding_enabled == true }, set: { enabled in
                        run {
                            var next = settings; next.seeding_enabled = enabled
                            try await client.data("\(pirateBase)/settings", method: "PUT", body: next.body)
                            settings = next
                        }
                    })).disabled(busy || !loadedSettings)
                Text("Turning this off stops sharing completed torrents. Torrent downloads still share pieces while downloading. This choice is saved on this host.")
                    .font(.caption).foregroundStyle(.secondary)
                TextField("Download KiB/s", value: $settings.download_kib, format: .number)
                TextField("Upload KiB/s", value: $settings.upload_kib, format: .number)
                TextField("Stop Seeding at Ratio", value: $settings.seed_ratio, format: .number)
                Text("0 means unlimited. Pause a torrent to stop transfers. Removing a torrent keeps downloaded and installed files.")
                    .font(.caption).foregroundStyle(.secondary)
                Button("Save Limits") { run { try await client.data("\(pirateBase)/settings", method: "PUT", body: settings.body) } }.disabled(busy)
            }
            Section("Pirate Face Account (Optional)") {
                SecureField("Community key (pfct_…)", text: $key)
                Text("For license-gated models, accept the terms on Pirate Face and save your community key. It is kept on this host and sent only to pirateface.co.")
                    .font(.caption).foregroundStyle(.secondary)
                Link("Get a Key", destination: URL(string: "https://pirateface.co/settings")!)
                HStack {
                    Button("Save Key") { run {
                        try await client.data("\(pirateBase)/key", method: "PUT", body: .object(["key": .string(key.trimmingCharacters(in: .whitespacesAndNewlines))]))
                        key = ""; notice = "Pirate Face key saved on this host."
                    }}.disabled(busy || key.isEmpty)
                    Button("Remove Saved Key") { run { try await client.data("\(pirateBase)/key", method: "PUT", body: .object(["key": .string("")])) } }.disabled(busy)
                }
            }
            Section("Torrent Client") {
                if torrents.isEmpty { Text("No torrents yet. Download the model list to begin.").foregroundStyle(.secondary) }
                ForEach(torrents) { torrent in torrentRow(torrent) }
            }
        }
        .emberForm()
        .task {
            if let hardware = try? await client.hardware() {
                memory = hardware.usable_model_memory_bytes ?? hardware.memory_bytes
            }
        }
        .alert("Seed completed Pirate Face downloads?", isPresented: $showingSeedingChoice) {
            Button("Enable Seeding") { chooseSeeding(true) }
            Button("Don’t Seed After Download") { chooseSeeding(false) }
            Button("Cancel", role: .cancel) { pendingDownload = nil }
        } message: {
            Text("Help others download by continuing to share models and the index after they finish. Seeding uses upload bandwidth and peers can see your public IP address. Torrent downloads still share pieces while downloading. You can change this with the seeding toggle anytime.")
        }
        .task(id: query) {
            do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
            while !Task.isCancelled {
                do { try await refresh() } catch { if !Task.isCancelled { issue = error.localizedDescription } }
                do { try await Task.sleep(for: .seconds(3)) } catch { break }
            }
        }
    }

    @ViewBuilder private func modelSection(_ preview: PiratePreview) -> some View {
        Section(repo) {
            HStack {
                Text("Revision \(preview.listing.revision.prefix(12)) · \(preview.listing.seeders.map(String.init) ?? "?") seeders")
                Spacer()
                Link("Model & License", destination: URL(string: "https://pirateface.co/\(repo)")!)
            }.font(.caption)
            if preview.listing.quants.count > 1 {
                Picker("Variant", selection: $quant) {
                    ForEach(preview.listing.quants) { Text($0.label).tag($0.quant) }
                }.onChange(of: quant) { if !quant.isEmpty { open(repo, quant: quant) } }.disabled(busy)
            }
            HStack {
                Button("Select All") { selected = Set(preview.files.map(\.path)) }
                Button("Clear Selection") { selected = [] }
                Text(bytes(preview.files.filter { selected.contains($0.path) }.reduce(Int64(0)) { $0 + $1.size }))
            }
            ForEach(preview.files) { file in
                Toggle("\(file.path) · \(bytes(file.size))", isOn: Binding(
                    get: { selected.contains(file.path) }, set: { if $0 { selected.insert(file.path) } else { selected.remove(file.path) } }))
            }
            Picker("After Download", selection: $engine) {
                Text("Keep in torrent storage").tag("files")
                Text("Install GGUF in library").tag("llama.cpp")
                Text("Install MLX text snapshot").tag("mlx-lm")
                Text("Install MLX vision snapshot").tag("mlx-vlm")
            }
            Text("Select all split GGUF shards. MLX needs all weights, configuration and tokenizer files. Installed models use a separate copy.")
                .font(.caption).foregroundStyle(.secondary)
            if !selected.isEmpty {
                let size = preview.files.filter { selected.contains($0.path) }.reduce(Int64(0)) { $0 + $1.size }
                let fit = QuantChoice.fit(size, memoryBytes: memory)
                Text("Selected files: \(fit == .comfortable ? "Fits" : fit == .tight ? "Tight fit" : fit == .tooLarge ? "Too large for this host" : "Memory estimate unavailable")")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Toggle("I have reviewed the license and agree to download and share these files with peers.", isOn: $acknowledged)
            HStack {
                Button("Download") { add(seedLocal: false) }.buttonStyle(.borderedProminent)
                Button("Seed Existing HF Files") { add(seedLocal: true) }.disabled(settings.seeding_enabled != true)
            }.disabled(busy || !loadedSettings || selected.isEmpty || !acknowledged)
        }
    }

    @ViewBuilder private func torrentRow(_ torrent: PirateTorrent) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack { Text(torrent.repo).font(.headline); Spacer(); Text(torrent.status).foregroundStyle(.secondary) }
            if let stats = torrent.stats {
                ProgressView(value: Double(stats.progress_bytes), total: Double(max(1, stats.total_bytes)))
                Text("\(bytes(stats.progress_bytes)) / \(bytes(stats.total_bytes)) · Uploaded \(bytes(stats.uploaded_bytes)) · Ratio \(Double(stats.uploaded_bytes) / Double(max(1, stats.total_bytes)), specifier: "%.2f")")
                    .font(.caption).foregroundStyle(.secondary)
                if let live = stats.live {
                    Text("↓ \(bytes(Int64(live.download_speed.mbps * 1024 * 1024)))/s · ↑ \(bytes(Int64(live.upload_speed.mbps * 1024 * 1024)))/s · \(live.snapshot.peer_stats.live) peers (\(live.snapshot.peer_stats.live_seeders) seeds) · \(live.snapshot.peer_stats.seen) seen")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            if let error = torrent.error ?? torrent.stats?.error { Text(error).foregroundStyle(.orange).font(.caption) }
            HStack {
                let paused = !torrent.http_fallback && (torrent.stats?.state == "paused" || torrent.stats == nil)
                let seedingOff = torrent.seed_paused && torrent.installed && settings.seeding_enabled != true
                Button(seedingOff ? "Seeding Off" : paused ? "Resume" : "Pause") { action(torrent, paused ? "resume" : "pause") }.disabled(seedingOff)
                Button("Recheck") { action(torrent, "recheck") }.disabled(torrent.http_fallback)
                if torrent.engine != "index" {
                    Button("HTTP Fallback") { action(torrent, "fallback") }.disabled(torrent.http_fallback)
                }
                Button("Remove · Keep Files") { action(torrent, "remove") }
            }.disabled(busy)
            DisclosureGroup("Files & Details") {
                Text("\(torrent.hash)\nRevision \(torrent.revision)\nSaved on host: \(torrent.details?.output_folder ?? "")")
                    .font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                ForEach(torrent.details?.files.filter { !$0.attributes.padding } ?? []) { file in
                    let path = torrent.path(file.name)
                    Toggle("\(path) · \(bytes(file.length))", isOn: Binding(
                        get: { (fileEdits[torrent.hash] ?? Set(torrent.selected)).contains(path) },
                        set: { included in
                            var files = fileEdits[torrent.hash] ?? Set(torrent.selected)
                            if included { files.insert(path) } else { files.remove(path) }
                            fileEdits[torrent.hash] = files
                        })).disabled(busy || torrent.engine == "index")
                }
                if let files = fileEdits[torrent.hash] {
                    Button("Apply File Selection") { action(torrent, "files", files: Array(files)) }.disabled(busy || files.isEmpty)
                }
            }
        }.padding(.vertical, 4)
    }

    private func refresh() async throws {
        async let listing: PirateCatalogue = client.request("\(pirateBase)/catalogue?q=\(encoded(query))")
        async let snapshot: PirateSnapshot = client.request("\(pirateBase)/torrents")
        let (found, current) = try await (listing, snapshot)
        try Task.checkCancellation()
        catalogue = found; torrents = current.torrents
        if !loadedSettings { settings = current.settings; loadedSettings = true }
        else { settings.seeding_enabled = current.settings.seeding_enabled }
    }

    private func run(_ work: @escaping @MainActor () async throws -> Void) {
        busy = true; issue = nil; notice = nil
        Task {
            defer { busy = false }
            do { try await work(); try await refresh(); await store.refreshModels() }
            catch { issue = error.localizedDescription }
        }
    }

    private func open(_ repository: String, quant: String = "") {
        run {
            preview = nil; acknowledged = false; repo = repository
            let result: PiratePreview = try await client.request("\(pirateBase)/model?repo=\(encoded(repository))\(quant.isEmpty ? "" : "&quant=\(encoded(quant))")")
            preview = result
            self.quant = quant.isEmpty ? (result.listing.quants.first?.quant ?? "") : quant
            let gguf = result.files.contains { $0.path.lowercased().hasSuffix(".gguf") }
            selected = gguf ? [] : Set(result.files.map(\.path))
            engine = gguf ? "llama.cpp" : "files"
        }
    }

    private func add(seedLocal: Bool) {
        download {
            try await client.data("\(pirateBase)/torrents", method: "POST", body: .object([
                "repo": .string(repo), "quant": quant.isEmpty ? .null : .string(quant),
                "files": .array(selected.sorted().map(JSONValue.string)), "engine": .string(seedLocal ? "files" : engine),
                "seed_local": .bool(seedLocal), "acknowledge": .bool(true)
            ]))
            notice = seedLocal ? "Existing HF files verified and added for seeding." : "Torrent added. Models appear in the library after verification and installation."
        }
    }

    private func download(_ work: @escaping @MainActor () async throws -> Void) {
        guard loadedSettings else { return }
        if settings.seeding_enabled == nil {
            pendingDownload = work; showingSeedingChoice = true
        } else { run(work) }
    }

    private func chooseSeeding(_ enabled: Bool) {
        guard let work = pendingDownload else { return }
        pendingDownload = nil
        run {
            var next = settings; next.seeding_enabled = enabled
            try await client.data("\(pirateBase)/settings", method: "PUT", body: next.body)
            settings = next
            try await work()
        }
    }

    private func action(_ torrent: PirateTorrent, _ name: String, files: [String]? = nil) {
        let work: @MainActor () async throws -> Void = {
            var body: [String: JSONValue] = ["action": .string(name)]
            if let files { body["files"] = .array(files.map(JSONValue.string)) }
            try await client.data("\(pirateBase)/torrents/\(torrent.hash)", method: "POST", body: .object(body))
            fileEdits[torrent.hash] = nil
        }
        if ["resume", "recheck", "files", "fallback"].contains(name) { download(work) }
        else { run(work) }
    }

    private func encoded(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .alphanumerics) ?? ""
    }
}
