import BrazierKit
import Foundation
import Security

struct ConnectionStore {
    private let service = "com.brazier.macos.remote"

    func saved() -> [ConnectionProfile] {
        guard let data = UserDefaults.standard.data(forKey: "remoteProfiles"),
              let profiles = try? JSONDecoder().decode([ConnectionProfile].self, from: data) else { return [] }
        return profiles
    }

    func write(_ profiles: [ConnectionProfile]) throws {
        UserDefaults.standard.set(try JSONEncoder().encode(profiles), forKey: "remoteProfiles")
    }

    private func query(_ id: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: id]
    }

    func saveKey(_ key: String, id: String) throws {
        let data = Data(key.utf8)
        let attributes = [kSecValueData as String: data]
        var status = SecItemUpdate(query(id) as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query(id).merging(attributes, uniquingKeysWith: { _, latest in latest }) as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw BrazierError.response("Could not save the remote credential in Keychain (\(status)).") }
    }

    func key(id: String) throws -> String? {
        var lookup = query(id)
        lookup[kSecReturnData as String] = true
        var result: CFTypeRef?
        let status = SecItemCopyMatching(lookup as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = result as? Data else {
            throw BrazierError.response("Could not read the remote credential from Keychain (\(status)).")
        }
        return String(data: data, encoding: .utf8)
    }

    func deleteKey(id: String) {
        SecItemDelete(query(id) as CFDictionary)
    }
}
