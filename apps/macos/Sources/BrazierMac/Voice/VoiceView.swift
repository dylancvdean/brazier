import AppKit
import BrazierKit
import SwiftUI

struct VoiceView: View {
    let store: AppStore
    let client: BrazierClient
    let downloads: () -> Void
    @State private var voice = VoiceController()
    @State private var configuring = true

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    SectionHeader(title: "Voice",
                                  summary: "Talk to PersonaPlex and optionally send recognized speech to a background model.")
                    status
                        .padding(14)
                        .emberCard(12, stroke: voice.live ? Theme.accent.opacity(0.4) : Theme.line)
                    if let error = voice.error {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .foregroundStyle(.red).textSelection(.enabled)
                    }
                    DisclosureGroup(isExpanded: $configuring) {
                        settings
                    } label: {
                        Label("Session configuration", systemImage: "slider.horizontal.3")
                            .font(.system(size: 12, weight: .medium)).foregroundStyle(Theme.soft)
                    }
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .emberCard(10)
                    if voice.live || voice.starting {
                        meters
                    }
                    if !voice.transcript.isEmpty || !voice.routeStatus.isEmpty {
                        GroupBox("Speech recognition") {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(voice.transcript).textSelection(.enabled)
                                if !voice.routeStatus.isEmpty {
                                    Text(voice.routeStatus).font(.caption).foregroundStyle(.secondary)
                                }
                            }.frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    if !voice.modelText.isEmpty {
                        GroupBox("PersonaPlex · live speech, not saved") {
                            Text(voice.modelText).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    sharedConversation
                    Color.clear.frame(height: 1).id("voice-bottom")
                }
                .frame(maxWidth: 760, alignment: .leading)
                .padding(24)
                .frame(maxWidth: .infinity)
            }
            .onChange(of: store.leaf) { withAnimation { proxy.scrollTo("voice-bottom", anchor: .bottom) } }
        }
        .task { await voice.load(client) }
        .onDisappear { Task { await voice.stop(client) } }
        .onReceive(store.workspaceWillClose) { Task { await voice.stop(client) } }
    }

    private var status: some View {
        HStack(spacing: 10) {
            Image(systemName: voice.live ? "waveform" : "mic")
                .font(.system(size: 16, weight: .semibold)).foregroundStyle(Theme.accent)
                .symbolEffect(.variableColor.iterative, isActive: voice.live)
                .frame(width: 40, height: 40)
                .emberCard(10, fill: Theme.accentDark, stroke: Theme.accent.opacity(0.3))
            if voice.live || voice.starting {
                Button(voice.starting ? "Cancel Start" : "End Session", systemImage: "phone.down.fill") {
                    Task { await voice.stop(client) }
                }
                .buttonStyle(EmberPrimaryButtonStyle())
                Button(voice.muted ? "Unmute Microphone" : "Mute Microphone",
                       systemImage: voice.muted ? "mic.slash.fill" : "mic.fill") {
                    voice.mute(client, store: store)
                }.labelStyle(.iconOnly).buttonStyle(EmberIconButtonStyle(active: voice.muted)).disabled(!voice.live)
                Button(voice.audioEnabled ? "Stop Audio" : "Resume Audio",
                       systemImage: voice.audioEnabled ? "speaker.slash" : "speaker.wave.2") {
                    if voice.audioEnabled { voice.stopAudio() } else { voice.audioEnabled = true }
                }.labelStyle(.iconOnly).buttonStyle(EmberIconButtonStyle(active: !voice.audioEnabled)).disabled(!voice.live)
            } else {
                Button("Start Voice", systemImage: "mic.fill") { Task { await voice.start(client, store: store) } }
                    .buttonStyle(EmberPrimaryButtonStyle())
                    .disabled(voice.realtimeAvailable && voice.destination != .local && !voice.batchAvailable && !voice.streamingAvailable)
            }
            if voice.starting { ProgressView().controlSize(.small) }
            if !voice.status.isEmpty { Text(voice.status).font(.system(size: 12)).foregroundStyle(Theme.muted) }
            Spacer()
        }
    }

    private var settings: some View {
        @Bindable var voice = voice
        return VStack(alignment: .leading, spacing: 9) {
            Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 8) {
                GridRow {
                    Text("Voice model")
                    Picker("Voice model", selection: $voice.voiceModel) {
                        Text("Host default").tag("")
                        ForEach(voice.models) { Text($0.id).tag($0.id) }
                    }.labelsHidden()
                }
                GridRow {
                    Text("Spoken turns go to")
                    Picker("Spoken turns go to", selection: $voice.destination) {
                        ForEach(VoiceController.Destination.allCases) { Text($0.rawValue).tag($0) }
                    }.labelsHidden()
                }
                if voice.destination != .local {
                    GridRow {
                        Text("Background routing")
                        Picker("Background routing", selection: $voice.routing) {
                            Text("Auto").tag(VoiceRouting.auto)
                            Text("Always").tag(VoiceRouting.always)
                            Text("When asked").tag(VoiceRouting.explicit)
                        }.labelsHidden().pickerStyle(.segmented)
                    }
                    GridRow {
                        Text("Transcription")
                        Picker("Transcription", selection: $voice.recognizer) {
                            Text("Automatic").tag(VoiceController.Recognizer.auto)
                            if voice.streamingAvailable { Text("Streaming ASR").tag(VoiceController.Recognizer.streaming) }
                            if voice.batchAvailable { Text("Batch ASR").tag(VoiceController.Recognizer.batch) }
                        }.labelsHidden()
                    }
                }
                if voice.destination == .chat {
                    GridRow {
                        Text("Chat model")
                        Picker("Chat model", selection: Binding(get: { store.model }, set: { store.model = $0 })) {
                            if store.models.isEmpty { Text("No installed chat models").tag("") }
                            ForEach(store.models) { Text($0.id).tag($0.id) }
                        }.labelsHidden()
                    }
                }
                GridRow {
                    Text("Persona")
                    TextField("Use the host persona", text: $voice.persona)
                }
                GridRow {
                    Text("Voice prompt")
                    TextField("NATF2.pt (default)", text: $voice.speaker)
                }
            }
            if !voice.realtimeAvailable {
                HStack {
                    Label("This host does not report an installed PersonaPlex runtime and model.", systemImage: "info.circle")
                    Spacer()
                    Button("Downloads", action: downloads)
                    Button("Refresh") { Task { await voice.load(client) } }
                }.font(.callout).foregroundStyle(.secondary)
            }
            if voice.destination != .local && !voice.batchAvailable && !voice.streamingAvailable {
                Label("Install Streaming ASR or Whisper on this host to route spoken turns.",
                      systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
            if voice.destination == .agent {
                Label("Experimental: Speech recognition can mishear you. Agent actions may edit files or run commands. Review held actions before approving them.",
                      systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
                if store.incognito || store.selectedConversation?.agent_session_id == nil {
                    Text("Select a saved conversation with a bound agent session.").foregroundStyle(.secondary)
                }
            }
        }.padding(.vertical, 8).disabled(voice.live || voice.starting || voice.agentBusy)
    }

    private var meters: some View {
        GroupBox("Audio") {
            VStack(alignment: .leading) {
                ProgressView(value: min(1, voice.inputLevel * 8)) { Label("Microphone", systemImage: "mic") }
                ProgressView(value: min(1, voice.outputLevel * 8)) { Label("Playback", systemImage: "speaker.wave.2") }
                Text("Adaptive energy VAD · \(voice.speaking ? "Speech" : "Listening") · noise floor \(voice.noiseFloor.formatted(.number.precision(.fractionLength(4))))")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .tint(Theme.accent)
    }

    private var sharedConversation: some View {
        GroupBox(store.selectedConversation?.title ?? (store.incognito ? "Incognito" : "Shared conversation")) {
            VStack(alignment: .leading, spacing: 10) {
                if store.path.isEmpty && !store.busy && !voice.agentBusy {
                    Text("Routed turns appear here and in the shared conversation.").foregroundStyle(.secondary)
                }
                ForEach(store.path.filter { ["user", "assistant"].contains($0.role) }) { message in
                    HStack(alignment: .top, spacing: 10) {
                        ChatAvatar(user: message.role == "user",
                                   symbol: message.source == "assistant_agent" ? "cpu" : "flame")
                        VStack(alignment: .leading, spacing: 3) {
                            Text(message.role == "user" ? "You" : message.source == "assistant_agent" ? "Agent" : "Brazier")
                                .font(.system(size: 12, weight: .semibold))
                            Text(message.content.text).textSelection(.enabled)
                        }
                    }
                }
                if store.busy {
                    HStack {
                        Label("Chat is responding", systemImage: "bubble.left")
                        Spacer()
                        Button("Cancel Reply", role: .destructive, action: store.stop)
                    }
                    Text(store.partial).textSelection(.enabled)
                }
                if voice.agentBusy {
                    HStack {
                        Label("Agent is working", systemImage: "cpu")
                        Spacer()
                        Button("Abandon Agent Task", role: .destructive) { Task { await voice.cancelAgent(client) } }
                    }
                    if !voice.agentText.isEmpty { Text(voice.agentText).textSelection(.enabled) }
                }
                if let approval = voice.approval {
                    approvalCard(approval)
                }
                if let issue = store.issue {
                    Label(issue, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func approvalCard(_ approval: JSONValue) -> some View {
        GroupBox("Approval required") {
            VStack(alignment: .leading, spacing: 6) {
                Text(approval["summary"]?.string ?? approval["intent"]?.string ?? "Review the requested action.")
                if let action = approval["arguments"], let encoded = try? JSONEncoder().encode(action) {
                    Text(String(decoding: encoded, as: UTF8.self)).font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                }
                if let location = approval["execution_location"] {
                    Text("Host: \(location["daemon_display_name"]?.string ?? location["kind"]?.string ?? "Unknown")")
                }
                if let sandbox = approval["sandbox"], let encoded = try? JSONEncoder().encode(sandbox) {
                    Text("Sandbox: \(String(decoding: encoded, as: UTF8.self))").font(.caption)
                }
                if let id = approval["id"]?.string {
                    HStack {
                        Button("Deny", role: .destructive) { Task { await voice.decide(false, client: client, expectedID: id) } }
                        Button("Approve Once") { Task { await voice.decide(true, client: client, expectedID: id) } }
                    }
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}
