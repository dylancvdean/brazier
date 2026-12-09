import Foundation
import XCTest
@testable import BrazierKit

final class ParityExtrasTests: XCTestCase {
    private func client() -> BrazierClient {
        BrazierClient(origin: URL(string: "http://127.0.0.1:7613")!, apiKey: "owner", certificateSha256: nil,
                      localControlKey: nil, protocolClasses: [MockDaemon.self])
    }

    func testSupportBundleDownloadsArchiveFromDaemon() async throws {
        MockDaemon.reset([
            "GET /api/v1/support/bundle": .init(body: "PK\u{03}\u{04}mock-zip", contentType: "application/zip")
        ])
        let zip = try await client().supportBundle()
        XCTAssertEqual(String(data: zip, encoding: .utf8), "PK\u{03}\u{04}mock-zip")
        let request = try XCTUnwrap(MockDaemon.requests.last)
        XCTAssertEqual(request.url?.path, "/api/v1/support/bundle")
        XCTAssertEqual(request.timeoutInterval, 120)
    }

    func testModelResidencySummarizesGPUWeightsKVAndContext() {
        let gib: Int64 = 1024 * 1024 * 1024
        let residency = ModelResidency(
            placement: "gpu", backend: "metal", description: "Loaded on GPU",
            gpu_bytes: 4 * gib, cpu_bytes: 0, gpu_kv_bytes: 1 * gib, cpu_kv_bytes: 0,
            gpu_capacity_bytes: 16 * gib, aggregate_context_tokens: 32_768, parallel_slots: 2
        )
        let summary = residency.summary
        XCTAssertEqual(summary.placement, "gpu")
        XCTAssertTrue(summary.headline.contains("32K ctx"))
        XCTAssertTrue(summary.headline.contains("2 slots"))
        XCTAssertEqual(summary.weightsFraction ?? -1, 0.25, accuracy: 0.001)
        XCTAssertEqual(summary.kvFraction ?? -1, 0.0625, accuracy: 0.001)
        XCTAssertTrue(summary.detail?.contains("weights") == true)
        XCTAssertTrue(summary.detail?.contains("KV") == true)

        let minimal = ModelResidency(placement: "unavailable", backend: "remote", description: "Remote server")
        XCTAssertEqual(minimal.summary.headline, "Remote server")
        XCTAssertNil(minimal.summary.weightsFraction)
    }

    func testPrepareAndUnloadModelUseExpectedRoutes() async throws {
        let stream = """
        data: {"phase":"loading","message":"Loading weights…"}

        data: {"status":"ready","residency":{"placement":"gpu","backend":"metal","description":"Resident on Metal","gpu_bytes":1073741824,"gpu_capacity_bytes":8589934592}}

        data: [DONE]

        """
        MockDaemon.reset([
            "POST /api/v1/models/prepare": .init(body: stream, contentType: "text/event-stream"),
            "DELETE /api/v1/models/loaded": .init(body: "{}")
        ])
        let collector = PrepareStatusCollector()
        let residency = try await client().prepareModel("gguf:acme/model.gguf", mode: "chat") {
            collector.append($0)
        }
        XCTAssertEqual(collector.statuses, ["Loading weights…"])
        XCTAssertEqual(residency?.placement, "gpu")
        XCTAssertEqual(residency?.description, "Resident on Metal")

        let prepareReq = try XCTUnwrap(MockDaemon.requests.first { $0.url?.path == "/api/v1/models/prepare" })
        XCTAssertEqual(prepareReq.url?.query, "stream=true")
        let body = try XCTUnwrap(MockDaemon.body(prepareReq))
        XCTAssertEqual(body["model_id"], .string("gguf:acme/model.gguf"))
        XCTAssertEqual(body["mode"], .string("chat"))

        try await client().unloadModel()
        XCTAssertTrue(MockDaemon.requests.contains { $0.httpMethod == "DELETE" && $0.url?.path == "/api/v1/models/loaded" })
    }

