import Foundation

public struct BrazierClient: Sendable {
    private let origin: URL
    private let apiKey: String?
    private let localControlKey: String?
    private let session: URLSession

    public init(origin: URL, apiKey: String? = nil, certificateSha256: String? = nil, localControlKey: String? = nil) {
        self.init(origin: origin, apiKey: apiKey, certificateSha256: certificateSha256, localControlKey: localControlKey,
                  protocolClasses: nil)
    }

    init(origin: URL, apiKey: String?, certificateSha256: String?, localControlKey: String?, protocolClasses: [AnyClass]?) {
        self.origin = origin
        self.apiKey = apiKey
        self.localControlKey = ["127.0.0.1", "[::1]", "::1"].contains(origin.host ?? "") ? localControlKey : nil
        let configuration = URLSessionConfiguration.ephemeral
        if let protocolClasses { configuration.protocolClasses = protocolClasses }
        configuration.timeoutIntervalForRequest = 90
        configuration.urlCache = nil
        configuration.httpShouldSetCookies = false
        session = URLSession(configuration: configuration,
                             delegate: ConnectionTrust(origin: origin, fingerprint: certificateSha256),
                             delegateQueue: nil)
    }

    public func request<Response: Decodable>(_ path: String, method: String = "GET",
                                             body: JSONValue? = nil) async throws -> Response {
        try JSONDecoder().decode(Response.self, from: await data(path, method: method, body: body))
    }

    @discardableResult
    public func data(_ path: String, method: String = "GET", body: JSONValue? = nil,
                     timeout: TimeInterval? = nil) async throws -> Data {
        var request = try urlRequest(path, method: method, body: body)
        if let timeout { request.timeoutInterval = timeout }
        let (data, response) = try await session.data(for: request)
        try check(response, data)
        return data
    }

    func requestIfPermitted<Response: Decodable>(_ path: String) async throws -> Response? {
        let (body, response) = try await session.data(for: urlRequest(path, method: "GET", body: nil))
        if (response as? HTTPURLResponse)?.statusCode == 403 { return nil }
        try check(response, body)
        return try JSONDecoder().decode(Response.self, from: body)
    }

    private func urlRequest(_ path: String, method: String, body: JSONValue?,
                            headers: [String: String] = [:]) throws -> URLRequest {
        guard path.hasPrefix("/"), !path.hasPrefix("//"),
              let url = URL(string: path, relativeTo: origin)?.absoluteURL,
              url.host == origin.host, url.scheme == origin.scheme, url.port == origin.port
        else { throw BrazierError.response("Invalid daemon request path.") }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let apiKey { request.setValue("Bearer \(apiKey)", forHTTPHeaderField: "Authorization") }
        if let localControlKey { request.setValue(localControlKey, forHTTPHeaderField: "X-Brazier-Local-Control") }
        if let body {
            request.httpBody = try JSONEncoder().encode(body)
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        for (name, value) in headers { request.setValue(value, forHTTPHeaderField: name) }
        return request
    }

    private func check(_ response: URLResponse, _ body: Data) throws {
        guard let http = response as? HTTPURLResponse else {
            throw BrazierError.response("The host did not return an HTTP response.")
        }
        guard 200..<300 ~= http.statusCode else {
            let payload = try? JSONDecoder().decode(JSONValue.self, from: body)
            throw BrazierError.response(payload?["error"]?["message"]?.string ?? "The host returned HTTP \(http.statusCode).")
        }
    }

    public func info(expectedIdentity: String? = nil) async throws -> DaemonInfo {
        let info: DaemonInfo = try await request("/api/v1/daemon/info")
        guard info.product == "brazier" else { throw BrazierError.response("This server is not a Brazier host.") }
        guard info.management_api.major == 1 else { throw BrazierError.incompatible(info.version) }
        if let expectedIdentity, info.daemon.instance_id != expectedIdentity { throw BrazierError.wrongIdentity }
        return info
    }

    private struct List<T: Decodable>: Decodable { let data: [T] }

    public var hasLocalControl: Bool { localControlKey != nil }

    func localControl(_ path: String, body: JSONValue? = nil) async throws -> Data {
        guard let localControlKey else { throw BrazierError.response("This operation must be authorized from the daemon host.") }
        let request = try urlRequest(path, method: "POST", body: body,
                                     headers: ["x-brazier-local-control": localControlKey])
        let (data, response) = try await session.data(for: request)
        try check(response, data)
        return data
    }

    func eventFrames(_ path: String, after: Int? = nil) -> AsyncThrowingStream<String, Error> {
        var headers = ["Accept": "text/event-stream"]
        if let after { headers["Last-Event-ID"] = String(after) }
        return streamFrames(path, method: "GET", body: nil, headers: headers)
    }

    func postEventFrames(_ path: String, body: JSONValue) -> AsyncThrowingStream<String, Error> {
        streamFrames(path, method: "POST", body: body, headers: ["Accept": "text/event-stream"])
    }

    private func streamFrames(_ path: String, method: String, body: JSONValue?,
                              headers: [String: String]) -> AsyncThrowingStream<String, Error> {
        AsyncThrowingStream { stream in
            let task = Task {
                do {
                    let request = try urlRequest(path, method: method, body: body, headers: headers)
                    let (bytes, response) = try await session.bytes(for: request)
                    if (response as? HTTPURLResponse).map({ !(200..<300 ~= $0.statusCode) }) ?? true {
                        var payload = Data()
                        for try await byte in bytes {
                            payload.append(byte)
                            if payload.count >= 65_536 { break }
                        }
                        try check(response, payload)
                    }
                    var parser = ServerEvents()
                    for try await byte in bytes {
                        if let frame = parser.consume(byte), !frame.isEmpty { stream.yield(frame) }
                    }
                    stream.finish()
                } catch {
                    stream.finish(throwing: error)
                }
            }
            stream.onTermination = { _ in task.cancel() }
        }
    }

    public func conversations(matching query: String = "") async throws -> [Conversation] {
        var components = URLComponents()
        components.path = "/api/v1/conversations"
        if !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            components.queryItems = [URLQueryItem(name: "q", value: query)]
            components.percentEncodedQuery = components.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        }
        let response: List<Conversation> = try await request(components.string ?? "/api/v1/conversations")
        return response.data
    }

