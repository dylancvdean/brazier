import BrazierKit
import SwiftUI

struct ConnectionsView: View {
    private enum Tab: Hashable {
        case addHost, pair, invite
    }

    @Environment(\.dismiss) private var dismiss
    let store: AppStore
    var embedded = false
    @State private var name = ""
    @State private var address = ""
    @State private var key = ""
    @State private var pin = ""
    @State private var invitation = ""
    @State private var scanning = false
    @State private var preview: PairingPreview?
    @State private var invite: PairingInvite?
    @State private var working = false
    @State private var error: String?
    @State private var editing: ConnectionProfile?
    @State private var tab = Tab.addHost
    @State private var profilesHeight: CGFloat = 30

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Label("Connections", systemImage: "point.3.connected.trianglepath.dotted")
                    .font(.title2.bold())
                Spacer()
                if !embedded { Button("Done") { dismiss() }.keyboardShortcut(.cancelAction) }
            }
            ScrollView {
                profiles.onGeometryChange(for: CGFloat.self) { $0.size.height } action: { profilesHeight = $0 }
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(height: min(profilesHeight, 120))
            ViewThatFits(in: .horizontal) {
                Picker("Connection action", selection: $tab) { tabs }
                    .pickerStyle(.segmented)
                    .fixedSize()
                Picker("Connection action", selection: $tab) { tabs }
                    .pickerStyle(.menu)
            }
            .labelsHidden()
            Group {
                switch tab {
                case .addHost: addHostForm
                case .pair: pairForm
                case .invite: InviteHostView(store: store).id(store.profile.id)
                }
            }
            if working { ProgressView().controlSize(.small) }
            if let error {
                ScrollView {
                    Label(error, systemImage: "exclamationmark.circle")
                        .foregroundStyle(.orange)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 64)
            }
        }
        .disabled(working || store.busy)
        .padding(20)
        .frame(width: embedded ? nil : 600, height: embedded ? nil : 500)
        .frame(maxWidth: embedded ? 640 : nil, maxHeight: embedded ? .infinity : nil, alignment: .top)
        .emberModal()
        .interactiveDismissDisabled(working)
        .alert("Discard this incognito chat?", isPresented: Bindable(store).confirmingConnectionDiscard) {
            Button("Keep Chat", role: .cancel) { store.resolveConnectionDiscard(false) }
            Button("Discard and Connect", role: .destructive) { store.resolveConnectionDiscard(true) }
        } message: {
            Text("Switching the connection will clear your unsaved incognito messages and attachments.")
        }
        .onDisappear { store.resolveConnectionDiscard(false) }
        .onAppear { store.refreshConnectionProfiles() }
        .sheet(isPresented: $scanning) {
            PairingScanner { code in
                scanning = false
                invitation = code
                reviewInvitation(code)
            }.emberModal()
        }
    }

    @ViewBuilder private var tabs: some View {
        Text("Add Host").tag(Tab.addHost)
        Text("Pair").tag(Tab.pair)
        if !embedded { Text("Invite Devices").tag(Tab.invite) }
    }

    private var profiles: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(store.profiles) { profile in
                HStack {
                    VStack(alignment: .leading) {
                        Label(profile.name, systemImage: profile.origin == nil ? "desktopcomputer" : "network")
                        if profile.id == store.profile.id {
                            Text(store.info?.version ?? "Not connected").font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    Spacer()
                    Button(profile.id == store.profile.id ? "Reconnect" : "Connect") {
                        perform { await store.connect(to: profile); error = store.issue }
                    }
                    if profile.origin != nil {
                        Button("Edit") {
                            editing = profile
                            name = profile.name
                            address = profile.origin?.absoluteString ?? ""
                            pin = profile.certificateSha256 ?? ""
                            key = ""
                            tab = .addHost
                        }
                        Button("Forget", role: .destructive) {
                            perform { await store.removeRemote(profile); error = store.issue }
                        }
                    }
                }
            }
        }
    }

    private var addHostForm: some View {
        Form {
            TextField("Name", text: $name, prompt: Text("Host’s name"))
            TextField("HTTPS origin", text: $address, prompt: Text("https://host.example:7614"))
            SecureField("API key", text: $key, prompt: editing == nil ? nil : Text("Leave blank to keep the stored key"))
            TextField("Certificate SHA-256", text: $pin, prompt: Text("Optional for a self-signed certificate"))
            Button(editing == nil ? "Verify and Save" : "Save Changes") {
                perform {
                    if try await store.saveRemote(name: name, address: address, key: key.isEmpty ? nil : key,
                                                  pin: ConnectionProfile.certificatePin(pin), replacing: editing) {
                        resetProfileForm()
                    }
                }
            }
            .disabled(address.isEmpty)
            if editing != nil { Button("Cancel Edit", action: resetProfileForm) }
        }
        .emberForm()
    }

    private var pairForm: some View {
        Form {
            if let preview, let invite {
                Text(preview.daemon.display_name).font(.headline)
                LabeledContent("Address", value: invite.origin)
                LabeledContent("Device", value: preview.pairing.client_name.isEmpty ? PairingNetwork.deviceName : preview.pairing.client_name)
                LabeledContent("Permissions", value: preview.pairing.scopes.joined(separator: ", "))
                HStack {
                    Button("Back") { self.preview = nil; self.invite = nil }
                    Button("Pair with Host") {
                        perform {
                            let origin = try ConnectionProfile.remoteOrigin(invite.origin)
                            let client = BrazierClient(origin: origin, certificateSha256: invite.certificateSha256)
                            let identity = preview.daemon.instance_id
                            guard try await store.saveRemote(name: preview.daemon.display_name, address: invite.origin,
                                                              key: nil, pin: invite.certificateSha256, identity: identity,
                                                              claiming: { try await client.claim(invite, expectedIdentity: identity) })
                            else { return }
                            self.preview = nil
                            self.invite = nil
                            invitation = ""
                        }
                    }
                    .buttonStyle(EmberPrimaryButtonStyle())
                }
            } else {
                Text("Scan or paste a pairing invitation from a Brazier host. Review its identity and permissions before pairing.")
                    .foregroundStyle(.secondary)
                Button("Scan QR Code", systemImage: "qrcode.viewfinder") { scanning = true }
                SecureField("Pairing invitation", text: $invitation)
                Button("Review Invitation") { reviewInvitation(invitation) }
                .disabled(invitation.isEmpty)
            }
        }
        .emberForm()
    }

    private func reviewInvitation(_ text: String) {
        perform {
            let parsed = try PairingInvite.parse(text)
            guard parsed.expiresAt > Int(Date().timeIntervalSince1970) else {
                throw BrazierError.response("This invite expired. Ask the host for a fresh invite.")
            }
            let origin = try ConnectionProfile.remoteOrigin(parsed.origin)
            let client = BrazierClient(origin: origin, certificateSha256: parsed.certificateSha256)
            preview = try await client.preview(parsed)
            invite = parsed
        }
    }

    private func resetProfileForm() {
        editing = nil
        name = ""
        address = ""
        pin = ""
        key = ""
    }

    private func perform(_ action: @escaping () async throws -> Void) {
        working = true
        error = nil
        Task {
            defer { working = false }
            do { try await action() }
            catch { self.error = error.localizedDescription }
        }
    }
}
