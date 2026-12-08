import Foundation

// MARK: - Shared values

public extension JSONValue {
    var number: Double? { if case .number(let value) = self { return value }; return nil }
    var bool: Bool? { if case .bool(let value) = self { return value }; return nil }
    var int: Int? { number.map { Int($0) } }
    var isNull: Bool { self == .null }
    var fields: [String: JSONValue] { if case .object(let values) = self { return values }; return [:] }

    /// Returns a copy with `key` set, or removed when `value` is nil.
    func setting(_ key: String, _ value: JSONValue?) -> JSONValue {
        var values = fields
        values[key] = value
        return .object(values)
    }
}

/// One event from a streamed install, ensure, or build operation.
public struct ProgressEvent: Decodable, Sendable, Equatable {
    public let phase: String
    public let bytes: Double?
    public let total: Double?
    public let percent: Double?
    public let message: String?
    public let done: Bool?
    public let error: String?
    public let result: JSONValue?

    public init(phase: String, bytes: Double? = nil, total: Double? = nil, percent: Double? = nil,
                message: String? = nil, done: Bool? = nil, error: String? = nil, result: JSONValue? = nil) {
        self.phase = phase; self.bytes = bytes; self.total = total; self.percent = percent
        self.message = message; self.done = done; self.error = error; self.result = result
    }

    public var isTerminal: Bool { done == true || phase == "error" || (phase == "done" && result != nil) }

    /// Completed fraction, from the percent the daemon reports or the byte counts.
    public var fraction: Double? {
        if let percent { return max(0, min(1, percent / 100)) }
        if let bytes, let total, total > 0 { return max(0, min(1, bytes / total)) }
        return nil
    }
}

struct DataList<Item: Decodable>: Decodable { let data: [Item] }

// MARK: - Remote access

/// The daemon's HTTPS listener for paired devices.
public struct RemoteAccessStatus: Decodable, Sendable, Equatable {
    public let enabled: Bool
    public let listening: Bool
    public let port: Int?
    public let tls_certificate_sha256: String?
    public let managed_by_launcher: Bool
}

// MARK: - Models

public struct LocalModel: Decodable, Identifiable, Sendable, Equatable {
    public struct Projector: Decodable, Sendable, Equatable {
        public let filename: String
        public let size_bytes: Int64?
    }
    public struct Capabilities: Decodable, Sendable, Equatable {
        public let input_modalities: [String]
        public let output_modalities: [String]
        public let tools: Bool?
        public let reasoning: Bool?
        public let max_context_length: Int?
        public let audio_input: String?
        public let computer_use: Bool?
    }
    public let id: String
    public let operations: [String]?
    public let owned_by: String?
    public let engine: String?
    public let size_bytes: Int64?
    public let read_only: Bool?
    public let library_label: String?
    public let repo_id: String?
    public let projectors: [Projector]?
    public let capabilities: Capabilities?

    /// The file or folder name without the engine prefix and repository.
    public var displayName: String {
        let bare = id.split(separator: ":", maxSplits: 1).last.map(String.init) ?? id
        return bare.split(separator: "/").last.map(String.init) ?? bare
    }

    public var kind: ModelKind {
        if let operations {
            if operations.contains("video") { return .video }
            if operations.contains("image") { return .image }
            if operations.contains("realtime-voice") { return .voice }
            if operations.contains("transcription") || operations.contains("streaming-transcription") { return .transcription }
            if operations.contains("chat") { return .text }
            if operations.contains("embeddings") { return .embeddings }
        }
        let outputs = capabilities?.output_modalities ?? []
        if outputs.contains("video") { return .video }
        if outputs.contains("image") { return .image }
        if outputs.contains("audio") && (capabilities?.input_modalities.contains("audio") ?? false) &&
            (engine == "personaplex" || engine == "personaplex-mlx") { return .voice }
        if engine == "whisper.cpp" || engine == "streaming-asr" || engine == "whisperkit" { return .transcription }
        return .text
    }

    public var capabilityBadges: [String] {
        guard let capabilities else { return [] }
        var badges: [String] = []
        if capabilities.input_modalities.contains("image") { badges.append("vision") }
        if capabilities.tools == true { badges.append("tools") }
        if capabilities.reasoning == true { badges.append("reasoning") }
        if capabilities.audio_input != nil || capabilities.input_modalities.contains("audio") { badges.append("audio") }
        if capabilities.computer_use == true { badges.append("computer use") }
        if capabilities.output_modalities.contains("image") { badges.append("image") }
        if capabilities.output_modalities.contains("video") { badges.append("video") }
        return badges
    }
}

public enum ModelKind: String, Codable, CaseIterable, Sendable {
    case text, image, video, transcription, voice, embeddings
}

public struct HubModel: Decodable, Identifiable, Sendable, Equatable {
    public let id: String
    public let author: String?
    public let downloads: Int?
    public let likes: Int?
    public let gated: JSONValue?
    public let last_modified: String?
    public let tags: [String]?
    public let preferred_quantizer: Bool?