    public func createConversation(title: String) async throws -> Conversation {
        try await request("/api/v1/conversations", method: "POST", body: .object(["title": .string(title)]))
    }

    public func rename(_ conversation: String, title: String) async throws {
        try await data("/api/v1/conversations/\(conversation)", method: "PATCH", body: .object(["title": .string(title)]))
    }

    public func deleteConversation(_ id: String) async throws {
        try await data("/api/v1/conversations/\(id)", method: "DELETE")
    }

    public func exportConversation(_ id: String) async throws -> Data {
        try await data("/api/v1/conversations/\(id)/export")
    }

    public func importConversation(_ bundle: Data) async throws -> Conversation {
        let payload = try JSONDecoder().decode(JSONValue.self, from: bundle)
        return try await request("/api/v1/conversations/import", method: "POST", body: payload)
    }

    public func messages(in conversation: String) async throws -> [Message] {
        let response: List<Message> = try await request("/api/v1/conversations/\(conversation)/messages")
        return response.data
    }

    public func append(_ message: Message, to conversation: String) async throws -> Message {
        var body: [String: JSONValue] = [
            "role": .string(message.role), "content": message.content,
            "parent_id": message.parent_id.map(JSONValue.string) ?? .null
        ]
        if let model = message.model { body["model"] = .string(model) }
        if let source = message.source { body["source"] = .string(source) }
        if let correlation = message.correlation_id { body["correlation_id"] = .string(correlation) }
        if let status = message.status { body["status"] = .string(status) }
        return try await request("/api/v1/conversations/\(conversation)/messages", method: "POST", body: .object(body))
    }

    public func models() async throws -> [Model] {
        let response: List<Model> = try await request("/v1/models")
        return response.data
    }

    public func downloads() async throws -> [DownloadJob] {
        let response: List<DownloadJob> = try await request("/api/v1/models/downloads")
        return response.data
    }

    public enum DownloadAction: String, Sendable { case pause, resume, cancel, dismiss }

    public func updateDownload(_ id: String, _ action: DownloadAction) async throws {
        try await data("/api/v1/models/download/\(action.rawValue)", method: "POST", body: .object(["job_id": .string(id)]))
    }

    public func cancelRuntimeBuild(_ id: String) async throws {
        try await data("/api/v1/runtimes/build/cancel-job", method: "POST", body: .object(["job_id": .string(id)]))
    }

