import BrazierKit
import SwiftUI

struct DownloadsView: View {
    @Environment(\.dismiss) private var dismiss
    let store: AppStore
    @State private var repository = ""
    @State private var filename = ""
    @State private var issue: String?
    @State private var queueing = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Label("Downloads & Setup", systemImage: "arrow.down.circle").font(.title2.bold())
                Spacer()
                Button("Clear Finished") {
                    if let client = store.client {
                        Task {
                            do { try await client.clearFinishedDownloads(); await store.refreshDownloads() }
                            catch { issue = error.localizedDescription }
                        }
                    }
                }.disabled(!store.downloads.contains { ["completed", "failed", "cancelled"].contains($0.status) })
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            if store.downloads.isEmpty && store.setups.isEmpty {
                ContentUnavailableView("No activity", systemImage: "tray", description: Text("Downloads, recommendation setups, and runtime builds from this host appear here."))
                    .frame(height: 160)
            } else {
                ScrollView {
                    VStack(spacing: 12) {
                        ForEach(store.setups) { setup in setupRow(setup) }
                        ForEach(store.downloads) { job in download(job) }
                    }
                }
                .frame(minHeight: 100, maxHeight: 300)
            }
            Rectangle().fill(Theme.line).frame(height: 1)
            Text("Download a GGUF model from Hugging Face").font(.headline)
            TextField("Repository (owner/name)", text: $repository)
            TextField("GGUF filename", text: $filename)
            HStack {
                Spacer()
                if queueing { ProgressView().controlSize(.small) }
                Button("Queue Download") {
                    guard let client = store.client else { return }
                    queueing = true
                    issue = nil
                    Task {
                        defer { queueing = false }
                        do {
                            try await client.queueDownload(repo: repository.trimmingCharacters(in: .whitespacesAndNewlines),
                                                           file: filename.trimmingCharacters(in: .whitespacesAndNewlines))
                            repository = ""
                            filename = ""
                            await store.refreshDownloads()
                        } catch { issue = error.localizedDescription }
                    }
                }
                .buttonStyle(EmberPrimaryButtonStyle())
                .disabled(queueing || store.client == nil || repository.isEmpty || !filename.lowercased().hasSuffix(".gguf"))
            }
            if let issue { Label(issue, systemImage: "exclamationmark.circle").foregroundStyle(.orange) }
        }
        .padding(20)
        .frame(width: 475)
        .emberModal()
        .task { await store.refreshDownloads() }
    }

    private func setupRow(_ setup: RecommendationSetup) -> some View {
        GroupBox {
            VStack(alignment: .leading, spacing: 5) {
                ForEach(Array(setup.steps.enumerated()), id: \.offset) { _, step in
                    LabeledContent(step.label, value: step.status.capitalized)
                }
                if let error = setup.error { Text(error).font(.caption).foregroundStyle(.orange) }
                if setup.active {
                    Button("Cancel Setup", role: .destructive) {
                        guard let client = store.client else { return }
                        Task {
                            do { try await client.cancelSetup(setup.id); await store.refreshDownloads() }
                            catch { issue = error.localizedDescription }
                        }
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            Label("\(setup.categories.joined(separator: ", ").capitalized) setup · \(setup.status.capitalized)",
                  systemImage: "gearshape.2")
        }
    }

    private func download(_ job: DownloadJob) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(job.label ?? job.filename).font(.headline).lineLimit(1)
                Spacer()
                Text(job.status.capitalized).foregroundStyle(.secondary)
            }
            if let progress = job.progress {
                ProgressView(value: progress)
                if let written = job.bytes_downloaded, let total = job.total_bytes {
                    Text("\(ByteCountFormatter.string(fromByteCount: written, countStyle: .file)) of \(ByteCountFormatter.string(fromByteCount: total, countStyle: .file))")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            if let error = job.error { Text(error).font(.caption).foregroundStyle(.orange) }
            HStack {
                Spacer()
                if ["pending", "queued", "running", "downloading"].contains(job.status) {
                    if job.kind != "runtime-build" { action("Pause", .pause, job) }
                    action("Cancel", .cancel, job)
                } else {
                    if let model = store.models.first(where: { $0.id == job.completedChatModelID }) {
                        Button("Use Model") { store.model = model.id; store.surface = .chat; dismiss() }
                            .disabled(store.busy)
                    }
                    if job.kind != "runtime-build", ["paused", "failed", "cancelled"].contains(job.status) {
                        action("Resume", .resume, job)
                    }
                    if job.status == "paused" {
                        action("Cancel", .cancel, job)
                    } else if ["completed", "failed", "cancelled"].contains(job.status) {
                        action("Dismiss", .dismiss, job)
                    }
                }
            }
        }
        .padding(10).emberCard(10)
    }

    private func action(_ title: String, _ action: BrazierClient.DownloadAction, _ job: DownloadJob) -> some View {
        Button(title) {
            Task {
                do {
                    if job.kind == "runtime-build", action == .cancel {
                        try await store.client?.cancelRuntimeBuild(job.id)
                    } else {
                        try await store.client?.updateDownload(job.id, action)
                    }
                    await store.refreshDownloads()
                } catch { issue = error.localizedDescription }
            }
        }
        .controlSize(.small)
    }
}