    public var isGated: Bool {
        switch gated {
        case .bool(let value): return value
        case .string(let value): return !value.isEmpty && value != "false"
        default: return false
        }
    }
}

public struct HubFile: Decodable, Sendable, Equatable, Identifiable {
    public let path: String
    public let size: Int64?
    public var id: String { path }
    public init(path: String, size: Int64?) { self.path = path; self.size = size }
}

public struct HubFiles: Decodable, Sendable {
    public let repo_id: String
    public let data: [HubFile]
    public let preferred_filename: String?
}

public struct ModelTrust: Decodable, Sendable, Equatable {
    public let repo_id: String
    public let gated: Bool
    public let license: String?
    public let remote_code: Bool
    public let requires_acknowledgement: Bool
}

public struct HuggingFaceAccessRequest: Decodable, Identifiable, Sendable {
    public let repo_id: String
    public let requested_at: Int
    public let checks: Int
    public let checks_left: Int
    public let granted: Bool
    public let expired: Bool
    public var id: String { repo_id }
}

/// How Discover browses and downloads one kind of model.
public enum DiscoverEngine: String, CaseIterable, Identifiable, Sendable {
    case llama = "llama.cpp", mlxText = "mlx-lm", mlxVision = "mlx-vlm", whisper = "whisper.cpp",
         streamingASR = "streaming-asr", diffusion = "stable-diffusion.cpp", personaplex

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .llama: "GGUF · llama.cpp"
        case .mlxText: "MLX · text"
        case .mlxVision: "MLX · vision"
        case .whisper: "ASR · whisper.cpp"
        case .streamingASR: "ASR · streaming"
        case .diffusion: "Gen · sd.cpp"
        case .personaplex: "Voice · PersonaPlex"
        }
    }

    public var help: String {
        switch self {
        case .llama: "GGUF weights for llama.cpp on CPU, CUDA, Metal, or Vulkan."
        case .mlxText: "Text-only MLX models for Apple Silicon (chat, tools, reasoning)."
        case .mlxVision: "Vision MLX models for Apple Silicon (image + text input)."
        case .whisper: "Whisper speech-to-text weights (ggml/gguf) for local audio transcription."
        case .streamingASR: "Nemotron ASR Streaming snapshots for low-latency chunked transcription (Transformers)."
        case .diffusion: "Image (SD/Flux/Qwen) and video (Wan/LTX) checkpoints for sd-cli generation."
        case .personaplex: "PersonaPlex / Moshi speech-to-speech snapshots for realtime Voice mode."
        }
    }

    /// Engines that download a single file rather than a whole snapshot.
    public var downloadsFiles: Bool { self == .llama || self == .whisper || self == .diffusion }

    public var snapshotKind: String? {
        switch self {
        case .mlxText, .mlxVision: "mlx"
        case .streamingASR: "streaming-asr"
        case .personaplex: "personaplex"
        default: nil
        }
    }

    public var appleSiliconOnly: Bool { self == .mlxText || self == .mlxVision }
}

/// A model file with its quantization, ranked against the memory this host has.
public struct QuantChoice: Equatable, Sendable, Identifiable {
    public enum Fit: String, Sendable { case comfortable, tight, tooLarge }
    public let file: HubFile
    public let quantization: String?
    public let fit: Fit?
    public let preferred: Bool
    public var id: String { file.path }

    /// Ranks GGUF files: the daemon's pick first, then those that fit, then by size.
    public static func rank(_ files: [HubFile], preferred: String?, memoryBytes: Int64?) -> [QuantChoice] {
        let projectors = files.filter { isProjector($0.path) }
        let weights = files.filter { !isProjector($0.path) }
        let choices = (weights.isEmpty ? files : weights + projectors).map { file in
            QuantChoice(file: file, quantization: quantization(of: file.path),
                        fit: fit(file.size, memoryBytes: memoryBytes), preferred: file.path == preferred)
        }
        return choices.sorted { lhs, rhs in
            if lhs.preferred != rhs.preferred { return lhs.preferred }
            let lhsProjector = isProjector(lhs.file.path), rhsProjector = isProjector(rhs.file.path)
            if lhsProjector != rhsProjector { return !lhsProjector }
            let lhsFits = lhs.fit != .tooLarge, rhsFits = rhs.fit != .tooLarge
            if lhsFits != rhsFits { return lhsFits }
            // The largest file that fits keeps the most quality; past that, the smallest is closest.
            let lhsSize = lhs.file.size ?? 0, rhsSize = rhs.file.size ?? 0
            return lhsFits ? lhsSize > rhsSize : lhsSize < rhsSize
        }
    }

    public static func isProjector(_ path: String) -> Bool {
        let name = path.split(separator: "/").last.map { $0.lowercased() } ?? path.lowercased()
        return name.contains("mmproj") || name.contains("projector")
    }