    public func queueDownload(repo: String, file: String) async throws {
        try await data("/api/v1/models/download/queue", method: "POST", body: .object([
            "repo_id": .string(repo), "filename": .string(file), "revision": .string("main"), "engine": .string("llama.cpp")
        ]))
    }

    public struct ChatRecommendation: Decodable, Sendable {
        public let id: String
        public let label: String
        public let summary: String?
        public let bytes: UInt64?
        public let unresolved: String?
        let repo_id: String?
        let files: [String]?
        let companion_files: [String]?
        let runtime_build: JSONValue?
        let bundle_id: String?
        let parts: [BundlePart]?
        let variant: String?
        public let gated: Bool?
        public let quant: String?
        public let tight: Bool?
        public let context_tokens: Int?

        struct BundlePart: Decodable, Sendable { let bundle_id: String; let variant: String? }
        var bundles: [BundlePart] { parts ?? bundle_id.map { [.init(bundle_id: $0, variant: nil)] } ?? [] }
        public var canInstall: Bool { unresolved == nil && (files?.isEmpty == false || !bundles.isEmpty) }
    }

    public struct Recommendations: Decodable, Sendable {
        public struct Voice: Decodable, Sendable {
            public struct Model: Decodable, Identifiable, Sendable {
                public let id: String
                public let label: String
                public let kind: String
                public let repo_id: String
                public let filename: String?
                public let gated: Bool
            }
            public let models: [Model]
        }
        public let categories: [String: ChatRecommendation]
        public let voice: Voice?
        public let tier_gb: Int?
    }

    public func recommendations() async throws -> Recommendations {
        try await request("/api/v1/recommendations")
    }

    public func installRecommendation(_ recommendation: ChatRecommendation, category: String) async throws {
        guard recommendation.canInstall else { return }
        if !recommendation.bundles.isEmpty {
            let needsCatalog = recommendation.bundles.contains { $0.variant != nil || recommendation.variant != nil }
            let catalog: List<JSONValue>? = needsCatalog ? try await request("/api/v1/models/sdcpp/catalog") : nil
            for part in recommendation.bundles {
                let id = part.bundle_id
                var body: JSONValue = .object(["id": .string(id)])
                if let variant = part.variant ?? recommendation.variant {
                    guard let bundle = catalog?.data.first(where: { $0["id"]?.string == id }) else {
                        throw BrazierError.response("Recommended bundle \(id) is unavailable.")
                    }
                    body = .object(["bundle": try Self.resolveBundleVariant(variant, in: bundle)])
                }
                try await data("/api/v1/models/sdcpp/install/queue", method: "POST", body: body)
            }
            return
        }
        guard let files = recommendation.files, let repo = recommendation.repo_id else { return }
        var body: [String: JSONValue] = [
            "recommendation_id": .string(recommendation.id),
            "categories": .array([.string(category)]),
            "required_bytes": .number(Double(recommendation.bytes ?? 0)),
            "works": .array((files + (recommendation.companion_files ?? [])).map { file in
                .object(["kind": .string("gguf"), "repo_id": .string(repo),
                         "filename": .string(file), "revision": .string("main"), "engine": .string("llama.cpp")])
            })
        ]
        if case .object(var build) = recommendation.runtime_build {
            build["name"] = build.removeValue(forKey: "label")
            body["build"] = .object(build)
        }
        try await data("/api/v1/recommendations/setups", method: "POST", body: .object(body))
    }

    static func resolveBundleVariant(_ label: String, in bundle: JSONValue) throws -> JSONValue {
        guard case .object(var fields) = bundle, let id = fields["id"]?.string,
              let key = fields["key"]?.string, let components = fields["components"] else {
            throw BrazierError.response("The host returned an invalid model bundle.")
        }
        var picked: [String] = []
        var matched = false
        fields["components"] = .array(components.elements.map { component in
            guard case .object(var values) = component,
                  let variant = component["variants"]?.elements.first(where: { $0["label"]?.string == label }),
                  let path = variant["path"]?.string else { return component }
            matched = true
            if variant["in_place"] != .bool(true) { picked.append(label) }
            values["path"] = .string(path)
            if let repository = variant["repo_id"]?.string, !repository.isEmpty { values["repo_id"] = .string(repository) }
            for field in ["flag", "approx_bytes"] {
                if let value = variant[field], value != .null { values[field] = value }
            }
            return .object(values)
        })
        guard matched else { throw BrazierError.response("Recommended variant \(label) is unavailable for \(id).") }
        if !picked.isEmpty {
            let slug = picked.joined(separator: "-").lowercased()
                .replacingOccurrences(of: "[^a-z0-9]+", with: "-", options: .regularExpression)
                .trimmingCharacters(in: CharacterSet(charactersIn: "-"))
            fields["id"] = .string("\(id)-\(slug)")
            fields["key"] = .string("\(key)-\(slug)")
        }
        return .object(fields)
    }

