import BrazierKit
import SwiftUI

struct RuntimesSection: View {
    let store: AppStore
    let client: BrazierClient
    @State private var activity = Activity()
    @State private var runtimes: [RuntimeEntry] = []
    @State private var managed: [ManagedEngine: ManagedEngineStatus] = [:]
    @State private var hardware: BrazierClient.Hardware?
    @State private var installing: [String: ProgressEvent] = [:]
    @State private var plan = BuildPlan(engine: "llama.cpp")
    @State private var trustsSource = false
    @State private var activateBuilt = true
    @State private var building: ProgressEvent?
    @State private var buildID: String?
    @State private var buildWarning: String?
    @State private var buildTask: Task<Void, Never>?
    @State private var deleting: RuntimeEntry?

    var body: some View {
        Form {
            Section {
                SectionHeader(title: "Runtimes", summary: "Engines that run models on this host. Install a prebuilt release, or build one from source.")
            }
            Section("Prebuilt Engines") {
                ForEach(ManagedEngine.allCases) { engine in managedRow(engine) }
            }
            Section("Installed Runtimes") {
                if runtimes.isEmpty { Text("No runtimes installed").foregroundStyle(.secondary) }
                ForEach(runtimes) { runtime in
                    HStack {
                        VStack(alignment: .leading) {
                            HStack {
                                Text(runtime.label).font(.headline)
                                if runtime.active { Text("Active").font(.caption).padding(.horizontal, 6).background(Color.accentColor.opacity(0.2), in: Capsule()) }
                            }
                            Text([runtime.engine, runtime.kind, runtime.target, runtime.version].compactMap { $0 }.joined(separator: " · "))
                                .font(.caption).foregroundStyle(.secondary)
                            Text(runtime.path).font(.caption2.monospaced()).foregroundStyle(.tertiary).lineLimit(1).truncationMode(.middle)
                        }
                        Spacer()
                        if runtime.active {
                            Button("Deactivate") { activity { try await client.deactivateRuntime(runtime.id); try await reload() } }
                        } else {
                            Button("Activate") { activity { try await client.activateRuntime(runtime.id); try await reload() } }
                        }
                        if runtime.deletable { Button("Delete…", role: .destructive) { deleting = runtime } }
                    }
                }
            }
            Section("Build from Source") {
                Picker("Engine", selection: Binding(get: { plan.engine }, set: { engine in
                    plan = BuildPlan(engine: engine, target: plan.target, jobs: plan.jobs)
                    trustsSource = false
                })) {
                    ForEach(buildEngines, id: \.self) {
                        Text(BuildPlan.label($0)).tag($0)
                    }
                }
                TextField("Repository", text: $plan.repository).onChange(of: plan.repository) { trustsSource = false }
                TextField("Revision", text: $plan.revision, prompt: Text("Default branch"))
                TextField("Name", text: $plan.name, prompt: Text("Optional"))
                Picker("Target", selection: $plan.target) {
                    Text("Auto").tag("auto")
                    ForEach((hardware?.targets ?? []).filter(\.available)) { Text($0.name).tag($0.id) }
                }
                Stepper("Parallel jobs: \(plan.jobs)", value: $plan.jobs, in: 1...max(1, hardware?.logical_cpus ?? 8))
                if let warning = plan.untrustedWarning {
                    WarningBox(text: warning)
                    Toggle("I trust this source and want to build it.", isOn: $trustsSource)
                }
                Text("Builds run locally. A fork runs untrusted native code: only build sources you trust.")
                    .font(.caption).foregroundStyle(.secondary)
                Toggle("Activate when build finishes", isOn: $activateBuilt)
                if let buildWarning { WarningBox(text: buildWarning) }
                if let building { ProgressRow(event: building) }
                HStack {
                    Spacer()
                    if buildTask != nil {
                        Button("Cancel Build", role: .destructive) {
                            if let buildID { Task { try? await client.cancelBuild(buildID) } }
                            buildTask?.cancel()
                        }
                    } else {
                        Button("Build") { build() }
                            .buttonStyle(.borderedProminent)
                            .disabled(plan.repository.trimmingCharacters(in: .whitespaces).isEmpty || (plan.untrustedWarning != nil && !trustsSource))
                    }
                }
            }
            Section {
                Button("Check for Updates") { activity { try await reload(force: true) } }
                ActivityFooter(activity: activity)
            }
        }
        .formStyle(.grouped)
        .task { activity { try await reload() } }
        .onDisappear { buildTask?.cancel() }
        .confirmationDialog("Delete \(deleting?.label ?? "runtime")?", isPresented: Binding(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } })) {
            Button("Delete", role: .destructive) {
                guard let runtime = deleting else { return }
                activity { try await client.deleteRuntime(runtime.id); try await reload() }
            }
        }
    }

    private var buildEngines: [String] {
        guard let platform = hardware?.platform else { return BuildPlan.engines }
        return BuildPlan.engines.filter { BuildPlan.supports($0, platform: platform) }
    }

    @ViewBuilder private func managedRow(_ engine: ManagedEngine) -> some View {
        let status = managed[engine]
        let targets = (hardware?.targets ?? []).filter { $0.available && $0.managed_install }
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(engine.label).font(.headline)
                Spacer()
                if status?.latest_pending == true { Text("Checking for releases…").font(.caption).foregroundStyle(.secondary) }
                else if let latest = status?.latest_version { Text("Latest \(latest)").font(.caption).foregroundStyle(.secondary) }
            }
            if status == nil { Text("Prebuilt releases are not available for this host.").font(.caption).foregroundStyle(.secondary) }
            ForEach(targets) { target in
                let state = status?.targets.first { $0.target == target.id }
                let key = "\(engine.rawValue)/\(target.id)"
                HStack {
                    Text(target.name)
                    if target.recommended { Text("Recommended").font(.caption).foregroundStyle(.secondary) }
                    Spacer()
                    if let event = installing[key] { ProgressRow(event: event).frame(width: 200) }
                    else if state?.installed == true {
                        Text(state?.installed_version ?? "Installed").font(.caption).foregroundStyle(.secondary)
                        if state?.update_available == true { Button("Update") { ensure(engine, target: target.id, force: true) } }
                        else { Button("Reinstall") { ensure(engine, target: target.id, force: true) }.controlSize(.small) }
                    } else if status != nil {
                        Button("Install") { ensure(engine, target: target.id) }
                    }
                }
            }
        }
    }

    private func ensure(_ engine: ManagedEngine, target: String, force: Bool = false) {
        let key = "\(engine.rawValue)/\(target)"
        installing[key] = ProgressEvent(phase: "starting")
        Task {
            defer { installing[key] = nil }
            do {
                for try await event in client.ensure(engine, target: target, force: force) { installing[key] = event }
                try await reload()
            } catch { activity.issue = error.localizedDescription }
        }
    }

    private func build() {
        let current = plan
        let activate = activateBuilt
        building = ProgressEvent(phase: "Preparing source build")
        buildWarning = nil
        buildID = nil
        activity.issue = nil
        buildTask = Task {
            defer { buildTask = nil; building = nil }
            do {
                var binary: String?
                for try await event in client.build(current) {
                    if event.phase == "warning", let message = event.message { buildWarning = message; continue }
                    if let id = event.result?["build_id"]?.string { buildID = id }
                    if let path = event.result?["binary"]?.string { binary = path }
                    building = event
                }
                try await reload()
                if activate, let binary, let runtime = runtimes.first(where: { $0.path == binary }) {
                    try await client.activateRuntime(runtime.id)
                    try await reload()
                }
                activity.notice = "Build finished."
            } catch BrazierError.progress(let message, let diagnostics) {
                let hint = diagnostics?["hint"]?.string ?? diagnostics?["summary"]?.string
                activity.issue = [message, hint].compactMap { $0 }.joined(separator: "\n")
            } catch is CancellationError {
            } catch { activity.issue = error.localizedDescription }
        }
    }

    private func reload(force: Bool = false) async throws {
        async let list = client.runtimes()
        async let system = client.hardware()
        hardware = try await system
        runtimes = try await list.data
        var statuses: [ManagedEngine: ManagedEngineStatus] = [:]
        for engine in ManagedEngine.allCases {
            statuses[engine] = try? await client.managedStatus(engine, force: force)
        }
        managed = statuses
    }
}