    public static func quantization(of path: String) -> String? {
        let name = (path.split(separator: "/").last.map(String.init) ?? path)
        let stem = name.replacingOccurrences(of: ".gguf", with: "", options: [.caseInsensitive, .anchored, .backwards])
        let pattern = #"(?i)(?:^|[-_.])((?:IQ|Q)\d(?:_[A-Z0-9]+)*|BF16|F16|F32|MXFP4(?:_MOE)?)(?:$|[-_.])"#
        guard let regex = try? NSRegularExpression(pattern: pattern),
              let match = regex.matches(in: stem, range: NSRange(stem.startIndex..., in: stem)).last,
              let range = Range(match.range(at: 1), in: stem) else { return nil }
        return stem[range].uppercased()
    }

    /// Weights plus about a fifth for context and runtime overhead must fit in memory.
    public static func fit(_ size: Int64?, memoryBytes: Int64?) -> Fit? {
        guard let size, let memoryBytes, memoryBytes > 0 else { return nil }
        let needed = Double(size) * 1.2
        if needed <= Double(memoryBytes) * 0.6 { return .comfortable }
        if needed <= Double(memoryBytes) * 0.85 { return .tight }
        return .tooLarge
    }
}

// MARK: - Runtimes and engines

public struct RuntimeEntry: Decodable, Identifiable, Sendable, Equatable {
    public let id: String
    public let engine: String
    public let kind: String
    public let label: String
    public let target: String?
    public let version: String?
    public let repository: String?
    public let path: String
    public let active: Bool
    public let deletable: Bool
}

public struct RuntimeList: Decodable, Sendable {
    public let data: [RuntimeEntry]
    public let active_binary: String?
}

public struct ManagedEngineStatus: Decodable, Sendable, Equatable {
    public struct Target: Decodable, Sendable, Equatable, Identifiable {
        public let target: String
        public let installed: Bool
        public let installed_version: String?
        public let latest_version: String?
        public let update_available: Bool
        public let managed_supported: Bool?
        public var id: String { target }
    }
    public let latest_version: String?
    public let latest_pending: Bool?
    public let managed_supported: Bool?
    public let note: String?
    public let targets: [Target]
}

/// An engine the daemon can download a prebuilt release for.
public enum ManagedEngine: String, CaseIterable, Identifiable, Sendable {
    case llama = "llama.cpp", whisper = "whisper.cpp", diffusion = "stable-diffusion.cpp"
    public var id: String { rawValue }
    public var label: String {
        switch self {
        case .llama: "llama.cpp (chat)"
        case .whisper: "whisper.cpp (transcription)"
        case .diffusion: "stable-diffusion.cpp (image and video)"
        }
    }
}

/// A source build of an engine: where it comes from and whether it can run on this host.
public struct BuildPlan: Equatable, Sendable {
    public let engine: String
    public var repository: String
    public var revision: String
    public var target: String
    public var jobs: Int
    public var name: String

    public static let engines: [String] = [
        "llama.cpp", "mlx-lm", "mlx-vlm", "vllm", "whisper.cpp", "streaming-asr",
        "stable-diffusion.cpp", "personaplex", "personaplex-mlx", "whisperkit"
    ]

    public static let defaults: [String: (repository: String, revision: String)] = [
        "llama.cpp": ("https://github.com/ggml-org/llama.cpp", ""),
        "mlx-lm": ("https://github.com/ml-explore/mlx-lm", "main"),
        "mlx-vlm": ("https://github.com/Blaizzy/mlx-vlm", "main"),
        "vllm": ("https://github.com/vllm-project/vllm", "main"),
        "whisper.cpp": ("https://github.com/ggml-org/whisper.cpp", "master"),
        "streaming-asr": ("https://github.com/huggingface/transformers", "bundled"),
        "stable-diffusion.cpp": ("https://github.com/leejet/stable-diffusion.cpp", ""),
        "personaplex": ("https://github.com/NVIDIA/personaplex", "main"),
        "personaplex-mlx": ("https://github.com/mu-hashmi/personaplex-mlx", "main"),
        "whisperkit": ("https://github.com/argmaxinc/argmax-oss-swift", "main")
    ]

    static let platforms: [String: [String]] = [
        "mlx-lm": ["macos-arm64"], "mlx-vlm": ["macos-arm64"],
        "vllm": ["linux-x64", "linux-arm64", "macos-arm64"],
        "streaming-asr": ["macos-arm64", "macos-x64", "linux-x64", "linux-arm64"],
        "personaplex": ["linux-x64"], "personaplex-mlx": ["macos-arm64"],
        "whisperkit": ["macos-arm64"]
    ]

    public static func label(_ engine: String) -> String {
        switch engine {
        case "vllm": "Language · vLLM (experimental)"
        case "personaplex-mlx": "Voice · PersonaPlex MLX"
        case "whisperkit": "ASR · WhisperKit"
        default: DiscoverEngine(rawValue: engine)?.label ?? engine
        }
    }

    public init(engine: String, target: String = "auto", jobs: Int = 4) {
        self.engine = engine
        let source = Self.defaults[engine] ?? ("", "")
        repository = source.repository
        revision = source.revision
        self.target = target
        self.jobs = jobs
        name = ""
    }