    public func installVoiceModel(_ model: Recommendations.Voice.Model) async throws {
        if model.kind == "whisper", let filename = model.filename {
            try await data("/api/v1/models/download/queue", method: "POST", body: .object([
                "repo_id": .string(model.repo_id), "filename": .string(filename), "engine": .string("whisper.cpp")
            ]))
        } else if model.kind == "personaplex" {
            try await data("/api/v1/models/download/queue/snapshot/personaplex", method: "POST",
                           body: .object(["repo_id": .string(model.repo_id)]))
        }
    }

    public func recommendationSetups() async throws -> [RecommendationSetup] {
        let response: List<RecommendationSetup> = try await request("/api/v1/recommendations/setups")
        return response.data
    }

    public func cancelSetup(_ id: String) async throws {
        try await data("/api/v1/recommendations/setups/\(id)/cancel", method: "POST")
    }

    public func clearFinishedDownloads() async throws {
        try await data("/api/v1/models/downloads/finished", method: "DELETE")
    }

    public struct Hardware: Decodable, Sendable {
        public let os: String
        public let architecture: String
        public let memory_bytes: Int64?
        public let recommended_target: String
        public let gpu: String?
        public let logical_cpus: Int?
        public let usable_model_memory_bytes: Int64?
        public let targets: [Target]?

        public struct Target: Decodable, Sendable, Identifiable {
            public let id: String
            public let name: String
            public let available: Bool
            public let recommended: Bool
            public let managed_install: Bool
            public let detail: String
        }

        /// The platform tag source builds are gated on, e.g. `macos-arm64`.
        public var platform: String {
            "\(os)-\(architecture == "aarch64" || architecture == "arm64" ? "arm64" : architecture == "x86_64" ? "x64" : architecture)"
        }
    }

    public struct Toolchain: Decodable, Sendable {
        public struct OS: Decodable, Sendable { public let family: String }
        public struct Tool: Decodable, Identifiable, Sendable {
            public let id: String
            public let label: String
            public let available: Bool
            public let install_hint: String?
            public let required_for: String?
        }
        public struct Platforms: Decodable, Sendable {
            public let mlx: Bool?
            public let streaming_asr: Bool?
        }
        public let tools: [Tool]
        public let os: OS
        public let platforms: Platforms?
        /// What the host printed while installing prerequisites.
        public var output: String?
        public var canInstallPrerequisites: Bool { os.family == "macos" && tools.contains { !$0.available } }
    }

    public func hardware() async throws -> Hardware { try await request("/api/v1/hardware") }

    public func toolchain(_ needs: [String: Bool], install: Bool = false) async throws -> Toolchain {
        if install {
            struct Result: Decodable { let status: Toolchain; let output: String? }
            let result: Result = try await request("/api/v1/toolchain", method: "POST",
                                                   body: .object(needs.mapValues(JSONValue.bool)))
            var status = result.status
            status.output = result.output
            return status
        }
        let query = needs.sorted(by: { $0.key < $1.key }).map { "\($0.key)=\($0.value)" }.joined(separator: "&")
        return try await request("/api/v1/toolchain?\(query)")
    }

    public func hasHuggingFaceToken() async throws -> Bool {
        struct Status: Decodable { let configured: Bool }
        let value: Status = try await request("/api/v1/huggingface/token")
        return value.configured
    }

    public func saveHuggingFaceToken(_ token: String) async throws {
        try await data("/api/v1/huggingface/token", method: "PUT", body: .object(["token": .string(token)]))
    }

    public func saveWorkspaceModes(_ modes: [String: Bool]) async throws {
        try await data("/api/v1/preferences/workspace", method: "PUT", body: .object(["modes": .object(modes.mapValues(JSONValue.bool))]))
    }

    public func workspaceModes() async throws -> [String: Bool] {
        struct Modes: Decodable { let modes: [String: Bool] }
        let result: Modes = try await request("/api/v1/preferences/workspace")
        return result.modes
    }

