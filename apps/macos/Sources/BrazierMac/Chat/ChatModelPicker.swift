import BrazierKit
import SwiftUI

extension Model {
    var pickerTitle: String {
        let name = id.split(separator: "/").last.map(String.init) ?? id
        return name
            .replacingOccurrences(of: #"^(gguf|mlx|mlx-vlm)(-ext:\d+)?:"#,
                                  with: "", options: .regularExpression)
            .replacingOccurrences(of: #"(-\d{1,5}-of-\d{1,5})?\.gguf$"#,
                                  with: "", options: [.regularExpression, .caseInsensitive])
    }

    var pickerDetail: String {
        var parts = [String]()
        if let engine, !engine.isEmpty { parts.append(engine) }
        if let context = capabilities?.max_context_length { parts.append("\(context.formatted()) context") }
        if id.hasPrefix("remote:") {
            parts.append("Remote")
        } else if id.contains("-ext:") {
            parts.append("External library")
        } else if let slash = id.lastIndex(of: "/") {
            let source = id[..<slash].split(separator: ":").last
            if let source { parts.append(String(source)) }
        }
        return parts.isEmpty ? "Local library" : parts.joined(separator: " · ")
    }

    func matchesPickerQuery(_ query: String) -> Bool {
        let terms = query.split(whereSeparator: { $0.isWhitespace })
        guard !terms.isEmpty else { return true }
        let fields = [id, pickerDetail] + (capabilities?.capabilityBadges ?? [])
        return terms.allSatisfy { term in
            fields.contains { $0.localizedCaseInsensitiveContains(String(term)) }
        }
    }
}

struct ChatModelPicker: View {
    let store: AppStore
    let dismiss: () -> Void
    @State private var query = ""
    @State private var highlighted: String?
    @FocusState private var searching: Bool

    private func choose(_ model: Model) {
        store.model = model.id
        dismiss()
    }

    private func move(_ step: Int, in models: [Model]) {
        guard !models.isEmpty else { return }
        let index = models.firstIndex { $0.id == highlighted } ?? 0
        highlighted = models[(index + step + models.count) % models.count].id
    }

    private func row(_ model: Model) -> some View {
        let selected = store.model == model.id
        return Button { choose(model) } label: {
            HStack(spacing: 10) {
                Image(systemName: "cube").foregroundStyle(selected ? Theme.accent : Theme.soft)
                VStack(alignment: .leading, spacing: 4) {
                    Text(model.pickerTitle).font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Theme.text).lineLimit(1).truncationMode(.middle)
                    HStack(spacing: 6) {
                        Text(model.pickerDetail).lineLimit(1)
                        ForEach(model.capabilities?.capabilityBadges ?? [], id: \.self) { badge in
                            Image(systemName: CapabilityBadges.icon(badge)).help(badge.capitalized)
                        }
                    }
                    .font(.caption).foregroundStyle(Theme.soft)
                }
                Spacer()
                if store.loadedModelID == model.id, let residency = store.residency {
                    Circle().fill(residency.placement == "gpu" ? Color.green : .orange)
                        .frame(width: 7, height: 7).help(residency.description)
                }
                if selected { Image(systemName: "checkmark").foregroundStyle(Theme.accent) }
            }
            .padding(10).contentShape(Rectangle())
            .emberCard(9, fill: selected ? Theme.accent.opacity(0.12) : highlighted == model.id ? Theme.hover : .clear,
                       stroke: highlighted == model.id ? Theme.accent.opacity(0.6) : .clear)
        }
        .buttonStyle(.plain).help(model.id)
        .accessibilityLabel(model.id)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .onHover { inside in if inside { highlighted = model.id } }
    }

    var body: some View {
        let results = store.models.filter { $0.matchesPickerQuery(query) }
        VStack(alignment: .leading, spacing: 10) {
            Text("Choose a model").font(.headline)
            HStack {
                Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
                TextField("Search models, engines or capabilities", text: $query)
                    .textFieldStyle(.plain).focused($searching)
                    .onKeyPress(.downArrow) { move(1, in: results); return .handled }
                    .onKeyPress(.upArrow) { move(-1, in: results); return .handled }
                    .onSubmit {
                        if let model = results.first(where: { $0.id == highlighted }) ?? results.first {
                            choose(model)
                        }
                    }
                if !query.isEmpty {
                    Button { query = "" } label: { Image(systemName: "xmark.circle.fill") }
                        .buttonStyle(.plain).help("Clear search")
                }
            }
            .padding(9).emberCard(8, fill: Theme.raised, stroke: Theme.lineStrong)
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 3) {
                        ForEach(results) { model in row(model).id(model.id) }
                    }
                }
                .onAppear {
                    highlighted = results.first(where: { $0.id == store.model })?.id ?? results.first?.id
                }
                .onChange(of: query) { highlighted = results.first?.id }
                .onChange(of: highlighted) { if let highlighted { proxy.scrollTo(highlighted) } }
                .overlay {
                    if results.isEmpty { Text("No matching models").foregroundStyle(Theme.soft) }
                }
            }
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
                    Text("\(results.count) of \(store.models.count) models").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
        .padding(14).frame(width: 412, height: 374)
        .onAppear { searching = true }
        .onExitCommand(perform: dismiss)
        .emberPopover()
    }
}