    /// Whether this engine builds on the host's platform, e.g. `macos-arm64`.
    public static func supports(_ engine: String, platform: String) -> Bool {
        platforms[engine]?.contains(platform) ?? true
    }

    /// Sources other than the engine's upstream repository are someone else's native code.
    public var isUpstream: Bool {
        Self.normalized(repository) == Self.normalized(Self.defaults[engine]?.repository ?? "")
    }

    public var untrustedWarning: String? {
        isUpstream ? nil :
            "\(repository.isEmpty ? "This source" : repository) is not \(engine)'s official repository. Building it compiles and runs its native code on this host with your account's access. Only build sources you trust."
    }

    public var body: JSONValue {
        var fields: [String: JSONValue] = [
            "engine": .string(engine), "repository": .string(repository.trimmingCharacters(in: .whitespaces)),
            "revision": .string(revision.trimmingCharacters(in: .whitespaces)), "target": .string(target),
            "jobs": .number(Double(jobs))
        ]
        let trimmed = name.trimmingCharacters(in: .whitespaces)
        if !trimmed.isEmpty { fields["name"] = .string(trimmed) }
        return .object(fields)
    }

    static func normalized(_ repository: String) -> String {
        var value = repository.trimmingCharacters(in: .whitespaces).lowercased()
        while value.hasSuffix("/") { value.removeLast() }
        if value.hasSuffix(".git") { value.removeLast(4) }
        return value
    }
}

// MARK: - Settings

/// Per-model profile fields, grouped the way the Electron settings modal shows them.
public struct ModelSettingField: Identifiable, Sendable, Equatable {
    public enum Kind: Sendable, Equatable { case integer, decimal, toggle, text, longText, choice([String]) }
    public let key: String
    public let label: String
    public let kind: Kind
    public let help: String?
    public var id: String { key }

    public init(_ key: String, _ label: String, _ kind: Kind, _ help: String? = nil) {
        self.key = key; self.label = label; self.kind = kind; self.help = help
    }

    public static func groups(for kind: ModelKind) -> [(title: String, fields: [ModelSettingField])] {
        switch kind {
        case .embeddings: return []
        case .text: return [
            ("Prompt", [
                .init("system_prompt", "System prompt", .longText),
                .init("chat_template", "Chat template", .longText, "Leave empty to use the template bundled in the GGUF.")
            ]),
            ("Sampling", [
                .init("temperature", "Temperature", .decimal), .init("top_p", "Top P", .decimal),
                .init("top_k", "Top K", .integer), .init("min_p", "Min P", .decimal),
                .init("typical_p", "Typical P", .decimal), .init("repeat_penalty", "Repeat penalty", .decimal),
                .init("repeat_last_n", "Repeat window", .integer), .init("presence_penalty", "Presence penalty", .decimal),
                .init("frequency_penalty", "Frequency penalty", .decimal), .init("seed", "Seed", .integer),
                .init("max_tokens", "Max tokens", .integer)
            ]),
            ("Reasoning", [
                .init("enable_reasoning", "Reasoning", .toggle),
                .init("reasoning_budget_tokens", "Reasoning budget", .integer)
            ]),
            ("Context and memory", [
                .init("context_size", "Context size", .integer), .init("batch_size", "Batch size", .integer),
                .init("ubatch_size", "Micro-batch size", .integer), .init("threads", "Threads", .integer),
                .init("gpu_layers", "GPU layers", .integer, "0 runs on the CPU."),
                .init("flash_attention", "Flash attention", .toggle),
                .init("kv_cache_type_k", "K cache type", .choice(["f16", "q8_0", "q4_0", "f32", "bf16"])),
                .init("kv_cache_type_v", "V cache type", .choice(["f16", "q8_0", "q4_0", "f32", "bf16"])),
                .init("mlock", "Lock in memory", .toggle), .init("no_mmap", "Disable mmap", .toggle),
                .init("n_cpu_moe", "MoE layers on CPU", .integer), .init("cache_reuse", "Cache reuse", .integer)
            ]),
            ("Speculative decoding", [
                .init("mtp", "Multi-token prediction", .toggle),
                .init("mtp_draft_tokens", "MTP draft tokens", .integer),
                .init("speculative_draft_model", "Draft model", .text),
                .init("speculative_draft_type", "Draft type", .choice(["draft-simple", "draft-dflash", "draft-dspark"]))
            ]),
            ("RoPE", [
                .init("rope_scaling", "RoPE scaling", .choice(["none", "linear", "yarn"])),
                .init("rope_freq_base", "Frequency base", .decimal), .init("rope_freq_scale", "Frequency scale", .decimal),
                .init("yarn_orig_ctx", "YaRN original context", .integer)
            ]),
            ("Capabilities", [
                .init("capability_vision", "Vision", .toggle), .init("capability_reasoning", "Reasoning", .toggle),
                .init("capability_tools", "Tools", .toggle), .init("capability_computer_use", "Computer use", .toggle)
            ])
        ]
        case .image, .video:
            var generation: [ModelSettingField] = [
                .init("width", "Width", .integer), .init("height", "Height", .integer), .init("steps", "Steps", .integer),
                .init("cfg_scale", "CFG scale", .decimal), .init("guidance", "Guidance", .decimal),
                .init("sampling_method", "Sampler", .text), .init("schedule", "Schedule", .text),
                .init("seed", "Seed", .integer), .init("negative_prompt", "Negative prompt", .longText)
            ]
            if kind == .video {
                generation += [.init("video_frames", "Frames", .integer), .init("fps", "FPS", .integer),
                               .init("flow_shift", "Flow shift", .decimal)]
            }
            return [("Generation", generation), ("Memory", [
                .init("threads", "Threads", .integer), .init("vae_tiling", "VAE tiling", .toggle),
                .init("vae_on_cpu", "VAE on CPU", .toggle), .init("clip_on_cpu", "CLIP on CPU", .toggle),
                .init("diffusion_fa", "Flash attention", .toggle), .init("offload_to_cpu", "Offload to CPU", .toggle)
            ])]
        case .transcription: return [("Transcription", [
            .init("language", "Language", .text), .init("translate", "Translate to English", .toggle),
            .init("beam_size", "Beam size", .integer), .init("best_of", "Best of", .integer),
            .init("temperature", "Temperature", .decimal), .init("threads", "Threads", .integer),
            .init("flash_attention", "Flash attention", .toggle), .init("initial_prompt", "Initial prompt", .longText)
        ])]
        case .voice: return [("Voice", [
            .init("persona_text", "Persona", .longText), .init("voice_id", "Voice", .text),
            .init("voice_prompt_path", "Voice prompt file", .text), .init("quantization", "Quantization bits", .integer)
        ])]
        }
    }
}

