import Foundation
import XCTest
@testable import BrazierKit

final class BrazierKitTests: XCTestCase {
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