    public func upload(_ bytes: Data, name: String, mimeType: String, draft: UUID? = nil) async throws -> Blob {
        try await request("/api/v1/blobs", method: "POST",
                          body: Self.blobUploadBody(bytes, name: name, mimeType: mimeType, draft: draft))
    }

    static func blobUploadBody(_ bytes: Data, name: String, mimeType: String, draft: UUID?) -> JSONValue {
        var body: [String: JSONValue] = [
            "filename": .string(name), "mime_type": .string(mimeType), "data_base64": .string(bytes.base64EncodedString())
        ]
        if let draft { body["draft_id"] = .string(draft.uuidString) }
        return .object(body)
    }

    public func releaseBlobDraft(_ draft: UUID) async throws {
        try await data("/api/v1/blobs/drafts/\(draft.uuidString)", method: "DELETE")
    }

    public func blob(_ hash: String) async throws -> Data {
        try await data("/api/v1/blobs/\(hash)")
    }

    public func generate(_ modality: GenerationModality, body: JSONValue) async throws -> GenerationResult {
        var request = try urlRequest("/api/v1/generate/\(modality.rawValue)", method: "POST", body: body)
        request.timeoutInterval = 86_400
        let (bytes, response) = try await session.data(for: request)
        try check(response, bytes)
        return try JSONDecoder().decode(GenerationResult.self, from: bytes)
    }

    public func voiceSocket(_ voice: VoiceSession, prompt: String) throws -> URLSessionWebSocketTask {
        guard voice.ws_url == "/api/v1/voice/sessions/\(voice.id)/stream",
              var components = URLComponents(url: try urlRequest(voice.ws_url, method: "GET", body: nil).url!,
                                             resolvingAgainstBaseURL: false)
        else { throw BrazierError.response("Invalid voice stream path.") }
        components.scheme = origin.scheme == "https" ? "wss" : "ws"
        components.queryItems = [.init(name: "text_prompt", value: prompt),
                                 .init(name: "voice_prompt", value: voice.voice_prompt ?? "NATF2.pt")]
        components.percentEncodedQuery = components.percentEncodedQuery?.replacingOccurrences(of: "+", with: "%2B")
        guard let url = components.url else { throw BrazierError.response("Invalid voice stream URL.") }
        var request = URLRequest(url: url)
        if let protocolName = voice.ws_protocol {
            request.setValue(protocolName, forHTTPHeaderField: "Sec-WebSocket-Protocol")
        }
        return session.webSocketTask(with: request)
    }

    public func streamTranscription(_ frames: AsyncStream<Data>,
                                    onEvent: @escaping @Sendable (TranscriptionEvent) async -> Void) async throws -> String {
        struct Created: Decodable { let id: UUID }
        let created: Created = try await request("/v1/audio/transcriptions/sessions", method: "POST",
                                                 body: .object(["sample_rate": .number(16_000)]))
        let path = "/v1/audio/transcriptions/sessions/\(created.id.uuidString.lowercased())"
        var input: InputStream?
        var output: OutputStream?
        Stream.getBoundStreams(withBufferSize: 32 * 1024, inputStream: &input, outputStream: &output)
        guard let input, let output else { throw BrazierError.response("Could not open an audio upload stream.") }
        var upload = try urlRequest(path + "/audio", method: "POST", body: nil,
                                    headers: ["Content-Type": "application/octet-stream"])
        upload.httpBodyStream = input
        let streamedRequest = upload
        let writer = PCMUpload(output: output)
        let writerTask = Task.detached { try await writer.write(frames) }
        defer { writerTask.cancel() }
        async let sent: Void = sendPCM(streamedRequest)
        async let text = readTranscriptionEvents(path + "/events", onEvent: onEvent)
        do {
            try await sent
            try await writerTask.value
            return try await text
        } catch {
            writerTask.cancel()
            throw error
        }
    }

    private func sendPCM(_ request: URLRequest) async throws {
        let (data, response) = try await session.data(for: request)
        try check(response, data)
    }

