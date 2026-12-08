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

    public init(id: String = UUID().uuidString, parent: String?, role: String, content: JSONValue,
                model: String? = nil, reasoning: String? = nil) {
        self.id = id
        parent_id = parent
        self.role = role
        self.content = content
        self.model = model
        metadata = reasoning.map { ["reasoning_content": .string($0)] }
        tool_calls = nil
        tool_call_id = nil
        status = nil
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

    public init(_ messages: [Message]) {
        self.messages = messages
        byID = Dictionary(messages.map { ($0.id, $0) }, uniquingKeysWith: { _, newer in newer })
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
        messages.filter {
            $0.parent_id == message.parent_id && $0.role == message.role && $0.status != "superseded"
        }
    }

    public func latestDescendant(of id: String) -> String {
        messages.last { path(to: $0.id).contains { $0.id == id } && $0.status != "superseded" }?.id ?? id
    }
}

public struct Model: Codable, Identifiable, Sendable {
    public let id: String
    public let engine: String?
    public let capabilities: Capabilities?

    public struct Capabilities: Codable, Sendable {
        public let output_modalities: [String]
    }
}

public struct DownloadJob: Codable, Identifiable, Sendable {
    public let id: String
    public let label: String?
    public let repo_id: String
    public let filename: String
    public let status: String
    public let bytes_downloaded: Int64?
    public let total_bytes: Int64?
    public let error: String?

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

public struct DaemonInfo: Decodable, Sendable {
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
}
