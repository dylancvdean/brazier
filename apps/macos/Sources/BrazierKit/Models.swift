import Foundation

public enum JSONValue: Codable, Equatable, Sendable {
    case object([String: JSONValue]), array([JSONValue]), string(String), number(Double), bool(Bool), null

    public init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() { self = .null }
        else if let decoded = try? value.decode(Bool.self) { self = .bool(decoded) }
        else if let decoded = try? value.decode(Double.self) { self = .number(decoded) }
        else if let decoded = try? value.decode(String.self) { self = .string(decoded) }
        else if let decoded = try? value.decode([Self].self) { self = .array(decoded) }
        else { self = .object(try value.decode([String: Self].self)) }
    }

    public func encode(to encoder: Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .object(let items): try value.encode(items)
        case .array(let items): try value.encode(items)
        case .string(let text): try value.encode(text)
        case .number(let number): try value.encode(number)
        case .bool(let flag): try value.encode(flag)
        case .null: try value.encodeNil()
        }
    }

    public var text: String {
        switch self {
        case .string(let text): return text
        case .array(let parts): return parts.compactMap { $0["text"]?.string }.joined(separator: "\n")
        default: return ""
        }
    }

    public var string: String? { if case .string(let text) = self { return text }; return nil }
    public var elements: [Self] { if case .array(let items) = self { return items }; return [] }
    public subscript(key: String) -> Self? {
        guard case .object(let values) = self else { return nil }
        return values[key]
    }
}

public struct Conversation: Codable, Identifiable, Sendable {
    public let id: String
    public let title: String
    public let updated_at: String
    public let agent_session_id: String?
    public let summary: String?
}

public struct Message: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let parent_id: String?
    public let role: String
    public let content: JSONValue
    public let model: String?
    public let metadata: [String: JSONValue]?
    public let tool_calls: [JSONValue]?
    public let tool_call_id: String?
    public let status: String?
    public let source: String?
    public let correlation_id: String?

    public init(id: String = UUID().uuidString, parent: String?, role: String, content: JSONValue,
                model: String? = nil, reasoning: String? = nil,
                source: String? = nil, correlationID: String? = nil, status: String? = nil) {
        self.id = id
        parent_id = parent
        self.role = role
        self.content = content
        self.model = model
        metadata = reasoning.map { ["reasoning_content": .string($0)] }
        tool_calls = nil
        tool_call_id = nil
        self.status = status
        self.source = source
        correlation_id = correlationID
    }

    public var reasoning: String? { metadata?["reasoning_content"]?.string }
    public var attachments: [JSONValue] { content.elements.compactMap { $0["brazier_blob"] } }

    var completionMessage: JSONValue {
        var result: [String: JSONValue] = ["role": .string(role), "content": content]
        if let tool_calls { result["tool_calls"] = .array(tool_calls) }
        if let tool_call_id { result["tool_call_id"] = .string(tool_call_id) }
        if let reasoning { result["reasoning_content"] = .string(reasoning) }
        return .object(result)
    }
}

public struct MessageGraph: Sendable {
    public let messages: [Message]
    private let byID: [String: Message]
    private let children: [String: [Message]]

    public init(_ messages: [Message]) {
        self.messages = messages
        byID = Dictionary(messages.map { ($0.id, $0) }, uniquingKeysWith: { _, newer in newer })
        children = Dictionary(grouping: messages.filter { $0.parent_id != nil && $0.status != "superseded" }) {
            $0.parent_id ?? ""
        }
    }

    public func path(to id: String?) -> [Message] {
        var leaf = id
        var seen = Set<String>()
        var path: [Message] = []
        while let current = leaf, seen.insert(current).inserted, let message = byID[current] {
            path.append(message)
            leaf = message.parent_id
        }
        return path.reversed()
    }

    public func siblings(of message: Message) -> [Message] {
        if let parent = message.parent_id { return children[parent] ?? [] }
        return messages.filter {
            $0.parent_id == nil && $0.role == message.role && $0.status != "superseded"
        }
    }

    public func turnRoot(of message: Message) -> Message {
        guard message.role != "user" else { return message }
        var current = message
        var visited: Set<String> = [message.id]
        while let id = current.parent_id, let parent = byID[id], visited.insert(id).inserted {
            if parent.role == "user", !isHostMediaContext(parent) { break }
            current = parent
        }
        return current
    }

