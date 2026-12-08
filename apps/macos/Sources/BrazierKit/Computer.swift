import Foundation

public struct ComputerSession: Decodable, Identifiable, Sendable {
    public let id: String
    public let title: String
    public let target: ComputerTarget
    public let model_id: String?
    public let permission_mode: String
    public let memories: [String]
}

public enum ComputerTarget: String, Codable, CaseIterable, Sendable {
    case browser, desktop
}

public enum ComputerActionArguments {
    private static let common = [
        "screenshot", "left_click", "right_click", "double_click", "triple_click", "mouse_move",
        "left_click_drag", "type", "keypress", "scroll", "wait", "memorize", "ask_user", "terminate"
    ]

    public static func names(for target: ComputerTarget) -> [String] {
        target == .browser ? common + ["visit_url", "web_search"] : common
    }

    public static func decode(_ input: String) -> JSONValue? {
        let trimmed = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if let exact = try? JSONDecoder().decode(JSONValue.self, from: Data(trimmed.utf8)) { return exact }
        guard trimmed.hasPrefix("```"), trimmed.hasSuffix("```"), let newline = trimmed.firstIndex(of: "\n") else { return nil }
        let start = trimmed.index(after: newline)
        let end = trimmed.index(trimmed.endIndex, offsetBy: -3)
        guard start <= end else { return nil }
        return try? JSONDecoder().decode(JSONValue.self, from: Data(trimmed[start..<end].utf8))
    }

    public static func shouldRepairMissingAction(hasToolCalls: Bool, expectsJSONAction: Bool, reply: String) -> Bool {
        if hasToolCalls { return true }
        if let type = decode(reply)?["type"]?.string, names(for: .browser).contains(type) { return true }
        guard expectsJSONAction else { return false }
        let trimmed = reply.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.hasPrefix("{") || trimmed.hasPrefix("```")
    }

    public static func areValid(_ value: JSONValue) -> Bool {
        func numbers(_ keys: String...) -> Bool {
            keys.allSatisfy { key in
                guard case .number(let number) = value[key] else { return false }
                return number.isFinite
            }
        }

        switch value["type"]?.string {
        case "left_click", "right_click", "double_click", "triple_click", "mouse_move":
            return numbers("x", "y")
        case "left_click_drag": return numbers("start_x", "start_y", "end_x", "end_y")
        case "scroll": return numbers("x", "y", "delta_x", "delta_y")
        case "type": return value["text"]?.string != nil
        case "keypress":
            guard case .array(let keys) = value["keys"] else { return false }
            return keys.allSatisfy { $0.string != nil }
        case "wait":
            guard let milliseconds = value["milliseconds"] else { return true }
            guard case .number(let number) = milliseconds else { return false }
            return UInt64(exactly: number) != nil
        case "visit_url": return value["url"]?.string != nil
        case "web_search": return value["query"]?.string != nil
        case "memorize": return value["fact"]?.string != nil
        case "ask_user": return value["question"]?.string != nil
        case "terminate": return value["response"] == nil || value["response"] == .null || value["response"]?.string != nil
        case "screenshot": return true
        default: return false
        }
    }
}

public struct ComputerStep: Decodable, Identifiable, Sendable {
    public let id: String
    public let role: String
    public let content: String
    public let thought: String?
    public let action: JSONValue?
    public let result: ComputerResult?
}

public struct ComputerResult: Decodable, Sendable {
    public let status: String
    public let message: String?
    public let screenshot_base64: String?
    public let mime_type: String?
    public let url: String?
    public let approval_id: String?
    public let execution_location: JSONValue?

    public var screenshot: Data? { screenshot_base64.flatMap { Data(base64Encoded: $0) } }
    public var imageURL: String? {
        screenshot_base64.map { "data:\(mime_type ?? "image/png");base64,\($0)" }
    }
}

public struct ComputerPermissions: Decodable, Sendable {
    public let screen_capture: String
    public let input_injection: String
    public let detail: String?
    public let platform: String
}

public enum ComputerPause: Sendable {
    case approval(ComputerResult, action: JSONValue?)
    case question(String)

    public static func allowsBrowserInteraction(_ pause: Self?, busy: Bool, stopped: Bool) -> Bool {
        if case .approval = pause { return false }
        return !busy && !stopped
    }

    public static func restore(from steps: [ComputerStep]) -> Self? {
        for step in steps.reversed() {
            if step.role == "user" { return nil }
            guard let result = step.result else { continue }
            switch result.status {
            case "needs_approval": return .approval(result, action: step.action)
            case "waiting_for_user": return .question(result.message ?? "The model asked for input.")
            default: return nil
            }
        }
        return nil
    }
}

