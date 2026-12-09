import Darwin
import Foundation

/// Picks the address another device can use to reach this Mac's pairing listener.
public enum PairingNetwork {
    public static var deviceName: String {
        let raw = Host.current().localizedName ?? ProcessInfo.processInfo.hostName
        let clean = raw.components(separatedBy: .controlCharacters).joined().trimmingCharacters(in: .whitespacesAndNewlines)
        return clean.isEmpty ? "Brazier Mac" : String(clean.prefix(80))
    }
    public enum Route: String, CaseIterable, Sendable {
        case automatic, lan, tailscale
    }
    public struct Interface: Equatable, Sendable {
        public let name: String
        public let address: String
        public init(name: String, address: String) { self.name = name; self.address = address }
    }

    /// The daemon's pairing port when nothing has claimed one yet; Electron uses the same default.
    public static let defaultPort = 7614

    /// A private LAN address on a physical interface first, then a Tailscale address.
    public static func address(from interfaces: [Interface], route: Route = .automatic) -> String? {
        let lan = interfaces.first { physical($0.name) && privateIPv4($0.address) }
        let tailnet = interfaces.first { tailscale($0.address) }
        switch route {
        case .automatic: return (lan ?? tailnet)?.address
        case .lan: return lan?.address
        case .tailscale: return tailnet?.address
        }
    }

    public static func origin(host: String, port: Int) -> URL? {
        guard (1...65535).contains(port) else { return nil }
        return URL(string: "https://\(host):\(port)")
    }

    public static func interfaces() -> [Interface] {
        var head: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&head) == 0, let first = head else { return [] }
        defer { freeifaddrs(head) }
        var found: [Interface] = []
        for entry in sequence(first: first, next: { $0.pointee.ifa_next }) {
            let flags = Int32(entry.pointee.ifa_flags)
            guard flags & IFF_UP != 0, flags & IFF_LOOPBACK == 0,
                  let socket = entry.pointee.ifa_addr, socket.pointee.sa_family == UInt8(AF_INET) else { continue }
            var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            guard getnameinfo(socket, socklen_t(socket.pointee.sa_len), &host, socklen_t(host.count),
                              nil, 0, NI_NUMERICHOST) == 0 else { continue }
            found.append(Interface(name: String(cString: entry.pointee.ifa_name), address: String(cString: host)))
        }
        return found
    }

    static func octets(_ address: String) -> [Int]? {
        let parts = address.split(separator: ".").compactMap { Int($0) }
        return parts.count == 4 && parts.allSatisfy({ (0...255).contains($0) }) ? parts : nil
    }

    static func privateIPv4(_ address: String) -> Bool {
        guard let octets = octets(address) else { return false }
        return octets[0] == 10 || (octets[0] == 172 && (16...31).contains(octets[1])) ||
            (octets[0] == 192 && octets[1] == 168)
    }

    static func tailscale(_ address: String) -> Bool {
        guard let octets = octets(address) else { return false }
        return octets[0] == 100 && (64...127).contains(octets[1])
    }

    /// Wi-Fi and Ethernet; VPN tunnels, bridges and VM networks are not reachable from a phone.
    static func physical(_ name: String) -> Bool { name.hasPrefix("en") }
}

extension BrazierClient {
    /// Opens this daemon's HTTPS listener for paired devices and returns the address and
    /// certificate pin to put in an invitation. `fallbackPin` is the data-directory certificate
    /// the readiness file published, for listeners another app launched.
    public func openPairingAccess(fallbackPin: String?,
                                  interfaces: [PairingNetwork.Interface] = PairingNetwork.interfaces(),
                                  route: PairingNetwork.Route = .automatic) async throws -> (origin: URL, pin: String?) {
        guard let host = PairingNetwork.address(from: interfaces, route: route) else {
            let message = route == .tailscale
                ? "Connect this Mac to Tailscale before creating a Tailscale invitation. The other device must be on the same tailnet."
                : "Connect this Mac to a local network or Tailscale so other devices can reach it."
            throw BrazierError.response(message)
        }
        let status: RemoteAccessStatus
        do {
            status = try await setRemoteAccess(true, port: PairingNetwork.defaultPort)
        } catch BrazierError.response(let message) {
            throw BrazierError.response("This Mac's daemon could not open pairing access: \(message) Update Brazier, or enter an HTTPS address that reaches this host.")
        }
        guard status.listening, let port = status.port else {
            throw BrazierError.response("This Mac's daemon did not open its pairing listener.")
        }
        guard let origin = PairingNetwork.origin(host: host, port: port) else {
            throw BrazierError.response("The pairing listener returned an invalid port.")
        }
        return (origin, status.tls_certificate_sha256 ?? fallbackPin)
    }
}