    public func isHostMediaContext(_ message: Message) -> Bool {
        guard message.role == "user", let previous = message.parent_id, byID[previous]?.role == "tool",
              message.content.elements.contains(where: { $0["type"] == .string("brazier_blob") }),
              let first = message.content.elements.first, first["type"] == .string("text"),
              let raw = first["text"]?.string else { return false }
        let marker = "[Automatic note from Brazier, not written by the user] "
        let notice = raw.hasPrefix(marker) ? String(raw.dropFirst(marker.count)) : raw
        return ["The requested media was generated", "The requested document pages were rendered",
                "Screenshot after the computer action"].contains { notice.hasPrefix($0) }
    }

    public func prompt(for message: Message) -> Message? {
        guard let id = turnRoot(of: message).parent_id, let parent = byID[id], parent.role == "user" else { return nil }
        return parent
    }

    public func latestDescendant(of id: String) -> String {
        var current = id
        var visited: Set<String> = [id]
        while let next = children[current]?.last, visited.insert(next.id).inserted { current = next.id }
        return current
    }
}

public struct Model: Codable, Identifiable, Sendable {
    public let operations: [String]?
    public let id: String
    public let engine: String?
    public let capabilities: Capabilities?
    public let conditioning: String?

    public struct Capabilities: Codable, Sendable {
        public let output_modalities: [String]
        public let input_modalities: [String]?
        public let tools: Bool?
        public let reasoning: Bool?
        public let reasoning_modes: [String]?
        public let max_context_length: Int?
        public let audio_input: String?
        public let computer_use: Bool?

        /// Whether the model can switch thinking on and off.
        public var canReason: Bool { reasoning == true || reasoning_modes?.isEmpty == false }

        public var capabilityBadges: [String] {
            var badges: [String] = []
            if input_modalities?.contains("image") == true { badges.append("vision") }
            if tools == true { badges.append("tools") }
            if canReason { badges.append("reasoning") }
            if audio_input != nil || input_modalities?.contains("audio") == true { badges.append("audio") }
            if computer_use == true { badges.append("computer use") }
            return badges
        }
    }
}

public struct DownloadJob: Codable, Identifiable, Sendable {
    public let id: String
    public let label: String?
    public let repo_id: String
    public let filename: String
    public let status: String
    public let kind: String?
    public let bytes_downloaded: Int64?
    public let total_bytes: Int64?
    public let error: String?

    public var completedChatModelID: String? {
        guard status == "completed" else { return nil }
        switch kind {
        case "gguf", nil:
            guard filename.lowercased().hasSuffix(".gguf") else { return nil }
            return "gguf:\(repo_id)/\(filename)"
        case "mlx": return "mlx:\(repo_id)"
        default: return nil
        }
    }

    public var progress: Double? {
        guard let total_bytes, total_bytes > 0, let bytes_downloaded else { return nil }
        return max(0, min(1, Double(bytes_downloaded) / Double(total_bytes)))
    }
}

public struct Blob: Codable, Identifiable, Sendable {
    public let sha256: String
    public let mime_type: String
    public let original_name: String?
    public let created: Bool?
    public var id: String { sha256 }
    public var name: String { original_name ?? sha256 }
    public var part: JSONValue {
        .object(["type": .string("brazier_blob"), "brazier_blob": .object([
            "sha256": .string(sha256), "mime_type": .string(mime_type), "name": .string(name)
        ])])
    }
}

public struct RecommendationSetup: Decodable, Identifiable, Sendable {
    public struct Step: Decodable, Sendable {
        public let label: String
        public let status: String
        public let job_id: String?
    }
    public let id: String
    public let recommendation_id: String
    public let categories: [String]
    public let status: String
    public let steps: [Step]
    public let error: String?
    public var active: Bool { ["pending", "running", "paused"].contains(status) }
}

public struct DaemonInfo: Decodable, Sendable {
    public struct User: Decodable, Sendable {
        public let id: String
    }
    public struct Identity: Decodable, Sendable {
        public let instance_id: String
        public let display_name: String
    }
    public struct APIVersion: Decodable, Sendable {
        public let major: Int
        public let minor: Int
    }
    public let product: String
    public let version: String
    public let boot_id: String?
    public let management_api: APIVersion
    public let daemon: Identity
    public let user: User?
}