public struct ModelSettings: Decodable, Sendable {
    public let models: [String: JSONValue]
    public let kinds: [String: ModelKind]?
}

public struct Adapter: Decodable, Identifiable, Sendable, Equatable {
    public let id: String
    public let kind: String
    public let name: String
    public let path: String
    public let size_bytes: Int64?
    public let engines: [String]
    public let external: Bool
    public let source_repo: String?
}

// MARK: - Connections and access

public struct RemoteConnection: Decodable, Identifiable, Sendable, Equatable {
    public let id: String
    public let label: String
    public let base_url: String
    public let enabled: Bool
    public let has_api_key: Bool
    public let llama_cpp_compatible: Bool
}

public struct RemoteConnectionTest: Decodable, Sendable {
    public let reachable: Bool
    public let models: [String]
    public let error: String?
}

public struct HostUser: Decodable, Identifiable, Sendable, Equatable {
    public let id: String
    public let name: String
    public let role: String
    public let agent_allowed: Bool
    public let remote_computer_use: Bool?
    public let created_at: String?
    public let device_count: Int?
    public var isAdmin: Bool { role == "admin" }
}

public struct HostUsers: Decodable, Sendable {
    public let data: [HostUser]
    public let agent_access_warning: String?
}

public struct APIClient: Decodable, Identifiable, Sendable, Equatable {
    public let id: String
    public let name: String
    public let user_id: String?
    public let scopes: [String]
    public let created_at: String?
    public let last_used_at: String?
    public let revoked_at: String?
}

public struct MCPServer: Decodable, Identifiable, Sendable, Equatable {
    public struct Tool: Decodable, Sendable, Equatable { public let name: String; public let description: String? }
    public let id: String
    public let name: String
    public let command: String
    public let args: [String]
    public let enabled: Bool
    public let tools: [Tool]
}

// MARK: - Knowledge

public struct KnowledgeArchive: Decodable, Identifiable, Sendable, Equatable {
    public struct Installed: Decodable, Sendable, Equatable {
        public let indexed: Bool?
    }
    public let id: String
    public let title: String
    public let summary: String
    public let language_name: String
    public let category: String?
    public let family_label: String?
    public let variant_label: String?
    public let article_count: Int
    public let size_bytes: Int64
    public let snapshot: String
    public let installed: Installed?
}

public struct WikipediaLibrary: Decodable, Sendable {
    public let archives: [KnowledgeArchive]
    public let catalog_error: String?
}

public struct KiwixLibrary: Decodable, Sendable {
    public struct Category: Decodable, Sendable, Identifiable { public let key: String; public let label: String; public var id: String { key } }
    public let categories: [Category]
    public let sources: [KnowledgeArchive]
    public let catalog_error: String?
}

public struct KnowledgePack: Decodable, Identifiable, Sendable, Equatable {
    public struct Installed: Decodable, Sendable, Equatable { public let version: String; public let bytes: Int64 }
    public let id: String
    public let title: String
    public let summary: String
    public let category: String
    public let language: String
    public let license: String
    public let documents: Int
    public let download_bytes: Int64
    public let size_bytes: Int64
    public let installed: Installed?
}

public struct KnowledgePackLibrary: Decodable, Sendable {
    public let enabled: Bool
    public let registry_url: String?
    public let registry_source: String
    public let download_hosts: [String]
    public let packs: [KnowledgePack]
    public let imports: [KnowledgePack]
    public let registry_error: String?
}

