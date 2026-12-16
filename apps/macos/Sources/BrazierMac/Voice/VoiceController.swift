import AVFoundation
import BrazierKit
import Foundation

@MainActor @Observable
final class VoiceController {
    enum Destination: String, CaseIterable, Identifiable {
        case local = "Voice only", chat = "Chat", agent = "Agent (experimental)"
        var id: Self { self }
    }
    enum Recognizer: String, CaseIterable, Identifiable {
        case auto = "Automatic", streaming = "Streaming ASR", batch = "Batch ASR"
        var id: Self { self }
    }

    var destination: Destination = .local
    var routing: VoiceRouting = .auto
    var recognizer: Recognizer = .auto
    var voiceModel = ""
    var persona = ""
    var speaker = ""
    var models: [Model] = []
    var batchAvailable = false
    var streamingAvailable = false
    var realtimeAvailable = false
    var starting = false
    var live = false
    var muted = false
    var audioEnabled = true
    var inputLevel: Float = 0
    var outputLevel: Float = 0
    var noiseFloor: Float = 0
    var speaking = false
    var modelText = ""
    var transcript = ""
    var routeStatus = ""
    var status = ""
    var error: String?
    var agentText = ""
    var agentBusy = false

    @ObservationIgnored private var active: Transport?
    @ObservationIgnored private var epoch = UUID()
    @ObservationIgnored private var frames = VoiceFrames()
    @ObservationIgnored private var vad = VoiceActivityDetector()
    @ObservationIgnored private var upload: AsyncStream<Data>.Continuation?
    @ObservationIgnored private var reading: Task<String, Error>?
    @ObservationIgnored private var recognition: Task<Void, Never>?
    @ObservationIgnored private var agentTask: Task<Void, Never>?
    @ObservationIgnored private var currentAgentRun: String?
    @ObservationIgnored private var currentAgentSession: String?
    @ObservationIgnored private var pendingAudio: Data?
    @ObservationIgnored private var utteranceApprovalID: String?
    @ObservationIgnored private var speculativeMute = false
    @ObservationIgnored private var lastOutput = Date.distantPast
    @ObservationIgnored private var renewal: Task<Void, Never>?

    @MainActor private final class Transport {
        let session: VoiceSession
        let socket: URLSessionWebSocketTask
        let audio = VoiceEngine()
        let opus: VoiceOpus
        var outgoing = VoiceOgg()
        var incoming = VoiceOgg()
        let queue: AsyncStream<Data>
        let enqueue: AsyncStream<Data>.Continuation
        var sender: Task<Void, Never>?
        var receiver: Task<Void, Never>?

        @MainActor init(session: VoiceSession, socket: URLSessionWebSocketTask) throws {
            self.session = session
            self.socket = socket
            opus = try VoiceOpus()
            (queue, enqueue) = AsyncStream.makeStream(bufferingPolicy: .bufferingNewest(100))
        }
    }

    func load(_ client: BrazierClient) async {
        async let list = try? client.models()
        async let capabilities: JSONValue = client.request("/api/v1/capabilities")
        async let settings: JSONValue? = try? client.request("/api/v1/runtime/settings")
        models = await (list ?? []).filter { $0.operations?.contains("realtime-voice") ?? ($0.id.hasPrefix("vllm-omni:") || $0.id.hasPrefix("fish-mlx:")) }
        let defaults = await settings
        voiceModel = models.first { $0.id == defaults?["default_voice_model"]?.string }?.id ?? models.first?.id ?? ""
        persona = defaults?["default_voice_persona"]?.string ?? ""
        do {
            let interfaces = try await capabilities["features"]?["audio_interfaces"]
            batchAvailable = interfaces?["batch_asr"]?["available"] == .bool(true)
            streamingAvailable = interfaces?["streaming_asr"]?["available"] == .bool(true)
            realtimeAvailable = interfaces?["realtime_voice"]?["available"] == .bool(true)
        } catch { self.error = error.localizedDescription }
    }

