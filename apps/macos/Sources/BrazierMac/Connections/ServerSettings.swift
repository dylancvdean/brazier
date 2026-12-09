import BrazierKit
import Foundation
import Security

/// How this Mac's own Brazier host listens for other apps. Only the key
/// values are secret; they live in Keychain, never in preferences.
struct ServerSettings: Codable, Equatable {
    struct Key: Codable, Identifiable, Equatable {
        var id: String
        var name: String
        var createdAt: Date
    }

    var enabled = false
    var port = 7614
    var apiKeyEnabled = true
    var localhostOnly = true
    var allowInsecureRemote = false
    var jitLoading = true
    var keys: [Key] = []

    /// Whether the host binds a network listener at launch.
    var listening: Bool { enabled }
    var requiresKey: Bool { enabled && (!localhostOnly || apiKeyEnabled) }
    var baseURL: String {
        enabled ? "\(localhostOnly ? "http://127.0.0.1" : "https://<this-mac>"):\(port)/v1" : "Private to Brazier Native"
    }

    private static let defaultsKey = "serverSettings"

    static func load() -> ServerSettings {
        guard let data = UserDefaults.standard.data(forKey: defaultsKey),
              var settings = try? JSONDecoder().decode(ServerSettings.self, from: data) else { return ServerSettings() }
        if !(1...65535).contains(settings.port) { settings.port = 7614 }
        // Never trust a stored combination that would expose an unauthenticated host.
        if !settings.localhostOnly { settings.apiKeyEnabled = true } else { settings.allowInsecureRemote = false }
        return settings
    }

    func save() {
        if let data = try? JSONEncoder().encode(self) { UserDefaults.standard.set(data, forKey: Self.defaultsKey) }
    }

    /// Arguments that follow `--desktop --data-dir …` for this configuration.
    var daemonArguments: [String] {
        guard listening else { return [] }
        var arguments = ["--host", localhostOnly ? "127.0.0.1" : "0.0.0.0", "--port", String(port)]
        arguments.append(requiresKey ? "--api-keys-stdin" : "--no-auth")
        if !localhostOnly && allowInsecureRemote { arguments.append("--allow-insecure-remote") }
        arguments += ["--jit-loading", String(jitLoading)]
        return arguments
    }
}

enum ServerKeychain {
    private static let service = "com.brazier.macos.server-keys"

    static func value(for id: String) throws -> String? {
        let query: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
                                    kSecAttrAccount as String: id, kSecReturnData as String: true]
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw BrazierError.response("Could not read the API key from Keychain (\(status)).")
        }
        return String(data: data, encoding: .utf8)
    }

    static func store(_ value: String, for id: String) throws {
        let base: [String: Any] = [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
                                   kSecAttrAccount as String: id]
        SecItemDelete(base as CFDictionary)
        var item = base
        item[kSecValueData as String] = Data(value.utf8)
        item[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(item as CFDictionary, nil)
        guard status == errSecSuccess else { throw BrazierError.response("Could not save the API key to Keychain (\(status)).") }
    }

    static func remove(_ id: String) {
        SecItemDelete([kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service,
                       kSecAttrAccount as String: id] as CFDictionary)
    }

    static func generate() -> String {
        var bytes = [UInt8](repeating: 0, count: 32)
        _ = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
        return "brazier_" + bytes.map { String(format: "%02x", $0) }.joined()
    }
}
