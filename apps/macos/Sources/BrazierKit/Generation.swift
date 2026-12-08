import Foundation

public enum GenerationModality: String, Codable, CaseIterable, Identifiable, Sendable {
    case image, video
    public var id: Self { self }
}

public enum GenerationReferenceLimits {
    public static func allows(images: Int, videos: Int, audio: Int) -> Bool {
        images <= 9 && videos <= 3 && audio <= 3 && images + videos + audio <= 12
    }
}

public struct GenerationDefaults: Decodable, Sendable {
    public let width, height, steps, video_frames, fps: Int?
    public let cfg_scale, guidance: Double?
    public let seed: Int64?
    public let kind: String?
}

public struct GenerationParameters: Sendable {
    public var width = 512, height = 512, steps = 20, frames = 16, fps = 24
    public var cfg = 7.0
    public var guidance = ""
    public var seed = ""
    public var seedLocked = false

    public init() {}

    public mutating func apply(profile: GenerationDefaults?, catalog: GenerationDefaults?,
                               modality: GenerationModality, integratedVulkan: Bool) {
        guard profile != nil || catalog != nil else { return }
        func dimension(_ configured: Int?, _ curated: Int?, limit: Int, fallback: Int) -> Int {
            configured ?? (integratedVulkan ? min(curated ?? limit, limit) : curated ?? fallback)
        }
        width = dimension(profile?.width, catalog?.width, limit: 512, fallback: width)
        height = dimension(profile?.height, catalog?.height, limit: modality == .video ? 320 : 512, fallback: height)
        steps = profile?.steps ?? catalog?.steps ?? steps
        cfg = profile?.cfg_scale ?? catalog?.cfg_scale ?? cfg
        guidance = (profile?.guidance ?? catalog?.guidance).map { String($0) } ?? ""
        frames = profile?.video_frames ?? (integratedVulkan && modality == .video
            ? min(catalog?.video_frames ?? 17, 17) : catalog?.video_frames ?? frames)
        fps = profile?.fps ?? catalog?.fps ?? fps
        if let configured = profile?.seed, !seedLocked { seed = String(configured) }
    }

    public func body(modality: GenerationModality, model: String, prompt: String, negative: String,
                     conditioning: [String: JSONValue] = [:]) throws -> JSONValue {
        let prompt = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        let negative = negative.trimmingCharacters(in: .whitespacesAndNewlines)
        let seed = seed.trimmingCharacters(in: .whitespacesAndNewlines)
        let guidance = guidance.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !prompt.isEmpty, !model.isEmpty else { throw BrazierError.response("A model and prompt are required.") }
        guard (64...2048).contains(width), (64...2048).contains(height), (1...150).contains(steps),
              (0...30).contains(cfg), modality != .video || ((1...241).contains(frames) && (1...60).contains(fps))
        else { throw BrazierError.response("Check the dimensions, steps, guidance scale, frames and frame rate.") }
        var body = conditioning
        body["prompt"] = .string(prompt)
        body["model_id"] = .string(model)
        body["width"] = .number(Double(width))
        body["height"] = .number(Double(height))
        body["steps"] = .number(Double(steps))
        body["cfg_scale"] = .number(cfg)
        if !negative.isEmpty { body["negative_prompt"] = .string(negative) }
        if !seed.isEmpty {
            guard let value = Int64(seed), abs(Double(value)) <= 9_007_199_254_740_991
            else { throw BrazierError.response("Seed must be a whole number.") }
            body["seed"] = .number(Double(value))
        }
        if !guidance.isEmpty {
            guard let value = Double(guidance), value.isFinite
            else { throw BrazierError.response("Guidance must be a finite number.") }
            body["guidance"] = .number(value)
        }
        if modality == .video {
            body["video_frames"] = .number(Double(frames))
            body["fps"] = .number(Double(fps))
        }
        return .object(body)
    }
}

public struct GenerationBundle: Decodable, Sendable {
    public let model_id: String
    public let conditioning: String?
    public let defaults: GenerationDefaults
}

public struct GenerationEntry: Decodable, Identifiable, Sendable {
    public let id: String
    public let modality: GenerationModality
    public let created_at: Double
    public let blob: Blob
    public let metadata: JSONValue
    public var prompt: String { metadata["prompt"]?.string ?? "" }
    public var negativePrompt: String { metadata["negative_prompt"]?.string ?? "" }
}

public struct GenerationResult: Decodable, Sendable {
    public let blob: Blob
    public let metadata: JSONValue
    public let history_id: String?
}

public struct GenerationActivity: Decodable, Sendable {
    public struct Job: Decodable, Sendable {
        public let id, origin, model_id, prompt: String
        public let modality: GenerationModality
        public let negative_prompt, init_image_blob: String?
        public let current_step, total_steps, elapsed_secs, timeout_secs: Int
    }
    public let active: Job?
    public let waiting_for_other_user: Bool?
}

extension BrazierClient {
    public func generationCatalog() async throws -> [GenerationBundle] {
        struct Response: Decodable { let data: [GenerationBundle] }
        let response: Response = try await request("/api/v1/models/sdcpp/catalog")
        return response.data
    }

    public func generationProfiles() async throws -> [String: GenerationDefaults] {
        struct Response: Decodable { let models: [String: GenerationDefaults] }
        let response: Response = try await request("/api/v1/models/settings")
        return response.models.filter { ["image", "video"].contains($0.value.kind) }
    }

    public func generationHistory() async throws -> [GenerationEntry] {
        struct Response: Decodable { let data: [GenerationEntry] }
        let response: Response = try await request("/api/v1/generate/history")
        return response.data
    }

    public func deleteGeneration(_ id: String) async throws {
        try await data("/api/v1/generate/history/\(id)", method: "DELETE")
    }

    public func generationActivity() async throws -> GenerationActivity {
        try await request("/api/v1/generate/active")
    }

    public func cancelGeneration() async throws {
        try await data("/api/v1/generate/cancel", method: "POST")
    }
}
