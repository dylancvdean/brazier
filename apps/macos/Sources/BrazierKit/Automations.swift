import Foundation

public struct AgentAccessDefaults: Codable, Equatable, Sendable {
    public var persistent_agent_allowed: Bool
    public var additional_agents_allowed: Bool
    public var max_additional_agents: Int
}

public struct UserAgentAccessOverride: Codable, Equatable, Sendable {
    public var user_id: String
    public var persistent_agent_allowed: Bool?
    public var additional_agents_allowed: Bool?
    public var max_additional_agents: Int?
}

public struct EffectiveAgentAccess: Codable, Equatable, Sendable {
    public let persistent_agent_allowed: Bool
    public let additional_agents_allowed: Bool
    public let max_additional_agents: Int
    public let primary_agent_exists: Bool
    public let active_additional_agents: Int
    public let available_additional_slots: Int
    public let over_quota: Bool
    public let reason: String?
}

public struct AdminUserAccessRow: Codable, Identifiable, Equatable, Sendable {
    public let user_id: String
    public let user_name: String
    public let is_admin: Bool
    public let override_policy: UserAgentAccessOverride
    public let effective: EffectiveAgentAccess
    public let runs_today: Int
    public var id: String { user_id }
}

public struct AdminAccessSummary: Codable, Equatable, Sendable {
    public let defaults: AgentAccessDefaults
    public let users: [AdminUserAccessRow]
}

public struct AutomationSettings: Codable, Equatable, Sendable {
    public var enabled: Bool
    public var paused: Bool
    public var stopped_at: String?
    public var persistent_agent_enabled: Bool
    public var dream_model: String?
    public var timezone: String
    public var utc_offset_minutes: Int
    public var window_start_hour: Int?
    public var window_end_hour: Int?
    public var idle_only: Bool
    public var require_ac_power: Bool
    public var min_free_memory_mb: Int?
    public var max_background_memory_mb: Int?
    public var max_cpu_load_percent: Int?
    public var model_selection_policy: String
    public var fallback_model: String?
    public var max_concurrent_runs: Int
    public var max_run_seconds: Int
    public var max_daily_runs: Int
    public var max_daily_tokens: Int?
    public var onboarding_completed: Bool
    public var memory_revision: Int
    public var dream_source_cursor_ms: Int64
    public var dream_last_attempt_ms: Int64?
    public var dream_last_success_ms: Int64?
    public var notify_webhook_url: String?

    public var isStopped: Bool { stopped_at != nil }

    enum CodingKeys: String, CodingKey {
        case enabled, paused, stopped_at, persistent_agent_enabled, dream_model
        case timezone, utc_offset_minutes, window_start_hour, window_end_hour
        case idle_only, require_ac_power, min_free_memory_mb, max_background_memory_mb
        case max_cpu_load_percent, model_selection_policy, fallback_model
        case max_concurrent_runs, max_run_seconds, max_daily_runs, max_daily_tokens
        case onboarding_completed, memory_revision, dream_source_cursor_ms
        case dream_last_attempt_ms, dream_last_success_ms, notify_webhook_url
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decode(Bool.self, forKey: .enabled)
        paused = try c.decode(Bool.self, forKey: .paused)
        stopped_at = try c.decodeIfPresent(String.self, forKey: .stopped_at)
        persistent_agent_enabled = try c.decode(Bool.self, forKey: .persistent_agent_enabled)
        dream_model = try c.decodeIfPresent(String.self, forKey: .dream_model)
        timezone = try c.decode(String.self, forKey: .timezone)
        utc_offset_minutes = try c.decode(Int.self, forKey: .utc_offset_minutes)
        window_start_hour = try c.decodeIfPresent(Int.self, forKey: .window_start_hour)
        window_end_hour = try c.decodeIfPresent(Int.self, forKey: .window_end_hour)
        idle_only = try c.decode(Bool.self, forKey: .idle_only)
        require_ac_power = try c.decode(Bool.self, forKey: .require_ac_power)
        min_free_memory_mb = try c.decodeIfPresent(Int.self, forKey: .min_free_memory_mb)
        max_background_memory_mb = try c.decodeIfPresent(Int.self, forKey: .max_background_memory_mb)
        max_cpu_load_percent = try c.decodeIfPresent(Int.self, forKey: .max_cpu_load_percent)
        model_selection_policy = try c.decodeIfPresent(String.self, forKey: .model_selection_policy) ?? "configured_only"
        fallback_model = try c.decodeIfPresent(String.self, forKey: .fallback_model)
        max_concurrent_runs = try c.decode(Int.self, forKey: .max_concurrent_runs)
        max_run_seconds = try c.decode(Int.self, forKey: .max_run_seconds)
        max_daily_runs = try c.decode(Int.self, forKey: .max_daily_runs)
        max_daily_tokens = try c.decodeIfPresent(Int.self, forKey: .max_daily_tokens)
        onboarding_completed = try c.decode(Bool.self, forKey: .onboarding_completed)
        memory_revision = try c.decode(Int.self, forKey: .memory_revision)
        dream_source_cursor_ms = try c.decode(Int64.self, forKey: .dream_source_cursor_ms)
        dream_last_attempt_ms = try c.decodeIfPresent(Int64.self, forKey: .dream_last_attempt_ms)
        dream_last_success_ms = try c.decodeIfPresent(Int64.self, forKey: .dream_last_success_ms)
        notify_webhook_url = try c.decodeIfPresent(String.self, forKey: .notify_webhook_url)
    }
}

