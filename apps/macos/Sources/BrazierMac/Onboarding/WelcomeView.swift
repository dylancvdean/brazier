import BrazierKit
import SwiftUI

struct WelcomeView: View {
    @Environment(\.dismiss) private var dismiss
    @AppStorage("finishedWelcome") private var finished = false
    @State private var recommendation: BrazierClient.ChatRecommendation?
    @State private var loading = false
    @State private var installing = false
    @State private var issue: String?
    let store: AppStore
    let openConnections: () -> Void
    let openDownloads: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Image(systemName: "flame.fill")
                .font(.system(size: 48, weight: .light))
                .foregroundStyle(Color.accentColor)
            VStack(alignment: .leading, spacing: 6) {
                Text("Welcome to Brazier Native").font(.largeTitle.bold())
                Text("A native workspace for your local and remote models.")
                    .font(.title3).foregroundStyle(.secondary)
            }
            Divider()
            Label("Use the models and conversations already on this Mac.", systemImage: "desktopcomputer")
            Label("Connect to a Brazier host with an invite or an API key.", systemImage: "link")
            Label("Use incognito for conversations you don’t want to keep.", systemImage: "eye.slash")
            if loading {
                ProgressView("Finding a chat model for this host…").controlSize(.small)
            }
            if let recommendation {
                VStack(alignment: .leading, spacing: 5) {
                    Text("Recommended for chat: \(recommendation.label)").font(.headline)
                    if let detail = recommendation.unresolved ?? recommendation.summary {
                        Text(detail).foregroundStyle(.secondary)
                    }
                    if let bytes = recommendation.bytes, let count = Int64(exactly: bytes) {
                        Text(ByteCountFormatter.string(fromByteCount: count, countStyle: .file)).foregroundStyle(.secondary)
                    }
                    Button(installing ? "Starting Setup…" : "Install Recommended Model") {
                        guard let client = store.client else { return }
                        installing = true
                        issue = nil
                        Task {
                            defer { installing = false }
                            do {
                                try await client.installChatModel(recommendation)
                                finished = true
                                openDownloads()
                            } catch { issue = error.localizedDescription }
                        }
                    }
                    .disabled(installing || !recommendation.canInstall)
                }
            }
            if let issue { Text(issue).foregroundStyle(.secondary) }
            Divider()
            HStack {
                Button("Connect to a Host…") { finished = true; openConnections() }
                Button("Get a Model…") { finished = true; openDownloads() }
                Spacer()
                Button("Continue") { finished = true; dismiss() }
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(30)
        .frame(width: 490)
        .task(id: store.client != nil && store.models.isEmpty) {
            guard let client = store.client, store.models.isEmpty else { return }
            loading = true
            defer { loading = false }
            do {
                let result = try await client.recommendChatModel()
                if !Task.isCancelled { recommendation = result }
            } catch {
                if !Task.isCancelled { issue = error.localizedDescription }
            }
        }
    }
}
