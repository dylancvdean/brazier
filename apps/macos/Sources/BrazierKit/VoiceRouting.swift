import Foundation

public enum VoiceRouting: String, CaseIterable, Identifiable, Sendable {
    case auto, always, explicit

    public var id: Self { self }

    private static let lightweight = #"^(hi|hello|hey|hiya|yo)( there)?$|^(thanks|thank you|cheers|appreciate it|ok|okay|cool|great|nice|perfect|awesome|sick|got it|sounds good|right|exactly|yes|yeah|yep|no|nope|maybe|sure|how are you|how's it going|what's up|tell me a joke)$"#
    private static let cue = #"\b(check|look\s*up|search|browse|find|verify|inspect|investigate|research|run|execute|build|test|debug|fix|implement|change|edit|add|remove|delete|create|write|read|open|show|list|summarize|use\s+(the\s+)?(agent|tool|terminal)|file|folder|directory|repo(sitory)?|code|branch|commit|pull request|issue|test suite|terminal|command|workspace|latest|current|today|news|weather|time)\b"#

    public func shouldRoute(_ text: String, taskActive: Bool = false) -> Bool {
        let text = text.lowercased().trimmingCharacters(in: .whitespacesAndNewlines.union(.punctuationCharacters))
        guard !text.isEmpty else { return false }
        if self == .always { return true }
        if text.range(of: Self.lightweight, options: .regularExpression) != nil { return false }
        if text.range(of: Self.cue, options: .regularExpression) != nil { return true }
        return self == .auto && (taskActive || Self.words(text).count > 8)
    }

    public static func isEcho(_ input: String, of output: String) -> Bool {
        let heard = words(input), spoken = words(output)
        guard heard.count >= 3, heard.count <= Int(Double(spoken.count) * 1.5), !spoken.isEmpty else { return false }
        var counts = Dictionary(grouping: spoken, by: { $0 }).mapValues(\.count)
        var overlap = 0
        for word in heard where counts[word, default: 0] > 0 {
            counts[word, default: 0] -= 1
            overlap += 1
        }
        return overlap * 5 >= heard.count * 4
    }

    public static func approvalDecision(_ transcript: String) -> Bool? {
        switch transcript.lowercased().trimmingCharacters(in: .whitespacesAndNewlines.union(CharacterSet(charactersIn: ".!"))) {
        case "yes", "yes approve", "i approve", "approve once": return true
        case "no", "deny", "do not approve", "don't approve": return false
        default: return nil
        }
    }

    private static func words(_ value: String) -> [Substring] {
        value.lowercased().split { !$0.isLetter && !$0.isNumber && $0 != "'" }
    }

    public static func prompt(persona: String, summary: String?, messages: [Message]) -> String {
        let prefix = persona.isEmpty ? "You are a helpful assistant." : persona
        let rules = "Keep spoken replies brief. Do not invent tool results, file contents, or task progress. Stop speaking when interrupted."
        let recent = messages.filter { ($0.status == nil || $0.status == "final") && ["user", "assistant"].contains($0.role) }
            .suffix(4).map { "\($0.role): \($0.content.text.prefix(300))" }.joined(separator: "\n")
        return [prefix, rules, summary.map { String($0.prefix(900)) } ?? "", recent]
            .filter { !$0.isEmpty }.joined(separator: "\n\n")
    }
}
