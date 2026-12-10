import Foundation
import XCTest
@testable import BrazierKit
@testable import BrazierMac

final class DreamingTests: XCTestCase {
    private func client() -> BrazierClient {
        BrazierClient(origin: URL(string: "http://127.0.0.1:7613")!, apiKey: "owner", certificateSha256: nil,
                      localControlKey: nil, protocolClasses: [MockDaemon.self])
    }

    private func memory(_ id: String, _ text: String, pinned: Bool = false) -> Memory {
        Memory(id: id, text: text, kind: "fact", pinned: pinned, tags: [],
               created_at: "2026-01-05 09:00:00", updated_at: "2026-07-20 14:30:00")
    }

    private func sseStream(loadPhase: String? = nil, loadMessage: String? = nil, text: String) -> String {
        var lines: [String] = []
        if let loadMessage {
            let phaseField = loadPhase.map { #""phase":"\#($0)","# } ?? ""
            lines.append(#"data: {"brazier":{"load":{\#(phaseField)"message":"\#(loadMessage)"}}}"#)
        }
        let encoded = String(data: try! JSONEncoder().encode(text), encoding: .utf8)!
        lines.append(#"data: {"choices":[{"delta":{"content":\#(encoded)}}]}"#)
        lines.append("data: [DONE]")
        return lines.joined(separator: "\n\n") + "\n\n"
    }

    func testFormatDayNormalizesSQLiteISOAndDates() {
        XCTAssertEqual(MemoryDream.formatDay("2026-07-20 14:30:00"), "2026-07-20")
        XCTAssertEqual(MemoryDream.formatDay("2026-07-20T14:30:00.000Z"), "2026-07-20")
        XCTAssertEqual(MemoryDream.formatDay(Date(timeIntervalSince1970: 1_784_505_600)), "2026-07-20")
        XCTAssertEqual(MemoryDream.formatDay(""), "unknown")
        XCTAssertEqual(MemoryDream.formatDay(nil as String?), "unknown")
        XCTAssertEqual(MemoryDream.formatDay("not-a-date"), "unknown")
    }

    func testBuildContextRespectsBudgetAndIncludesDates() {
        XCTAssertNil(MemoryDream.buildContext(memories: [], budgetChars: 1000))
        let memories = [
            memory("1", String(repeating: "a", count: 100)),
            memory("2", String(repeating: "b", count: 100)),
            memory("3", String(repeating: "c", count: 100))
        ]
        let context = MemoryDream.buildContext(memories: memories, budgetChars: 260,
                                               now: Date(timeIntervalSince1970: 1_785_888_000))
        XCTAssertNotNil(context)
        XCTAssertTrue(context?.contains("today is 2026-08-05") == true)
        XCTAssertTrue(context?.contains("(updated 2026-07-20)") == true)
        XCTAssertTrue(context?.contains("aaa") == true)
        XCTAssertTrue(context?.contains("bbb") == true)
        XCTAssertFalse(context?.contains("ccc") == true)
    }

    func testRenderInputIncludesDatesPinsAndConversationSummaries() {
        let conv = Conversation(id: "c1", title: "Tea talk", updated_at: "2026-07-19 10:00:00",
                                agent_session_id: nil, summary: "Discussed brewing.")
        let empty = Conversation(id: "c2", title: "Quick chat", updated_at: "2026-07-18 10:00:00",
                                 agent_session_id: nil, summary: nil)
        let input = MemoryDream.renderInput(
            memories: [memory("m1", "User prefers tea.", pinned: true)],
            conversations: [conv, empty],
            now: Date(timeIntervalSince1970: 1_785_888_000)
        )
        XCTAssertTrue(input.contains("TODAY: 2026-08-05"))
        XCTAssertTrue(input.contains("[id: m1] [pinned] [created: 2026-01-05] [updated: 2026-07-20] User prefers tea."))
        XCTAssertTrue(input.contains("- Tea talk (2026-07-19): Discussed brewing."))
        XCTAssertTrue(input.contains("- Quick chat (2026-07-18): no summary"))
    }

    func testExtractAndNormalizeProposalProtectPinnedAndUnknownMemories() throws {
        let raw = """
        Here you go:
        ```json
        {"new_memories":[{"text":" New fact. ","tags":["pref",""]},{"text":""}],
         "updates":[{"id":"keep","text":"rewritten pinned"},{"id":"drop","text":"rewritten"},{"id":"missing","text":"nowhere"}],
         "deletes":["keep","drop","missing","drop"]}
        ```
        Done.
        """
        let extracted = try XCTUnwrap(MemoryDream.extractProposal(from: raw))
        XCTAssertNil(MemoryDream.extractProposal(from: "no json here"))

        let current = [memory("keep", "Keep this.", pinned: true), memory("drop", "Old fact.")]
        let normalized = try XCTUnwrap(MemoryDream.normalizeProposal(extracted, current: current))
        XCTAssertEqual(normalized.newMemories, [.init(text: "New fact.", tags: ["pref"])])
        XCTAssertEqual(normalized.updates, [.init(id: "drop", text: "rewritten")])
        XCTAssertEqual(normalized.deletes, ["drop"])

        let pinnedOnly = try XCTUnwrap(MemoryDream.extractProposal(from: #"{"updates":[{"id":"keep","text":"nope"}],"deletes":["keep"]}"#))
        XCTAssertNil(MemoryDream.normalizeProposal(pinnedOnly, current: [memory("keep", "Keep this.", pinned: true)]))
    }

    func testShouldScheduleHonorsModeIncognitoModelAndInterval() {
        let dayMs: Double = 24 * 60 * 60 * 1000
        let now = 100 * dayMs
        let auto = MemoryPreference(enabled: true, dreaming: "auto", dream_interval_days: 7, last_dream_at: 92 * dayMs)
        XCTAssertTrue(MemoryDream.shouldSchedule(preference: auto, incognito: false, model: "llama", nowMs: now))
        XCTAssertFalse(MemoryDream.shouldSchedule(preference: auto, incognito: true, model: "llama", nowMs: now))
        XCTAssertFalse(MemoryDream.shouldSchedule(preference: auto, incognito: false, model: "", nowMs: now))

        let recent = MemoryPreference(enabled: true, dreaming: "ask", dream_interval_days: 7, last_dream_at: 95 * dayMs)
        XCTAssertFalse(MemoryDream.shouldSchedule(preference: recent, incognito: false, model: "llama", nowMs: now))

        let off = MemoryPreference(enabled: true, dreaming: "off", dream_interval_days: 1, last_dream_at: 0)
        XCTAssertFalse(MemoryDream.shouldSchedule(preference: off, incognito: false, model: "llama", nowMs: now))

        let unsetLast = MemoryPreference(enabled: true, dreaming: "ask", dream_interval_days: 7, last_dream_at: nil)
        XCTAssertFalse(MemoryDream.shouldSchedule(preference: unsetLast, incognito: false, model: "llama",
                                                  nowMs: now, fallbackLastDreamAtMs: 98 * dayMs))
        XCTAssertTrue(MemoryDream.shouldSchedule(preference: unsetLast, incognito: false, model: "llama",
                                                 nowMs: now, fallbackLastDreamAtMs: 90 * dayMs))
    }

    func testStatusForLoadRelabelsReadyPhase() {
        XCTAssertEqual(MemoryDream.statusForLoad(phase: "ready", message: "Model ready — generating…"), "Dreaming…")
        XCTAssertEqual(MemoryDream.statusForLoad(phase: "loading", message: "Loading model…"), "Dreaming: Loading model…")
    }

    func testBuildContextRespectsCanUpdateFlag() throws {
        let items = [memory("1", "User prefers Rust.")]
        let writable = try XCTUnwrap(MemoryDream.buildContext(memories: items, budgetChars: 1000, canUpdate: true))
        XCTAssertTrue(writable.contains("and update them when the user corrects one."))

        let readOnly = try XCTUnwrap(MemoryDream.buildContext(memories: items, budgetChars: 1000, canUpdate: false))
        XCTAssertTrue(readOnly.contains("Use them when they are relevant."))
        XCTAssertFalse(readOnly.contains("update them when the user corrects one"))
    }

    func testDefaultPromptAvoidsStaleDateAndDummyPlaceholders() {
        let prompt = MemoryDream.defaultPrompt
        XCTAssertFalse(prompt.contains("June 2026"))
        XCTAssertFalse(prompt.contains("existing-id"))
        XCTAssertFalse(prompt.contains("\"sentence\""))
        XCTAssertFalse(prompt.contains("\"tag\""))
        XCTAssertTrue(prompt.contains("agent outcomes"))
        XCTAssertTrue(prompt.contains(#"{"new_memories": [], "updates": [], "deletes": []}"#))
    }

    func testExtractProposalStripsThinkingBlocksIncludingUnclosedTrailingTags() throws {
        let withThink = """
        <think>Let me consider {"fake": true} first.</think>
        {"new_memories":[{"text":"User uses Swift.","tags":["lang"]}],"updates":[],"deletes":[]}
        """
        let extracted1 = try XCTUnwrap(MemoryDream.extractProposal(from: withThink))
        XCTAssertEqual(extracted1["new_memories"]?.elements.first?["text"], .string("User uses Swift."))

        let withThought = """
        <thought>Checking dates {2026}</thought>
        {"nop": true}
        <|thought|>unclosed trailing reasoning {"ignored": 1}
        """
        let extracted2 = try XCTUnwrap(MemoryDream.extractProposal(from: withThought))
        XCTAssertEqual(extracted2["nop"], .bool(true))

        let withPipeThought = """
        <|thought|>Internal plan {"x": 1}</|thought|>
        {"new_memories":[],"updates":[],"deletes":["old1"]}
        """
        let extracted3 = try XCTUnwrap(MemoryDream.extractProposal(from: withPipeThought))
        XCTAssertEqual(extracted3["deletes"], .array([.string("old1")]))

        XCTAssertNil(MemoryDream.extractProposal(from: "<think>unclosed reasoning only {\"new_memories\":[]}"))
    }

    func testChatOptionsSerializesEnableReasoningAndMaxTokens() async throws {
        MockDaemon.reset([
            "POST /v1/chat/completions": .init(body: sseStream(text: "Short Title"), contentType: "text/event-stream")
        ])
        let msg = Message(parent: nil, role: "user", content: .string("Hello"))
        var collected = ""
        for try await event in client().chat(
            [msg],
            model: "model-a",
            turn: nil,
            options: .init(toolChoice: "none", enableReasoning: false, maxTokens: 32)
        ) {
            if case .text(let token) = event { collected += token }
        }
        XCTAssertEqual(collected, "Short Title")
        let req = try XCTUnwrap(MockDaemon.requests.first { $0.url?.path == "/v1/chat/completions" })
        let body = try XCTUnwrap(MockDaemon.body(req))
        XCTAssertEqual(body["tool_choice"], .string("none"))
        XCTAssertEqual(body["enable_reasoning"], .bool(false))
        XCTAssertEqual(body["max_tokens"], .number(32))
    }

    @MainActor
    func testCleanSuggestedTitleStripsThinkingLabelsMarkdownAndCapsLength() {
        XCTAssertEqual(
            AppStore.cleanSuggestedTitle("<think>Let me think of a title.</think>\n**Title:** `Swift Concurrency Debugging`.\nExtra explanation line that exceeds 120 characters " + String(repeating: "x", count: 140)),
            "Swift Concurrency Debugging"
        )
        XCTAssertEqual(
            AppStore.cleanSuggestedTitle("<|thought|>reasoning</|thought|>\n\"Weekly Grocery Plan.\"<think>unclosed"),
            "Weekly Grocery Plan"
        )
        let longLine = String(repeating: "a", count: 130)
        XCTAssertEqual(AppStore.cleanSuggestedTitle(longLine)?.count, 72)
        XCTAssertNil(AppStore.cleanSuggestedTitle("<think>only thinking"))
    }

    func testDreamAppliesProposalEndToEndAndUsesCustomPrompt() async throws {
        let proposal = #"{"new_memories":[{"text":"User prefers tea.","tags":["drinks"]}],"updates":[{"id":"1","text":"User likes dark mode and tea."}],"deletes":["2","pinned"]}"#
        MockDaemon.reset([
            "POST /v1/chat/completions": .init(
                body: sseStream(loadPhase: "loading", loadMessage: "Loading weights…", text: proposal),
                contentType: "text/event-stream"
            ),
            "POST /api/v1/memories": .init(body: #"{"id":"3","text":"User prefers tea.","kind":"summary","pinned":false,"tags":["drinks"]}"#),
            "PATCH /api/v1/memories/1": .init(body: #"{"id":"1","text":"User likes dark mode and tea.","kind":"fact","pinned":false,"tags":[]}"#),
            "DELETE /api/v1/memories/2": .init(body: #"{"deleted":true}"#)
        ])
        let box = StatusCollector()
        let result = try await client().dream(
            model: "model-a",
            memories: [memory("1", "User likes dark mode."), memory("2", "Outdated."), memory("pinned", "Keep.", pinned: true)],
            conversations: [],
            prompt: "Custom dream prompt.",
            onStatus: { box.append($0) }
        )
        XCTAssertEqual(result, DreamResult(created: 1, updated: 1, deleted: 1))
        XCTAssertEqual(result.summaryText, "Dreaming done: 1 added, 1 updated, 1 removed.")
        XCTAssertEqual(box.statuses, ["Dreaming: Loading weights…"])

        let completionRequest = try XCTUnwrap(MockDaemon.requests.first { $0.url?.path == "/v1/chat/completions" })
        let completionBody = try XCTUnwrap(MockDaemon.body(completionRequest))
        XCTAssertEqual(completionBody["tool_choice"], .string("none"))
        XCTAssertEqual(completionBody["enable_reasoning"], .bool(false))
        XCTAssertEqual(completionBody["messages"]?.elements.first?["content"], .string("Custom dream prompt."))

        let createRequest = try XCTUnwrap(MockDaemon.requests.first { $0.httpMethod == "POST" && $0.url?.path == "/api/v1/memories" })
        let createBody = try XCTUnwrap(MockDaemon.body(createRequest))
        XCTAssertEqual(createBody["kind"], .string("summary"))
        XCTAssertEqual(createBody["tags"], .array([.string("drinks")]))

        XCTAssertFalse(MockDaemon.requests.contains { $0.url?.path == "/api/v1/memories/pinned" })
    }

    func testDreamTreatsNoOpAndUnparseableRepliesAsZeroChanges() async throws {
        for reply in [#"{"nop": true}"#, "I am not sure what to change."] {
            MockDaemon.reset([
                "POST /v1/chat/completions": .init(body: sseStream(text: reply), contentType: "text/event-stream")
            ])
            let result = try await client().dream(model: "model-a", memories: [memory("1", "Fact.")], conversations: [])
            XCTAssertEqual(result, DreamResult())
            XCTAssertEqual(result.summaryText, "Dreaming found nothing to change.")
            XCTAssertEqual(MockDaemon.requests.count, 1)
        }
    }

    func testLoadRelevantMemoriesFallsBackToRecentWhenSearchMatchesNothing() async {
        MockDaemon.reset([
            "GET /api/v1/memories": .init(body: #"{"data":[{"id":"1","text":"Tea","pinned":false,"tags":[]},{"id":"2","text":"Coffee","pinned":false,"tags":[]},{"id":"3","text":"Water","pinned":false,"tags":[]}]}"#)
        ])
        let recalled = await client().loadRelevantMemories(query: "morning drink", count: 2)
        XCTAssertEqual(recalled.map(\.id), ["1", "2"])
        let query = MockDaemon.requests.first?.url?.query ?? ""
        XCTAssertTrue(query.contains("q=morning%20drink"))
        XCTAssertTrue(query.contains("limit=2"))
    }
}

private final class StatusCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [String] = []
    func append(_ value: String) {
        lock.lock()
        values.append(value)
        lock.unlock()
    }
    var statuses: [String] {
        lock.lock()
        defer { lock.unlock() }
        return values
    }
}
