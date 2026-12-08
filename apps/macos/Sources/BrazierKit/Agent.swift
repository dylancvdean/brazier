import Foundation

public struct AgentToolPreferences: Decodable, Sendable {
    public let default_runtime_id: String
    public let power_tools: [String]?

    public static func isAvailable(_ tool: JSONValue, runtime: String, existing: Set<String> = []) -> Bool {
        guard let name = tool["name"]?.string else { return false }
        return runtime == "powerful" || tool["simple_tool"] == .bool(true) ||
            tool["opt_in"] == .bool(true) || name.hasPrefix("mcp/") || existing.contains(name)
    }

    public func defaultTools(in catalog: [JSONValue], runtime: String) -> Set<String> {
        let powerful = runtime == "powerful"
        return Set(catalog.compactMap { tool in
            guard let name = tool["name"]?.string, tool["opt_in"] != .bool(true) else { return nil }
            if powerful {
                return tool["power_tool"] != .bool(true) || power_tools?.contains(name) == true ? name : nil
            }
            return Self.isAvailable(tool, runtime: runtime) ? name : nil
        })
    }

    public static func applyingOverrides(_ overrides: [String: Bool], to defaults: Set<String>,
                                         offered: [JSONValue]) -> Set<String> {
        var tools = defaults
        for entry in offered {
            guard let name = entry["name"]?.string, let enabled = overrides[name] else { continue }
            if enabled { tools.insert(name) } else { tools.remove(name) }
        }
        return tools
    }
}

public struct AgentSession: Decodable, Identifiable, Sendable {
    public let id: String
    public let title: String
    public let workspace_path: String?
    public let model: String
    public let runtime_id: String
    public let permission_mode: String
    public let enabled_tools: [String]?
    public let runtime_metadata: JSONValue?
    public let last_run_status: String
}

public struct AgentMessage: Decodable, Identifiable, Sendable {
    public let id: String
    public let seq: Int
    public let role: String
    public let payload: JSONValue
}

public struct AgentInferenceConnection: Decodable, Identifiable, Sendable {
    public let id: String
    public let label: String
    public let enabled: Bool
}

public struct AgentRunKey: Hashable, Sendable {
    public let session: String
    public let run: String

    public init(session: String, run: String) {
        self.session = session
        self.run = run
    }
}

public struct AgentRun: Decodable, Identifiable, Sendable {
    public let id: String
    public let sessionId: String
    public let status: String
    public let model: String
    public let canResume: Bool
    public let approvalId: String?
    public let error: String?
    public var key: AgentRunKey { AgentRunKey(session: sessionId, run: id) }
    public var live: Bool { status == "running" || status == "awaiting-approval" }
}

public struct AgentRunEvent: Decodable, Sendable {
    public let type: String
    public let sessionId: String
    public let runId: String
    public let sequence: Int
    public let payload: JSONValue

    public init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        type = try fields.decode(String.self, forKey: .type)
        sessionId = try fields.decode(String.self, forKey: .sessionId)
        runId = try fields.decode(String.self, forKey: .runId)
        sequence = try fields.decode(Int.self, forKey: .sequence)
        payload = try JSONValue(from: decoder)
    }

    private enum CodingKeys: CodingKey { case type, sessionId, runId, sequence }
    public var key: AgentRunKey { AgentRunKey(session: sessionId, run: runId) }
}

public struct RunApproval: Identifiable, Sendable {
    public let id: String
    public let summary: String
    public let location: JSONValue
    public let details: JSONValue
    public let allowsSession: Bool

    public init?(_ payload: JSONValue) {
        guard let id = payload["id"]?.string, let summary = payload["summary"]?.string,
              let location = payload["execution_location"], location["kind"]?.string != nil else { return nil }
        self.id = id
        self.summary = summary
        self.location = location
        details = payload
        allowsSession = payload["allow_session_scope"] == .bool(true)
    }

    public func decision(approve: Bool, forSession: Bool) -> JSONValue {
        .object([
            "decision": .string(approve ? "approve" : "deny"),
            "scope": .string(approve && forSession && allowsSession ? "session" : "once"),
            "expected_execution_location": location
        ])
    }
}

public struct AgentRunActivity: Sendable {
    public let key: AgentRunKey
    public private(set) var cursor = 0
    public private(set) var text = ""
    public private(set) var reasoning = ""
    public private(set) var progress: String?
    public private(set) var outcome: String?
    public private(set) var approval: RunApproval?
    public private(set) var tools: [AgentRunEvent] = []
    public private(set) var children: [AgentRunKey] = []

    public init(key: AgentRunKey) { self.key = key }

