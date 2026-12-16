import Foundation

public struct VoiceSession: Decodable, Sendable {
    public let id, ws_url: String
    public let ws_protocol, voice_prompt: String?
}

public enum TranscriptionEvent: Equatable, Sendable {
    case status(String), delta(String), done(String), failed(String)

    init?(frame: String) {
        guard let payload = try? JSONDecoder().decode(JSONValue.self, from: Data(frame.utf8)) else { return nil }
        if let error = payload["error"]?["message"]?.string { self = .failed(error); return }
        switch payload["type"]?.string {
        case "transcription.status": self = .status(payload["message"]?.string ?? "")
        case "transcription.delta": self = .delta(payload["text"]?.string ?? "")
        case "transcription.done": self = .done(payload["text"]?.string ?? "")
        default: return nil
        }
    }
}

extension BrazierClient {
    public func startVoice(model: String, persona: String, voice: String) async throws -> VoiceSession {
        // VoiceController still speaks the legacy binary wire format, so do not
        // advertise openai-realtime-duplex until the Swift voice client is
        // ported; the daemon's protocol guard rejects unsupported clients.
        var body: [String: JSONValue] = ["supported_protocols": .array([])]
        if !model.isEmpty { body["model_id"] = .string(model) }
        if !persona.isEmpty { body["persona_text"] = .string(persona) }
        _ = voice
        return try await request("/api/v1/voice/sessions", method: "POST", body: .object(body))
    }

    public func stopVoice(_ voice: VoiceSession) async throws {
        try await data("/api/v1/voice/sessions/\(voice.id)", method: "DELETE")
    }

    public func startSpokenAgentRun(session: String, run: String, text: String) async throws {
        try await data("/api/v1/agent/sessions/\(session)/runs", method: "POST",
                       body: .object(["text": .string(text), "runId": .string(run)]))
    }

    public func cancelSpokenAgentRun(session: String, run: String) async throws {
        try await data("/api/v1/agent/sessions/\(session)/runs/\(run)/cancel", method: "POST")
    }

    public func decideSpokenAgentRun(session: String, run: String, approval: String,
                                     location: JSONValue, approved: Bool) async throws {
        try await data("/api/v1/agent/sessions/\(session)/runs/\(run)/approvals/\(approval)", method: "POST",
                       body: .object(["decision": .string(approved ? "approve" : "deny"), "scope": .string("once"),
                                      "expected_execution_location": location]))
    }

    public func transcribe(_ wav: Data, via engine: String,
                           onEvent: @escaping @Sendable (TranscriptionEvent) async -> Void) async throws -> String {
        let body = JSONValue.object([
            "file_base64": .string(wav.base64EncodedString()), "mime_type": .string("audio/wav"),
            "engine": .string(engine), "stream": .bool(engine == "streaming-asr")
        ])
        if engine == "streaming-asr" {
            return try await readTranscriptionEvents("/v1/audio/transcriptions", method: "POST", body: body, onEvent: onEvent)
        }
        struct Response: Decodable { let text: String }
        let result: Response = try await request("/v1/audio/transcriptions", method: "POST", body: body)
        return result.text
    }
}

final class PCMUpload: @unchecked Sendable {
    private let output: OutputStream

    init(output: OutputStream) { self.output = output }

    func write(_ frames: AsyncStream<Data>) async throws {
        output.open()
        defer { output.close() }
        for await frame in frames {
            var offset = 0
            while offset < frame.count {
                try Task.checkCancellation()
                if output.streamStatus == .error || output.streamStatus == .closed {
                    throw output.streamError ?? BrazierError.response("The audio upload was closed.")
                }
                if !output.hasSpaceAvailable {
                    try await Task.sleep(for: .milliseconds(5))
                    continue
                }
                let position = offset
                let count = frame.withUnsafeBytes { buffer in
                    output.write(buffer.bindMemory(to: UInt8.self).baseAddress!.advanced(by: position),
                                 maxLength: frame.count - position)
                }
                guard count > 0 else { throw output.streamError ?? BrazierError.response("Could not upload microphone audio.") }
                offset += count
            }
        }
    }
}
