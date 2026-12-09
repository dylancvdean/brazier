import BrazierKit
import SwiftUI

struct MCPSection: View {
    private struct Recipe: Identifiable {
        let id: String
        let name: String
        let command: String
        let args: [String]
        let description: String
        let setup: String
    }

    /// Well-known local stdio configurations. Applying a recipe only fills the editable form.
    private static let recipes: [Recipe] = [
        Recipe(id: "blender", name: "Blender bridge", command: "blender-mcp-server", args: [],
               description: "Control an open Blender scene: create objects, edit materials, render, and export.",
               setup: "Install blender-mcp-server and enable its Blender MCP Bridge add-on; the bridge must be listening locally.")
    ]

    let client: BrazierClient
    @State private var activity = Activity()
    @State private var servers: [MCPServer] = []
    @State private var editing: String?
    @State private var id = ""
    @State private var name = ""
    @State private var command = ""
    @State private var args = ""
    @State private var originalArgs: [String] = []
    @State private var enabled = true

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "MCP Servers", summary: "Local Model Context Protocol servers whose tools chat and agent models can call. Each runs as a command on this host.")
            }
            Section("Servers") {
                if servers.isEmpty { Text("No MCP servers").foregroundStyle(.secondary) }
                ForEach(servers) { server in
                    DisclosureGroup {
                        if server.tools.isEmpty { Text("No tools reported").foregroundStyle(.secondary) }
                        ForEach(server.tools, id: \.name) { tool in
                            VStack(alignment: .leading) {
                                Text(tool.name).font(.body.monospaced())
                                if let description = tool.description { Text(description).font(.caption).foregroundStyle(.secondary) }
                            }
                        }
                    } label: {
                        HStack {
                            VStack(alignment: .leading) {
                                Text(server.name).font(.headline)
                                Text(([server.command] + server.args).joined(separator: " ")).font(.caption.monospaced()).foregroundStyle(.secondary).lineLimit(1)
                            }
                            Spacer()
                            Text(server.enabled ? "\(server.tools.count) tools" : "Disabled").font(.caption).foregroundStyle(.secondary)
                            Button("Refresh") { activity { try await client.refreshMCPServer(server.id); try await reload() } }
                            Button("Edit") { edit(server) }
                            Button("Remove", role: .destructive) { activity { try await client.deleteMCPServer(server.id); try await reload() } }
                        }
                    }
                }
            }
            Section(editing == nil ? "Add Server" : "Edit Server") {
                TextField("ID", text: $id, prompt: Text("filesystem")).disabled(editing != nil)
                TextField("Name", text: $name)
                TextField("Command", text: $command, prompt: Text("npx"))
                TextField("Arguments", text: $args, prompt: Text("-y @modelcontextprotocol/server-filesystem ~/Documents"))
                Toggle("Enabled", isOn: $enabled)
                WarningBox(text: "MCP servers run with your account’s permissions on this host. Only add commands you trust.")
                HStack {
                    if editing != nil { Button("Cancel", action: reset) }
                    Spacer()
                    Button(editing == nil ? "Add" : "Save") {
                        activity {
                            try await client.saveMCPServer(id: id.trimmingCharacters(in: .whitespaces), name: name.isEmpty ? id : name,
                                                           command: command, args: editedArgs, enabled: enabled, replacing: editing)
                            reset()
                            try await reload()
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(id.trimmingCharacters(in: .whitespaces).isEmpty || command.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
            Section("Recipes") {
                Text("Applying a recipe only fills the form above; it never installs or runs software on its own.")
                    .font(.caption).foregroundStyle(.secondary)
                ForEach(Self.recipes) { recipe in
                    HStack(alignment: .top) {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(recipe.name).font(.headline)
                            Text(recipe.description).font(.caption).foregroundStyle(.secondary)
                            Text(recipe.setup).font(.caption2).foregroundStyle(.tertiary)
                        }
                        Spacer()
                        let installed = servers.contains { $0.id == recipe.id }
                        Button(installed ? "Configured" : "Use Recipe") {
                            editing = nil
                            id = recipe.id
                            name = recipe.name
                            command = recipe.command
                            args = recipe.args.joined(separator: " ")
                            originalArgs = recipe.args
                            enabled = true
                        }
                        .disabled(installed)
                        .controlSize(.small)
                    }
                }
            }
            Section { ActivityFooter(activity: activity) }
        }
        .formStyle(.grouped)
        .task { activity { try await reload() } }
    }

    private func edit(_ server: MCPServer) {
        editing = server.id
        id = server.id
        name = server.name
        command = server.command
        args = server.args.joined(separator: " ")
        originalArgs = server.args
        enabled = server.enabled
    }

    private func reset() { editing = nil; id = ""; name = ""; command = ""; args = ""; originalArgs = []; enabled = true }

    /// Untouched arguments keep their original tokens, including any with spaces.
    private var editedArgs: [String] {
        editing != nil && args == originalArgs.joined(separator: " ") ? originalArgs : Self.split(args)
    }

    private func reload() async throws { servers = try await client.mcpServers() }

    /// Splits on spaces, keeping quoted arguments together.
    static func split(_ text: String) -> [String] {
        var parts: [String] = []
        var current = ""
        var quote: Character?
        for character in text {
            if let open = quote {
                if character == open { quote = nil } else { current.append(character) }
            } else if character == "\"" || character == "'" {
                quote = character
            } else if character == " " {
                if !current.isEmpty { parts.append(current); current = "" }
            } else {
                current.append(character)
            }
        }
        if !current.isEmpty { parts.append(current) }
        return parts
    }
}

struct RemoteServersSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var connections: [RemoteConnection] = []
    @State private var tests: [String: RemoteConnectionTest] = [:]
    @State private var editing: RemoteConnection?
    @State private var label = ""
    @State private var baseURL = ""
    @State private var apiKey = ""
    @State private var enabled = true
    @State private var llamaCompatible = false

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Remote Servers", summary: "OpenAI-compatible servers (OpenAI, OpenRouter, vLLM, another llama.cpp) whose models appear next to local ones.")
            }
            Section("Servers") {
                if connections.isEmpty { Text("No remote servers").foregroundStyle(.secondary) }
                ForEach(connections) { connection in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            VStack(alignment: .leading) {
                                Text(connection.label).font(.headline)
                                Text(connection.base_url).font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            if !connection.enabled { Text("Disabled").font(.caption).foregroundStyle(.secondary) }
                            Button("Test") {
                                activity { tests[connection.id] = try await client.testRemoteConnection(connection.id) }
                            }
                            Button("Edit") { edit(connection) }
                            Button("Remove", role: .destructive) {
                                activity { try await client.deleteRemoteConnection(connection.id); try await reload() }
                            }
                        }
                        if let test = tests[connection.id] {
                            Text(test.reachable ? "Reachable · \(test.models.count) models" : (test.error ?? "Unreachable"))
                                .font(.caption).foregroundStyle(test.reachable ? Color.secondary : Color.orange)
                        }
                    }
                }
            }
            Section(editing == nil ? "Add Server" : "Edit \(editing?.label ?? "")") {
                TextField("Name", text: $label, prompt: Text("OpenRouter"))
                TextField("Base URL", text: $baseURL, prompt: Text("https://openrouter.ai/api/v1"))
                SecureField("API key", text: $apiKey, prompt: Text(editing?.has_api_key == true ? "Saved. Leave blank to keep it" : "Optional"))
                Toggle("Enabled", isOn: $enabled)
                Toggle("llama.cpp server (supports its extra endpoints)", isOn: $llamaCompatible)
                HStack {
                    if editing != nil { Button("Cancel", action: reset) }
                    Spacer()
                    Button(editing == nil ? "Add" : "Save") {
                        activity {
                            let id = editing?.id ?? Self.uniqueID(Self.slug(label.isEmpty ? baseURL : label), taken: Set(connections.map(\.id)))
                            try await client.saveRemoteConnection(id: id, label: label.isEmpty ? baseURL : label, baseURL: baseURL,
                                                                  apiKey: apiKey.isEmpty ? nil : apiKey, enabled: enabled,
                                                                  llamaCompatible: llamaCompatible)
                            reset()
                            try await reload()
                            await store.refreshModels()
                        }
                    }
                    .buttonStyle(.borderedProminent).disabled(baseURL.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
            Section { ActivityFooter(activity: activity) }
        }
        .formStyle(.grouped)
        .task { activity { try await reload() } }
    }

    static func uniqueID(_ base: String, taken: Set<String>) -> String {
        guard taken.contains(base) else { return base }
        return (2...).lazy.map { "\(base)-\($0)" }.first { !taken.contains($0) }!
    }

    static func slug(_ text: String) -> String {
        let value = text.lowercased().replacingOccurrences(of: "https://", with: "").replacingOccurrences(of: "http://", with: "")
            .replacingOccurrences(of: "[^a-z0-9]+", with: "-", options: .regularExpression)
            .trimmingCharacters(in: CharacterSet(charactersIn: "-"))
        return value.isEmpty ? "remote" : String(value.prefix(48))
    }

    private func edit(_ connection: RemoteConnection) {
        editing = connection
        label = connection.label
        baseURL = connection.base_url
        apiKey = ""
        enabled = connection.enabled
        llamaCompatible = connection.llama_cpp_compatible
    }

    private func reset() { editing = nil; label = ""; baseURL = ""; apiKey = ""; enabled = true; llamaCompatible = false }

    private func reload() async throws { connections = try await client.remoteConnections() }
}

