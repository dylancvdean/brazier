import AppKit
import BrazierKit
import CoreImage.CIFilterBuiltins
import SwiftUI

/// Creates one-time HTTPS pairing invitations. On this Mac's own daemon it opens the pairing
/// listener itself, whichever app launched the daemon, so nothing needs configuring.
struct InviteHostView: View {
    let store: AppStore
    @State private var deviceName = ""
    @State private var scopes: Set<String> = ["inference"]
    @State private var user = ""
    @State private var users: [HostUser] = []
    @State private var customOrigin = ""
    @State private var route = PairingNetwork.Route.automatic
    @State private var customPin = ""
    @State private var showsAdvanced = false
    @State private var invites: [PairingPreview.Pairing] = []
    @State private var devices: [PairedDevice] = []
    @State private var lastInvite: PairingInvite?
    @State private var access: RemoteAccessStatus?
    @State private var copied = false
    @State private var working = false
    @State private var issue: String?
    @State private var revoking: PairedDevice?

    private var local: Bool { store.profile.origin == nil }

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Pair a Device", summary: "Show a one-time QR code or invitation to connect a phone or another computer to this host over HTTPS.")
            }
            Section("Create a One-Time Invitation") {
                TextField("Device name (optional)", text: $deviceName, prompt: Text("Use the other device’s system name"))
                ForEach([("inference", "Chat and generation"), ("management", "Manage this host"), ("agent", "Agent and computer use")], id: \.0) { scope, label in
                    Toggle(label, isOn: Binding(get: { scopes.contains(scope) }, set: {
                        if $0 { scopes.insert(scope) } else { scopes.remove(scope) }
                    }))
                }
                if scopes.contains("agent") || scopes.contains("management") {
                    Text("Only share with trusted people. Management and Agent can grant broad access to this host.")
                        .foregroundStyle(.orange)
                }
                if users.count > 1 {
                    Picker("Signs in as", selection: $user) {
                        Text("Me").tag("")
                        ForEach(users.filter { !$0.isAdmin }) { Text($0.name).tag($0.id) }
                    }
                }
                if local {
                    Picker("Network", selection: $route) {
                        Text("Automatic (local network first)").tag(PairingNetwork.Route.automatic)
                        Text("Local network").tag(PairingNetwork.Route.lan)
                        Text("Tailscale").tag(PairingNetwork.Route.tailscale)
                    }
                    if route == .tailscale {
                        Text("The other device must be signed in to the same tailnet. This address also works away from home.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                }
                DisclosureGroup("Advanced", isExpanded: $showsAdvanced) {
                    Text(local ? "Leave blank to use this Mac’s network address. Enter an address only when devices reach this host through a reverse proxy."
                               : "Leave blank to use the address this app connects to.")
                        .font(.caption).foregroundStyle(.secondary)
                    TextField("HTTPS address", text: $customOrigin, prompt: Text("https://host.example"))
                    TextField("Certificate SHA-256", text: $customPin, prompt: Text("Only for self-signed certificates"))
                }
                HStack {
                    Spacer()
                    Button("Create Invitation", action: create)
                        .buttonStyle(.borderedProminent)
                        .disabled(scopes.isEmpty)
                }
            }
            if let lastInvite, invites.contains(where: { $0.id == lastInvite.pairingId && $0.pending }),
               let encoded = try? lastInvite.encoded() {
                Section("Scan with the Other Device") {
                    HStack(alignment: .top, spacing: 18) {
                        if let code = Self.qrCode(encoded) {
                            Image(nsImage: code).interpolation(.none).resizable().frame(width: 190, height: 190)
                                .accessibilityLabel("Pairing QR code")
                        }
                        VStack(alignment: .leading, spacing: 8) {
                            LabeledContent("Address", value: lastInvite.origin)
                            LabeledContent("Code", value: lastInvite.code).font(.body.monospaced())
                            HStack(spacing: 4) {
                                Text("Expires")
                                Text(Date(timeIntervalSince1970: Double(lastInvite.expiresAt)), style: .relative)
                            }.foregroundStyle(.secondary)
                            Button(copied ? "Copied" : "Copy Invitation") {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(encoded, forType: .string)
                                copied = true
                            }
                            Text("On the other device, open Connections → Pair and scan or paste this invitation.")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
            }
            Section("Pending Invitations") {
                if !invites.contains(where: \.pending) { Text("No pending invitations").foregroundStyle(.secondary) }
                ForEach(invites.filter(\.pending)) { invite in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(invite.client_name.isEmpty ? "Unnamed device" : invite.client_name)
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
            Section {
                if local, let access {
                    LabeledContent("Pairing listener", value: access.listening ? "Open on port \(access.port.map(String.init) ?? "–")" : "Closed until you create an invitation")
                }
                HStack {
                    Button("Refresh") { perform { try await reload($0) } }
                    if working { ProgressView().controlSize(.small) }
                }
                if let issue { Label(issue, systemImage: "exclamationmark.triangle").foregroundStyle(.orange).textSelection(.enabled) }
            }
        }
        .formStyle(.grouped)
        .disabled(working || store.client == nil)
        .task {
            if let client = store.client {
                do { try await reload(client) } catch { issue = error.localizedDescription }
            }
        }
        .task(id: invites.contains(where: \.pending)) {
            // While an invitation is pending, poll so a claim shows up in Paired Devices at once.
            while invites.contains(where: \.pending), let client = store.client {
                try? await Task.sleep(for: .seconds(3))
                guard !Task.isCancelled else { return }
                try? await reload(client)
            }
        }
        .alert("Revoke this device?", isPresented: Binding(get: { revoking != nil }, set: { if !$0 { revoking = nil } })) {
            Button("Revoke", role: .destructive) {
                if let revoking { perform { try await $0.revokeDevice(revoking); try await reload($0) } }
            }
            Button("Cancel", role: .cancel) {}
        }
    }

    private func create() {
        perform { client in
            guard let host = store.info?.daemon else { return }
            let (origin, pin) = try await invitationAddress(client)
            lastInvite = try await client.createInvite(origin: origin, pin: pin, host: host,
                                                       name: deviceName.trimmingCharacters(in: .whitespacesAndNewlines),
                                                       scopes: scopes.sorted(), user: user.isEmpty ? nil : user)
            copied = false
            try await reload(client)
        }
    }

    /// The custom address when one is given, the remote host's own address, or this Mac's
    /// LAN/Tailscale address after opening the daemon's pairing listener.
    private func invitationAddress(_ client: BrazierClient) async throws -> (URL, String?) {
        let typedPin = try ConnectionProfile.certificatePin(customPin)
        if !customOrigin.trimmingCharacters(in: .whitespaces).isEmpty {
            return (try PairingInvite.shareableOrigin(customOrigin), typedPin)
        }
        if let origin = store.profile.origin {
            return (try PairingInvite.shareableOrigin(origin.absoluteString), typedPin ?? store.profile.certificateSha256)
        }
        let opened = try await client.openPairingAccess(fallbackPin: store.localCertificate, route: route)
        access = try? await client.remoteAccess()
        return (opened.origin, typedPin ?? opened.pin)
    }

    private func reload(_ client: BrazierClient) async throws {
        async let requests = client.pairingRequests()
        async let clients = client.pairedDevices()
        async let people = try? client.users()
        (invites, devices) = try await (requests, clients)
        users = await people?.data ?? []
        if local { access = try? await client.remoteAccess() }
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

    static func qrCode(_ text: String) -> NSImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage?.transformed(by: CGAffineTransform(scaleX: 8, y: 8)) else { return nil }
        let representation = NSCIImageRep(ciImage: output)
        let image = NSImage(size: representation.size)
        image.addRepresentation(representation)
        return image
    }
}