public struct HostResources: Codable, Equatable, Sendable {
    public let total_memory_bytes: UInt64?
    public let available_memory_bytes: UInt64?
    public let on_ac_power: Bool?
    public let battery_percent: Int?
    public let cpu_load_ratio: Double?
    public let logical_cpus: Int
    public let loaded_chat_model: String?
    public let loaded_chat_model_bytes: UInt64?
    public let launch_blocked_reason: String?
}

public struct PersistentAgent: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let user_id: String
    public var name: String
    public let is_primary: Bool
    public var role_description: String
    public var instructions: String
    public var model: String?
    public var status: String
    public var use_shared_memory: Bool
    public var allowed_tools: [String]
    public let created_at: String
    public let updated_at: String
}

public struct PersistentGoal: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let agent_id: String
    public let user_id: String
    public var title: String
    public var instructions: String
    public var success_criteria: String
    public var status: String
    public var cadence_minutes: Int
    public let next_review_at_ms: Int64?
    public let last_review_at_ms: Int64?
    public let progress_summary: String
    public let steering_note: String?
    public let revision: Int
    public let created_at: String
    public let updated_at: String
}

public struct ScheduledJob: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let user_id: String
    public let agent_id: String?
    public var name: String
    public let kind: String
    public var prompt: String
    public var model: String?
    public var allowed_tools: [String]
    public var schedule_kind: String
    public var interval_minutes: Int?
    public var daily_hour: Int?
    public var daily_minute: Int?
    public var run_at_ms: Int64?
    public let next_run_at_ms: Int64?
    public var missed_policy: String
    public var enabled: Bool
    public let last_run_at_ms: Int64?
    public let last_status: String?
    public let last_result: String?
    public let defer_reason: String?
    public let revision: Int
    public let created_at: String
    public let updated_at: String
}

public struct AutomationActivity: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let user_id: String
    public let agent_id: String?
    public let goal_id: String?
    public let job_id: String?
    public let kind: String
    public let title: String
    public let status: String
    public let summary: String
    public let detail: String?
    public let model: String?
    public let tokens_used: Int?
    public let elapsed_ms: Int64?
    public let created_at: String
    public let finished_at: String?
}

public struct DreamMemoryChange: Codable, Equatable, Sendable {
    public let action: String
    public let memory_id: String
    public let before_text: String?
    public let after_text: String?
    public let tags: [String]
}

public struct DreamRunRecord: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let user_id: String
    public let status: String
    public let model: String?
    public let created_count: Int
    public let updated_count: Int
    public let deleted_count: Int
    public let changes: [DreamMemoryChange]
    public let memory_revision_before: Int
    public let memory_revision_after: Int
    public let source_cursor_ms: Int64
    public let created_at: String
    public let reverted_at: String?

    public var changedCount: Int { created_count + updated_count + deleted_count }

    public var summaryText: String {
        if status == "reverted" { return "Reverted" }
        if changedCount == 0 { return "No changes" }
        return "\(created_count) added, \(updated_count) updated, \(deleted_count) removed"
    }
}

public struct PendingDreamRequest: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let user_id: String
    public let created_at: String
    public let reason: String
    public let source_count: Int
}

public struct AutomationUsageToday: Codable, Equatable, Sendable {
    public let runs_today: Int
    public let tokens_today: Int
    public let active_runs: Int
}

public struct ZotToolEvent: Codable, Equatable, Sendable {
    public let name: String
    public let summary: String
    public let task_id: String?
    public let ok: Bool
}

public struct ZotMessage: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public let agent_id: String
    public let user_id: String
    public let role: String
    public let kind: String
    public let content: String
    public let goal_id: String?
    public let activity_id: String?
    public let tool_events: [ZotToolEvent]
    public let model: String?
    public let read_at_ms: Int64?
    public let created_at_ms: Int64
    public let created_at: String

    public var isProactive: Bool {
        kind == "proactive" || kind == "needs_input" || kind == "task_update"
    }
}

