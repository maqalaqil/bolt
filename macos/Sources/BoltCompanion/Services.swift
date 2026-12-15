import SwiftUI
import BoltBridge

/// Keep pending actions and failures alive across page and window changes.
@MainActor
final class ServiceChanges: ObservableObject {
    @Published private(set) var busy = false
    @Published private(set) var revision = 0
    @Published var failure: String?

    func perform(_ action: Action, on instance: String) {
        guard !busy else { return }
        busy = true
        Task {
            do { _ = try await query(action, on: instance) }
            catch { failure = "Lima instance \(instance). " + error.localizedDescription }
            busy = false
            revision += 1
        }
    }

    func query(_ action: Action, on instance: String) async throws -> String {
        try Task.checkCancellation()
        let client = try Client(executable: Lima.executable(), arguments: Lima(instance: instance).arguments(action))
        let timeout = Task {
            do { try await Task.sleep(nanoseconds: 75_000_000_000) } catch { return }
            client.cancel()
        }
        defer { timeout.cancel() }
        let result = try await withTaskCancellationHandler {
            try await Task.detached { try client.collect() }.value
        } onCancel: { client.cancel() }
        try Task.checkCancellation()
        guard result.code == 0 else {
            throw NSError(domain: "Bolt", code: Int(result.code), userInfo: [
                NSLocalizedDescriptionKey: result.text.isEmpty ? "Lima returned exit \(result.code)." : String(result.text.prefix(240))
            ])
        }
        return result.text
    }
}

struct ServiceSetup: View {
    let configure: () -> Void

    var body: some View {
        VStack(spacing: 15) {
            GuestStack()
            Text("Keep a script running in Lima").font(.title2.bold())
            Text("The built-in VM closes after each job. Connect to a running Lima VM to start a service, view its logs and stop it when you’re done.")
                .foregroundColor(.muted).multilineTextAlignment(.center)
                .lineSpacing(3).frame(maxWidth: 375).fixedSize(horizontal: false, vertical: true)
            Button("Choose runtime…", action: configure).buttonStyle(ActionStyle())
        }.frame(maxWidth: .infinity, maxHeight: .infinity).panel()
    }
}

/// Read requests are cancellable. Mutations require an explicit user action.
struct Services: View {
    let instance: String
    let connected: Bool
    let configure: () -> Void
    let fontSize: CGFloat
    let image: String?
    let draft: Draft
    @State private var showStart = false
    @State private var stopTarget: Service?
    @ObservedObject var changes: ServiceChanges
    private var changing: Bool { changes.busy }

    @State private var services = [Service]()
    @State private var selection: String?
    @State private var reading = false
    @State private var message = ""
    @State private var logs = ""
    @State private var refresh = 0

    private struct Request: Equatable {
        let instance: String
        let connected: Bool
        let serial: Int
        let revision: Int
        let name: String?
    }

