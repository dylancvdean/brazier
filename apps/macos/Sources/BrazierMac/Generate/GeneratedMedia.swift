import AppKit
import AVKit
import BrazierKit
import SwiftUI
import UniformTypeIdentifiers

struct GeneratedMedia: View {
    let client: BrazierClient
    let hash: String
    let mime: String

    @State private var image: NSImage?
    @State private var video: AVPlayer?
    @State private var file: URL?
    @State private var failure: String?

    init(client: BrazierClient, blob: Blob) {
        self.client = client
        hash = blob.id
        mime = blob.mime_type
    }

    init(client: BrazierClient, hash: String) {
        self.client = client
        self.hash = hash
        mime = "image/png"
    }

    var body: some View {
        Group {
            if let image {
                Image(nsImage: image).resizable().scaledToFit().frame(maxHeight: 480)
                    .accessibilityLabel("Generated or conditioning image")
            } else if let video {
                VideoPlayer(player: video).frame(minHeight: 260)
            } else if let failure {
                Label(failure, systemImage: "exclamationmark.triangle").foregroundStyle(.secondary)
            } else {
                ProgressView("Loading preview…").controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity)
        .task(id: hash) {
            cleanup()
            failure = nil
            do {
                let bytes = try await client.blob(hash)
                try Task.checkCancellation()
                if mime.hasPrefix("video/") {
                    let ext = UTType(mimeType: mime)?.preferredFilenameExtension ?? "mp4"
                    let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
                        .appendingPathExtension(ext)
                    try bytes.write(to: url, options: .atomic)
                    file = url
                    video = AVPlayer(url: url)
                } else if let decoded = NSImage(data: bytes) {
                    image = decoded
                } else {
                    failure = "The image could not be decoded."
                }
            } catch {
                if !Task.isCancelled { failure = error.localizedDescription }
            }
        }
        .onDisappear(perform: cleanup)
    }

    private func cleanup() {
        video?.pause()
        video = nil
        image = nil
        if let file { try? FileManager.default.removeItem(at: file) }
        file = nil
    }
}
