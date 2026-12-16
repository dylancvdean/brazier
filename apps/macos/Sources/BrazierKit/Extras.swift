import Foundation

/// Live GPU/CPU memory residency for a loaded local chat model.
public struct ModelResidency: Decodable, Equatable, Sendable {
    public struct Summary: Equatable, Sendable {
        public let placement: String
        public let headline: String
        public let detail: String?
        public let weightsFraction: Double?
        public let kvFraction: Double?
    }

    public let placement: String
    public let backend: String
    public let description: String
    public let gpu_bytes: Int64?
    public let cpu_bytes: Int64?
    public let gpu_kv_bytes: Int64?
    public let cpu_kv_bytes: Int64?
    public let gpu_capacity_bytes: Int64?
    public let aggregate_context_tokens: Int?
    public let parallel_slots: Int?

    public init(placement: String, backend: String, description: String,
                gpu_bytes: Int64? = nil, cpu_bytes: Int64? = nil,
                gpu_kv_bytes: Int64? = nil, cpu_kv_bytes: Int64? = nil,
                gpu_capacity_bytes: Int64? = nil, aggregate_context_tokens: Int? = nil,
                parallel_slots: Int? = nil) {
        self.placement = placement; self.backend = backend; self.description = description
        self.gpu_bytes = gpu_bytes; self.cpu_bytes = cpu_bytes
        self.gpu_kv_bytes = gpu_kv_bytes; self.cpu_kv_bytes = cpu_kv_bytes
        self.gpu_capacity_bytes = gpu_capacity_bytes
        self.aggregate_context_tokens = aggregate_context_tokens
        self.parallel_slots = parallel_slots
    }

    public var summary: Summary {
        let hasGPU = gpu_bytes != nil || gpu_kv_bytes != nil
        let gpuWeights = gpu_bytes ?? 0
        let gpuKV = gpu_kv_bytes ?? 0
        let gpuTotal = gpuWeights + gpuKV
        let cpuTotal = (cpu_bytes ?? 0) + (cpu_kv_bytes ?? 0)

        let ctxPart = aggregate_context_tokens.map { "\(Self.formatTokens($0)) ctx" }
        let slotsPart = parallel_slots.map { "\($0) \($0 == 1 ? "slot" : "slots")" }

        if !hasGPU && cpuTotal == 0 {
            let extras = [ctxPart, slotsPart].compactMap { $0 }.joined(separator: " · ")
            return Summary(placement: placement, headline: description,
                           detail: extras.isEmpty ? nil : extras,
                           weightsFraction: nil, kvFraction: nil)
        }

        let gpuLabel = gpu_capacity_bytes.map { "GPU \(Self.formatBytes(gpuTotal)) / \(Self.formatBytes($0))" }
            ?? "GPU \(Self.formatBytes(gpuTotal))"
        let cpuLabel = cpuTotal > 0 ? "CPU \(Self.formatBytes(cpuTotal))" : nil
        let headline = [gpuLabel, cpuLabel, ctxPart, slotsPart].compactMap { $0 }.joined(separator: " · ")

        var parts: [String] = []
        if let gpu_bytes { parts.append("weights \(Self.formatBytes(gpu_bytes))") }
        if let gpu_kv_bytes { parts.append("KV \(Self.formatBytes(gpu_kv_bytes))") }
        if let cpu_kv_bytes, cpu_kv_bytes > 0 { parts.append("CPU KV \(Self.formatBytes(cpu_kv_bytes))") }

        var weightsFraction: Double?
        var kvFraction: Double?
        if let capacity = gpu_capacity_bytes, capacity > 0 {
            let cap = Double(capacity)
            let w = min(1, max(0, Double(gpuWeights) / cap))
            let k = min(1 - w, max(0, Double(gpuKV) / cap))
            weightsFraction = w
            kvFraction = k
        }
        return Summary(placement: placement, headline: headline,
                       detail: parts.isEmpty ? description : parts.joined(separator: " + "),
                       weightsFraction: weightsFraction, kvFraction: kvFraction)
    }

    private static func formatTokens(_ value: Int) -> String {
        if value >= 1024 && value % 1024 == 0 { return "\(value / 1024)K" }
        if value >= 1000 { return "\(Int((Double(value) / 1000).rounded()))K" }
        return "\(value)"
    }