struct UsersSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var users: [HostUser] = []
    @State private var warning: String?
    @State private var clients: [APIClient] = []
    @State private var newUser = ""
    @State private var hostName = ""
    @State private var deleting: HostUser?

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Users & Devices", summary: "People who use this host, and the devices and API keys that sign in as them.")
                HStack {
                    TextField("Host name", text: $hostName)
                    Button("Rename") {
                        activity { try await client.renameHost(hostName.isEmpty ? nil : hostName); await store.refresh() }
                    }.disabled(hostName == store.info?.daemon.display_name)
                }
            }
            Section("Users") {
                ForEach(users) { user in
                    VStack(alignment: .leading, spacing: 4) {
                        HStack {
                            Text(user.name).font(.headline)
                            Text(user.isAdmin ? "Owner" : "\(user.device_count ?? 0) devices").font(.caption).foregroundStyle(.secondary)
                            Spacer()
                            if !user.isAdmin { Button("Remove…", role: .destructive) { deleting = user } }
                        }
                        if !user.isAdmin {
                            Toggle("Agent and file access", isOn: Binding(get: { user.agent_allowed }, set: { on in
                                activity { try await client.updateUser(user.id, agentAllowed: on); try await reload() }
                            }))
                            Toggle("Remote computer use", isOn: Binding(get: { user.remote_computer_use ?? false }, set: { on in
                                activity { try await client.updateUser(user.id, remoteComputerUse: on); try await reload() }
                            })).disabled(!user.agent_allowed)
                        }
                    }
                }
                if let warning { Text(warning).font(.caption).foregroundStyle(.orange) }
                HStack {
                    TextField("New user", text: $newUser)
                    Button("Add User") {
                        activity { _ = try await client.createUser(newUser); newUser = ""; try await reload() }
                    }.disabled(newUser.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
            Section("API Clients") {
                let active = clients.filter { $0.revoked_at == nil }
                if active.isEmpty { Text("No API clients").foregroundStyle(.secondary) }
                ForEach(active) { item in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(item.name)
                            Text([users.first { $0.id == item.user_id }?.name, item.scopes.joined(separator: ", "),
                                  item.last_used_at.map { "Last used \($0)" }].compactMap { $0 }.joined(separator: " · "))
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("Revoke", role: .destructive) { activity { try await client.revokeClient(item.id); try await reload() } }
                    }
                }
                Text("Pair new devices from Access → Pairing.").font(.caption).foregroundStyle(.secondary)
            }
            Section { ActivityFooter(activity: activity) }
        }
        .formStyle(.grouped)
        .task { hostName = store.info?.daemon.display_name ?? ""; activity { try await reload() } }
        .confirmationDialog("Remove \(deleting?.name ?? "user")?", isPresented: Binding(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
            Button("Remove User and Devices", role: .destructive) {
                guard let user = deleting else { return }
                activity { try await client.deleteUser(user.id); try await reload() }
            }
        } message: { Text("Their devices are signed out and their chats are deleted from this host.") }
    }

    private func reload() async throws {
        async let people = client.users()
        async let keys = client.apiClients()
        let result = try await people
        users = result.data
        warning = result.agent_access_warning
        clients = try await keys
    }
}
