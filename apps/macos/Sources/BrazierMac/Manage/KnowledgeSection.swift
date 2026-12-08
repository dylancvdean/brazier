import BrazierKit
import SwiftUI

struct KnowledgeSection: View {
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var source = BrazierClient.KnowledgeSource.wikipedia
    @State private var wikipedia: WikipediaLibrary?
    @State private var kiwix: KiwixLibrary?
    @State private var packs: KnowledgePackLibrary?
    @State private var category = ""
    @State private var query = ""
    @State private var registry = ""
    @State private var hosts = ""
    @State private var importName = ""
    @State private var importPath = ""
    @State private var importLicense = ""

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Knowledge", summary: "Offline references chat and agent models can search: Wikipedia, Kiwix archives, knowledge packs, and your own documents.")
                Picker("Source", selection: $source) {
                    Text("Wikipedia").tag(BrazierClient.KnowledgeSource.wikipedia)
                    Text("Kiwix").tag(BrazierClient.KnowledgeSource.kiwix)
                    Text("Packs").tag(BrazierClient.KnowledgeSource.packs)
                }
                .pickerStyle(.segmented)
                TextField("Filter", text: $query)
            }
            switch source {
            case .wikipedia:
                if let error = wikipedia?.catalog_error { Section { WarningBox(text: error) } }
                archiveList(wikipedia?.archives ?? [], source: .wikipedia)
            case .kiwix:
                if let error = kiwix?.catalog_error { Section { WarningBox(text: error) } }
                Section {
                    Picker("Category", selection: $category) {
                        Text("All").tag("")
                        ForEach(kiwix?.categories ?? []) { Text($0.label).tag($0.key) }
                    }
                }
                archiveList((kiwix?.sources ?? []).filter { category.isEmpty || $0.category == category }, source: .kiwix)
            case .packs:
                packSections
            }
            Section {
                HStack {
                    Button("Refresh Catalogs") { load(refresh: true) }
                    if activity.running != nil { ProgressView().controlSize(.small) }
                }
                ActivityFooter(activity: activity)
            }
        }
        .formStyle(.grouped)
        .task { load() }
    }

    private func matches(_ text: String) -> Bool {
        query.isEmpty || text.localizedCaseInsensitiveContains(query)
    }

    private func archiveList(_ archives: [KnowledgeArchive], source: BrazierClient.KnowledgeSource) -> some View {
        let shown = archives.filter { matches($0.title + $0.summary + $0.language_name) }
        let installed = shown.filter { $0.installed != nil }
        return Group {
            Section("Installed") {
                if installed.isEmpty { Text("Nothing installed").foregroundStyle(.secondary) }
                ForEach(installed) { archive in archiveRow(archive, source: source) }
            }
            Section("Available") {
                ForEach(shown.filter { $0.installed == nil }.prefix(200)) { archive in archiveRow(archive, source: source) }
            }
        }
    }

    private func archiveRow(_ archive: KnowledgeArchive, source: BrazierClient.KnowledgeSource) -> some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text([archive.title, archive.variant_label].compactMap { $0 }.joined(separator: " · ")).font(.headline)
                Text(archive.summary).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                Text("\(archive.language_name) · \(archive.article_count.formatted()) articles · \(bytes(archive.size_bytes)) · \(archive.snapshot)")
                    .font(.caption2).foregroundStyle(.tertiary)
            }
            Spacer()
            if let installed = archive.installed {
                if installed.indexed == false { Text("Indexing…").font(.caption).foregroundStyle(.secondary) }
                Button("Remove", role: .destructive) { activity { try await client.removeKnowledge(source, id: archive.id); try await reload() } }
            } else {
                Button("Install") { activity { try await client.installKnowledge(source, id: archive.id); activity.notice = "Download queued."; try await reload() } }
            }
        }
    }

    @ViewBuilder private var packSections: some View {
        if let packs {
            if let error = packs.registry_error { Section { WarningBox(text: error) } }
            Section("Packs") {
                let shown = packs.packs.filter { matches($0.title + $0.summary) }
                if shown.isEmpty { Text(packs.enabled ? "No packs in this registry" : "Add a registry to browse packs.").foregroundStyle(.secondary) }
                ForEach(shown) { pack in packRow(pack, removable: true) }
            }
            Section("Registry") {
                TextField("Registry URL", text: $registry, prompt: Text("https://example.com/packs.json"))
                TextField("Download hosts", text: $hosts, prompt: Text("Comma-separated hosts packs may download from"))
                Text("Packs are downloaded only from these hosts. Source: \(packs.registry_source).").font(.caption).foregroundStyle(.secondary)
                Button("Save Registry") {
                    activity {
                        try await client.saveKnowledgeRegistry(url: registry, downloadHosts: hosts.split(separator: ",")
                            .map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty })
                        try await reload(refresh: true)
                    }
                }
            }
            Section("Your Documents") {
                ForEach(packs.imports) { pack in packRow(pack, removable: true) }
                TextField("Name", text: $importName)
                HStack {
                    Text(importPath.isEmpty ? "No folder chosen" : importPath).lineLimit(1).truncationMode(.middle).foregroundStyle(.secondary)
                    Spacer()
                    Button("Choose…") { if let path = choosePath(directories: true, files: true) { importPath = path } }
                }
                TextField("License", text: $importLicense, prompt: Text("Optional"))
                Button("Import Documents") {
                    activity {
                        try await client.importKnowledge(name: importName, path: importPath, license: importLicense)
                        importName = ""; importPath = ""; importLicense = ""
                        try await reload()
                    }
                }.disabled(importName.isEmpty || importPath.isEmpty)
            }
        }
    }

    private func packRow(_ pack: KnowledgePack, removable: Bool) -> some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(pack.title).font(.headline)
                Text(pack.summary).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                Text("\(pack.documents) documents · \(bytes(pack.download_bytes)) · \(pack.license)").font(.caption2).foregroundStyle(.tertiary)
            }
            Spacer()
            if pack.installed != nil {
                Button("Remove", role: .destructive) { activity { try await client.removeKnowledge(.packs, id: pack.id); try await reload() } }
            } else {
                Button("Install") { activity { try await client.installKnowledge(.packs, id: pack.id); try await reload() } }
            }
        }
    }

    private func load(refresh: Bool = false) { activity { try await reload(refresh: refresh) } }

    private func reload(refresh: Bool = false) async throws {
        async let wiki = try? client.wikipedia(refresh: refresh)
        async let zims = try? client.kiwix(refresh: refresh)
        async let library = client.knowledgePacks(refresh: refresh)
        packs = try await library
        wikipedia = await wiki
        kiwix = await zims
        registry = packs?.registry_url ?? ""
        hosts = packs?.download_hosts.joined(separator: ", ") ?? ""
    }
}