    @discardableResult
    public mutating func apply(_ event: AgentRunEvent) -> Bool {
        guard event.key == key, event.sequence > cursor else { return false }
        cursor = event.sequence
        let data = event.payload
        switch event.type {
        case "text-delta":
            if data["channel"] == .string("reasoning") { reasoning += data["delta"]?.text ?? "" }
            if data["channel"] == .string("text") { text += data["delta"]?.text ?? "" }
            progress = nil
        case "message-committed":
            if data["message"]?["role"] == .string("assistant") { clearDraft() }
        case "compacted":
            clearDraft()
            progress = "Context compacted"
        case "model-loading":
            progress = data["message"]?.string
        case "prefill-progress":
            if case .number(let processed) = data["processed"], case .number(let total) = data["total"] {
                progress = "Reading context: \(processed.formatted()) / \(total.formatted())"
            }
        case "approval-required":
            approval = data["approval"].flatMap(RunApproval.init)
            progress = nil
        case "approval-resolved":
            if approval?.id == data["approvalId"]?.string { approval = nil }
        case "run-interrupted", "run-completed", "run-failed", "run-cancelled":
            clearDraft()
            approval = nil
            progress = nil
            outcome = data["error"]?.string ?? event.type
        case "run-resumed":
            clearDraft()
            approval = nil
            outcome = nil
        default: break
        }
        if event.type == "subagent-started", let session = data["childSessionId"]?.string,
           let run = data["childRunId"]?.string {
            let child = AgentRunKey(session: session, run: run)
            if !children.contains(child) { children.append(child) }
        }
        if event.type.hasPrefix("tool-") || event.type.hasPrefix("subagent-") || event.type == "approval-reviewed" {
            tools.append(event)
            if tools.count > 300 { tools.removeFirst(tools.count - 300) }
        }
        return true
    }

    private mutating func clearDraft() {
        text = ""
        reasoning = ""
    }
}

extension BrazierClient {
    private struct AgentList<Element: Decodable>: Decodable { let data: [Element] }
    private func agentPath(_ session: String? = nil) -> String {
        "/api/v1/agent/sessions" + (session.map { "/\(Self.pathComponent($0))" } ?? "")
    }
    private func runPath(_ key: AgentRunKey) -> String {
        agentPath(key.session) + "/runs/" + Self.pathComponent(key.run)
    }

    static func pathComponent(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: CharacterSet(charactersIn:
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_" )) ?? ""
    }

    public func agentSessions() async throws -> [AgentSession] {
        let list: AgentList<AgentSession> = try await request(agentPath())
        return list.data
    }

    public func createAgentSession(_ settings: JSONValue) async throws -> AgentSession {
        try await request(agentPath(), method: "POST", body: settings)
    }

    public func updateAgentSession(_ id: String, settings: JSONValue) async throws -> AgentSession {
        try await request(agentPath(id), method: "PATCH", body: settings)
    }

    public func deleteAgentSession(_ id: String, discardUnapplied: Bool = false) async throws {
        let query = discardUnapplied ? "?discard_unapplied=true" : ""
        try await data(agentPath(id) + query, method: "DELETE")
    }

    public func agentMessages(_ id: String) async throws -> [AgentMessage] {
        let list: AgentList<AgentMessage> = try await request(agentPath(id) + "/messages")
        return list.data
    }

    public func agentRuns(_ id: String) async throws -> [AgentRun] {
        let list: AgentList<AgentRun> = try await request(agentPath(id) + "/runs")
        return list.data
    }

    public func agentRun(_ key: AgentRunKey) async throws -> AgentRun { try await request(runPath(key)) }

    public func startAgentRun(_ key: AgentRunKey, prompt: String, images: [String] = [],
                              inferenceConnection: String? = nil) async throws -> AgentRun {
        var body: [String: JSONValue] = ["text": .string(prompt), "runId": .string(key.run),
                                         "images": .array(images.map(JSONValue.string))]
        if let inferenceConnection { body["inferenceConnection"] = .string(inferenceConnection) }
        return try await request(agentPath(key.session) + "/runs", method: "POST", body: .object(body))
    }

    public func compactAgentSession(_ id: String, inferenceConnection: String? = nil) async throws -> AgentRun {
        let body = inferenceConnection.map { JSONValue.object(["inferenceConnection": .string($0)]) }
        return try await request(agentPath(id) + "/compact", method: "POST", body: body ?? .object([:]))
    }

    public func cancelAgentRun(_ key: AgentRunKey) async throws -> AgentRun {
        try await request(runPath(key) + "/cancel", method: "POST")
    }

    public func resumeAgentRun(_ key: AgentRunKey) async throws -> AgentRun {
        try await request(runPath(key) + "/resume", method: "POST")
    }

    public func decideAgentApproval(_ key: AgentRunKey, approval: RunApproval, approve: Bool,
                                    forSession: Bool = false) async throws {
        try await data(runPath(key) + "/approvals/" + Self.pathComponent(approval.id), method: "POST",
                       body: approval.decision(approve: approve, forSession: forSession))
    }

    public func agentEventFrames(_ key: AgentRunKey, after: Int) -> AsyncThrowingStream<String, Error> {
        eventFrames(runPath(key) + "/events", after: after)
    }

    public func agentToolCatalog() async throws -> JSONValue { try await request("/api/v1/agent/tools") }

    public func agentToolPreferences() async throws -> AgentToolPreferences {
        if let preferences: AgentToolPreferences = try await requestIfPermitted("/api/v1/preferences/agent") {
            return preferences
        }
        return try await request("/api/v1/agent/capabilities")
    }

    public func agentInferenceConnections() async throws -> [AgentInferenceConnection] {
        let result: AgentList<AgentInferenceConnection> = try await request("/api/v1/remote/connections")
        return result.data.filter(\.enabled)
    }

    public func agentWorktree(_ id: String) async throws -> JSONValue {
        try await request(agentPath(id) + "/worktree")
    }

    public func applyAgentWorktree(_ id: String) async throws -> JSONValue {
        try await request(agentPath(id) + "/apply-worktree", method: "POST")
    }
}
