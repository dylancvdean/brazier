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

/// How dreaming is scheduled. `ask` prompts before running inference.
public enum DreamingMode: String, CaseIterable, Codable, Sendable, Identifiable {
    case off, auto, ask

    public var id: Self { self }

    public var label: String {
        switch self {
        case .off: "Off"
        case .auto: "Auto"
        case .ask: "Ask"
        }
    }

    public var summary: String {
        switch self {
        case .off: "Never run dreaming."
        case .auto: "Run silently while idle after a conversation."
        case .ask: "Ask before running a dreaming pass."
        }
    }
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

    public var dreamingMode: DreamingMode {
        get { DreamingMode(rawValue: dreaming) ?? .off }
        set { dreaming = newValue.rawValue }
    }

    public init(enabled: Bool = true, recall_count: Int = 8, recall_chars: Int = 2000, dreaming: String = "off",
                dream_interval_days: Int = 7, last_dream_at: Double? = nil, dream_prompt: String? = nil) {
        self.enabled = enabled; self.recall_count = recall_count; self.recall_chars = recall_chars
        self.dreaming = dreaming; self.dream_interval_days = dream_interval_days
        self.last_dream_at = last_dream_at; self.dream_prompt = dream_prompt
    }
}

/// A validated consolidation proposal ready to apply against the memory store.
public struct DreamProposal: Equatable, Sendable {
    public struct NewMemory: Equatable, Sendable {
        public let text: String
        public let tags: [String]?
        public init(text: String, tags: [String]? = nil) { self.text = text; self.tags = tags }
    }

    public struct Update: Equatable, Sendable {
        public let id: String
        public let text: String
        public init(id: String, text: String) { self.id = id; self.text = text }
    }

    public let newMemories: [NewMemory]
    public let updates: [Update]
    public let deletes: [String]
}

/// Counts of changes applied by one dreaming pass.
public struct DreamResult: Equatable, Sendable {
    public let created: Int
    public let updated: Int
    public let deleted: Int

    public init(created: Int = 0, updated: Int = 0, deleted: Int = 0) {
        self.created = created; self.updated = updated; self.deleted = deleted
    }

    public var changed: Int { created + updated + deleted }

    public var summaryText: String {
        changed == 0
            ? "Dreaming found nothing to change."
            : "Dreaming done: \(created) added, \(updated) updated, \(deleted) removed."
    }
}

/// Pure helpers for chat memory recall and dreaming consolidation.
public enum MemoryDream {
    /// How long chat must sit idle after a reply before a scheduled dream runs.
    public static let idleDelaySeconds: TimeInterval = 120

    public static let defaultPrompt = """
    You are consolidating the user's long-term memory. Below are TODAY's date, the
    current saved memories with their created/updated dates, and recent conversation
    summaries and agent outcomes. Return a single JSON object with exactly three
    arrays:
    - "new_memories": objects with "text" (one specific, self-contained fact) and optional "tags" (short labels)
    - "updates": objects with "id" (from CURRENT MEMORIES) and "text" (rewritten fact)
    - "deletes": ids (from CURRENT MEMORIES) to remove

    Rules:
    - Keep the store small and high-signal. Merge overlapping memories into one,
      delete duplicates and facts contradicted by recent conversations or agent
      outcomes, and add durable facts not already covered.
    - Use TODAY and the [created]/[updated] dates on each memory to judge freshness:
      update memories that have been superseded, and drop memories that are clearly
      outdated or contradicted. Pinned memories are exempt from pruning.
    - When adding a time-sensitive memory, state when it applies using TODAY's date
      or the specific date from the input.
    - Do not invent facts that are not supported by the input.
    - Do not touch memories marked [pinned].
    - Every id in "updates" and "deletes" must appear in the CURRENT MEMORIES list.
    - If nothing needs to change, return {"new_memories": [], "updates": [], "deletes": []}.
    - Return ONLY the JSON object, with no surrounding text, thinking, or markdown.
    """

    /// Short day for a SQLite or ISO timestamp: `YYYY-MM-DD`, or `unknown`.
    public static func formatDay(_ value: String?) -> String {
        guard let raw = value?.trimmingCharacters(in: .whitespacesAndNewlines),
              raw.count >= 10 else { return "unknown" }
        let prefix = String(raw.prefix(10))
        guard prefix.range(of: #"^\d{4}-\d{2}-\d{2}$"#, options: .regularExpression) != nil else {
            return "unknown"
        }
        return prefix
    }