    func readTranscriptionEvents(_ path: String, method: String = "GET", body: JSONValue? = nil,
                                 onEvent: @escaping @Sendable (TranscriptionEvent) async -> Void) async throws -> String {
        let request = try urlRequest(path, method: method, body: body, headers: ["Accept": "text/event-stream"])
        let (bytes, response) = try await session.bytes(for: request)
        if let http = response as? HTTPURLResponse, !(200..<300 ~= http.statusCode) {
            var body = Data()
            for try await byte in bytes {
                body.append(byte)
                if body.count >= 65_536 { break }
            }
            try check(response, body)
        }
        var parser = ServerEvents()
        for try await byte in bytes {
            guard let frame = parser.consume(byte), let event = TranscriptionEvent(frame: frame) else { continue }
            switch event {
            case .failed(let message): throw BrazierError.response(message)
            case .done(let text): return text
            default: await onEvent(event)
            }
        }
        throw BrazierError.incompleteStream
    }

    public func spokenAgentEvents(session id: String, run: String) -> AsyncThrowingStream<JSONValue, Error> {
        AsyncThrowingStream { stream in
            let task = Task {
                do {
                    let request = try urlRequest("/api/v1/agent/sessions/\(id)/runs/\(run)/events", method: "GET",
                                                 body: nil, headers: ["Accept": "text/event-stream"])
                    let (bytes, response) = try await session.bytes(for: request)
                    if let http = response as? HTTPURLResponse, !(200..<300 ~= http.statusCode) {
                        var data = Data()
                        for try await byte in bytes {
                            data.append(byte)
                            if data.count >= 65_536 { break }
                        }
                        try check(response, data)
                    }
                    var parser = ServerEvents()
                    for try await byte in bytes {
                        guard let frame = parser.consume(byte) else { continue }
                        let event = try JSONDecoder().decode(JSONValue.self, from: Data(frame.utf8))
                        stream.yield(event)
                        if ["run-completed", "run-failed", "run-cancelled", "run-interrupted"].contains(event["type"]?.string ?? "") {
                            stream.finish()
                            return
                        }
                    }
                    throw BrazierError.incompleteStream
                } catch { stream.finish(throwing: error) }
            }
            stream.onTermination = { _ in task.cancel() }
        }
    }

    public func discardBlob(_ hash: String) async throws {
        try await data("/api/v1/blobs/\(hash)", method: "DELETE")
    }

    public func cancelTurn(in conversation: String) async throws {
        try await data("/api/v1/conversations/\(conversation)/turn/cancel", method: "POST")
    }

    public func preview(_ invite: PairingInvite) async throws -> PairingPreview {
        let result: PairingPreview = try await request("/api/v1/auth/pairings/\(invite.pairingId)/preview",
                                                        method: "POST", body: .object(["code": .string(invite.code)]))
        guard result.pairing.id == invite.pairingId else { throw BrazierError.wrongIdentity }
        return result
    }

    public func verifyPairingOrigin(expectedIdentity: String) async throws {
        struct Probe: Decodable { let instance_id: String }
        let probe: Probe = try await request("/api/v1/auth/pairings/00000000-0000-0000-0000-000000000000/preview",
                                             method: "POST", body: .object(["code": .string("")]))
        guard probe.instance_id == expectedIdentity else { throw BrazierError.wrongIdentity }
    }

    public func createInvite(origin: URL, pin: String?, host: DaemonInfo.Identity, name: String,
                             scopes: [String], user: String? = nil) async throws -> PairingInvite {
        try await BrazierClient(origin: origin, certificateSha256: pin).verifyPairingOrigin(expectedIdentity: host.instance_id)
        struct Created: Decodable { let pairing: PairingPreview.Pairing; let code: String }
        var body: [String: JSONValue] = [
            "client_name": .string(name), "scopes": .array(scopes.map(JSONValue.string)), "ttl_seconds": .number(300)
        ]
        if let user { body["user_id"] = .string(user) }
        let created: Created = try await request("/api/v1/auth/pairings", method: "POST", body: .object(body))
        return PairingInvite(origin: origin, hostName: host.display_name, pairing: created.pairing, code: created.code, pin: pin)
    }

    public func pairingRequests() async throws -> [PairingPreview.Pairing] {
        let response: List<PairingPreview.Pairing> = try await request("/api/v1/auth/pairings")
        return response.data
    }

    public func pairedDevices() async throws -> [PairedDevice] {
        let response: List<PairedDevice> = try await request("/api/v1/auth/clients")
        return response.data
    }

    public func cancelPairing(_ pairing: PairingPreview.Pairing) async throws {
        try await data("/api/v1/auth/pairings/\(pairing.id)", method: "DELETE")
    }

    public func revokeDevice(_ device: PairedDevice) async throws {
        try await data("/api/v1/auth/clients/\(device.id)", method: "DELETE")
    }

