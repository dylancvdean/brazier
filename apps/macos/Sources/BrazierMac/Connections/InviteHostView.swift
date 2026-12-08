import AppKit
import BrazierKit
import SwiftUI

struct InviteHostView: View {
    let store: AppStore
    @State private var origin = ""
    @State private var fingerprint = ""
    @State private var deviceName = ""
    @State private var scopes: Set<String> = ["inference"]
    @State private var invites: [PairingPreview.Pairing] = []
    @State private var devices: [PairedDevice] = []
    @State private var lastInvite: PairingInvite?
    @State private var copied = false
    @State private var working = false
    @State private var issue: String?
    @State private var revoking: PairedDevice?

    var body: some View {
        Form {
            Section("Create a One-Time Invitation") {
                Text("Use the reachable HTTPS address for this host. If this Mac is loopback-only, configure an HTTPS reverse proxy or enable sharing from the app that started its daemon.")
                    .foregroundStyle(.secondary)
                TextField("Reachable HTTPS origin", text: $origin)
                TextField("SHA-256 pin (self-signed only)", text: $fingerprint)
                TextField("Device name", text: $deviceName)
                ForEach(["inference", "management", "agent"], id: \.self) { scope in
                    Toggle(scope.capitalized, isOn: Binding(get: { scopes.contains(scope) }, set: {
                        if $0 { scopes.insert(scope) } else { scopes.remove(scope) }
                    }))
                }
                if scopes.contains("agent") || scopes.contains("management") {
                    Text("Only share with trusted people. Management and Agent can grant broad access to this host.")
                        .foregroundStyle(.orange)
                }
                Button("Create Invitation") {
                    perform { client in
                        guard let host = store.info?.daemon else { return }
                        let address = try PairingInvite.shareableOrigin(origin)
                        let pin = try ConnectionProfile.certificatePin(fingerprint)
                        lastInvite = try await client.createInvite(origin: address, pin: pin, host: host,
                                                                   name: deviceName.trimmingCharacters(in: .whitespacesAndNewlines),
                                                                   scopes: scopes.sorted())
                        copied = false
                        try await reload(client)
                    }
                }
                .disabled(origin.isEmpty || deviceName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || scopes.isEmpty)
                if let lastInvite, invites.contains(where: { $0.id == lastInvite.pairingId && $0.pending }) {
                    Button(copied ? "Copied" : "Copy Invitation") {
                        guard let encoded = try? lastInvite.encoded() else { return }
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(encoded, forType: .string)
                        copied = true
                    }
                }
            }
            Section("Pending Invitations") {
                if !invites.contains(where: \.pending) { Text("No pending invitations").foregroundStyle(.secondary) }
                ForEach(invites.filter(\.pending)) { invite in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(invite.client_name)
                            Text(Date(timeIntervalSince1970: Double(invite.expires_at)), style: .relative)
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Cancel", role: .destructive) { perform { try await $0.cancelPairing(invite); try await reload($0) } }
                    }
                }
            }
            Section("Paired Devices") {
                if devices.isEmpty { Text("No paired devices").foregroundStyle(.secondary) }
                ForEach(devices) { device in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(device.name)
                            Text(device.revoked_at == nil ? device.scopes.joined(separator: ", ") : "Revoked")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        if device.revoked_at == nil {
                            Button("Revoke…", role: .destructive) { revoking = device }
                        }
                    }
                }
            }
            Button("Refresh") { perform { try await reload($0) } }
            if let issue { Text(issue).foregroundStyle(.orange) }
        }
        .disabled(working || store.client == nil)
        .task {
            origin = store.profile.origin?.absoluteString ?? ""
            fingerprint = store.profile.certificateSha256 ?? ""
            if let client = store.client {
                do { try await reload(client) } catch { issue = error.localizedDescription }
            }
        }
        .alert("Revoke this device?", isPresented: Binding(get: { revoking != nil }, set: { if !$0 { revoking = nil } })) {
            Button("Revoke", role: .destructive) {
                if let revoking { perform { try await $0.revokeDevice(revoking); try await reload($0) } }
            }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func reload(_ client: BrazierClient) async throws {
        async let requests = client.pairingRequests()
        async let clients = client.pairedDevices()
        (invites, devices) = try await (requests, clients)
    }

    private func perform(_ action: @escaping (BrazierClient) async throws -> Void) {
        guard let client = store.client else { return }
        working = true
        issue = nil
        Task {
            defer { working = false }
            do { try await action(client) } catch { issue = error.localizedDescription }
        }
    }
}
