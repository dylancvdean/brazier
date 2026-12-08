import Foundation
import XCTest
@testable import BrazierKit

final class AgentComputerTests: XCTestCase {
    func testComputerRepairsActionShapedTextEvenWhenJSONWasNotRequired() {
        XCTAssertTrue(ComputerActionArguments.shouldRepairMissingAction(
            hasToolCalls: false, expectsJSONAction: false, reply: #"{"type":"left_click"}"#))
        XCTAssertTrue(ComputerActionArguments.shouldRepairMissingAction(
            hasToolCalls: false, expectsJSONAction: false, reply: "```json\n{\"type\":\"scroll\"}\n```"))
        XCTAssertFalse(ComputerActionArguments.shouldRepairMissingAction(
            hasToolCalls: false, expectsJSONAction: false, reply: #"{"type":"summary","text":"Done"}"#))
    }

    func testAgentToolOverridesPreserveUnchangedHostDefaults() {
        let offered = ["read", "optional", "web_search"].map { JSONValue.object(["name": .string($0)]) }
        XCTAssertEqual(AgentToolPreferences.applyingOverrides(["read": false, "optional": true, "unavailable": true],
            to: ["read", "web_search"], offered: offered), ["optional", "web_search"])
    }

    func testComputerToolModelCanReplyWithJSONWithoutTriggeringRepair() {
        XCTAssertFalse(ComputerActionArguments.shouldRepairMissingAction(
            hasToolCalls: false, expectsJSONAction: false, reply: #"{"answer":"Done"}"#))
        XCTAssertTrue(ComputerActionArguments.shouldRepairMissingAction(
            hasToolCalls: true, expectsJSONAction: false, reply: ""))
        XCTAssertTrue(ComputerActionArguments.shouldRepairMissingAction(
            hasToolCalls: false, expectsJSONAction: true, reply: #"{"type":"left_click"}"#))
    }

    func testAgentCapabilitiesProvideDefaultsWithoutManagementPreferences() throws {
        let capabilities = try JSONDecoder().decode(AgentToolPreferences.self,
            from: Data(#"{"default_runtime_id":"powerful"}"#.utf8))
        let catalog: [JSONValue] = [
            .object(["name": .string("read"), "simple_tool": .bool(true)]),
            .object(["name": .string("web_search"), "power_tool": .bool(true)])
        ]
        XCTAssertEqual(capabilities.default_runtime_id, "powerful")
        XCTAssertEqual(capabilities.defaultTools(in: catalog, runtime: capabilities.default_runtime_id), ["read"])
    }

    func testComputerActionsRejectMissingOrIncorrectArgumentTypes() throws {
        func valid(_ json: String) throws -> Bool {
            ComputerActionArguments.areValid(try JSONDecoder().decode(JSONValue.self, from: Data(json.utf8)))
        }
        XCTAssertFalse(try valid(#"{"type":"left_click"}"#))
        XCTAssertFalse(try valid(#"{"type":"left_click","x":0,"y":"20"}"#))
        XCTAssertTrue(try valid(#"{"type":"left_click","x":0,"y":20}"#))
        XCTAssertFalse(try valid(#"{"type":"left_click_drag","start_x":0,"start_y":0,"end_x":20}"#))
        XCTAssertFalse(try valid(#"{"type":"keypress","keys":[1]}"#))
        XCTAssertFalse(try valid(#"{"type":"wait","milliseconds":1.5}"#))
        XCTAssertTrue(try valid(#"{"type":"wait"}"#))
    }

    func testManualBrowserInteractionIsAllowedDuringAQuestionButNotAnApproval() throws {
        XCTAssertTrue(ComputerPause.allowsBrowserInteraction(.question("Can you sign in?"), busy: false, stopped: false))
        let pending = try JSONDecoder().decode(ComputerResult.self, from: Data(#"{"status":"needs_approval"}"#.utf8))
        XCTAssertFalse(ComputerPause.allowsBrowserInteraction(.approval(pending, action: nil), busy: false, stopped: false))
    }

    func testManualBrowserInteractionIsBlockedWhileBusyOrStopped() {
        XCTAssertTrue(ComputerPause.allowsBrowserInteraction(nil, busy: false, stopped: false))
        XCTAssertFalse(ComputerPause.allowsBrowserInteraction(nil, busy: true, stopped: false))
        XCTAssertFalse(ComputerPause.allowsBrowserInteraction(nil, busy: false, stopped: true))
    }

    func testAgentSimpleModeOffersCoreOptInMCPAndGrandfatheredToolsOnly() {
        let advanced = JSONValue.object(["name": .string("advanced")])
        XCTAssertFalse(AgentToolPreferences.isAvailable(advanced, runtime: "simple"))
        XCTAssertTrue(AgentToolPreferences.isAvailable(advanced, runtime: "simple", existing: ["advanced"]))
        XCTAssertTrue(AgentToolPreferences.isAvailable(advanced, runtime: "powerful"))
        for entry in [JSONValue.object(["name": .string("read"), "simple_tool": .bool(true)]),
                      .object(["name": .string("optional"), "opt_in": .bool(true)]),
                      .object(["name": .string("mcp/server/tool")])] {
            XCTAssertTrue(AgentToolPreferences.isAvailable(entry, runtime: "simple"))
        }
    }

    func testAgentToolDefaultsMatchRuntimeAndHostPowerPreferences() throws {
        let preferences = try JSONDecoder().decode(AgentToolPreferences.self, from: Data(
            #"{"default_runtime_id":"powerful","power_tools":["web_search"]}"#.utf8))
        let catalog: [JSONValue] = [
            .object(["name": .string("read"), "simple_tool": .bool(true)]),
            .object(["name": .string("mcp/server/tool")]),
            .object(["name": .string("web_search"), "power_tool": .bool(true)]),
            .object(["name": .string("other_power_tool"), "power_tool": .bool(true)]),
            .object(["name": .string("optional"), "opt_in": .bool(true)])
        ]
        XCTAssertEqual(preferences.defaultTools(in: catalog, runtime: "simple"), ["read", "mcp/server/tool"])
        XCTAssertEqual(preferences.defaultTools(in: catalog, runtime: preferences.default_runtime_id),
                       ["read", "mcp/server/tool", "web_search"])
    }

    private let parent = AgentRunKey(session: "session", run: "run")

    private func event(_ sequence: Int, type: String, fields: String = "") throws -> AgentRunEvent {
        let payload = """
        {"type":"\(type)","sequence":\(sequence),"sessionId":"session","runId":"run","timestamp":"2026-01-01T12:00:00Z"\(fields)}
        """
        return try JSONDecoder().decode(AgentRunEvent.self, from: Data(payload.utf8))
    }

    func testRunReplayIgnoresDuplicatesAndUnknownEventsAdvanceTheCursor() throws {
        var activity = AgentRunActivity(key: parent)
        let string = #" ,"channel":"text","delta":"draft""#
        let delta = try event(1, type: "text-delta", fields: string)
        XCTAssertTrue(activity.apply(delta))
        XCTAssertFalse(activity.apply(delta))
        XCTAssertTrue(activity.apply(try event(2, type: "new-event")))
        XCTAssertEqual(activity.cursor, 2)
        XCTAssertEqual(activity.text, "draft")
        XCTAssertTrue(activity.apply(try event(3, type: "message-committed", fields: #" ,"message":{"role":"assistant","text":"draft"}"#)))
        XCTAssertEqual(activity.text, "")
    }

    func testInterruptionDropsProvisionalTextAndKeepsSequenceSpace() throws {
        var activity = AgentRunActivity(key: parent)
        activity.apply(try event(1, type: "text-delta", fields: #" ,"channel":"reasoning","delta":"scratch""#))
        activity.apply(try event(2, type: "subagent-started", fields: #" ,"childSessionId":"child","childRunId":"child-run""#))
        activity.apply(try event(3, type: "run-interrupted"))
        XCTAssertEqual(activity.reasoning, "")
        XCTAssertNotNil(activity.outcome)
        XCTAssertEqual(activity.children, [.init(session: "child", run: "child-run")])
        activity.apply(try event(4, type: "run-resumed"))
        XCTAssertNil(activity.outcome)
        XCTAssertEqual(activity.cursor, 4)
    }

    func testApprovalEchoesTheEntireLocationAndOnlyOffersPermittedScope() throws {
        var activity = AgentRunActivity(key: parent)
        activity.apply(try event(1, type: "approval-required", fields: """
        ,"approval":{"id":"held","summary":"Make a change","allow_session_scope":false,
                     "execution_location":{"kind":"daemon","daemon_instance_id":"host","future":{"value":"exact"}}}
        """))
        let approval = try XCTUnwrap(activity.approval)
        let decision = approval.decision(approve: true, forSession: true)
        XCTAssertEqual(decision["expected_execution_location"]?["future"]?["value"], .string("exact"))
        XCTAssertEqual(decision["scope"], .string("once"))
        activity.apply(try event(2, type: "approval-resolved", fields: #" ,"approvalId":"different""#))
        XCTAssertNotNil(activity.approval)
        activity.apply(try event(3, type: "approval-resolved", fields: #" ,"approvalId":"held""#))
        XCTAssertNil(activity.approval)
    }

    func testComputerHistoryRetainsNewestImageAndRecoversOnlyUnresolvedApprovals() throws {
        let wire = """
        [
          {"id":"1","role":"user","content":"Find the title"},
          {"id":"2","role":"action","content":"Screenshot","result":{"status":"ok","screenshot_base64":"AAAA"}},
          {"id":"3","role":"action","content":"Screenshot","result":{"status":"ok","screenshot_base64":"BBBB"}},
          {"id":"4","role":"action","content":"Click","action":{"type":"left_click"},"result":{"status":"needs_approval","approval_id":"held"}},
          {"id":"5","role":"action","content":"Denied","result":{"status":"refused","approval_id":"held"}}
        ]
        """
        let steps = try JSONDecoder().decode([ComputerStep].self, from: Data(wire.utf8))
        guard case .approval(let result, let action) = ComputerPause.restore(from: Array(steps.dropLast())) else {
            return XCTFail("Expected a held action")
        }
        XCTAssertEqual(result.approval_id, "held")
        XCTAssertEqual(action?["type"], .string("left_click"))
        XCTAssertNil(ComputerPause.restore(from: steps))
        let history = ComputerHistory.messages(steps, system: "instructions", screenshotLimit: 1)
        XCTAssertEqual(history[0]["role"], .string("system"))
        XCTAssertEqual(history[1]["content"], .string("Find the title"))
        XCTAssertNotNil(history[2]["content"]?.string)
        XCTAssertEqual(history[3]["content"]?.elements.last?["image_url"]?["url"], .string("data:image/png;base64,BBBB"))
    }
}
