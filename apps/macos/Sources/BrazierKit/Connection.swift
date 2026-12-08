import CryptoKit
import Foundation
import Security

public enum BrazierError: LocalizedError {
    case response(String), invalidOrigin, incompatible(String), wrongIdentity, incompleteStream
    /// A long operation failed; the payload carries build diagnostics when there are any.
    case progress(String, JSONValue?)

    public var errorDescription: String? {
        switch self {
        case .response(let message): return message
        case .invalidOrigin: return "Enter an HTTPS origin without a path, credentials, query, or fragment."
        case .incompatible(let version): return "Brazier \(version) uses an incompatible management API. Update the host, or quit the app that started the local daemon and retry."
        case .wrongIdentity: return "The host identity changed. Check the address and pair again."
        case .incompleteStream: return "The chat stream ended before the host finished its reply."
        case .progress(let message, _): return message
        }
    }
}

public struct ConnectionProfile: Codable, Identifiable, Equatable, Sendable {
    public static let local = ConnectionProfile(id: "local", name: "This Mac")
    public let id: String
    public var name: String
    public let origin: URL?
    public let certificateSha256: String?
    public let instanceID: String?

    public init(id: String = UUID().uuidString, name: String, origin: URL? = nil,
                certificateSha256: String? = nil, instanceID: String? = nil) {
        self.id = id
        self.name = name
        self.origin = origin
        self.certificateSha256 = certificateSha256
        self.instanceID = instanceID
    }

    public static func remoteOrigin(_ input: String) throws -> URL {
        guard var parts = URLComponents(string: input.trimmingCharacters(in: .whitespacesAndNewlines)),
              parts.scheme?.lowercased() == "https", let host = parts.host, !host.isEmpty,
              parts.user == nil, parts.password == nil, parts.query == nil, parts.fragment == nil,
              parts.path.isEmpty || parts.path == "/", parts.port.map({ 1...65535 ~= $0 }) ?? true
        else { throw BrazierError.invalidOrigin }
        parts.path = ""
        guard let url = parts.url else { throw BrazierError.invalidOrigin }
        return url
    }

    public static func certificatePin(_ input: String) throws -> String? {
        let value = input.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !value.isEmpty else { return nil }
        guard value.utf8.count == 64, value.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { throw BrazierError.response("Enter a 64-character SHA-256 certificate fingerprint.") }
        return value
    }
}

public struct PairingInvite: Codable, Sendable {
    public let version: Int
    public let origin: String
    public let pairingId: String
    public let code: String
    public let hostName: String
    public let scopes: [String]
    public let expiresAt: Int
    public let certificateSha256: String?

    public init(origin: URL, hostName: String, pairing: PairingPreview.Pairing, code: String, pin: String?) {
        version = 1
        self.origin = origin.absoluteString
        self.hostName = hostName
        pairingId = pairing.id
        self.code = code
        scopes = pairing.scopes
        expiresAt = pairing.expires_at
        certificateSha256 = pin
    }

    public func encoded() throws -> String {
        "brazier-pairing:" + String(decoding: try JSONEncoder().encode(self), as: UTF8.self)
    }

    public static func shareableOrigin(_ input: String) throws -> URL {
        let origin = try ConnectionProfile.remoteOrigin(input)
        let host = origin.host(percentEncoded: false)?.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "[].")) ?? ""
        guard !host.isEmpty, host != "localhost", !host.hasSuffix(".localhost"),
              host != "0.0.0.0", !host.hasPrefix("127."), host != "::", host != "::1", !host.hasPrefix("::ffff:")
        else { throw BrazierError.response("Enter an HTTPS host address reachable from another device.") }
        return origin
    }

    public static func parse(_ input: String) throws -> PairingInvite {
        let text = input.trimmingCharacters(in: .whitespacesAndNewlines)
        let prefix = "brazier-pairing:"
        guard text.hasPrefix(prefix), text.utf8.count <= 4096,
              let invite = try? JSONDecoder().decode(Self.self, from: Data(text.dropFirst(prefix.count).utf8)),
              invite.version == 1, invite.expiresAt > 0, !invite.hostName.isEmpty,
              !invite.scopes.isEmpty, invite.scopes.allSatisfy(["inference", "management", "agent"].contains),
              [invite.pairingId, invite.code].allSatisfy({ $0.range(of: #"^[a-zA-Z0-9_-]{1,128}$"#, options: .regularExpression) != nil }),
              invite.certificateSha256.map({ $0.range(of: #"^[0-9a-f]{64}$"#, options: .regularExpression) != nil }) ?? true
        else { throw BrazierError.response("Paste a valid Brazier pairing invitation.") }
        _ = try ConnectionProfile.remoteOrigin(invite.origin)
        return invite
    }
}

public struct PairingPreview: Decodable, Sendable {
    public struct Pairing: Decodable, Identifiable, Sendable {
        public let id: String
        public let client_name: String
        public let scopes: [String]
        public let expires_at: Int
        public let consumed_at: String?
        public let attempts: Int?
        public let max_attempts: Int?
        public var pending: Bool {
            consumed_at == nil && Date().timeIntervalSince1970 < Double(expires_at) &&
                (attempts ?? 0) < (max_attempts ?? .max)
        }
    }
    public let daemon: DaemonInfo.Identity
    public let pairing: Pairing
}

public struct PairedDevice: Decodable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let scopes: [String]
    public let revoked_at: String?
}

final class ConnectionTrust: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    let origin: URL
    let fingerprint: String?

    init(origin: URL, fingerprint: String?) {
        self.origin = origin
        self.fingerprint = fingerprint
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }

    func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                    completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let fingerprint else {
            completionHandler(.performDefaultHandling, nil)
            return
        }
        guard let trust = challenge.protectionSpace.serverTrust,
              let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate], let leaf = chain.first,
              matches(host: challenge.protectionSpace.host, port: challenge.protectionSpace.port,
                      leafDER: SecCertificateCopyData(leaf) as Data, fingerprint: fingerprint) else {
            completionHandler(.cancelAuthenticationChallenge, nil)
            return
        }
        completionHandler(.useCredential, URLCredential(trust: trust))
    }

    func matches(host: String, port: Int, leafDER: Data, fingerprint: String) -> Bool {
        func normalized(_ host: String) -> String {
            host.trimmingCharacters(in: CharacterSet(charactersIn: "[]")).lowercased()
        }
        return origin.scheme == "https" && origin.host.map(normalized) == normalized(host)
            && port == (origin.port ?? 443) && Self.fingerprint(leafDER) == fingerprint.lowercased()
    }

    static func fingerprint(_ der: Data) -> String {
        SHA256.hash(data: der).map { String(format: "%02x", $0) }.joined()
    }
}