public struct SendZotMessageResponse: Decodable, Sendable {
    public let user_message: ZotMessage
    public let assistant_message: ZotMessage
}

public enum ZotChatStreamEvent: Sendable {
    case userMessage(ZotMessage)
    case delta(String)
    case tool(ZotToolEvent)
    case assistantMessage(ZotMessage)
    case error(String)
    case done
}

public struct AutomationsOverview: Decodable, Sendable {
    public let host_name: String
    public let host_instance_id: String
    public let daemon_version: String
    public let settings: AutomationSettings
    public let host_resources: HostResources?
    public let memory_preference: MemoryPreference
    public let access: EffectiveAgentAccess
    public let admin_access: AdminAccessSummary?
    public let agents: [PersistentAgent]
    public let goals: [PersistentGoal]
    public let jobs: [ScheduledJob]
    public let pending_dream: PendingDreamRequest?
    public let dream_history: [DreamRunRecord]
    public let activity: [AutomationActivity]
    public let usage_today: AutomationUsageToday
    public let unread_counts: [String: Int]?
    public let default_dream_prompt: String?
}

extension BrazierClient {
    public func automationsOverview() async throws -> AutomationsOverview {
        try await request("/api/v1/automations/overview")
    }

    @discardableResult
    public func saveAutomationSettings(_ patch: JSONValue) async throws -> AutomationSettings {
        try await request("/api/v1/automations/settings", method: "PUT", body: patch)
    }

    @discardableResult
    public func pauseAutomations() async throws -> AutomationSettings {
        try await request("/api/v1/automations/pause", method: "POST")
    }

    @discardableResult
    public func resumeAutomations() async throws -> AutomationSettings {
        try await request("/api/v1/automations/resume", method: "POST")
    }

    @discardableResult
    public func stopAllAutomations() async throws -> AutomationSettings {
        try await request("/api/v1/automations/stop", method: "POST")
    }

