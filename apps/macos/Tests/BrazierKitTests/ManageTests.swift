import Foundation
import XCTest
@testable import BrazierKit

/// Answers client requests in-process and records what the client sent.
final class MockDaemon: URLProtocol {
    struct Reply { var status = 200; var body: String; var contentType = "application/json" }
    nonisolated(unsafe) static var replies: [String: Reply] = [:]
    nonisolated(unsafe) static var requests: [URLRequest] = []

    static func reset(_ routes: [String: Reply]) { replies = routes; requests = [] }

    static func body(_ request: URLRequest) -> JSONValue? {
        var data = request.httpBody
        if data == nil, let stream = request.httpBodyStream {
            stream.open()
            var buffer = Data()
            var chunk = [UInt8](repeating: 0, count: 4096)
            while stream.hasBytesAvailable {
                let count = stream.read(&chunk, maxLength: chunk.count)
                if count <= 0 { break }
                buffer.append(chunk, count: count)
            }
            stream.close()
            data = buffer
        }
        return data.flatMap { try? JSONDecoder().decode(JSONValue.self, from: $0) }
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}

    override func startLoading() {
        var recorded = request
        if recorded.httpBody == nil, let body = Self.body(request) { recorded.httpBody = try? JSONEncoder().encode(body) }
        Self.requests.append(recorded)
        let key = "\(request.httpMethod ?? "GET") \(request.url?.path ?? "")"
        let reply = Self.replies[key] ?? Reply(status: 404, body: #"{"error":{"message":"not found"}}"#)
        let response = HTTPURLResponse(url: request.url!, statusCode: reply.status, httpVersion: "HTTP/1.1",
                                       headerFields: ["Content-Type": reply.contentType])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(reply.body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}

final class ManageTests: XCTestCase {
    private func client(control: String? = "control-key") -> BrazierClient {
        BrazierClient(origin: URL(string: "http://127.0.0.1:7613")!, apiKey: "owner", certificateSha256: nil,
                      localControlKey: control, protocolClasses: [MockDaemon.self])
    }

    private let lan = [PairingNetwork.Interface(name: "utun4", address: "100.101.102.103"),
                       PairingNetwork.Interface(name: "bridge100", address: "192.168.64.1"),
                       PairingNetwork.Interface(name: "en0", address: "192.168.1.20")]

    func testEngineSetupAllowsLongRunningRequest() async throws {
        MockDaemon.reset(["POST /api/v1/engines/install": .init(body: "{}")])
        try await client().data("/api/v1/engines/install", method: "POST", body: .object([:]), timeout: 14_400)
        XCTAssertEqual(try XCTUnwrap(MockDaemon.requests.last).timeoutInterval, 14_400)
    }

    func testPairingPrefersPhysicalLANThenTailscale() {
        XCTAssertEqual(PairingNetwork.address(from: lan), "192.168.1.20")
        XCTAssertEqual(PairingNetwork.address(from: Array(lan.prefix(2))), "100.101.102.103")
        XCTAssertNil(PairingNetwork.address(from: [.init(name: "en0", address: "8.8.8.8"), .init(name: "bridge0", address: "10.0.0.2")]))
        XCTAssertEqual(PairingNetwork.origin(host: "10.0.0.5", port: 7614)?.absoluteString, "https://10.0.0.5:7614")
        XCTAssertNil(PairingNetwork.origin(host: "10.0.0.5", port: 0))
        XCTAssertTrue(PairingNetwork.privateIPv4("172.20.1.1"))
        XCTAssertFalse(PairingNetwork.privateIPv4("172.32.1.1"))
    }

    func testTailscaleSelectionDoesNotFallBackToTheLAN() async throws {
        XCTAssertEqual(PairingNetwork.address(from: lan, route: .tailscale), "100.101.102.103")
        XCTAssertEqual(PairingNetwork.address(from: lan, route: .lan), "192.168.1.20")
        XCTAssertNil(PairingNetwork.address(from: [.init(name: "en0", address: "192.168.1.20")], route: .tailscale))
        MockDaemon.reset(["PUT /api/v1/daemon/remote-access": .init(body: """
            {"enabled":true,"listening":true,"port":7700,"tls_certificate_sha256":"aa","managed_by_launcher":false}
            """)])
        let opened = try await client().openPairingAccess(fallbackPin: nil, interfaces: lan, route: .tailscale)
        XCTAssertEqual(opened.origin.absoluteString, "https://100.101.102.103:7700")
        XCTAssertEqual(opened.pin, "aa")
    }

    func testClaimUsesThisMacsSystemNameWithoutPrompting() async throws {
        let text = #"brazier-pairing:{"version":1,"origin":"https://host.test","pairingId":"id-1","code":"code","hostName":"Host","scopes":["inference"],"expiresAt":2000000000}"#
        let invite = try PairingInvite.parse(text)
        MockDaemon.reset(["POST /api/v1/auth/pairings/id-1/claim": .init(body: #"{"api_key":"paired"}"#)])
        let key = try await client().claim(invite, expectedIdentity: "host-id")
        XCTAssertEqual(key, "paired")
        let body = try XCTUnwrap(MockDaemon.body(try XCTUnwrap(MockDaemon.requests.last)))
        XCTAssertEqual(body["client_name"], .string(PairingNetwork.deviceName))
        XCTAssertFalse(PairingNetwork.deviceName.isEmpty)
        XCTAssertEqual(body["expected_daemon_instance_id"], .string("host-id"))
    }

    func testOpeningPairingAccessEnablesTheListenerWithLocalControl() async throws {
        MockDaemon.reset(["PUT /api/v1/daemon/remote-access": .init(body: """
            {"enabled":true,"listening":true,"port":7700,"tls_certificate_sha256":"aa:bb","managed_by_launcher":false}
            """)])
        let opened = try await client().openPairingAccess(fallbackPin: "ignored", interfaces: lan)
        XCTAssertEqual(opened.origin.absoluteString, "https://192.168.1.20:7700")
        XCTAssertEqual(opened.pin, "aa:bb")
        let sent = try XCTUnwrap(MockDaemon.requests.last)
        XCTAssertEqual(sent.value(forHTTPHeaderField: "X-Brazier-Local-Control"), "control-key")
        XCTAssertEqual(sent.value(forHTTPHeaderField: "Authorization"), "Bearer owner")
        XCTAssertEqual(MockDaemon.body(sent), .object(["enabled": .bool(true), "port": .number(Double(PairingNetwork.defaultPort))]))
    }

    func testLauncherManagedListenerFallsBackToTheReadinessCertificate() async throws {
        MockDaemon.reset(["PUT /api/v1/daemon/remote-access": .init(body: """
            {"enabled":true,"listening":true,"port":7614,"tls_certificate_sha256":null,"managed_by_launcher":true}
            """)])
        let opened = try await client().openPairingAccess(fallbackPin: "cc:dd", interfaces: lan)
        XCTAssertEqual(opened.pin, "cc:dd")
    }

    func testPairingAccessExplainsMissingNetworkAndOldDaemons() async throws {
        MockDaemon.reset(["PUT /api/v1/daemon/remote-access": .init(body: """
            {"enabled":true,"listening":true,"port":7614,"tls_certificate_sha256":"aa","managed_by_launcher":false}
            """)])
        do {
            _ = try await client().openPairingAccess(fallbackPin: nil, interfaces: [])
            XCTFail("expected an error")
        } catch { XCTAssertTrue(error.localizedDescription.contains("local network or Tailscale")) }
        MockDaemon.reset([:])
        do {
            _ = try await client().openPairingAccess(fallbackPin: nil, interfaces: lan)
            XCTFail("expected an error")
        } catch { XCTAssertTrue(error.localizedDescription.contains("could not open pairing access")) }
    }

    func testQuantChoicesPreferTheDaemonPickThenTheLargestThatFits() {
        let files = [HubFile(path: "m-Q8_0.gguf", size: 9_000), HubFile(path: "m-Q4_K_M.gguf", size: 5_000),
                     HubFile(path: "m-Q2_K.gguf", size: 3_000), HubFile(path: "mmproj-f16.gguf", size: 600),
                     HubFile(path: "m-F16.gguf", size: 20_000)]
        let ranked = QuantChoice.rank(files, preferred: nil, memoryBytes: 10_000)
        XCTAssertEqual(ranked.map(\.file.path), ["m-Q4_K_M.gguf", "m-Q2_K.gguf", "m-Q8_0.gguf", "m-F16.gguf", "mmproj-f16.gguf"])
        XCTAssertEqual(ranked.first?.fit, .comfortable)
        XCTAssertEqual(ranked[2].fit, .tooLarge)
        XCTAssertEqual(ranked.first?.quantization, "Q4_K_M")
        XCTAssertEqual(QuantChoice.rank(files, preferred: "m-Q2_K.gguf", memoryBytes: 10_000).first?.file.path, "m-Q2_K.gguf")
        XCTAssertEqual(QuantChoice.quantization(of: "dir/Model-IQ3_XXS.gguf"), "IQ3_XXS")
        XCTAssertNil(QuantChoice.fit(100, memoryBytes: nil))
    }

    func testSourceBuildsWarnOnlyForNonUpstreamRepositories() {
        var plan = BuildPlan(engine: "llama.cpp")
        XCTAssertNil(plan.untrustedWarning)
        plan.repository = "https://github.com/ggml-org/llama.cpp.git/"
        XCTAssertTrue(plan.isUpstream)
        plan.repository = "https://github.com/someone/llama.cpp"
        XCTAssertNotNil(plan.untrustedWarning)
        plan.name = "  fork "
        XCTAssertEqual(plan.body["name"], .string("fork"))
        XCTAssertEqual(plan.body["jobs"], .number(4))
        XCTAssertFalse(BuildPlan.supports("mlx-lm", platform: "linux-x64"))
        XCTAssertTrue(BuildPlan.supports("llama.cpp", platform: "windows-x64"))
    }

    func testProgressStreamYieldsEventsUntilDone() async throws {
        MockDaemon.reset(["POST /api/v1/engines/llama.cpp/ensure": .init(body: """
            data: {"phase":"download","bytes":50,"total":200}

            : keepalive

            data: {"phase":"done","done":true,"result":{"binary":"/x/llama-server"}}


            """, contentType: "text/event-stream")])
        var events: [ProgressEvent] = []
        for try await event in client().ensure(.llama, target: "cpu") { events.append(event) }
        XCTAssertEqual(events.count, 2)
        XCTAssertEqual(events.first?.fraction, 0.25)
        XCTAssertEqual(events.last?.result?["binary"], .string("/x/llama-server"))
        let sent = try XCTUnwrap(MockDaemon.requests.last)
        XCTAssertEqual(sent.url?.query, "stream=true")
        XCTAssertEqual(MockDaemon.body(sent), .object(["target": .string("cpu")]))
    }

    func testProgressStreamThrowsTheDaemonsError() async {
        MockDaemon.reset(["POST /api/v1/runtimes/build": .init(body: """
            data: {"phase":"error","error":"cmake missing"}


            """, contentType: "text/event-stream")])
        do {
            for try await _ in client().build(BuildPlan(engine: "llama.cpp")) {}
            XCTFail("expected an error")
        } catch { XCTAssertEqual(error.localizedDescription, "cmake missing") }
    }

    func testDiscoverQueuesFilesAndSnapshotsOnTheirEndpoints() async throws {
        MockDaemon.reset(["POST /api/v1/models/download/queue": .init(body: "{}"),
                          "POST /api/v1/models/download/queue/snapshot/mlx": .init(body: "{}")])
        try await client().queue("org/model", file: "a/model-Q4.gguf", engine: .whisper)
        XCTAssertEqual(MockDaemon.body(MockDaemon.requests[0])?["engine"], .string("whisper.cpp"))
        XCTAssertEqual(MockDaemon.body(MockDaemon.requests[0])?["filename"], .string("a/model-Q4.gguf"))
        try await client().queue("org/model", file: nil, engine: .mlxVision)
        XCTAssertEqual(MockDaemon.requests[1].url?.path, "/api/v1/models/download/queue/snapshot/mlx")
        XCTAssertEqual(MockDaemon.body(MockDaemon.requests[1])?["engine"], .string("mlx-vlm"))
        XCTAssertThrowsError(try BrazierClient.repoPath("no-slash"))
        XCTAssertThrowsError(try BrazierClient.repoPath("a/b/c"))
    }

    func testLibraryModelsDecodeCapabilitiesAndKinds() async throws {
        MockDaemon.reset(["GET /v1/models": .init(body: """
            {"data":[{"id":"gguf:org/m/m-Q4.gguf","engine":"llama.cpp","size_bytes":10,"projectors":[{"filename":"mmproj.gguf"}],
              "capabilities":{"input_modalities":["text","image"],"output_modalities":["text"],"tools":true}}]}
            """), "GET /api/v1/models/settings": .init(body: #"{"models":{"x":{"temperature":0.2}},"kinds":{"x":"image"}}"#)])
        let models = try await client().libraryModels()
        XCTAssertEqual(models.first?.kind, .text)
        XCTAssertTrue(models.first?.capabilityBadges.contains("vision") == true)
        XCTAssertTrue(models.first?.capabilityBadges.contains("tools") == true)
        let settings = try await client().modelSettings()
        XCTAssertEqual(settings.kinds?["x"], .image)
        XCTAssertEqual(settings.models["x"]?["temperature"], .number(0.2))
    }

    func testSettingsHelpersEditProfilesWithoutDroppingOtherFields() {
        let profile: JSONValue = .object(["temperature": .number(0.5), "top_p": .number(0.9)])
        XCTAssertEqual(profile.setting("temperature", nil), .object(["top_p": .number(0.9)]))
        XCTAssertEqual(profile.setting("seed", .number(1))["seed"], .number(1))
        XCTAssertFalse(ModelSettingField.groups(for: .text).isEmpty)
        XCTAssertTrue(ModelSettingField.groups(for: .image).flatMap(\.fields).contains { $0.key == "steps" })
    }

    func testUserAndClientEndpointsUseEscapedIDs() async throws {
        MockDaemon.reset(["PATCH /api/v1/auth/users/a b": .init(body: "{}"), "DELETE /api/v1/auth/clients/c/d": .init(body: "{}")])
        try await client().updateUser("a b", agentAllowed: true)
        XCTAssertEqual(MockDaemon.body(MockDaemon.requests[0]), .object(["agent_allowed": .bool(true)]))
        XCTAssertTrue(MockDaemon.requests[0].url?.absoluteString.hasSuffix("users/a%20b") == true)
        try? await client().revokeClient("c/d")
        XCTAssertFalse(MockDaemon.requests[1].url?.absoluteString.contains("c/d") ?? true)
    }

    func testSavingOneRuntimeSettingKeepsTheOthers() async throws {
        MockDaemon.reset([
            "GET /api/v1/runtime/settings": .init(body: #"{"gpu_layers":0,"threads":4,"brave_api_key":"k"}"#),
            "PUT /api/v1/runtime/settings": .init(body: #"{"gpu_layers":0,"threads":8,"brave_api_key":"k"}"#)
        ])
        _ = try await client().saveRuntimeSettings(.object(["threads": .number(8)]))
        let sent = MockDaemon.requests.last.flatMap(MockDaemon.body)
        XCTAssertEqual(sent, .object(["gpu_layers": .number(0), "threads": .number(8), "brave_api_key": .string("k")]))
    }

    func testDiffusionFilesQueueAsAssembledBundles() async throws {
        MockDaemon.reset([
            "POST /api/v1/models/sdcpp/assemble": .init(body: #"{"bundle":{"id":"custom-flux"},"warnings":[]}"#),
            "POST /api/v1/models/sdcpp/install/queue": .init(body: #"{"job_id":"j"}"#)
        ])
        try await client().queue("city96/FLUX.1-dev-gguf", file: "flux1-dev-Q4_K_S.gguf", engine: .diffusion)
        XCTAssertEqual(MockDaemon.requests.map { $0.url?.path }, ["/api/v1/models/sdcpp/assemble", "/api/v1/models/sdcpp/install/queue"])
        XCTAssertEqual(MockDaemon.requests.last.flatMap(MockDaemon.body), .object(["bundle": .object(["id": .string("custom-flux")])]))
    }

    func testManagedStatusDecodesUnsupportedPrebuilts() throws {
        let json = #"{"latest_version":null,"latest_pending":false,"managed_supported":false,"note":"Build from source on macOS.","targets":[{"target":"cpu","installed":false,"installed_version":null,"latest_version":null,"update_available":false,"managed_supported":false}]}"#
        let status = try JSONDecoder().decode(ManagedEngineStatus.self, from: Data(json.utf8))
        XCTAssertEqual(status.managed_supported, false)
        XCTAssertEqual(status.targets.first?.managed_supported, false)
        XCTAssertEqual(status.note, "Build from source on macOS.")
    }
}