    func start(_ client: BrazierClient, store: AppStore, renewing: Bool = false) async {
        guard !starting, active == nil else { return }
        let id = UUID()
        epoch = id
        starting = true
        status = "Starting voice…"
        error = nil
        modelText = ""
        transcript = ""
        routeStatus = ""
        audioEnabled = true
        if !renewing { muted = false }
        defer { if epoch == id, active == nil { starting = false } }
        do {
            // A host without Voice installed can diagnose its setup without asking for mic access.
            if realtimeAvailable { try await VoiceEngine.authorize() }
            guard epoch == id else { return }
            let session = try await client.startVoice(model: voiceModel, persona: persona, voice: speaker)
            do {
                try await VoiceEngine.authorize()
                guard epoch == id else { try? await client.stopVoice(session); return }
                let prompt = VoiceRouting.prompt(
                    persona: persona,
                    summary: store.selectedConversation?.summary,
                    messages: store.path,
                    routesToBackground: destination != .local && (batchAvailable || streamingAvailable)
                )
                let transport = try Transport(session: session, socket: client.voiceSocket(session, prompt: prompt))
                active = transport
                transport.socket.resume()
                status = "Connecting audio…"
                try transport.audio.start { [weak self, weak store] samples in
                    guard let self, let store, self.epoch == id, self.live else { return }
                    self.capture(samples, client: client, store: store)
                }
                transport.receiver = Task { [weak self, weak store] in
                    guard let self, let store else { return }
                    await self.receive(transport, client: client, store: store, epoch: id)
                }
                transport.sender = Task { [weak self] in
                    for await page in transport.queue {
                        do { try await transport.socket.send(.data(Data([1]) + page)) }
                        catch {
                            guard let self, self.epoch == id, !Task.isCancelled else { return }
                            self.error = error.localizedDescription
                            await self.stop(client)
                            return
                        }
                    }
                }
                renewal = Task { [weak self, weak store] in
                    try? await Task.sleep(for: .seconds(300))
                    guard let self, let store, !Task.isCancelled, self.epoch == id else { return }
                    while self.speaking || self.recognition != nil || store.busy || self.agentBusy {
                        do { try await Task.sleep(for: .seconds(1)) } catch { return }
                    }
                    guard self.epoch == id else { return }
                    self.renewal = nil
                    await self.stop(client)
                    await self.start(client, store: store, renewing: true)
                }
            } catch {
                if active == nil { try? await client.stopVoice(session) }
                throw error
            }
        } catch {
            guard epoch == id else { return }
            self.error = error.localizedDescription
            await stop(client)
        }
    }

    func stop(_ client: BrazierClient) async {
        epoch = UUID()
        let transport = active
        active = nil
        starting = false
        live = false
        status = ""
        inputLevel = 0
        outputLevel = 0
        speaking = false
        pendingAudio = nil
        utteranceApprovalID = nil
        speculativeMute = false
        lastOutput = .distantPast
        frames = VoiceFrames()
        vad = VoiceActivityDetector()
        renewal?.cancel()
        renewal = nil
        upload?.finish()
        upload = nil
        reading?.cancel()
        reading = nil
        recognition?.cancel()
        recognition = nil
        if let transport {
            transport.audio.stop()
            transport.enqueue.finish()
            transport.sender?.cancel()
            transport.receiver?.cancel()
            transport.socket.cancel(with: .normalClosure, reason: nil)
            let session = transport.session
            await Task { try? await client.stopVoice(session) }.value
        }
    }

    func stopAudio() {
        audioEnabled = false
        interruptAudio()
    }

    func mute(_ client: BrazierClient, store: AppStore) {
        muted.toggle()
        if muted {
            inputLevel = 0
            handle(vad.finish(), client: client, store: store)
        }
    }

    private func interruptAudio() {
        active?.audio.interrupt()
        outputLevel = 0
    }

    private func receive(_ transport: Transport, client: BrazierClient, store: AppStore, epoch id: UUID) async {
        do {
            while epoch == id && !Task.isCancelled {
                let message = try await transport.socket.receive()
                guard epoch == id, case .data(let bytes) = message, let tag = bytes.first else { continue }
                switch tag {
                case 0:
                    guard !live else { continue }
                    transport.enqueue.yield(transport.outgoing.headers())
                    starting = false
                    live = true
                    status = "Listening"
                case 1:
                    for packet in try transport.incoming.decode(Data(bytes.dropFirst())) {
                        // Decode even when muted to maintain predictive codec state.
                        if let audio = try transport.opus.decode(packet),
                           audioEnabled && !speculativeMute && !speaking && !store.busy && !agentBusy {
                            if let data = audio.floatChannelData?.pointee {
                                let samples = Array(UnsafeBufferPointer(start: data, count: Int(audio.frameLength)))
                                outputLevel = VoiceFrames.rms(samples)
                                if outputLevel > 0.01 { lastOutput = Date() }
                            }
                            transport.audio.play(audio)
                        }
                    }
                case 2:
                    if let text = String(data: bytes.dropFirst(), encoding: .utf8) {
                        modelText = String((modelText + text).suffix(2_000))
                    }
                default: break
                }
            }
        } catch {
            guard epoch == id, !Task.isCancelled else { return }
            self.error = "Voice connection closed: \(error.localizedDescription)"
            await stop(client)
        }
    }