    @discardableResult
    public func saveAgentAccessDefaults(_ defaults: AgentAccessDefaults) async throws -> AdminAccessSummary {
        let body = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(defaults))
        return try await request("/api/v1/automations/access/defaults", method: "PUT", body: body)
    }

    @discardableResult
    public func updateUserAgentAccess(_ userID: String, body: JSONValue) async throws -> AdminAccessSummary {
        try await request("/api/v1/automations/access/users/\(Self.pathComponent(userID))", method: "PUT", body: body)
    }

    @discardableResult
    public func createPersistentAgent(_ body: JSONValue) async throws -> PersistentAgent {
        try await request("/api/v1/automations/agents", method: "POST", body: body)
    }

    @discardableResult
    public func updatePersistentAgent(_ id: String, body: JSONValue) async throws -> PersistentAgent {
        try await request("/api/v1/automations/agents/\(Self.pathComponent(id))", method: "PATCH", body: body)
    }

    @discardableResult
    public func transitionPersistentAgent(_ id: String, action: String) async throws -> PersistentAgent {
        try await request("/api/v1/automations/agents/\(Self.pathComponent(id))/\(action)", method: "POST")
    }

    @discardableResult
    public func createPersistentGoal(agentID: String, body: JSONValue) async throws -> PersistentGoal {
        try await request("/api/v1/automations/agents/\(Self.pathComponent(agentID))/goals", method: "POST", body: body)
    }

    @discardableResult
    public func updatePersistentGoal(_ id: String, body: JSONValue) async throws -> PersistentGoal {
        try await request("/api/v1/automations/goals/\(Self.pathComponent(id))", method: "PATCH", body: body)
    }

    public func deletePersistentGoal(_ id: String) async throws {
        try await data("/api/v1/automations/goals/\(Self.pathComponent(id))", method: "DELETE")
    }

    @discardableResult
    public func steerPersistentGoal(_ id: String, note: String) async throws -> PersistentGoal {
        try await request("/api/v1/automations/goals/\(Self.pathComponent(id))/steer", method: "POST",
                          body: .object(["note": .string(note)]))
    }

    @discardableResult
    public func runPersistentGoal(_ id: String) async throws -> AutomationActivity {
        try await request("/api/v1/automations/goals/\(Self.pathComponent(id))/run", method: "POST")
    }

    @discardableResult
    public func createScheduledJob(_ body: JSONValue) async throws -> ScheduledJob {
        try await request("/api/v1/automations/jobs", method: "POST", body: body)
    }

    @discardableResult
    public func updateScheduledJob(_ id: String, body: JSONValue) async throws -> ScheduledJob {
        try await request("/api/v1/automations/jobs/\(Self.pathComponent(id))", method: "PATCH", body: body)
    }

    public func deleteScheduledJob(_ id: String) async throws {
        try await data("/api/v1/automations/jobs/\(Self.pathComponent(id))", method: "DELETE")
    }

    @discardableResult
    public func runScheduledJob(_ id: String) async throws -> AutomationActivity {
        try await request("/api/v1/automations/jobs/\(Self.pathComponent(id))/run", method: "POST")
    }

    @discardableResult
    public func runDaemonDream() async throws -> DreamRunRecord {
        try await request("/api/v1/automations/dream/run", method: "POST")
    }

    @discardableResult
    public func approveDaemonDream() async throws -> DreamRunRecord {
        try await request("/api/v1/automations/dream/approve", method: "POST")
    }

    public func declineDaemonDream() async throws {
        try await data("/api/v1/automations/dream/decline", method: "POST")
    }

    @discardableResult
    public func revertDreamRun(_ id: String) async throws -> DreamRunRecord {
        try await request("/api/v1/automations/dream/history/\(Self.pathComponent(id))/revert", method: "POST")
    }

    public func cancelAutomationActivity(_ id: String) async throws {
        try await data("/api/v1/automations/activity/\(Self.pathComponent(id))/cancel", method: "POST")
    }

    public func zotMessages(agentID: String, limit: Int = 100) async throws -> [ZotMessage] {
        struct Envelope: Decodable { let data: [ZotMessage] }
        let res: Envelope = try await request(
            "/api/v1/automations/agents/\(Self.pathComponent(agentID))/messages?limit=\(limit)"
        )
        return res.data
    }

    public func sendZotMessage(agentID: String, content: String, model: String? = nil) async throws -> SendZotMessageResponse {
        var obj: [String: JSONValue] = ["content": .string(content)]
        if let model, !model.isEmpty { obj["model"] = .string(model) }
        return try await request(
            "/api/v1/automations/agents/\(Self.pathComponent(agentID))/messages",
            method: "POST",
            body: .object(obj)
        )
    }

    public func streamZotMessage(agentID: String, content: String, model: String? = nil) -> AsyncThrowingStream<ZotChatStreamEvent, Error> {
        var obj: [String: JSONValue] = ["content": .string(content)]
        if let model, !model.isEmpty { obj["model"] = .string(model) }
        let frames = postEventFrames(
            "/api/v1/automations/agents/\(Self.pathComponent(agentID))/messages/stream",
            body: .object(obj)
        )
        return AsyncThrowingStream { stream in
            let task = Task {
                struct RawEvent: Decodable {
                    let type: String
                    let content: String?
                    let message: JSONValue?
                    let event: ZotToolEvent?
                }
                let decoder = JSONDecoder()
                do {
                    for try await frame in frames {
                        guard let data = frame.data(using: .utf8),
                              let raw = try? decoder.decode(RawEvent.self, from: data) else { continue }
                        switch raw.type {
                        case "user_message":
                            if let msgVal = raw.message,
                               let encoded = try? JSONEncoder().encode(msgVal),
                               let msg = try? decoder.decode(ZotMessage.self, from: encoded) {
                                stream.yield(.userMessage(msg))
                            }
                        case "delta":
                            if let text = raw.content, !text.isEmpty { stream.yield(.delta(text)) }
                        case "tool":
                            if let ev = raw.event { stream.yield(.tool(ev)) }
                        case "assistant_message":
                            if let msgVal = raw.message,
                               let encoded = try? JSONEncoder().encode(msgVal),
                               let msg = try? decoder.decode(ZotMessage.self, from: encoded) {
                                stream.yield(.assistantMessage(msg))
                            }
                        case "error":
                            let errText: String = {
                                if case .string(let s) = raw.message { return s }
                                return raw.content ?? "Zot could not complete the reply."
                            }()
                            stream.yield(.error(errText))
                        case "done":
                            stream.yield(.done)
                        default:
                            break
                        }
                    }
                    stream.finish()
                } catch {
                    stream.finish(throwing: error)
                }
            }
            stream.onTermination = { _ in task.cancel() }
        }
    }

    public func markZotMessagesRead(agentID: String) async throws {
        try await data("/api/v1/automations/agents/\(Self.pathComponent(agentID))/messages/read", method: "POST")
    }

    public func clearZotMessages(agentID: String) async throws {
        try await data("/api/v1/automations/agents/\(Self.pathComponent(agentID))/messages", method: "DELETE")
    }
}
