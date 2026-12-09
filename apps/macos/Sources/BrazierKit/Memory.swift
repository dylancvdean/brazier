import Foundation

/// A fact the host remembers between conversations.
public struct Memory: Decodable, Identifiable, Sendable, Equatable {
    public let id: String
    public var text: String
    public var kind: String?
    public var pinned: Bool
    public var tags: [String]
    public let created_at: String?
    public let updated_at: String?

    public init(id: String, text: String, kind: String? = nil, pinned: Bool = false, tags: [String] = [],
                created_at: String? = nil, updated_at: String? = nil) {
        self.id = id; self.text = text; self.kind = kind; self.pinned = pinned; self.tags = tags
        self.created_at = created_at; self.updated_at = updated_at
    }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        text = try values.decode(String.self, forKey: .text)
        kind = try values.decodeIfPresent(String.self, forKey: .kind)
        pinned = try values.decodeIfPresent(Bool.self, forKey: .pinned) ?? false
        tags = try values.decodeIfPresent([String].self, forKey: .tags) ?? []
        created_at = try values.decodeIfPresent(String.self, forKey: .created_at)
        updated_at = try values.decodeIfPresent(String.self, forKey: .updated_at)
    }

    private enum CodingKeys: String, CodingKey { case id, text, kind, pinned, tags, created_at, updated_at }
}

/// How much memory a chat turn recalls and how the host consolidates it.
public struct MemoryPreference: Codable, Sendable, Equatable {
    public var enabled: Bool
    public var recall_count: Int
    public var recall_chars: Int
    public var dreaming: String
    public var dream_interval_days: Int
    public var last_dream_at: Double?
    public var dream_prompt: String?

    public init(enabled: Bool = true, recall_count: Int = 8, recall_chars: Int = 2000, dreaming: String = "off",
                dream_interval_days: Int = 7, last_dream_at: Double? = nil, dream_prompt: String? = nil) {
        self.enabled = enabled; self.recall_count = recall_count; self.recall_chars = recall_chars
        self.dreaming = dreaming; self.dream_interval_days = dream_interval_days
        self.last_dream_at = last_dream_at; self.dream_prompt = dream_prompt
    }
}

/// A tool the host can offer to a chat model, bundled or supplied by an MCP server.
public struct HostTool: Decodable, Identifiable, Sendable, Hashable {
    public let name: String
    public let title: String?
    public let description: String?
    public let network: Bool?
    public let source: String?
    public let server_name: String?
    public var id: String { name }

    public var displayTitle: String { title?.isEmpty == false ? title! : name }
    public var isMCP: Bool { source == "mcp" || name.hasPrefix("mcp/") }
    /// The group a tool is listed under in the composer.
    public var group: String {
        if source == "computer" { return "This Mac" }
        if isMCP { return "MCP · \(server_name ?? name.split(separator: "/").dropFirst().first.map(String.init) ?? "server")" }
        return "Built-in"
    }
}

extension BrazierClient {
    private struct Page<T: Decodable>: Decodable { let data: [T] }

    public func tools() async throws -> [HostTool] {
        try await (request("/api/v1/tools") as Page<HostTool>).data
    }

    public func memories(matching query: String = "") async throws -> [Memory] {
        var path = "/api/v1/memories"
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty, let encoded = trimmed.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) {
            path += "?q=\(encoded)"
        }
        return try await (request(path) as Page<Memory>).data
    }

    @discardableResult
    public func createMemory(_ text: String, pinned: Bool = false) async throws -> Memory {
        try await request("/api/v1/memories", method: "POST",
                          body: .object(["text": .string(text), "pinned": .bool(pinned)]))
    }

    @discardableResult
    public func updateMemory(_ id: String, text: String? = nil, pinned: Bool? = nil) async throws -> Memory {
        var patch: [String: JSONValue] = [:]
        if let text { patch["text"] = .string(text) }
        if let pinned { patch["pinned"] = .bool(pinned) }
        return try await request("/api/v1/memories/\(id)", method: "PATCH", body: .object(patch))
    }

    public func deleteMemory(_ id: String) async throws {
        try await data("/api/v1/memories/\(id)", method: "DELETE")
    }

    /// Paired users reach the same setting through the memory route; owners through preferences.
    private func memorySettingsPaths() -> [String] { ["/api/v1/preferences/memory", "/api/v1/memories/settings"] }

    public func memoryPreference() async throws -> MemoryPreference {
        var failure: Error?
        for path in memorySettingsPaths() {
            do { return try await request(path) } catch { failure = failure ?? error }
        }
        throw failure ?? BrazierError.response("Memory settings are unavailable.")
    }

    @discardableResult
    public func saveMemoryPreference(_ preference: MemoryPreference) async throws -> MemoryPreference {
        let body = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(preference))
        var failure: Error?
        for path in memorySettingsPaths() {
            do { return try await request(path, method: "PUT", body: body) } catch { failure = failure ?? error }
        }
        throw failure ?? BrazierError.response("Memory settings are unavailable.")
    }
}