    private func capture(_ samples: [Float], client: BrazierClient, store: AppStore) {
        guard let active else { return }
        for frame in frames.consume(samples) {
            let input = muted ? Array(repeating: Float.zero, count: frame.count) : frame
            do {
                for packet in try active.opus.encode(input) { active.enqueue.yield(active.outgoing.encode(packet)) }
            } catch {
                self.error = error.localizedDescription
                Task { await stop(client) }
                return
            }
            if !(active.audio.isPlaying) { outputLevel = 0 }
            guard !muted else { continue }
            inputLevel = VoiceFrames.rms(frame)
            let playback = active.audio.isPlaying || Date().timeIntervalSince(lastOutput) < 0.18
            for event in vad.push(frame, playback: playback) { handle(event, client: client, store: store) }
            noiseFloor = vad.noiseFloor
        }
    }

    private var useStreaming: Bool { streamingAvailable && recognizer != .batch }
    private static let leadingSilence = Data(repeating: 0, count: 3_200)
    private static let trailingSilence = Data(repeating: 0, count: 12_800)

    private func handle(_ event: VoiceActivityDetector.Event, client: BrazierClient, store: AppStore) {
        switch event {
        case .start(let preroll):
            speaking = true
            interruptAudio()
            guard destination != .local, recognition == nil, batchAvailable || streamingAvailable else { return }
            transcript = ""
            status = "Recognizing speech…"
            pendingAudio = Self.leadingSilence
            utteranceApprovalID = approval?["id"]?.string
            if useStreaming {
                let id = epoch
                let (stream, continuation) = AsyncStream<Data>.makeStream()
                upload = continuation
                continuation.yield(Self.leadingSilence)
                reading = Task { [weak self] in
                    try await client.streamTranscription(stream) { [weak self] event in
                        await self?.show(event, epoch: id)
                    }
                }
            }
            for frame in preroll { append(frame) }
        case .frame(let frame):
            append(frame)
        case .end(let valid):
            speaking = false
            guard var captured = pendingAudio else { return }
            pendingAudio = nil
            let heardApprovalID = utteranceApprovalID
            utteranceApprovalID = nil
            upload?.yield(Self.trailingSilence)
            upload?.finish()
            upload = nil
            let reader = reading
            reading = nil
            if !valid {
                reader?.cancel()
                speculativeMute = false
                status = "Listening"
                return
            }
            captured.append(Self.trailingSilence)
            let clip = VoiceFrames.wav(captured)
            let id = epoch
            recognition = Task { [weak self, weak store] in
                guard let self, let store else { return }
                defer {
                    if self.epoch == id {
                        self.recognition = nil
                        self.speculativeMute = false
                        self.status = "Listening"
                    }
                }
                do {
                    let result = try await withTaskCancellationHandler {
                        try await self.transcribe(clip, reader: reader, client: client, epoch: id)
                    } onCancel: { reader?.cancel() }
                    guard self.epoch == id, !Task.isCancelled else { return }
                    self.completeTranscript(result, heardApprovalID: heardApprovalID, client: client, store: store)
                } catch {
                    if self.epoch == id, !Task.isCancelled { self.error = error.localizedDescription }
                }
            }
        }
    }

    private func append(_ frame: [Float]) {
        guard pendingAudio != nil else { return }
        let pcm = VoiceFrames.pcm(VoiceFrames.resample(frame, from: 24_000, to: 16_000))
        pendingAudio?.append(pcm)
        upload?.yield(pcm)
    }

    private func show(_ event: TranscriptionEvent, epoch id: UUID) {
        guard epoch == id else { return }
        switch event {
        case .delta(let token):
            transcript += token
            if routing.shouldRoute(transcript, taskActive: agentBusy) && !VoiceRouting.isEcho(transcript, of: modelText) {
                speculativeMute = true
                interruptAudio()
            }
        case .status(let message): status = message
        default: break
        }
    }

