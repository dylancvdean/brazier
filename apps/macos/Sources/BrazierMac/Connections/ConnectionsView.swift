import BrazierKit
import SwiftUI

struct ConnectionsView: View {
    @Environment(\.dismiss) private var dismiss
    let store: AppStore
    var embedded = false
    @State private var name = ""
    @State private var address = ""
    @State private var key = ""
    @State private var pin = ""
    @State private var invitation = ""
    @State private var preview: PairingPreview?
    @State private var invite: PairingInvite?
    @State private var working = false
    @State private var error: String?
    @State private var editing: ConnectionProfile?
    @State private var tab = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Label("Connections", systemImage: "point.3.connected.trianglepath.dotted")
                    .font(.title2.bold())
                Spacer()
                if !embedded { Button("Done") { dismiss() }.keyboardShortcut(.cancelAction) }
            }
            ForEach(store.profiles) { profile in
                HStack {
                    Label(profile.name, systemImage: profile.origin == nil ? "desktopcomputer" : "network")
                    if profile.id == store.profile.id {
                        Text(store.info?.version ?? "Not connected").font(.caption).foregroundStyle(.secondary)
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
                            tab = 0
                        }
                        Button("Forget", role: .destructive) {
                            perform { await store.removeRemote(profile); error = store.issue }
                        }
                    }
                }
            }
            Divider()
            TabView(selection: $tab) {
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
                .tabItem { Label("Add Host", systemImage: "plus") }
                .tag(0)
                Form {
                    if let preview, let invite {
                        Text(preview.daemon.display_name).font(.headline)
                        LabeledContent("Address", value: invite.origin)
                        LabeledContent("Device", value: preview.pairing.client_name)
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
                            .buttonStyle(.borderedProminent)
                        }
                    } else {
                        Text("Paste a pairing invitation from a Brazier host. Review its identity and permissions before pairing.")
                            .foregroundStyle(.secondary)
                        SecureField("Pairing invitation", text: $invitation)
                        Button("Review Invitation") {
                            perform {
                                let parsed = try PairingInvite.parse(invitation)
                                let origin = try ConnectionProfile.remoteOrigin(parsed.origin)
                                let client = BrazierClient(origin: origin, certificateSha256: parsed.certificateSha256)
                                preview = try await client.preview(parsed)
                                invite = parsed
                            }
                        }
                        .disabled(invitation.isEmpty)
                    }
                }
                .tabItem { Label("Pair", systemImage: "link") }
                .tag(1)
                if !embedded {
                    InviteHostView(store: store)
                        .id(store.profile.id)
                        .tabItem { Label("Invite Devices", systemImage: "person.badge.plus") }
                        .tag(2)
                }
            }
            .formStyle(.grouped)
            .frame(height: tab == 2 ? 470 : 240)
            if working { ProgressView().controlSize(.small) }
            if let error { Label(error, systemImage: "exclamationmark.circle").foregroundStyle(.orange) }
        }
        .disabled(working || store.busy)
        .padding(20)
        .frame(width: embedded ? nil : 530)
        .frame(maxWidth: embedded ? 620 : nil, maxHeight: embedded ? .infinity : nil, alignment: .top)
        .interactiveDismissDisabled(working)
        .alert("Discard this incognito chat?", isPresented: Bindable(store).confirmingConnectionDiscard) {
            Button("Keep Chat", role: .cancel) { store.resolveConnectionDiscard(false) }
            Button("Discard and Connect", role: .destructive) { store.resolveConnectionDiscard(true) }
        } message: {
            Text("Switching the connection will clear your unsaved incognito messages and attachments.")
        }
        .onDisappear { store.resolveConnectionDiscard(false) }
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
