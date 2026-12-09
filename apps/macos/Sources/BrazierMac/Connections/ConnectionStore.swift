import BrazierKit
import Foundation
import Security

/// The same local helper as Electron owns profile metadata and Keychain entries.
/// Private stdin/stdout pipes keep credentials out of process arguments.
struct ConnectionStore {
    private struct SharedProfile: Codable {
        var id: String
        var name: String
        var baseUrl: String
        var apiKey: String?
        var daemonInstanceId: String?
        var certificateSha256: String?
        var agentOnThisComputer = false
        var followsHostName = false

        var profile: ConnectionProfile? {
            guard let origin = URL(string: baseUrl) else { return nil }
            return ConnectionProfile(id: id, name: name, origin: origin,
                                     certificateSha256: certificateSha256, instanceID: daemonInstanceId)
        }
    }

    private struct SharedResponse: Decodable {
        let profiles: [SharedProfile]
        let importedSources: [String]
    }

    private func request(_ operation: [String: JSONValue]) throws -> SharedResponse {
        let process = Process()
        let override = ProcessInfo.processInfo.environment["BRAZIER_DAEMON_PATH"]
        guard let executable = override.map({ URL(fileURLWithPath: $0) })
            ?? Bundle.main.url(forAuxiliaryExecutable: "brazierd")
        else { throw BrazierError.response("The brazierd executable is missing from this application.") }
        process.executableURL = executable
        process.arguments = ["--data-dir", LocalDaemon.defaultDirectory.path, "desktop-connections"]
        let input = Pipe(), output = Pipe(), errors = Pipe()
        process.standardInput = input
        process.standardOutput = output
        process.standardError = errors
        try process.run()
        try input.fileHandleForWriting.write(contentsOf: JSONEncoder().encode(operation))
        try input.fileHandleForWriting.close()
        let data = output.fileHandleForReading.readDataToEndOfFile()
        let diagnostics = errors.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            throw BrazierError.response(String(data: diagnostics, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines)
                                        ?? "Could not open shared remote connections. Unlock Keychain and retry.")
        }
        return try JSONDecoder().decode(SharedResponse.self, from: data)
    }

    func saved() throws -> [ConnectionProfile] {
        let shared = try request(["operation": .string("list")])
        if !shared.importedSources.contains("native-v1") {
            let data = UserDefaults.standard.data(forKey: "remoteProfiles")
            let legacy = try data.map { try JSONDecoder().decode([ConnectionProfile].self, from: $0) } ?? []
            let profiles = try legacy.compactMap { profile -> SharedProfile? in
                guard let origin = profile.origin else { return nil }
                return SharedProfile(id: profile.id, name: String(profile.name.prefix(80)), baseUrl: origin.absoluteString,
                                     apiKey: try legacyKey(id: profile.id), daemonInstanceId: profile.instanceID,
                                     certificateSha256: profile.certificateSha256)
            }
            let payload = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(profiles))
            let imported = try request(["operation": .string("import"), "source": .string("native-v1"), "profiles": payload])
            return imported.profiles.compactMap(\.profile)
        }
        return shared.profiles.compactMap(\.profile)
    }

    func save(_ profile: ConnectionProfile, key: String?) throws {
        guard let origin = profile.origin else { return }
        var shared = try request(["operation": .string("list")]).profiles.first { $0.id == profile.id }
            ?? SharedProfile(id: profile.id, name: profile.name, baseUrl: origin.absoluteString)
        shared.name = profile.name
        shared.baseUrl = origin.absoluteString
        shared.apiKey = key
        shared.daemonInstanceId = profile.instanceID
        shared.certificateSha256 = profile.certificateSha256
        let payload = try JSONDecoder().decode(JSONValue.self, from: JSONEncoder().encode(shared))
        _ = try request(["operation": .string("upsert"), "profile": payload])
    }

    func key(id: String) throws -> String? {
        try request(["operation": .string("list")]).profiles.first { $0.id == id }?.apiKey
    }

    func remove(id: String) throws {
        _ = try request(["operation": .string("delete"), "id": .string(id)])
    }

    private func legacyKey(id: String) throws -> String? {
        let query: [String: Any] = [kSecClass as String: kSecClassGenericPassword,
                                   kSecAttrService as String: "com.brazier.macos.remote",
                                   kSecAttrAccount as String: id, kSecReturnData as String: true]
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw BrazierError.response("Could not read the remote credential from Keychain (\(status)).")
        }
        return String(data: data, encoding: .utf8)
    }
}
