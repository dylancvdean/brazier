import BrazierKit
import Darwin
import Foundation

@MainActor
final class LocalDaemon {
    private struct Ready: Decodable {
        let product: String
        let address: String
        let api_key: String?
        let local_control_key: String?
        let tls_certificate_sha256: String?
        let boot_id: String
        let pid: Int32
        let version: String
        let management_api: DaemonInfo.APIVersion
    }

    private struct Health: Decodable {
        let status: String
        let boot_id: String?
    }

    private var owned: Process?
    /// The data directory's TLS certificate, which pairing invitations pin.
    private(set) var certificateSha256: String?
    private var pending: Task<BrazierClient, Error>?

    static let defaultDirectory = ProcessInfo.processInfo.environment["BRAZIER_DATA_DIR"].map { URL(fileURLWithPath: $0) }
        ?? FileManager.default.homeDirectoryForCurrentUser.appending(path: "Library/Application Support/Brazier")
    let directory = LocalDaemon.defaultDirectory

    func connection() async throws -> BrazierClient {
        if let pending { return try await pending.value }
        let task = Task { try await startOrDiscover() }
        pending = task
        defer { pending = nil }
        return try await task.value
    }

    private func startOrDiscover() async throws -> BrazierClient {
        if let running = try await discover() { return running }
        if owned?.isRunning != true {
            let process = Process()
            let override = ProcessInfo.processInfo.environment["BRAZIER_DAEMON_PATH"]
            guard let executable = override.map({ URL(fileURLWithPath: $0) })
                ?? Bundle.main.url(forAuxiliaryExecutable: "brazierd")
            else { throw BrazierError.response("The brazierd executable is missing from this application.") }
            process.executableURL = executable
            var settings = ServerSettings.load()
            process.arguments = ["--desktop", "--data-dir", directory.path] + settings.daemonArguments
            var keyInput: Pipe?
            var environment = ProcessInfo.processInfo.environment
            if environment["BRAZIER_CHROMIUM_PATH"] == nil {
                environment["BRAZIER_CHROMIUM_PATH"] = DesktopAuthority.chromiumExecutable()
            }
            process.environment = environment
            if settings.requiresKey {
                // The app's own connection needs a credential too, so mint one that stays
                // stable across restarts when nothing has been named yet.
                if settings.keys.isEmpty {
                    let key = ServerSettings.Key(id: UUID().uuidString, name: "Auto-generated", createdAt: .now)
                    try ServerKeychain.store(ServerKeychain.generate(), for: key.id)
                    settings.keys = [key]
                    settings.save()
                }
                keyInput = Pipe()
            }
            if let keyInput { process.standardInput = keyInput } else { process.standardInput = FileHandle.nullDevice }
            process.standardOutput = FileHandle.nullDevice
            process.standardError = FileHandle.standardError
            let credentials = try settings.requiresKey ? settings.keys.compactMap { try ServerKeychain.value(for: $0.id) } : []
            if settings.requiresKey && credentials.isEmpty {
                throw BrazierError.response("The server API keys are missing from Keychain. Create a new key in Manage → OpenAI Server.")
            }
            try process.run()
            if let keyInput {
                try keyInput.fileHandleForWriting.write(contentsOf: Data((credentials.joined(separator: "\n") + "\n").utf8))
                try keyInput.fileHandleForWriting.close()
            }
            owned = process
        }
        let clock = ContinuousClock()
        let deadline = clock.now.advanced(by: .seconds(20))
        while clock.now < deadline {
            try Task.checkCancellation()
            if let connected = try await discover() { return connected }
            if let owned, !owned.isRunning, owned.terminationStatus != 73 {
                throw BrazierError.response("The bundled Brazier daemon stopped during startup (status \(owned.terminationStatus)).")
            }
            try await Task.sleep(for: .milliseconds(120))
        }
        throw BrazierError.response("Could not connect to the local daemon. If another Brazier app or service is using this data directory, quit it and retry.")
    }

    private func readReady() -> Ready? {
        let path = directory.appending(path: "desktop-ready.json").path
        let descriptor = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else { return nil }
        let file = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        var info = stat()
        guard fstat(descriptor, &info) == 0,
              (info.st_mode & S_IFMT) == S_IFREG, (info.st_mode & 0o077) == 0,
              info.st_uid == getuid(), info.st_size <= 8192,
              let data = try? file.read(upToCount: 8192) else { return nil }
        return try? JSONDecoder().decode(Ready.self, from: data)
    }

    private func discover() async throws -> BrazierClient? {
        guard let ready = readReady(), ready.product == "brazier",
              UUID(uuidString: ready.boot_id) != nil,
              ready.address.range(of: #"^http://(?:127\.0\.0\.1|\[::1\]):[1-9][0-9]{0,4}$"#, options: .regularExpression) != nil,
              let url = URL(string: ready.address), let port = url.port, port <= 65535,
              ready.api_key.map({ $0.range(of: #"^brazier_\w+$"#, options: .regularExpression) != nil }) ?? true
        else { return nil }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 1
        configuration.timeoutIntervalForResource = 2
        let session = URLSession(configuration: configuration)
        defer { session.finishTasksAndInvalidate() }
        let healthURL = url.appending(path: "health")
        guard let (data, response) = try? await session.data(from: healthURL), response.url == healthURL,
              let health = try? JSONDecoder().decode(Health.self, from: data),
              health.status == "healthy", health.boot_id == ready.boot_id else { return nil }
        guard ready.management_api.major == 1 else { throw BrazierError.incompatible(ready.version) }
        let client = BrazierClient(origin: url, apiKey: ready.api_key, localControlKey: ready.local_control_key)
        let info = try await client.info()
        guard info.boot_id == ready.boot_id else { return nil }
        certificateSha256 = ready.tls_certificate_sha256
        return client
    }

    /// Whether this app started the running host and so may restart it.
    var ownsHost: Bool { owned?.isRunning == true }

    /// Relaunches the host this app owns so new listener settings apply.
    func restart() async throws -> BrazierClient {
        guard let process = owned, process.isRunning else {
            throw BrazierError.response("Another Brazier app started this host. Quit it, then reopen Brazier Native to change server settings.")
        }
        pending?.cancel()
        process.terminate()
        let clock = ContinuousClock()
        let deadline = clock.now.advanced(by: .seconds(15))
        while process.isRunning, clock.now < deadline { try await Task.sleep(for: .milliseconds(100)) }
        if process.isRunning { throw BrazierError.response("The host did not stop in time. Try again.") }
        owned = nil
        return try await connection()
    }

    func shutdown() {
        pending?.cancel()
        if let owned, owned.isRunning { owned.terminate() }
    }
}
