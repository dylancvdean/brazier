import Foundation
import XCTest
@testable import BrazierKit

final class GenerationVoiceTests: XCTestCase {
    func testBlobUploadUsesAnOptionalDraftLease() {
        let draft = UUID()
        let bytes = Data("ref".utf8)
        let leased = BrazierClient.blobUploadBody(bytes, name: "ref.wav", mimeType: "audio/wav", draft: draft)
        XCTAssertEqual(leased["draft_id"], .string(draft.uuidString))
        XCTAssertEqual(leased["data_base64"], .string("cmVm"))
        XCTAssertNil(BrazierClient.blobUploadBody(bytes, name: "ref.wav", mimeType: "audio/wav", draft: nil)["draft_id"])
    }

    func testInstalledVideoModelDecodesConditioningWithoutCatalog() throws {
        let model = try decode(Model.self, #"{"id":"sdcpp-video:model","conditioning":"first_last_frame"}"#)
        XCTAssertEqual(model.conditioning, "first_last_frame")
        XCTAssertNil(try decode(Model.self, #"{"id":"gguf:model"}"#).conditioning)
    }

    func testVideoReferenceLimitsMatchHost() {
        XCTAssertTrue(GenerationReferenceLimits.allows(images: 9, videos: 1, audio: 2))
        XCTAssertFalse(GenerationReferenceLimits.allows(images: 10, videos: 0, audio: 0))
        XCTAssertFalse(GenerationReferenceLimits.allows(images: 0, videos: 4, audio: 0))
        XCTAssertFalse(GenerationReferenceLimits.allows(images: 0, videos: 2, audio: 4))
        XCTAssertFalse(GenerationReferenceLimits.allows(images: 9, videos: 2, audio: 2))
    }

    func testGenerationProfileOverridesCuratedAndIntegratedDefaults() throws {
        let profile = try decode(GenerationDefaults.self, #"{"kind":"video","height":448,"seed":42}"#)
        let catalog = try decode(GenerationDefaults.self, #"{"width":832,"height":480,"cfg_scale":1,"video_frames":49,"steps":4,"fps":24}"#)
        var parameters = GenerationParameters()
        parameters.apply(profile: profile, catalog: catalog, modality: .video, integratedVulkan: true)
        XCTAssertEqual(parameters.width, 512)
        XCTAssertEqual(parameters.height, 448)
        XCTAssertEqual(parameters.frames, 17)
        XCTAssertEqual(parameters.seed, "42")
        let body = try parameters.body(modality: .video, model: "sdcpp-video:model", prompt: " fish ", negative: " ",
                                       conditioning: ["init_image_blob": .string("first")])
        XCTAssertEqual(body["prompt"], .string("fish"))
        XCTAssertEqual(body["init_image_blob"], .string("first"))
        XCTAssertEqual(body["video_frames"], .number(17))
        XCTAssertEqual(body["cfg_scale"], .number(1))
        XCTAssertEqual(body["steps"], .number(4))
        XCTAssertNil(body["negative_prompt"])
        parameters.seed = "1.2"
        XCTAssertThrowsError(try parameters.body(modality: .image, model: "image", prompt: "fish", negative: ""))
    }

    func testHistoryUsesHostOutputBlobAndRawPrompt() throws {
        let row = try decode(GenerationEntry.self, #"{"id":"g","modality":"image","created_at":123,"blob":{"sha256":"abc","mime_type":"image/png","size_bytes":30},"metadata":{"prompt":"fish","negative_prompt":"cats"}}"#)
        XCTAssertEqual(row.blob.id, "abc")
        XCTAssertEqual(row.modality, .image)
        XCTAssertEqual(row.prompt, "fish")
        XCTAssertEqual(row.negativePrompt, "cats")
        let activity = try decode(GenerationActivity.self, #"{"active":null,"waiting_for_other_user":true}"#)
        XCTAssertNil(activity.active)
        XCTAssertEqual(activity.waiting_for_other_user, true)
    }

    func testVoiceFramesAndWaveFormat() {
        var frames = VoiceFrames()
        XCTAssertTrue(frames.consume(Array(repeating: 0.2, count: 300)).isEmpty)
        let first = frames.consume(Array(repeating: 0.4, count: 660))
        XCTAssertEqual(first.map(\.count), [480, 480])
        XCTAssertEqual(first[0][299], 0.2)
        XCTAssertEqual(first[0][300], 0.4)
        let pcm = VoiceFrames.pcm(VoiceFrames.resample(first[0], from: 24_000, to: 16_000))
        XCTAssertEqual(pcm.count, 640)
        let wav = VoiceFrames.wav(pcm)
        XCTAssertEqual(wav.count, 684)
        XCTAssertEqual(wav[24..<28], Data([0x80, 0x3e, 0, 0]))
        XCTAssertEqual(wav[44...], pcm)
    }

    func testVADRetainsPrerollAndClosesAfterHalfASecond() {
        var vad = VoiceActivityDetector()
        let silence = Array(repeating: Float.zero, count: 480)
        let speech = Array(repeating: Float(0.05), count: 480)
        for _ in 0..<6 { XCTAssertTrue(vad.push(silence, playback: false).isEmpty) }
        for _ in 0..<2 { XCTAssertTrue(vad.push(speech, playback: false).isEmpty) }
        XCTAssertEqual(vad.push(speech, playback: false), [.start(Array(repeating: silence, count: 6) + Array(repeating: speech, count: 3))])
        for _ in 0..<2 { XCTAssertEqual(vad.push(speech, playback: false), [.frame(speech)]) }
        for _ in 0..<24 { XCTAssertEqual(vad.push(silence, playback: false), [.frame(silence)]) }
        XCTAssertEqual(vad.push(silence, playback: false), [.frame(silence), .end(valid: true)])
        XCTAssertFalse(vad.isSpeaking)
    }

    func testOggFramingBuffersPartialPagesAndSkipsHeaders() throws {
        var mux = VoiceOgg(serial: 123)
        var demux = VoiceOgg()
        let packet = Data(repeating: 0x7b, count: 255)
        let headers = mux.headers()
        let wire = headers + mux.encode(packet) + mux.encode(Data([1, 2]))
        XCTAssertEqual(try demux.decode(Data(wire.prefix(13))), [])
        XCTAssertFalse(demux.hasHead)
        XCTAssertEqual(try demux.decode(Data(wire.dropFirst(13).dropLast())), [packet])
        XCTAssertTrue(demux.hasHead)
        XCTAssertEqual(try demux.decode(Data(wire.suffix(1))), [Data([1, 2])])
    }

    func testTranscriptionWireAndExplicitRouting() throws {
        XCTAssertEqual(TranscriptionEvent(frame: #"{"type":"transcription.delta","text":" hello"}"#), .delta(" hello"))
        XCTAssertEqual(TranscriptionEvent(frame: #"{"type":"transcription.done","text":"hello"}"#), .done("hello"))
        XCTAssertEqual(TranscriptionEvent(frame: #"{"error":{"message":"offline"}}"#), .failed("offline"))
        XCTAssertFalse(VoiceRouting.auto.shouldRoute("Thanks!", taskActive: true))
        XCTAssertTrue(VoiceRouting.auto.shouldRoute("What about that alternative?", taskActive: true))
        XCTAssertTrue(VoiceRouting.explicit.shouldRoute("Check the weather."))
        XCTAssertFalse(VoiceRouting.explicit.shouldRoute("I am glad we spoke together this morning for a while"))
        XCTAssertTrue(VoiceRouting.always.shouldRoute("hello"))
        XCTAssertTrue(VoiceRouting.isEcho("these were your words", of: "I think these were your words"))
        XCTAssertNil(VoiceRouting.approvalDecision("Yes, but only if it is safe."))
        XCTAssertEqual(VoiceRouting.approvalDecision("Approve once."), true)
        XCTAssertEqual(VoiceRouting.approvalDecision("Don't approve."), false)
        let session = try decode(VoiceSession.self, #"{"id":"v","ws_url":"/api/v1/voice/sessions/v/stream","ws_protocol":"brazier.voice.test"}"#)
        let client = BrazierClient(origin: URL(string: "https://localhost:1234")!, apiKey: "test")
        let request = try XCTUnwrap(client.voiceSocket(session, prompt: "a + b").originalRequest)
        XCTAssertEqual(request.url?.scheme, "wss")
        XCTAssertEqual(request.url?.path, "/api/v1/voice/sessions/v/stream")
        XCTAssertNil(request.url?.query)
        XCTAssertEqual(request.value(forHTTPHeaderField: "Sec-WebSocket-Protocol"), "brazier.voice.test")
        XCTAssertNil(request.value(forHTTPHeaderField: "Authorization"))
    }

    func testVoicePromptTrimsWhitespacePersonaAddsBackgroundRulesAndEnforcesBudgets() {
        let longSummary = String(repeating: "s", count: 800)
        let longTurn = String(repeating: "m", count: 300)
        let messages = [
            Message(parent: nil, role: "user", content: .string("turn 1")),
            Message(parent: nil, role: "assistant", content: .string("reply 1")),
            Message(parent: nil, role: "user", content: .string("turn 2")),
            Message(parent: nil, role: "assistant", content: .string("reply 2")),
            Message(parent: nil, role: "user", content: .string(longTurn)),
            Message(parent: nil, role: "assistant", content: .string("latest reply"))
        ]

        let bgPrompt = VoiceRouting.prompt(
            persona: "   \n\t  ",
            summary: longSummary,
            messages: messages,
            routesToBackground: true
        )
        XCTAssertTrue(bgPrompt.hasPrefix("You are a helpful assistant."))
        XCTAssertTrue(bgPrompt.contains("checking"))
        XCTAssertTrue(bgPrompt.contains("Never claim you saw background work"))
        XCTAssertTrue(bgPrompt.contains("Stop speaking when interrupted."))
        XCTAssertTrue(bgPrompt.contains(String(repeating: "s", count: 600)))
        XCTAssertFalse(bgPrompt.contains(String(repeating: "s", count: 601)))
        XCTAssertTrue(bgPrompt.contains("User: " + String(repeating: "m", count: 200)))
        XCTAssertFalse(bgPrompt.contains(String(repeating: "m", count: 201)))
        XCTAssertTrue(bgPrompt.contains("You: latest reply"))
        XCTAssertFalse(bgPrompt.contains("user:"))
        XCTAssertFalse(bgPrompt.contains("assistant:"))
        XCTAssertFalse(bgPrompt.contains("turn 1"))

        let localPrompt = VoiceRouting.prompt(
            persona: "  Friendly guide  ",
            summary: nil,
            messages: [],
            routesToBackground: false
        )
        XCTAssertTrue(localPrompt.hasPrefix("Friendly guide"))
        XCTAssertFalse(localPrompt.contains("background work"))
    }

    private func decode<T: Decodable>(_ type: T.Type, _ payload: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(payload.utf8))
    }
}