    public func claim(_ invite: PairingInvite, expectedIdentity: String) async throws -> String {
        struct Claim: Decodable { let api_key: String }
        let result: Claim = try await request("/api/v1/auth/pairings/\(invite.pairingId)/claim", method: "POST", body: .object([
            "code": .string(invite.code), "expected_daemon_instance_id": .string(expectedIdentity),
            "client_name": .string(PairingNetwork.deviceName)
        ]))
        guard !result.api_key.isEmpty else { throw BrazierError.response("The host did not provide a pairing credential.") }
        return result.api_key
    }

    /// Streams a long operation's progress events until it finishes or fails.
    public func progress(_ path: String, body: JSONValue) -> AsyncThrowingStream<ProgressEvent, Error> {
        AsyncThrowingStream { stream in
            let task = Task {
                do {
                    let request = try urlRequest(path, method: "POST", body: body, headers: ["Accept": "text/event-stream"])
                    let (bytes, response) = try await session.bytes(for: request)
                    if let http = response as? HTTPURLResponse, !(200..<300 ~= http.statusCode) {
                        var payload = Data()
                        for try await byte in bytes {
                            payload.append(byte)
                            if payload.count >= 65_536 { break }
                        }
                        try check(response, payload)
                    }
                    var parser = ServerEvents()
                    for try await byte in bytes {
                        guard let frame = parser.consume(byte), !frame.isEmpty else { continue }
                        if frame == "[DONE]" { break }
                        let event = try JSONDecoder().decode(ProgressEvent.self, from: Data(frame.utf8))
                        stream.yield(event)
                        if let error = event.error { throw BrazierError.progress(error, event.result) }
                        if event.isTerminal { stream.finish(); return }
                    }
                    throw BrazierError.response("The operation ended without a completion event.")
                } catch {
                    stream.finish(throwing: error)
                }
            }
            stream.onTermination = { _ in task.cancel() }
        }
    }

    public struct HostTurn: Sendable {
        public let conversation: String
        public let parent: String
        public init(conversation: String, parent: String) { self.conversation = conversation; self.parent = parent }
    }

    public enum ChatEvent: Sendable {
        case text(String), reasoning(String), tool(ToolTrace), status(String, phase: String?), saved([Message])
    }

    private struct Chunk: Decodable {
        struct Choice: Decodable {
            struct Delta: Decodable { let content: String?; let reasoning_content: String? }
            let delta: Delta?
        }
        struct Extension: Decodable {
            struct Status: Decodable { let phase: String?; let message: String }
            let load: Status?
            let tool_call: ToolTrace?
            let saved_messages: [Message]?
        }
        struct ErrorPayload: Decodable { let message: String }
        let choices: [Choice]?
        let brazier: Extension?
        let error: ErrorPayload?
    }

    /// What a chat turn may use beyond the model itself.
    public struct ChatOptions: Sendable {
        public var tools: [String]
        public var memory: Bool
        public var toolChoice: String?
        public var enableReasoning: Bool?
        public var maxTokens: Int?
        public init(tools: [String] = [], memory: Bool = false, toolChoice: String? = nil,
                    enableReasoning: Bool? = nil, maxTokens: Int? = nil) {
            self.tools = tools
            self.memory = memory
            self.toolChoice = toolChoice
            self.enableReasoning = enableReasoning
            self.maxTokens = maxTokens
        }
    }

