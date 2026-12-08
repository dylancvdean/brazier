import Foundation

public struct ToolTrace: Decodable, Equatable, Sendable {
    public struct Media: Decodable, Equatable, Sendable {
        public let sha256: String
        public let mime_type: String
        public let name: String?
    }
    public let call_id: String
    public let name: String
    public let arguments: String
    public var output: String
    public var is_error: Bool
    public var media: [Media]?
}

public enum TraceStep: Equatable, Sendable {
    case reasoning(String), text(String), tool(ToolTrace), media([JSONValue])
}

public struct ChatDisplayItem: Identifiable, Sendable {
    public let message: Message
    public let answer: String
    public let trace: [TraceStep]
    public var id: String { message.id }

    public static func build(path: [Message], graph: MessageGraph) -> [Self] {
        var items: [Self] = []
        var assistant: Message?
        var trace: [TraceStep] = []
        var calls: [String: Int] = [:]
        var lastCall: Int?
        var shownMedia = Set<String>()
        var latestReasoning = ""

        func flush() {
            defer {
                assistant = nil
                trace = []
                calls = [:]
                lastCall = nil
                shownMedia = []
                latestReasoning = ""
            }
            guard let assistant, !trace.isEmpty else { return }
            var answer = ""
            if let index = trace.lastIndex(where: { if case .text = $0 { true } else { false } }),
               case .text(let text) = trace.remove(at: index) { answer = text }
            items.append(.init(message: assistant, answer: answer, trace: trace))
        }

        for message in path {
            if message.status == "superseded" { continue }
            if message.role == "user", !graph.isHostMediaContext(message) {
                flush()
                items.append(.init(message: message, answer: message.content.text, trace: []))
                continue
            }
            if message.role == "assistant" {
                assistant = message
                if let reasoning = message.reasoning, !reasoning.isEmpty {
                    if reasoning.hasPrefix(latestReasoning) {
                        let suffix = String(reasoning.dropFirst(latestReasoning.count))
                        if !suffix.isEmpty { trace.append(.reasoning(suffix)) }
                    } else if !latestReasoning.hasPrefix(reasoning) {
                        trace.append(.reasoning(reasoning))
                    }
                    if !latestReasoning.hasPrefix(reasoning) { latestReasoning = reasoning }
                }
                if !message.content.text.isEmpty, message.metadata?["generated_media_display"] != .bool(true) {
                    trace.append(.text(message.content.text))
                }
                for (index, value) in (message.tool_calls ?? []).enumerated() {
                    guard let name = value["function"]?["name"]?.string else { continue }
                    let arguments = value["function"]?["arguments"] ?? .null
                    let json = (try? JSONEncoder().encode(arguments)).map { String(decoding: $0, as: UTF8.self) }
                    let id = value["id"]?.string ?? "\(message.id)-\(index)"
                    calls[id] = trace.count
                    lastCall = trace.count
                    trace.append(.tool(.init(call_id: id, name: name, arguments: arguments.string ?? json ?? "",
                                             output: "", is_error: false, media: nil)))
                }
            } else if message.role == "tool" {
                let id = message.tool_call_id ?? message.id
                let output = message.content.text
                let failed = output.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().hasPrefix("error:")
                if let index = calls[id], case .tool(var call) = trace[index] {
                    call.output = output
                    call.is_error = failed
                    trace[index] = .tool(call)
                    lastCall = index
                } else {
                    calls[id] = trace.count
                    lastCall = trace.count
                    trace.append(.tool(.init(call_id: id, name: "Tool", arguments: "", output: output, is_error: failed, media: nil)))
                }
            }
            let generated = graph.isHostMediaContext(message) || message.metadata?["generated_media_display"] == .bool(true)
            var standalone: [JSONValue] = []
            for attachment in message.attachments {
                guard let hash = attachment["sha256"]?.string, shownMedia.insert(hash).inserted else { continue }
                let explicit = attachment["call_id"]?.string.flatMap { calls[$0] }
                if let index = explicit ?? (generated ? lastCall : nil), case .tool(var call) = trace[index],
                   let mime = attachment["mime_type"]?.string {
                    call.media = (call.media ?? []) + [.init(sha256: hash, mime_type: mime, name: attachment["name"]?.string)]
                    trace[index] = .tool(call)
                } else {
                    standalone.append(attachment)
                }
            }
            if !standalone.isEmpty { trace.append(.media(standalone)) }
        }
        flush()
        return items
    }
}