    private func transcribe(_ clip: Data, reader: Task<String, Error>?, client: BrazierClient, epoch id: UUID) async throws -> String {
        let onEvent: @Sendable (TranscriptionEvent) async -> Void = { [weak self] event in await self?.show(event, epoch: id) }
        if let reader {
            do {
                let live = try await reader.value
                if !live.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return live }
                if batchAvailable { return try await client.transcribe(clip, via: "whisper.cpp", onEvent: onEvent) }
            } catch {
                try Task.checkCancellation()
                if batchAvailable { return try await client.transcribe(clip, via: "whisper.cpp", onEvent: onEvent) }
            }
            return try await client.transcribe(clip, via: "streaming-asr", onEvent: onEvent)
        }
        let engine = batchAvailable ? "whisper.cpp" : "streaming-asr"
        let text = try await client.transcribe(clip, via: engine, onEvent: onEvent)
        if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && batchAvailable && streamingAvailable {
            return try await client.transcribe(clip, via: "streaming-asr", onEvent: onEvent)
        }
        return text
    }

    private func completeTranscript(_ text: String, heardApprovalID: String?, client: BrazierClient, store: AppStore) {
        transcript = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if transcript.isEmpty { routeStatus = "No speech recognized"; return }
        if VoiceRouting.isEcho(transcript, of: modelText) { routeStatus = "Playback echo ignored"; return }
        if destination == .agent, heardApprovalID != nil || approval != nil {
            if let id = heardApprovalID, id == approval?["id"]?.string,
               let decision = VoiceRouting.approvalDecision(transcript) {
                Task { await decide(decision, client: client, expectedID: id) }
            } else { routeStatus = "Approval still pending" }
            return
        }
        guard routing.shouldRoute(transcript, taskActive: agentBusy) else {
            routeStatus = "Kept with the voice model"; return
        }
        switch destination {
        case .local: break
        case .chat:
            routeStatus = store.sendVoice(transcript) ? "Sent to Chat" : "Chat is busy or has no model"
        case .agent:
            guard !agentBusy, !store.incognito, let conversation = store.selection,
                  let session = store.selectedConversation?.agent_session_id else {
                routeStatus = agentBusy ? "The agent is already working" : "Bind an agent session to this saved conversation first"
                return
            }
            let text = transcript
            let parent = store.leaf
            routeStatus = "Sent to Agent"
            agentBusy = true
            let run = UUID().uuidString.lowercased()
            currentAgentRun = run
            currentAgentSession = session
            agentText = ""
            agentTask = Task {
                defer {
                    agentBusy = false; currentAgentRun = nil; currentAgentSession = nil; agentTask = nil
                    approval = nil
                }
                do {
                    try await client.startSpokenAgentRun(session: session, run: run, text: text)
                    let user = try await store.updateVoiceAgentMessage(
                        Message(parent: parent, role: "user", content: .string(text),
                                source: "user_voice", correlationID: run, status: "final"),
                        conversation: conversation, using: client
                    )
                    var answer: String?
                    for try await event in client.spokenAgentEvents(session: session, run: run) {
                        switch event["type"]?.string {
                        case "text-delta":
                            if event["channel"]?.string == "text" { agentText += event["delta"]?.string ?? "" }
                        case "approval-required":
                            approval = event["approval"]
                        case "approval-resolved":
                            approval = nil
                        case "message-committed":
                            let message = event["message"]
                            if message?["role"]?.string == "assistant",
                               let text = message?["content"]?.string, !text.isEmpty { answer = text }
                        case "run-completed":
                            if let answer {
                                _ = try await store.updateVoiceAgentMessage(
                                    Message(parent: user.id, role: "assistant", content: .string(answer),
                                            source: "assistant_agent", correlationID: run, status: "final"),
                                    conversation: conversation, using: client
                                )
                            }
                        case "run-failed":
                            self.error = event["error"]?.string ?? "The agent run failed."
                        default: break
                        }
                    }
                } catch { self.error = error.localizedDescription }
            }
        }
    }

    var approval: JSONValue?

    func decide(_ approved: Bool, client: BrazierClient, expectedID: String) async {
        guard let session = currentAgentSession, let run = currentAgentRun,
              let approval, approval["id"]?.string == expectedID, let location = approval["execution_location"] else { return }
        do {
            try await client.decideSpokenAgentRun(session: session, run: run, approval: expectedID,
                                                location: location, approved: approved)
            routeStatus = approved ? "Approved once" : "Denied"
        } catch { self.error = error.localizedDescription }
    }

    func cancelAgent(_ client: BrazierClient) async {
        guard let session = currentAgentSession, let run = currentAgentRun else { return }
        do { try await client.cancelSpokenAgentRun(session: session, run: run) }
        catch { self.error = error.localizedDescription }
    }
}