    func testResolveLocalModelPathAndTotalDiskBytesDeduplicateSharedProjectors() throws {
        let json = """
        [
          {"id":"gguf:acme/model-q4.gguf","size_bytes":4000,"projectors":[{"filename":"mmproj.gguf","size_bytes":500}]},
          {"id":"gguf:acme/model-q8.gguf","size_bytes":8000,"projectors":[{"filename":"mmproj.gguf","size_bytes":500}]},
          {"id":"gguf-ext:0:sub/custom.gguf","size_bytes":2000},
          {"id":"mlx:org/model","size_bytes":3000},
          {"id":"remote:openai/gpt","size_bytes":0}
        ]
        """
        let models = try JSONDecoder().decode([LocalModel].self, from: Data(json.utf8))
        XCTAssertEqual(LocalModel.totalDiskBytes(for: models), 17_500)
        XCTAssertEqual(models[0].resolvePath(dataDir: "/data"), "/data/models/gguf/acme/model-q4.gguf")
        XCTAssertEqual(models[2].resolvePath(dataDir: "/data", extraLibraryPaths: ["/external/models"]), "/external/models/sub/custom.gguf")
        XCTAssertEqual(models[3].resolvePath(dataDir: "/data"), "/data/models/mlx/org/model")
        XCTAssertNil(models[4].resolvePath(dataDir: "/data"))
    }

    func testLibraryPathSuggestionsAndSdcppBundlesDecodeAndInstall() async throws {
        let suggestionsBody = """
        {"configured":[],"suggestions":[{"id":"lmstudio","label":"LM Studio","path":"/Users/test/.lmstudio/models","exists":true,"gguf_count":3,"mlx_count":1,"configured":false}]}
        """
        let bundlesBody = """
        {"data":[{"id":"flux-schnell","label":"FLUX.1 Schnell","modality":"image","key":"flux-schnell","summary":"Fast image model","license":"Apache-2.0","requires_license_acceptance":true,"consent":{"id":"flux-terms","label":"License","accepted":false},"model_id":"sdcpp-image:flux-schnell","installed":false,"gated":false,"approx_bytes":6000000000,"featured":true}]}
        """
        let installStream = """
        data: {"phase":"download","message":"Downloading weights","percent":50}

        data: {"phase":"done","message":"Installed","done":true,"result":{"model_id":"sdcpp-image:flux-schnell"}}

        """ + "\n"
        MockDaemon.reset([
            "GET /api/v1/models/library-paths/suggestions": .init(body: suggestionsBody),
            "GET /api/v1/models/sdcpp/catalog": .init(body: bundlesBody),
            "POST /api/v1/models/sdcpp/consent": .init(body: #"{"accepted":true}"#),
            "POST /api/v1/models/sdcpp/install": .init(body: installStream, contentType: "text/event-stream")
        ])

        let suggestions = try await client().libraryPathSuggestions()
        XCTAssertEqual(suggestions.suggestions.first?.modelCountSummary, "3 GGUF · 1 MLX")

        let bundles = try await client().sdcppBundles()
        let bundle = try XCTUnwrap(bundles.first)
        XCTAssertEqual(bundle.id, "flux-schnell")
        XCTAssertTrue(bundle.needsConsent)

        try await client().acceptSdcppLicense(bundleID: bundle.id)
        let consentReq = try XCTUnwrap(MockDaemon.requests.first { $0.url?.path == "/api/v1/models/sdcpp/consent" })
        XCTAssertEqual(MockDaemon.body(consentReq)?["bundle_id"], .string("flux-schnell"))

        var phases: [String] = []
        for try await event in client().installSdcppBundle(id: bundle.id) {
            phases.append(event.phase)
        }
        XCTAssertEqual(phases, ["download", "done"])
    }

    func testModelCapabilityBadgesReflectInputAndFeatureFlags() throws {
        let wire = """
        {"id":"qwen","engine":"mlx-vlm","capabilities":{"output_modalities":["text"],"input_modalities":["text","image","audio"],"tools":true,"reasoning":true,"computer_use":true}}
        """
        let model = try JSONDecoder().decode(Model.self, from: Data(wire.utf8))
        XCTAssertEqual(model.capabilities?.capabilityBadges, ["vision", "tools", "reasoning", "audio", "computer use"])
    }
}

private final class PrepareStatusCollector: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [String] = []
    func append(_ value: String) {
        lock.lock(); values.append(value); lock.unlock()
    }
    var statuses: [String] {
        lock.lock(); defer { lock.unlock() }; return values
    }
}