    private static func formatBytes(_ value: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: value, countStyle: .memory)
    }
}

/// An existing local model directory discovered on the host (e.g. Ollama, LM Studio, HF cache).
public struct ModelLibraryPathSuggestion: Decodable, Identifiable, Equatable, Sendable {
    public let id: String
    public let label: String
    public let path: String
    public let exists: Bool
    public let gguf_count: Int
    public let mlx_count: Int
    public let configured: Bool

    public var modelCountSummary: String {
        var parts: [String] = []
        if gguf_count > 0 { parts.append("\(gguf_count) GGUF") }
        if mlx_count > 0 { parts.append("\(mlx_count) MLX") }
        return parts.isEmpty ? "No models yet" : parts.joined(separator: " · ")
    }
}

public struct LibraryPathSuggestions: Decodable, Sendable {
    public let configured: [String]
    public let suggestions: [ModelLibraryPathSuggestion]
}

/// A curated stable-diffusion.cpp image or video bundle (weights + VAE + text encoders).
public struct SdcppBundle: Decodable, Identifiable, Equatable, Sendable {
    public struct Consent: Decodable, Equatable, Sendable {
        public let id: String
        public let label: String?
        public let version: String?
        public let url: String?
        public let summary: String?
        public let accepted: Bool?
    }

    public let id: String
    public let label: String
    public let modality: String
    public let key: String
    public let summary: String
    public let license: String?
    public let license_url: String?
    public let license_summary: String?
    public let requires_license_acceptance: Bool?
    public let consent: Consent?
    public let model_id: String
    public let installed: Bool
    public let gated: Bool
    public let approx_bytes: Int64?
    public let origin: String?
    public let featured: Bool?

    public var needsConsent: Bool {
        requires_license_acceptance == true && consent?.accepted != true
    }
}

extension LocalModel {
    /// Resolves this model's on-disk path for the local host, or `nil` for remote models.
    public func resolvePath(dataDir: String?, extraLibraryPaths: [String] = []) -> String? {
        guard !id.isEmpty, !id.hasPrefix("remote:") else { return nil }
        let prefixes = ["gguf-ext:", "mlx-ext:", "mlx-vlm-ext:"]
        for prefix in prefixes where id.hasPrefix(prefix) {
            let rest = String(id.dropFirst(prefix.count))
            guard let colon = rest.firstIndex(of: ":"),
                  let index = Int(rest[..<colon]),
                  extraLibraryPaths.indices.contains(index) else { return nil }
            let relative = String(rest[rest.index(after: colon)...])
            return Self.joinPath(root: extraLibraryPaths[index], relative: relative)
        }
        guard let dataDir, !dataDir.isEmpty else { return nil }
        if id.hasPrefix("gguf:") { return Self.joinPath(root: dataDir, relative: "models/gguf/\(id.dropFirst(5))") }
        if id.hasPrefix("mlx:") { return Self.joinPath(root: dataDir, relative: "models/mlx/\(id.dropFirst(4))") }
        if id.hasPrefix("mlx-vlm:") { return Self.joinPath(root: dataDir, relative: "models/mlx/\(id.dropFirst(8))") }
        if id.hasPrefix("sdcpp-image:") { return Self.joinPath(root: dataDir, relative: "models/sdcpp/image/\(id.dropFirst(12))") }
        if id.hasPrefix("sdcpp-video:") { return Self.joinPath(root: dataDir, relative: "models/sdcpp/video/\(id.dropFirst(12))") }
        if id.hasPrefix("vllm-omni:") { return Self.joinPath(root: dataDir, relative: "models/vllm-omni/\(id.dropFirst(10))") }
        if id.hasPrefix("fish-mlx:") { return Self.joinPath(root: dataDir, relative: "models/fish-mlx/\(id.dropFirst(9))") }
        if id.hasPrefix("whisper:") { return Self.joinPath(root: dataDir, relative: "models/whisper/\(id.dropFirst(8))") }
        if id.hasPrefix("streaming-asr:") { return Self.joinPath(root: dataDir, relative: "models/streaming-asr/\(id.dropFirst(14))") }
        return nil
    }