// MARK: - Client

extension BrazierClient {
    // Remote access
    public func remoteAccess() async throws -> RemoteAccessStatus { try await request("/api/v1/daemon/remote-access") }

    /// Opens (or closes) the daemon's HTTPS listener for paired devices. The daemon keeps the
    /// port devices already pair on; `port` only picks the first one.
    public func setRemoteAccess(_ enabled: Bool, port: Int? = nil) async throws -> RemoteAccessStatus {
        var body: [String: JSONValue] = ["enabled": .bool(enabled)]
        if let port { body["port"] = .number(Double(port)) }
        return try await request("/api/v1/daemon/remote-access", method: "PUT", body: .object(body))
    }

    public func renameHost(_ name: String?) async throws {
        try await data("/api/v1/daemon/name", method: "PUT", body: .object(["name": name.map(JSONValue.string) ?? .null]))
    }

    // Library
    public func libraryModels() async throws -> [LocalModel] {
        let response: DataList<LocalModel> = try await request("/v1/models")
        return response.data
    }

    public func deleteModel(_ id: String) async throws {
        try await data("/api/v1/models", method: "DELETE", body: .object(["model_id": .string(id)]))
    }

    public func attachProjector(to model: String, from path: String) async throws {
        try await data("/api/v1/models/projector/attach", method: "POST",
                       body: .object(["model_id": .string(model), "source_path": .string(path)]))
    }

    public func deleteProjector(of model: String, filename: String?) async throws {
        try await data("/api/v1/models/projector", method: "DELETE",
                       body: .object(["model_id": .string(model), "filename": filename.map(JSONValue.string) ?? .null]))
    }

    // Hugging Face
    public func searchHub(_ query: String, engine: DiscoverEngine) async throws -> [HubModel] {
        var components = URLComponents()
        components.queryItems = [.init(name: "q", value: query), .init(name: "engine", value: engine.rawValue),
                                 .init(name: "limit", value: "40")]
        let response: DataList<HubModel> = try await request("/api/v1/huggingface/models?\(components.percentEncodedQuery ?? "")")
        return response.data
    }

    public func hubFiles(_ repo: String, engine: DiscoverEngine) async throws -> HubFiles {
        try await request("/api/v1/huggingface/models/\(try Self.repoPath(repo))/files\(engine == .whisper ? "?engine=whisper.cpp" : "")")
    }

    public func hubTrust(_ repo: String) async throws -> ModelTrust {
        try await request("/api/v1/huggingface/models/\(try Self.repoPath(repo))/trust")
    }

    public func hubDescription(_ repo: String) async throws -> String {
        struct Description: Decodable { let description: String? }
        let response: Description = try await request("/api/v1/huggingface/models/\(try Self.repoPath(repo))/description")
        return response.description ?? ""
    }

    public func huggingFaceTokenSource() async throws -> String {
        struct Token: Decodable { let source: String }
        let response: Token = try await request("/api/v1/huggingface/token")
        return response.source
    }

    public func clearHuggingFaceToken() async throws {
        try await data("/api/v1/huggingface/token", method: "DELETE")
    }

    public func accessRequests() async throws -> [HuggingFaceAccessRequest] {
        let response: DataList<HuggingFaceAccessRequest> = try await request("/api/v1/huggingface/access")
        return response.data
    }

    public func requestAccess(_ repo: String) async throws {
        try await data("/api/v1/huggingface/access", method: "POST", body: .object(["repo_id": .string(repo)]))
    }

    /// Queues a download the way Discover would for this kind of model.
    public func queue(_ repo: String, file: String?, engine: DiscoverEngine) async throws {
        if let kind = engine.snapshotKind {
            try await data("/api/v1/models/download/queue/snapshot/\(kind)", method: "POST",
                           body: .object(["repo_id": .string(repo), "engine": .string(engine.rawValue)]))
            return
        }
        guard let file else { throw BrazierError.response("Choose a file to download.") }
        if engine == .diffusion {
            // sd.cpp checkpoints install as bundles so the VAE and text encoders come along.
            let proposal: JSONValue = try await request("/api/v1/models/sdcpp/assemble", method: "POST",
                                                        body: .object(["repo_id": .string(repo), "path": .string(file)]))
            guard let bundle = proposal["bundle"] else { throw BrazierError.response("The daemon could not assemble \(file).") }
            try await data("/api/v1/models/sdcpp/install/queue", method: "POST", body: .object(["bundle": bundle]))
            return
        }
        try await data("/api/v1/models/download/queue", method: "POST", body: .object([
            "repo_id": .string(repo), "filename": .string(file), "revision": .string("main"),
            "engine": .string(engine == .whisper ? "whisper.cpp" : "llama.cpp")
        ]))
    }

    static func repoPath(_ repo: String) throws -> String {
        let parts = repo.split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 2, parts.allSatisfy({ !$0.isEmpty }),
              let owner = String(parts[0]).addingPercentEncoding(withAllowedCharacters: .urlPathAllowed),
              let name = String(parts[1]).addingPercentEncoding(withAllowedCharacters: .urlPathAllowed)
        else { throw BrazierError.response("Repository id must be owner/name.") }
        return "\(owner)/\(name)"
    }

