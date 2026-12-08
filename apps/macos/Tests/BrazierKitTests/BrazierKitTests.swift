import Foundation
import XCTest
@testable import BrazierKit

final class BrazierKitTests: XCTestCase {
    func testAutomaticPrerequisiteInstallDependsOnHostOS() throws {
        for family in ["macos", "linux", "windows"] {
            let wire = """
            {"os":{"family":"\(family)"},"tools":[{"id":"uv","label":"uv","available":false,"install_hint":"Install uv"}]}
            """
            let status = try JSONDecoder().decode(BrazierClient.Toolchain.self, from: Data(wire.utf8))
            XCTAssertEqual(status.canInstallPrerequisites, family == "macos")
            XCTAssertEqual(status.tools.first?.install_hint, "Install uv")
        }
    }

    func testRecommendedBundleVariantOverridesCatalogDefault() throws {
        let wire = #"""
        {"id":"image","key":"image","components":[
          {"repo_id":"default/model","path":"Q4.gguf","variants":[{"label":"Q3","repo_id":"smaller/model","path":"Q3.gguf","approx_bytes":30}]},
          {"repo_id":"default/model","path":"vae.safetensors"}]}
        """#
        let bundle = try JSONDecoder().decode(JSONValue.self, from: Data(wire.utf8))
        let resolved = try BrazierClient.resolveBundleVariant("Q3", in: bundle)
        XCTAssertEqual(resolved["id"], .string("image-q3"))
        XCTAssertEqual(resolved["key"], .string("image-q3"))
        let components = try XCTUnwrap(resolved["components"]?.elements)
        XCTAssertEqual(components.first?["path"], .string("Q3.gguf"))
        XCTAssertEqual(components.first?["repo_id"], .string("smaller/model"))
        XCTAssertEqual(components.last?["path"], .string("vae.safetensors"))
        XCTAssertThrowsError(try BrazierClient.resolveBundleVariant("Q2", in: bundle))
    }

    func testTraceGroupsToolOutputAndReasoningBeforeTheFinalAnswer() throws {
        let wire = #"""
        [
          {"id":"u","role":"user","content":"Question"},
          {"id":"a","parent_id":"u","role":"assistant","content":"Checking","metadata":{"reasoning_content":"Think"},"tool_calls":[{"id":"call","function":{"name":"lookup","arguments":"{}"}}]},
          {"id":"t","parent_id":"a","role":"tool","tool_call_id":"call","content":"Result"},
          {"id":"f","parent_id":"t","role":"assistant","content":"Answer","metadata":{"reasoning_content":"Think again"}},
          {"id":"m","parent_id":"f","role":"assistant","content":[{"type":"brazier_blob","brazier_blob":{"sha256":"image","mime_type":"image/png","call_id":"call"}}],"metadata":{"generated_media_display":true}}
        ]
        """#
        let path = try JSONDecoder().decode([Message].self, from: Data(wire.utf8))
        let items = ChatDisplayItem.build(path: path, graph: MessageGraph(path))
        XCTAssertEqual(items.map(\.answer), ["Question", "Answer"])
        let trace = try XCTUnwrap(items.last).trace
        XCTAssertEqual(trace.first, .reasoning("Think"))
        XCTAssertEqual(trace.last, .reasoning(" again"))
        XCTAssertEqual(trace.count, 4)
        guard case .tool(let call) = trace[2] else { return XCTFail("Expected tool result") }
        XCTAssertEqual(call.output, "Result")
        XCTAssertEqual(call.media?.map(\.sha256), ["image"])
    }

    func testDownloadUsesRepositoryAndFullFilenameAsModelIdentity() throws {
        let payload = #"{"id":"1","kind":"gguf","repo_id":"acme/model","filename":"quant/model.gguf","status":"completed"}"#
        let decoder = JSONDecoder()
        let job = try decoder.decode(DownloadJob.self, from: Data(payload.utf8))
        XCTAssertEqual(job.completedChatModelID, "gguf:acme/model/quant/model.gguf")
        let paused = try decoder.decode(DownloadJob.self, from: Data(payload.replacingOccurrences(of: "completed", with: "paused").utf8))
        XCTAssertNil(paused.completedChatModelID)
    }

    func testServerEventsCollectMultilineDataAndIgnoreComments() {
        var parser = ServerEvents()
        XCTAssertNil(parser.consume(": heartbeat"))
        XCTAssertNil(parser.consume("event: progress"))
        XCTAssertNil(parser.consume("data: one"))
        XCTAssertNil(parser.consume("data:  two"))
        XCTAssertEqual(parser.consume(""), "one\n two")
        XCTAssertNil(parser.consume(""))
        XCTAssertNil(parser.consume("data:[DONE]"))
        XCTAssertEqual(parser.consume(""), "[DONE]")
    }

    func testMessageGraphBranchesAndTraversesTheSelectedPath() {
        let root = Message(id: "root", parent: nil, role: "user", content: .string("Question"))
        let old = Message(id: "old", parent: "root", role: "assistant", content: .string("First"))
        let new = Message(id: "new", parent: "root", role: "assistant", content: .string("Second"))
        let follow = Message(id: "follow", parent: "old", role: "user", content: .string("Tell me more"))
        let graph = MessageGraph([root, old, new, follow])
        XCTAssertEqual(graph.path(to: "new").map(\.id), ["root", "new"])
        XCTAssertEqual(graph.siblings(of: old).map(\.id), ["old", "new"])
        XCTAssertEqual(graph.latestDescendant(of: "old"), "follow")
    }

    func testTurnRootAndTipFollowTheLatestDirectChildRatherThanAnOlderSubtree() {
        func node(_ id: String, _ parent: String?, _ role: String) -> Message {
            Message(id: id, parent: parent, role: role, content: .string(id))
        }
        let nodes = [node("prompt", nil, "user"), node("call", "prompt", "assistant"),
                     node("tool", "call", "tool"), node("answer", "tool", "assistant"),
                     node("retry", "prompt", "assistant"), node("older-followup", "answer", "user")]
        let graph = MessageGraph(nodes)
        XCTAssertEqual(graph.turnRoot(of: nodes[3]).id, "call")
        XCTAssertEqual(graph.prompt(for: nodes[3])?.id, "prompt")
        XCTAssertEqual(graph.siblings(of: graph.turnRoot(of: nodes[3])).map(\.id), ["call", "retry"])
        XCTAssertEqual(graph.latestDescendant(of: "prompt"), "retry")
        XCTAssertEqual(graph.latestDescendant(of: "call"), "older-followup")
    }

    func testServerEventsHandleBOMAndMixedLineEndingsWithoutDispatchingTruncatedData() {
        var parser = ServerEvents()
        let wire = "\u{FEFF}data: α\r\ndata: 🐈\r\n\r\n: heartbeat\rdata:[DONE]\r\rdata: truncated"
        XCTAssertEqual(wire.utf8.compactMap { parser.consume($0) }, ["α\n🐈", "[DONE]"])
    }

    func testHostMediaNoteIsPartOfTheAssistantBranch() {
        let prompt = Message(id: "prompt", parent: nil, role: "user", content: .string("Render a page"))
        let call = Message(id: "call", parent: prompt.id, role: "assistant", content: .string(""))
        let result = Message(id: "result", parent: call.id, role: "tool", content: .string("Done"))
        let note = Message(id: "note", parent: result.id, role: "user", content: .array([
            .object(["type": .string("text"), "text": .string("The requested document pages were rendered.")]),
            .object(["type": .string("brazier_blob"), "brazier_blob": .object(["sha256": .string("image")])])
        ]))
        let answer = Message(id: "answer", parent: note.id, role: "assistant", content: .string("Here’s the page."))
        let graph = MessageGraph([prompt, call, result, note, answer])
        XCTAssertTrue(graph.isHostMediaContext(note))
        XCTAssertEqual(graph.turnRoot(of: answer).id, call.id)
        XCTAssertEqual(graph.prompt(for: answer)?.id, prompt.id)
    }

    func testCertificatePinBindsExactLeafToTheConfiguredHTTPSHostAndPort() throws {
        let leaf = Data("abc".utf8)
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        let pin = try XCTUnwrap(ConnectionProfile.certificatePin(" \(hash.uppercased())\n"))
        let trust = ConnectionTrust(origin: try ConnectionProfile.remoteOrigin("https://[::1]:7614"), fingerprint: pin)
        XCTAssertTrue(trust.matches(host: "::1", port: 7614, leafDER: leaf, fingerprint: pin))
        XCTAssertFalse(trust.matches(host: "host.test", port: 7614, leafDER: leaf, fingerprint: pin))
        XCTAssertFalse(trust.matches(host: "::1", port: 443, leafDER: leaf, fingerprint: pin))
        XCTAssertFalse(trust.matches(host: "::1", port: 7614, leafDER: Data(), fingerprint: pin))
        XCTAssertThrowsError(try ConnectionProfile.certificatePin(String(repeating: "g", count: 64)))
    }

    func testProfilesRequireAnExplicitHTTPSOrigin() throws {
        XCTAssertEqual(try ConnectionProfile.remoteOrigin(" https://host.test:7614/ ").absoluteString, "https://host.test:7614")
        for rejected in ["http://host.test", "https://a@host.test", "https://host.test/api", "https://host.test/?q=1"] {
            XCTAssertThrowsError(try ConnectionProfile.remoteOrigin(rejected))
        }
    }

    func testInviteKeepsThePinAndRejectsUnsafePairingIDs() throws {
        let pin = String(repeating: "a", count: 64)
        let invite = #"brazier-pairing:{"version":1,"origin":"https://host.test","pairingId":"id-1","code":"012_FE","scopes":["inference"],"hostName":"Studio","expiresAt":1780000000,"certificateSha256":"\#(pin)"}"#
        XCTAssertEqual(try PairingInvite.parse(invite).certificateSha256, pin)
        XCTAssertThrowsError(try PairingInvite.parse(invite.replacingOccurrences(of: "id-1", with: "../other")))
    }
}