    /// Total on-disk bytes for a model library, counting shared GGUF projectors once per folder.
    public static func totalDiskBytes(for models: [LocalModel]) -> Int64 {
        var total: Int64 = 0
        var seenProjectors: Set<String> = []
        for model in models {
            total += model.size_bytes ?? 0
            let folder = model.folderKey
            for projector in model.projectors ?? [] {
                if let folder {
                    let key = "\(folder)/\(projector.filename)"
                    guard seenProjectors.insert(key).inserted else { continue }
                }
                total += projector.size_bytes ?? 0
            }
        }
        return total
    }

    public var footprintBytes: Int64 {
        (size_bytes ?? 0) + (projectors ?? []).reduce(0) { $0 + ($1.size_bytes ?? 0) }
    }

    private var folderKey: String? {
        if id.hasPrefix("gguf-ext:") {
            let rest = String(id.dropFirst(9))
            guard let colon = rest.firstIndex(of: ":") else { return nil }
            let index = rest[..<colon]
            let path = String(rest[rest.index(after: colon)...])
            let dir = path.lastIndex(of: "/").map { String(path[..<$0]) } ?? ""
            return "gguf-ext:\(index):\(dir)"
        }
        if id.hasPrefix("gguf:") {
            let path = String(id.dropFirst(5))
            let dir = path.lastIndex(of: "/").map { String(path[..<$0]) } ?? ""
            return "gguf:\(dir)"
        }
        return nil
    }

    private static func joinPath(root: String, relative: String) -> String {
        let cleanRoot = root.hasSuffix("/") ? String(root.dropLast()) : root
        let parts = relative.split(separator: "/").filter { !$0.isEmpty && $0 != "." && $0 != ".." }
        return parts.isEmpty ? cleanRoot : "\(cleanRoot)/\(parts.joined(separator: "/"))"
    }
}

extension BrazierClient {
    private struct BundlePage: Decodable { let data: [SdcppBundle] }

    private struct PrepareChunk: Decodable {
        struct ErrorPayload: Decodable { let message: String? }
        let phase: String?
        let message: String?
        let status: String?
        let residency: ModelResidency?
        let error: ErrorPayload?
    }

    /// Downloads the daemon's privacy-redacted diagnostic ZIP archive.
    public func supportBundle() async throws -> Data {
        try await data("/api/v1/support/bundle", timeout: 120)
    }

    /// Preloads a local chat or agent model and reports its live memory residency.
    public func prepareModel(_ modelID: String, mode: String = "chat",
                             onStatus: (@Sendable (String) -> Void)? = nil) async throws -> ModelResidency? {
        let body: JSONValue = .object(["model_id": .string(modelID), "mode": .string(mode)])
        let decoder = JSONDecoder()
        for try await frame in postEventFrames("/api/v1/models/prepare?stream=true", body: body) {
            if frame == "[DONE]" { break }
            let chunk = try decoder.decode(PrepareChunk.self, from: Data(frame.utf8))
            if let message = chunk.error?.message { throw BrazierError.response(message) }
            if let message = chunk.message, !message.isEmpty { onStatus?(message) }
            if chunk.status == "ready" { return chunk.residency }
        }
        throw BrazierError.response("Model preparation ended before the model was ready. Please retry.")
    }

    /// Stops the currently resident local chat model to free GPU/unified memory.
    public func unloadModel() async throws {
        try await data("/api/v1/models/loaded", method: "DELETE")
    }

    /// Discovers well-known external model library folders on this host.
    public func libraryPathSuggestions() async throws -> LibraryPathSuggestions {
        try await request("/api/v1/models/library-paths/suggestions")
    }

    /// Curated image and video bundles for stable-diffusion.cpp.
    public func sdcppBundles() async throws -> [SdcppBundle] {
        try await (request("/api/v1/models/sdcpp/catalog") as BundlePage).data
    }

    /// Records acceptance of a curated bundle's license terms on this host.
    public func acceptSdcppLicense(bundleID: String) async throws {
        try await data("/api/v1/models/sdcpp/consent", method: "POST", body: .object(["bundle_id": .string(bundleID)]))
    }

    /// Installs a curated sd.cpp bundle, streaming progress until completion.
    public func installSdcppBundle(id: String) -> AsyncThrowingStream<ProgressEvent, Error> {
        progress("/api/v1/models/sdcpp/install?stream=true", body: .object(["id": .string(id)]))
    }
}