    public func chat(_ messages: [Message], model: String, turn: HostTurn?,
                     options: ChatOptions = ChatOptions()) -> AsyncThrowingStream<ChatEvent, Error> {
        AsyncThrowingStream { stream in
            let task = Task {
                do {
                    var headers = ["x-brazier-mode": "chat", "Accept": "text/event-stream"]
                    if let turn {
                        headers["x-brazier-conversation"] = turn.conversation
                        headers["x-brazier-parent-message"] = turn.parent
                    }
                    var fields: [String: JSONValue] = [
                        "model": .string(model), "stream": .bool(true),
                        "messages": .array(messages.filter {
                            $0.status != "superseded" && $0.metadata?["generated_media_display"] != .bool(true)
                        }.map(\.completionMessage))
                    ]
                    if !options.tools.isEmpty {
                        fields["builtin_tools"] = .bool(true)
                        fields["builtin_tool_names"] = .array(options.tools.map(JSONValue.string))
                    }
                    if options.memory, let turn {
                        fields["brazier_memory"] = .object(["source_conversation_id": .string(turn.conversation),
                                                           "source_message_id": .string(turn.parent)])
                    } else if options.memory {
                        fields["brazier_memory"] = .object([:])
                    }
                    if let choice = options.toolChoice {
                        fields["tool_choice"] = .string(choice)
                    } else if !options.tools.isEmpty || options.memory {
                        fields["tool_choice"] = .string("auto")
                    }
                    if let enableReasoning = options.enableReasoning {
                        fields["enable_reasoning"] = .bool(enableReasoning)
                    }
                    if let maxTokens = options.maxTokens {
                        fields["max_tokens"] = .number(Double(maxTokens))
                    }
                    let body: JSONValue = .object(fields)
                    let request = try urlRequest("/v1/chat/completions", method: "POST", body: body, headers: headers)
                    let (bytes, response) = try await session.bytes(for: request)
                    if let http = response as? HTTPURLResponse, !(200..<300 ~= http.statusCode) {
                        var payload = Data()
                        for try await byte in bytes {
                            payload.append(byte)
                            if payload.count >= 65_536 { break }
                        }
                        try check(response, payload)
                    }
                    var parser = ServerEvents()
                    let decoder = JSONDecoder()
                    for try await byte in bytes {
                        guard let frame = parser.consume(byte), !frame.isEmpty else { continue }
                        if frame == "[DONE]" { stream.finish(); return }
                        let chunk = try decoder.decode(Chunk.self, from: Data(frame.utf8))
                        if let error = chunk.error { throw BrazierError.response(error.message) }
                        if let load = chunk.brazier?.load { stream.yield(.status(load.message, phase: load.phase)) }
                        if let saved = chunk.brazier?.saved_messages { stream.yield(.saved(saved)) }
                        if let text = chunk.choices?.first?.delta?.content { stream.yield(.text(text)) }
                        if let reasoning = chunk.choices?.first?.delta?.reasoning_content { stream.yield(.reasoning(reasoning)) }
                        if let call = chunk.brazier?.tool_call { stream.yield(.tool(call)) }
                    }
                    throw BrazierError.incompleteStream
                } catch {
                    stream.finish(throwing: error)
                }
            }
            stream.onTermination = { _ in task.cancel() }
        }
    }

    public func computerCompletion(_ messages: [JSONValue], model: String, tool: JSONValue?)
        -> AsyncThrowingStream<ComputerModelEvent, Error> {
        AsyncThrowingStream { stream in
            let task = Task {
                do {
                    var body: [String: JSONValue] = ["model": .string(model), "messages": .array(messages), "stream": .bool(true)]
                    if let tool { body["tools"] = .array([tool]); body["tool_choice"] = .string("auto") }
                    let request = try urlRequest("/v1/chat/completions", method: "POST", body: .object(body),
                                                 headers: ["Accept": "text/event-stream", "x-brazier-mode": "computer"])
                    let (bytes, response) = try await session.bytes(for: request)
                    if (response as? HTTPURLResponse).map({ !(200..<300 ~= $0.statusCode) }) ?? true {
                        var payload = Data()
                        for try await byte in bytes {
                            payload.append(byte)
                            if payload.count >= 65_536 { break }
                        }
                        try check(response, payload)
                    }
                    var parser = ServerEvents()
                    for try await byte in bytes {
                        guard let frame = parser.consume(byte), !frame.isEmpty else { continue }
                        if frame == "[DONE]" { stream.finish(); return }
                        let value = try JSONDecoder().decode(JSONValue.self, from: Data(frame.utf8))
                        if let error = value["error"]?["message"]?.string { throw BrazierError.response(error) }
                        guard let delta = value["choices"]?.elements.first?["delta"] else { continue }
                        if let text = delta["content"]?.string { stream.yield(.text(text)) }
                        if let reasoning = delta["reasoning_content"]?.string { stream.yield(.reasoning(reasoning)) }
                        for call in delta["tool_calls"]?.elements ?? [] {
                            guard case .number(let index) = call["index"], (0...31).contains(index) else { continue }
                            let function = call["function"]
                            stream.yield(.tool(index: Int(index), name: function?["name"]?.string,
                                               arguments: function?["arguments"]?.string))
                        }
                    }
                    throw BrazierError.incompleteStream
                } catch { stream.finish(throwing: error) }
            }
            stream.onTermination = { _ in task.cancel() }
        }
    }
}