    // Engines and runtimes
    public func runtimes(includeSystem: Bool = true) async throws -> RuntimeList {
        try await request("/api/v1/runtimes\(includeSystem ? "?include_system=true" : "")")
    }

    public func activateRuntime(_ id: String) async throws {
        try await data("/api/v1/runtimes/activate", method: "POST", body: .object(["id": .string(id)]))
    }

    public func deactivateRuntime(_ id: String) async throws {
        try await data("/api/v1/runtimes/deactivate", method: "POST", body: .object(["id": .string(id)]))
    }

    public func deleteRuntime(_ id: String) async throws {
        try await data("/api/v1/runtimes", method: "DELETE", body: .object(["id": .string(id)]))
    }

    public func managedStatus(_ engine: ManagedEngine, force: Bool = false) async throws -> ManagedEngineStatus {
        try await request("/api/v1/engines/\(engine.rawValue)/managed-status\(force ? "?force=1" : "")")
    }

    /// Downloads (or updates) a prebuilt engine release.
    public func ensure(_ engine: ManagedEngine, target: String?, force: Bool = false) -> AsyncThrowingStream<ProgressEvent, Error> {
        var body: [String: JSONValue] = [:]
        if let target { body["target"] = .string(target) }
        if force { body["force"] = .bool(true) }
        return progress("/api/v1/engines/\(engine.rawValue)/ensure?stream=true", body: .object(body))
    }

    public func build(_ plan: BuildPlan) -> AsyncThrowingStream<ProgressEvent, Error> {
        progress("/api/v1/runtimes/build?stream=true", body: plan.body)
    }

    public func cancelBuild(_ id: String) async throws {
        try await data("/api/v1/runtimes/build/cancel", method: "POST", body: .object(["build_id": .string(id)]))
    }

    public func capabilities() async throws -> JSONValue { try await request("/api/v1/capabilities") }

    // Settings
    public func runtimeSettings() async throws -> JSONValue { try await request("/api/v1/runtime/settings") }

    /// Applies `patch` on top of the daemon's current settings. The endpoint
    /// replaces the whole document, so omitted fields would reset to defaults.
    @discardableResult
    public func saveRuntimeSettings(_ patch: JSONValue) async throws -> JSONValue {
        let current: JSONValue = try await request("/api/v1/runtime/settings")
        let merged = current.fields.merging(patch.fields) { _, new in new }
        return try await request("/api/v1/runtime/settings", method: "PUT", body: .object(merged))
    }

    public func modelSettings() async throws -> ModelSettings { try await request("/api/v1/models/settings") }

    public func saveModelProfile(_ model: String, profile: JSONValue) async throws {
        try await data("/api/v1/models/settings", method: "PUT",
                       body: .object(["model_id": .string(model), "profile": profile]))
    }

    public func resetModelProfile(_ model: String) async throws {
        try await data("/api/v1/models/settings/reset", method: "POST", body: .object(["model_id": .string(model)]))
    }

    public func modelBindings() async throws -> [String: String] {
        struct Bindings: Decodable { let bindings: [String: String]? }
        let response: Bindings = try await request("/api/v1/models/bindings")
        return response.bindings ?? [:]
    }

    public func bind(_ model: String, runtime: String?) async throws {
        try await data("/api/v1/models/bindings", method: "PUT",
                       body: .object(["model_id": .string(model), "runtime_id": runtime.map(JSONValue.string) ?? .null]))
    }

    public func adapters() async throws -> [Adapter] {
        let response: DataList<Adapter> = try await request("/api/v1/adapters")
        return response.data
    }

    public func registerAdapter(kind: String, path: String, name: String?) async throws {
        var body: [String: JSONValue] = ["kind": .string(kind), "path": .string(path)]
        if let name, !name.isEmpty { body["name"] = .string(name) }
        try await data("/api/v1/adapters/register", method: "POST", body: .object(body))
    }

    public func removeAdapter(_ adapter: Adapter) async throws {
        try await data("/api/v1/adapters/\(adapter.external ? "forget" : "delete")", method: "POST",
                       body: .object(["id": .string(adapter.id)]))
    }

    // Remote OpenAI-compatible servers
    public func remoteConnections() async throws -> [RemoteConnection] {
        let response: DataList<RemoteConnection> = try await request("/api/v1/remote/connections")
        return response.data
    }

    /// `apiKey` nil keeps the stored key; an empty string clears it.
    public func saveRemoteConnection(id: String, label: String, baseURL: String, apiKey: String?,
                                     enabled: Bool, llamaCompatible: Bool) async throws {
        var body: [String: JSONValue] = [
            "id": .string(id), "label": .string(label), "base_url": .string(baseURL),
            "enabled": .bool(enabled), "llama_cpp_compatible": .bool(llamaCompatible)
        ]
        if let apiKey { body["api_key"] = .string(apiKey) }
        try await data("/api/v1/remote/connections", method: "PUT", body: .object(body))
    }

