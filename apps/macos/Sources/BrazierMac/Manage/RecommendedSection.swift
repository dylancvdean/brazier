import BrazierKit
import SwiftUI

struct RecommendedSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var recommendations: BrazierClient.Recommendations?
    @State private var hardware: BrazierClient.Hardware?
    @State private var tokenConfigured = false

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Recommended", summary: "Models picked for this host’s memory and hardware. Downloads run in the background.")
                if let hardware {
                    LabeledContent("Hardware", value: [hardware.architecture, hardware.gpu, hardware.targets?.first(where: \.recommended)?.name]
                        .compactMap { $0 }.joined(separator: " · "))
                    if let memory = hardware.usable_model_memory_bytes ?? hardware.memory_bytes {
                        LabeledContent("Memory for models", value: ByteCountFormatter.string(fromByteCount: memory, countStyle: .memory))
                    }
                }
                if let tier = recommendations?.tier_gb { LabeledContent("Tier", value: "\(tier) GB") }
            }
            if let recommendations {
                RecommendationList(store: store, client: client, recommendations: recommendations,
                                   categories: RecommendationList.allCategories, tokenConfigured: tokenConfigured, activity: activity)
            } else if activity.running != nil {
                Section { ProgressView("Finding models that fit…") }
            }
            Section("Activity") { DownloadQueue(store: store) }
            Section {
                Button("Refresh") { load() }
                ActivityFooter(activity: activity)
            }
        }
        .emberForm()
        .task { load() }
    }

    private func load() {
        activity {
            async let system = try? client.hardware()
            async let token = try? client.hasHuggingFaceToken()
            recommendations = try await client.recommendations()
            hardware = await system
            tokenConfigured = await token ?? false
        }
    }
}

/// One card per feature, shared with onboarding.
struct RecommendationList: View {
    static let allCategories = ["text", "agent", "image", "video", "voice", "computer_use"].filter { $0 != "voice" || BuildFeatures.voice }
    static let labels = ["text": "Chat", "agent": "Agent", "image": "Image", "video": "Video",
                         "voice": "Voice (alpha)", "computer_use": "Computer use (beta)"]
    let store: AppStore
    let client: BrazierClient
    let recommendations: BrazierClient.Recommendations
    let categories: [String]
    let tokenConfigured: Bool
    let activity: Activity
    @State private var queued: Set<String> = []

    var body: some View {
        ForEach(categories, id: \.self) { category in
            Section(Self.labels[category] ?? category.capitalized) {
                if category == "voice" {
                    if let voice = recommendations.voice {
                        ForEach(voice.models) { model in
                            card(key: "voice/\(model.id)", title: model.label,
                                 detail: model.gated ? "Requires a Hugging Face token and access approval on the model page." : nil,
                                 meta: nil, installable: !model.gated || tokenConfigured) { try await client.installVoiceModel(model) }
                        }
                    } else {
                        Label("Voice needs a Hugging Face token. Add one in Download Models.", systemImage: "exclamationmark.circle")
                            .foregroundStyle(.secondary)
                    }
                } else if let model = recommendations.categories[category] {
                    card(key: category, title: model.label, detail: model.unresolved ?? model.summary,
                         meta: meta(model), installable: model.canInstall && (model.gated != true || tokenConfigured)) {
                        try await client.installRecommendation(model, category: category)
                    }
                    if model.gated == true && !tokenConfigured {
                        Text("This model is license-gated. Save a Hugging Face token first.").font(.caption).foregroundStyle(.orange)
                    }
                } else {
                    Text("Nothing fits this host yet.").foregroundStyle(.secondary)
                }
            }
        }
    }

    private func meta(_ model: BrazierClient.ChatRecommendation) -> String? {
        let parts = [model.bytes.map { ByteCountFormatter.string(fromByteCount: Int64($0), countStyle: .file) }, model.quant,
                     model.context_tokens.map { "\($0 / 1024)K context" }, model.tight == true ? "Tight fit" : nil].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    private func card(key: String, title: String, detail: String?, meta: String?, installable: Bool,
                      install: @escaping () async throws -> Void) -> some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(.headline)
                if let detail { Text(detail).foregroundStyle(.secondary) }
                if let meta { Text(meta).font(.caption).foregroundStyle(.tertiary) }
            }
            Spacer()
            Button(queued.contains(key) ? "Queued" : "Install") {
                activity {
                    try await install()
                    queued.insert(key)
                    await store.refreshDownloads()
                }
            }
            .disabled(!installable || queued.contains(key) || activity.running != nil)
        }
    }
}