    var body: some View {
        VStack(spacing: 15) {
            VStack(spacing: 0) {
                HStack {
                    Text("Detached jobs in \(instance)").font(.headline)
                    Spacer()
                    if reading || changing { ProgressView().controlSize(.small) }
                    if let image {
                        Button("Start service…") { showStart = true }
                            .disabled(!connected || reading || changing)
                            .sheet(isPresented: $showStart) {
                                StartService(instance: instance, image: image, draft: draft, fontSize: fontSize) { name in
                                    change(.start(name: name, image: image, script: draft.script, readOnly: draft.readOnly))
                                }
                            }
                    }
                    Tool("arrow.clockwise", "Refresh services and logs", caption: "Refresh") { refresh += 1 }
                        .disabled(!connected || reading || changing)
                }.padding(.horizontal, 15).frame(height: 46)
                Rule()
                if !connected {
                    Button("Connect to Lima", action: configure).buttonStyle(ActionStyle()).frame(maxHeight: .infinity)
                } else if !message.isEmpty {
                    Text(message).foregroundColor(.danger).textSelection(.enabled).padding(16).frame(maxHeight: .infinity)
                } else if services.isEmpty {
                    VStack(spacing: 8) {
                        Text(reading ? "Reading services…" : "No services running").font(.headline)
                        if !reading {
                            Text(image == nil ? "Add a Linux image to this VM, then refresh in Runtime." :
                                "Write a script in Workspace and choose Start service here.")
                                .foregroundColor(.muted).multilineTextAlignment(.center)
                        }
                    }.frame(maxHeight: .infinity)
                } else {
                    ScrollView {
                        LazyVStack(spacing: 1) {
                            ForEach(services) { service in
                                Button { selection = service.name } label: {
                                    HStack(spacing: 12) {
                                        Image(systemName: "server.rack").foregroundColor(.jade)
                                        Text(service.name).font(.system(.body, design: .monospaced)).lineLimit(1)
                                        Spacer()
                                        if let pid = service.pid { Text("PID \(pid)").foregroundColor(.muted) }
                                        Text(service.status).foregroundColor(.bodyText)
                                    }
                                    .padding(.horizontal, 15).frame(height: 39)
                                    .background(service.name == selection ? Color.jade.opacity(0.1) : .clear)
                                    .contentShape(Rectangle())
                                }.buttonStyle(.plain)
                            }
                        }
                    }
                }
            }.frame(maxWidth: .infinity, maxHeight: .infinity).panel()
            VStack(spacing: 0) {
                HStack {
                    Text(selection.map { "Logs · \($0)" } ?? "Logs").font(.headline)
                    Spacer()
                    if let service = services.first(where: { $0.name == selection }) {
                        Button("Stop…") { stopTarget = service }
                            .disabled(changing || reading)
                    }
                    CopyTool(text: logs, labeled: true)
                }.padding(.horizontal, 15).frame(height: 45)
                Rule()
                ScrollView {
                    Text(verbatim: logs.isEmpty ? (selection == nil ? "Select a service to view logs." : reading ? "Reading logs…" : "No output.") : logs)
                        .font(.system(size: fontSize, design: .monospaced)).textSelection(.enabled)
                        .foregroundColor(logs.isEmpty ? .muted : .bodyText)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(16)
                }
            }.frame(maxWidth: .infinity, maxHeight: .infinity).panel(.console)
                .foregroundColor(.title).environment(\.colorScheme, .dark)
        }
        .alert("Stop this service?", isPresented: .init(get: { stopTarget != nil }, set: { if !$0 { stopTarget = nil } }),
               presenting: stopTarget) { target in
            Button("Stop service", role: .destructive) { change(.stop(target.name)) }
            Button("Cancel", role: .cancel) {}
        } message: { target in
            Text("Stop the job currently named \(target.name) in \(instance). Its temporary files and logs will be discarded.")
        }
        .task(id: Request(instance: instance, connected: connected, serial: refresh, revision: changes.revision, name: selection)) {
            guard connected else {
                services = []; logs = ""; selection = nil; message = ""; reading = false
                return
            }
            await inspect()
        }
    }

    @MainActor private func change(_ action: Action) {
        guard connected else { return }
        changes.perform(action, on: instance)
    }

    @MainActor private func inspect() async {
        reading = true
        message = ""
        logs = ""
        defer { if !Task.isCancelled { reading = false } }
        do {
            let text = try await changes.query(.services, on: instance)
            services = try Service.parse(text)
            if let selection, services.contains(where: { $0.name == selection }) {
                do { logs = try await changes.query(.logs(selection), on: instance) }
                catch { if !Task.isCancelled { logs = "Could not read logs. " + error.localizedDescription } }
            } else {
                selection = nil
            }
        } catch {
            guard !Task.isCancelled else { return }
            services = []
            stopTarget = nil
            selection = nil
            message = error.localizedDescription
        }
    }
}

private struct StartService: View {
    let instance: String
    let image: String
    let draft: Draft
    let fontSize: CGFloat
    let start: (String) -> Void
    @State private var name = ""
    @Environment(\.dismiss) private var dismiss

    private var valid: Bool {
        (try? Lima(instance: instance).arguments(.start(name: name, image: image, script: draft.script, readOnly: draft.readOnly))) != nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Start a background service").font(.title2.bold())
            Text("Use the workspace script in \(instance). This job stays in the VM until it exits or you stop it. There is no 60-second job limit.")
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 12) {
                Label(image, systemImage: "shippingbox")
                Label("Network off", systemImage: "network.slash")
                Label(draft.readOnly ? "Read-only" : "Temporary writes", systemImage: "internaldrive")
            }.foregroundColor(.secondary).font(.callout)
            ScrollView {
                Text(verbatim: draft.script).font(.system(size: fontSize, design: .monospaced))
                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading).padding(14)
            }.frame(height: 123).panel()
            if (try? validateScript(draft.script)) == nil {
                Text("Enter a valid script in Workspace first.").foregroundColor(.danger)
            }
            TextField("Unique service name", text: $name).textFieldStyle(.roundedBorder)
            Text("Start with a letter or number. Use up to 128 ASCII letters, numbers, dots, hyphens and underscores.")
                .font(.callout).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Start service") { dismiss(); start(name) }.buttonStyle(ActionStyle()).disabled(!valid)
            }
        }.padding(24).frame(width: 510)
    }
}