    public func deleteRemoteConnection(_ id: String) async throws {
        try await data("/api/v1/remote/connections/\(Self.segment(id))", method: "DELETE")
    }

    public func testRemoteConnection(_ id: String) async throws -> RemoteConnectionTest {
        try await request("/api/v1/remote/connections/\(Self.segment(id))/test", method: "POST")
    }

    // Users and devices
    public func users() async throws -> HostUsers { try await request("/api/v1/auth/users") }

    public func createUser(_ name: String) async throws -> HostUser {
        try await request("/api/v1/auth/users", method: "POST", body: .object(["name": .string(name)]))
    }

    public func updateUser(_ id: String, name: String? = nil, agentAllowed: Bool? = nil,
                           remoteComputerUse: Bool? = nil) async throws {
        var body: [String: JSONValue] = [:]
        if let name { body["name"] = .string(name) }
        if let agentAllowed { body["agent_allowed"] = .bool(agentAllowed) }
        if let remoteComputerUse { body["remote_computer_use"] = .bool(remoteComputerUse) }
        try await data("/api/v1/auth/users/\(Self.segment(id))", method: "PATCH", body: .object(body))
    }

    public func deleteUser(_ id: String) async throws {
        try await data("/api/v1/auth/users/\(Self.segment(id))", method: "DELETE")
    }

    public func apiClients() async throws -> [APIClient] {
        let response: DataList<APIClient> = try await request("/api/v1/auth/clients")
        return response.data
    }

    public func revokeClient(_ id: String) async throws {
        try await data("/api/v1/auth/clients/\(Self.segment(id))", method: "DELETE")
    }

    // MCP
    public func mcpServers() async throws -> [MCPServer] {
        let response: DataList<MCPServer> = try await request("/api/v1/mcp/servers")
        return response.data
    }

    public func saveMCPServer(id: String, name: String, command: String, args: [String], enabled: Bool,
                              replacing existing: String?) async throws {
        let body: JSONValue = .object([
            "id": .string(id), "name": .string(name), "command": .string(command),
            "args": .array(args.map(JSONValue.string)), "enabled": .bool(enabled)
        ])
        if let existing {
            try await data("/api/v1/mcp/servers/\(Self.segment(existing))", method: "PUT", body: body)
        } else {
            try await data("/api/v1/mcp/servers", method: "POST", body: body)
        }
    }

    public func deleteMCPServer(_ id: String) async throws {
        try await data("/api/v1/mcp/servers/\(Self.segment(id))", method: "DELETE")
    }

    public func refreshMCPServer(_ id: String) async throws {
        try await data("/api/v1/mcp/servers/\(Self.segment(id))/refresh", method: "POST")
    }

    // Knowledge
    public func wikipedia(refresh: Bool = false) async throws -> WikipediaLibrary {
        try await request("/api/v1/knowledge/wikipedia\(refresh ? "?refresh=true" : "")")
    }

    public func kiwix(refresh: Bool = false) async throws -> KiwixLibrary {
        try await request("/api/v1/knowledge/kiwix\(refresh ? "?refresh=true" : "")")
    }

    public func knowledgePacks(refresh: Bool = false) async throws -> KnowledgePackLibrary {
        try await request("/api/v1/knowledge/packs\(refresh ? "?refresh=true" : "")")
    }

    public enum KnowledgeSource: String, Sendable { case wikipedia, kiwix, packs }

    public func installKnowledge(_ source: KnowledgeSource, id: String) async throws {
        try await data("/api/v1/knowledge/\(source.rawValue)/install", method: "POST", body: .object(["id": .string(id)]))
    }

    public func removeKnowledge(_ source: KnowledgeSource, id: String) async throws {
        try await data("/api/v1/knowledge/\(source.rawValue)/\(Self.segment(id))", method: "DELETE")
    }

    public func saveKnowledgeRegistry(url: String, downloadHosts: [String]) async throws {
        let trimmed = url.trimmingCharacters(in: .whitespaces)
        try await data("/api/v1/knowledge/registry", method: "PUT", body: .object([
            "url": trimmed.isEmpty ? .null : .string(trimmed), "download_hosts": .array(downloadHosts.map(JSONValue.string))
        ]))
    }

    public func importKnowledge(name: String, path: String, license: String?) async throws {
        var body: [String: JSONValue] = ["name": .string(name), "path": .string(path)]
        if let license, !license.isEmpty { body["license"] = .string(license) }
        try await data("/api/v1/knowledge/imports", method: "POST", body: .object(body))
    }

    // Onboarding
    public func welcomeCompleted() async throws -> Bool {
        struct Welcome: Decodable { let completed: Bool }
        let response: Welcome = try await request("/api/v1/preferences/welcome")
        return response.completed
    }

    public func completeWelcome() async throws {
        try await data("/api/v1/preferences/welcome", method: "PUT", body: .object(["completed": .bool(true)]))
    }

    static func segment(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .alphanumerics.union(.init(charactersIn: "-._~"))) ?? value
    }
}