    /// Short UTC day for a Date: `YYYY-MM-DD`.
    public static func formatDay(_ date: Date) -> String {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0) ?? .gmt
        let parts = calendar.dateComponents([.year, .month, .day], from: date)
        guard let year = parts.year, let month = parts.month, let day = parts.day else { return "unknown" }
        return String(format: "%04d-%02d-%02d", year, month, day)
    }

    /// Render recalled memories into the system message a chat turn starts with.
    public static func buildContext(memories: [Memory], budgetChars: Int, now: Date = .now, canUpdate: Bool = true) -> String? {
        guard !memories.isEmpty, budgetChars > 0 else { return nil }
        let today = formatDay(now)
        var lines: [String] = []
        var used = 0
        for memory in memories {
            let line = "- \(memory.text) (updated \(formatDay(memory.updated_at)))"
            if used + line.count + 1 > budgetChars { break }
            lines.append(line)
            used += line.count + 1
        }
        guard !lines.isEmpty else { return nil }
        let guidance = canUpdate
            ? "Use them when they are relevant, and update them when the user corrects one."
            : "Use them when they are relevant."
        return ([
            "The user has a long-term memory of the following facts, drawn from past conversations (today is \(today)).",
            guidance
        ] + lines).joined(separator: "\n")
    }

    /// Build the user message fed to the dreaming pass.
    public static func renderInput(memories: [Memory], conversations: [Conversation], now: Date = .now) -> String {
        let today = formatDay(now)
        let memoryLines = memories.isEmpty ? "(none)" : memories.map { memory in
            "[id: \(memory.id)]\(memory.pinned ? " [pinned]" : "") [created: \(formatDay(memory.created_at))] [updated: \(formatDay(memory.updated_at))] \(memory.text)"
        }.joined(separator: "\n")
        let conversationLines = conversations.isEmpty ? "(none)" : conversations.map { conversation in
            let summary = conversation.summary?.trimmingCharacters(in: .whitespacesAndNewlines)
            return "- \(conversation.title) (\(formatDay(conversation.updated_at))): \(summary?.isEmpty == false ? summary! : "no summary")"
        }.joined(separator: "\n")
        return "TODAY: \(today)\n\nCURRENT MEMORIES:\n\(memoryLines)\n\nRECENT CONVERSATIONS:\n\(conversationLines)"
    }

    /// Remove `<think>...</think>`, `<thought>...</thought>`, `<|thought|>...</|thought|>`
    /// blocks, including any unclosed trailing think block.
    public static func stripThinking(_ raw: String) -> String {
        let patterns = [
            #"(?is)<think>.*?</think>"#,
            #"(?is)<thought>.*?</thought>"#,
            #"(?is)<\|thought\|>.*?(?:</\|thought\|>|<\|\s*/thought\|>)"#,
            #"(?is)<think>[\s\S]*$"#,
            #"(?is)<thought>[\s\S]*$"#,
            #"(?is)<\|thought\|>[\s\S]*$"#
        ]
        var cleaned = raw
        for pattern in patterns {
            cleaned = cleaned.replacingOccurrences(of: pattern, with: "", options: .regularExpression)
        }
        return cleaned
    }

    /// Pull the first balanced JSON object out of a model's reply.
    public static func extractProposal(from raw: String) -> JSONValue? {
        let cleaned = stripThinking(raw).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleaned.isEmpty else { return nil }
        if let start = cleaned.firstIndex(of: "{"),
           let end = cleaned.lastIndex(of: "}"),
           end > start {
            let slice = String(cleaned[start...end])
            if let decoded = try? JSONDecoder().decode(JSONValue.self, from: Data(slice.utf8)),
               case .object = decoded {
                return decoded
            }
        }
        for candidate in balancedJSONObjects(in: cleaned) {
            if let decoded = try? JSONDecoder().decode(JSONValue.self, from: Data(candidate.utf8)),
               case .object = decoded {
                return decoded
            }
        }
        return nil
    }

    /// Scan balanced `{...}` JSON object slices while respecting string literals and escapes.
    static func balancedJSONObjects(in text: String) -> [String] {
        var results: [String] = []
        var depth = 0
        var inString = false
        var escaped = false
        var objectStart: String.Index?

        var index = text.startIndex
        while index < text.endIndex {
            let ch = text[index]
            if inString {
                if escaped {
                    escaped = false
                } else if ch == "\\" {
                    escaped = true
                } else if ch == "\"" {
                    inString = false
                }
            } else {
                if ch == "\"" {
                    inString = true
                } else if ch == "{" {
                    if depth == 0 { objectStart = index }
                    depth += 1
                } else if ch == "}", depth > 0 {
                    depth -= 1
                    if depth == 0, let start = objectStart {
                        results.append(String(text[start...index]))
                        objectStart = nil
                    }
                }
            }
            index = text.index(after: index)
        }
        return results
    }

    /// Validate a parsed proposal against the current store, dropping anything
    /// that references an unknown id or a pinned memory.
    public static func normalizeProposal(_ proposal: JSONValue, current: [Memory]) -> DreamProposal? {
        let byID = Dictionary(current.map { ($0.id, $0) }, uniquingKeysWith: { _, newer in newer })
        let pinned = Set(current.filter(\.pinned).map(\.id))

        var newMemories: [DreamProposal.NewMemory] = []
        for entry in proposal["new_memories"]?.elements ?? [] {
            let text = entry["text"]?.string?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            guard !text.isEmpty else { continue }
            let rawTags = entry["tags"]?.elements.compactMap { tag -> String? in
                guard let value = tag.string, !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return nil }
                return value
            }
            let tags = rawTags?.isEmpty == false ? rawTags : nil
            newMemories.append(.init(text: text, tags: tags))
        }

        var updates: [DreamProposal.Update] = []
        for entry in proposal["updates"]?.elements ?? [] {
            let id = entry["id"]?.string ?? ""
            let text = entry["text"]?.string?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            guard !id.isEmpty, !text.isEmpty, byID[id] != nil, !pinned.contains(id) else { continue }
            updates.append(.init(id: id, text: text))
        }

        var deletes: [String] = []
        for entry in proposal["deletes"]?.elements ?? [] {
            guard let id = entry.string, byID[id] != nil, !pinned.contains(id), !deletes.contains(id) else { continue }
            deletes.append(id)
        }

        if newMemories.isEmpty && updates.isEmpty && deletes.isEmpty { return nil }
        return DreamProposal(newMemories: newMemories, updates: updates, deletes: deletes)
    }

    /// Whether an idle dreaming pass should be scheduled after a reply.
    public static func shouldSchedule(preference: MemoryPreference?, incognito: Bool, model: String,
                                      nowMs: Double, fallbackLastDreamAtMs: Double = 0) -> Bool {
        guard let preference, preference.dreamingMode != .off, !incognito, !model.isEmpty else { return false }
        let days = max(1, preference.dream_interval_days)
        let intervalMs = Double(days) * 24 * 60 * 60 * 1000
        let lastDreamAt = preference.last_dream_at ?? fallbackLastDreamAtMs
        return nowMs - lastDreamAt >= intervalMs
    }

    /// Relabel a model-load status event so it describes dreaming rather than a chat turn.
    public static func statusForLoad(phase: String?, message: String) -> String {
        phase == "ready" ? "Dreaming…" : "Dreaming: \(message)"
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

    public func memories(matching query: String = "", limit: Int? = nil) async throws -> [Memory] {
        var components = URLComponents()
        components.path = "/api/v1/memories"
        var items: [URLQueryItem] = []
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        if !trimmed.isEmpty { items.append(URLQueryItem(name: "q", value: trimmed)) }
        if let limit { items.append(URLQueryItem(name: "limit", value: String(limit))) }
        if !items.isEmpty {
            components.queryItems = items
            components.percentEncodedQuery = components.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        }
        return try await (request(components.string ?? "/api/v1/memories") as Page<Memory>).data
    }

    /// Keyword search for the prompt, falling back to recent memories when nothing matches.
    public func loadRelevantMemories(query: String, count: Int) async -> [Memory] {
        guard count > 0 else { return [] }
        do {
            let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
            let matches = trimmed.isEmpty ? [] : try await memories(matching: trimmed, limit: count)
            let result = matches.isEmpty ? try await memories(limit: count) : matches
            return Array(result.prefix(count))
        } catch {
            return []
        }
    }

    @discardableResult
    public func createMemory(_ text: String, kind: String? = nil, tags: [String]? = nil, pinned: Bool = false) async throws -> Memory {
        var body: [String: JSONValue] = ["text": .string(text), "pinned": .bool(pinned)]
        if let kind { body["kind"] = .string(kind) }
        if let tags, !tags.isEmpty { body["tags"] = .array(tags.map(JSONValue.string)) }
        return try await request("/api/v1/memories", method: "POST", body: .object(body))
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

    /// Run one dreaming pass: ask the model to consolidate the memory store from
    /// recent conversation summaries, then apply the validated proposal.
    public func dream(model: String, memories: [Memory], conversations: [Conversation],
                      prompt: String? = nil, now: Date = .now,
                      onStatus: (@Sendable (String) -> Void)? = nil) async throws -> DreamResult {
        let systemPrompt = prompt?.trimmingCharacters(in: .whitespacesAndNewlines)
        let system = Message(parent: nil, role: "system",
                             content: .string(systemPrompt?.isEmpty == false ? systemPrompt! : MemoryDream.defaultPrompt))
        let user = Message(parent: system.id, role: "user",
                           content: .string(MemoryDream.renderInput(memories: memories, conversations: conversations, now: now)))
        var responseText = ""
        for try await event in chat([system, user], model: model, turn: nil,
                                    options: ChatOptions(toolChoice: "none", enableReasoning: false)) {
            switch event {
            case .text(let token): responseText += token
            case .status(let message, let phase): onStatus?(MemoryDream.statusForLoad(phase: phase, message: message))
            case .reasoning, .tool, .saved: break
            }
        }
        try Task.checkCancellation()
        guard let rawProposal = MemoryDream.extractProposal(from: responseText) else {
            return DreamResult()
        }
        if rawProposal["nop"] == .bool(true) { return DreamResult() }
        guard let normalized = MemoryDream.normalizeProposal(rawProposal, current: memories) else {
            return DreamResult()
        }
        var created = 0, updated = 0, deleted = 0
        for item in normalized.newMemories {
            try Task.checkCancellation()
            try await createMemory(item.text, kind: "summary", tags: item.tags)
            created += 1
        }
        for item in normalized.updates {
            try Task.checkCancellation()
            try await updateMemory(item.id, text: item.text)
            updated += 1
        }
        for id in normalized.deletes {
            try Task.checkCancellation()
            try await deleteMemory(id)
            deleted += 1
        }
        return DreamResult(created: created, updated: updated, deleted: deleted)
    }
}