public enum ComputerHistory {
    public static func messages(_ steps: [ComputerStep], system: String, screenshotLimit: Int) -> [JSONValue] {
        var budget = max(1, min(20, screenshotLimit))
        let start = steps.lastIndex { $0.role == "user" }
        let tail = steps.suffix(79)
        var messages = tail.reversed().compactMap { step -> JSONValue? in
            if step.role == "user" || step.role == "assistant" {
                guard !step.content.isEmpty else { return nil }
                return row(step.role, .string(step.content))
            }
            guard let result = step.result else { return nil }
            let text = "Computer observation (\(result.status)): \(result.message ?? step.content)"
            if budget > 0, let image = result.imageURL {
                budget -= 1
                return row("user", .array([
                    .object(["type": .string("text"), "text": .string(text)]),
                    .object(["type": .string("image_url"), "image_url": .object(["url": .string(image)])])
                ]))
            }
            return row("user", .string(text))
        }.reversed().map { $0 }
        if let start, start < steps.count - tail.count {
            messages.insert(row("user", .string(steps[start].content)), at: 0)
        }
        return [row("system", .string(system))] + messages
    }

    private static func row(_ role: String, _ content: JSONValue) -> JSONValue {
        .object(["role": .string(role), "content": content])
    }
}

public enum ComputerModelEvent: Sendable {
    case text(String)
    case reasoning(String)
    case tool(index: Int, name: String?, arguments: String?)
}

extension BrazierClient {
    private static let computerPath = "/api/v1/computer"
    private struct ComputerList: Decodable { let sessions: [ComputerSession] }
    private struct StepList: Decodable { let steps: [ComputerStep] }
    private struct ComputerDecision: Decodable { let result: ComputerResult? }
    private func computerPath(_ id: String) -> String { Self.computerPath + "/sessions/" + Self.pathComponent(id) }

    public func computerSessions() async throws -> [ComputerSession] {
        let response: ComputerList = try await request(Self.computerPath + "/sessions")
        return response.sessions
    }

    public func createComputerSession(title: String, target: ComputerTarget, model: String) async throws -> ComputerSession {
        try await request(Self.computerPath + "/sessions", method: "POST", body: .object([
            "title": .string(title), "target": .string(target.rawValue), "model_id": .string(model),
            "permission_mode": .string("ask")
        ]))
    }

    public func deleteComputerSession(_ id: String) async throws { try await data(computerPath(id), method: "DELETE") }
    public func stopComputerSession(_ id: String) async throws { try await data(computerPath(id) + "/stop", method: "POST") }

    public func computerSteps(_ id: String) async throws -> [ComputerStep] {
        let response: StepList = try await request(computerPath(id) + "/steps")
        return response.steps
    }

    public func appendComputerStep(_ id: String, role: String, content: String, thought: String? = nil) async throws {
        var body: [String: JSONValue] = ["role": .string(role), "content": .string(content)]
        if let thought { body["thought"] = .string(thought) }
        try await data(computerPath(id) + "/steps", method: "POST", body: .object(body))
    }

    public func computerScreenshot(_ id: String) async throws -> ComputerResult {
        try await request(computerPath(id) + "/screenshot", method: "POST")
    }

    public func computerViewport(_ id: String) -> AsyncThrowingStream<String, Error> {
        eventFrames(computerPath(id) + "/stream")
    }

    public func executeComputerAction(_ id: String, action: JSONValue) async throws -> ComputerResult {
        try await request(Self.computerPath + "/exec", method: "POST", body: .object([
            "session_id": .string(id), "action": action
        ]))
    }

    public func decideComputerApproval(_ pending: ComputerResult, approve: Bool) async throws -> ComputerResult? {
        guard let id = pending.approval_id, let location = pending.execution_location,
              location["kind"]?.string != nil else { throw BrazierError.response("The action has no verified execution host.") }
        let response: ComputerDecision = try await request(Self.computerPath + "/approvals/" + Self.pathComponent(id),
            method: "POST", body: .object(["approve": .bool(approve), "expected_execution_location": location]))
        return response.result
    }

    public func computerPermissions() async throws -> ComputerPermissions {
        try await request(Self.computerPath + "/permissions")
    }

    public func requestComputerPermissions() async throws -> ComputerPermissions {
        try JSONDecoder().decode(ComputerPermissions.self, from: await localControl(Self.computerPath + "/permissions"))
    }

    public func setComputerAuthority(_ id: String, active: Bool) async throws {
        let path = computerPath(id) + "/safety-authority"
        let body = JSONValue.object(["active": .bool(active)])
        if active { _ = try await localControl(path, body: body) }
        else { try await data(path, method: "POST", body: body) }
    }

    public func revokeDesktopAuthority() async throws {
        try await data(Self.computerPath + "/desktop-authority/revoke-all", method: "POST")
    }

    public func parseComputerModelAction(_ text: String) async throws -> [JSONValue] {
        let response: JSONValue = try await request(Self.computerPath + "/parse-fara", method: "POST",
                                                     body: .object(["text": .string(text)]))
        return response["actions"]?.elements ?? []
    }

    public func computerHistoryLimit() async throws -> Int {
        let preference: JSONValue = try await request("/api/v1/preferences/computer")
        guard case .number(let limit) = preference["max_screenshots_kept"], (1...20).contains(limit) else { return 3 }
        return Int(limit)
    }
}
