import AppKit
import SwiftUI
import BoltBridge

@main
struct BoltCompanion: App {
    var body: some Scene {
        Window("Bolt", id: "bolt") {
            Dashboard()
                .frame(minWidth: 740, minHeight: 475)
                .onAppear {
                    NSApp.setActivationPolicy(.regular)
                    NSApp.activate(ignoringOtherApps: true)
                }
        }
        .defaultSize(width: 900, height: 570)
    }
}

@MainActor
final class Session: ObservableObject {
    @Published var version = ""
    @Published var tags: [String] = []
    @Published var selection: String?
    @Published var status = "Choose a running Lima instance and click Connect."
    @Published var output = ""
    @Published var failed = false
    @Published private(set) var busy = false
    private var current: Client?
    private var timer: Task<Void, Never>?

    func reset() {
        version = ""
        tags = []
        selection = nil
        output = ""
        failed = false
        status = "Ready to connect."
    }

    func cancel(_ message: String = "Disconnected. A guest job may run until its 60-second deadline.") {
        guard let client = current else { return }
        current = nil
        timer?.cancel()
        client.cancel()
        busy = false
        failed = true
        status = message
    }

    func launch(instance: String, action: Action) {
        guard !busy else { return }
        do {
            let vm = try Lima(instance: instance)
            let client = try Client(executable: Lima.executable(), arguments: vm.arguments(action))
            current = client
            busy = true
            output = ""
            failed = false
            status = "Waiting for \(instance)…"
            timer = Task { [weak self] in
                do { try await Task.sleep(nanoseconds: 80_000_000_000) } catch { return }
                self?.cancel("Lima timed out. Check the guest connection.")
            }
            Task { [weak self] in
                let result = await Task.detached { try client.collect() }.result
                guard let self, self.current === client else { return }
                self.current = nil
                self.timer?.cancel()
                self.busy = false
                do {
                    let response = try result.get()
                    self.output = response.text
                    if response.code != 0 {
                        self.failed = true
                        self.status = response.code == 124 ? "Exit 124 · Check the job timeout." :
                            "Exit \(response.code) · See output for details."
                        if case .version = action { self.version = "" }
                        return
                    }
                    switch action {
                    case .version:
                        self.version = response.text.trimmingCharacters(in: .whitespacesAndNewlines)
                        self.launch(instance: instance, action: .images)
                    case .images:
                        self.tags = Lima.imageNames(in: response.text)
                        if !self.tags.contains(self.selection ?? "") { self.selection = self.tags.first }
                        self.status = self.tags.isEmpty ? "Import an image in the guest and refresh." :
                            "Loaded \(self.tags.count) local image(s)."
                    case .run:
                        self.status = "Completed · Exit 0"
                    }
                } catch {
                    self.failed = true
                    self.status = error.localizedDescription
                }
            }
        } catch {
            status = error.localizedDescription
            failed = true
        }
    }
}

@MainActor
struct Dashboard: View {
    @AppStorage("bolt.lima.instance") var instance = "bolt"
    @StateObject private var session = Session()
    @State private var script = "echo \"Hello from Bolt\"\nuname -m\nid"
    @State private var readOnly = true

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 14) {
                Image(systemName: "bolt.fill").font(.title).foregroundStyle(.orange)
                Text("Lima VM").fontWeight(.medium)
                TextField("Instance", text: $instance)
                    .frame(width: 165).disabled(session.busy)
                    .onChange(of: instance) { _ in session.reset() }
                Button(session.version.isEmpty ? "Connect" : "Refresh") {
                    session.launch(instance: instance, action: .version)
                }.disabled(session.busy)
                Spacer()
                Text(session.version).foregroundStyle(.secondary).lineLimit(1)
            }.padding()
            Divider()
            HStack(spacing: 0) {
                VStack(alignment: .leading) {
                    Text("Local images").font(.headline).padding(.horizontal)
                    List(session.tags, id: \.self, selection: $session.selection) { name in
                        Label(name, systemImage: "shippingbox").tag(name)
                    }
                    .listStyle(.sidebar)
                    .disabled(session.busy)
                }.padding(.top).frame(width: 205)
                Divider()
                VStack(alignment: .leading, spacing: 12) {
                    Text(session.selection ?? "Select an image").font(.title2.bold())
                    Text("Commands run in /bin/sh with external networking disabled.")
                        .font(.callout).foregroundStyle(.secondary)
                    TextEditor(text: $script).font(.system(.body, design: .monospaced))
                        .disabled(session.busy)
                        .frame(minHeight: 76, maxHeight: 155)
                        .border(Color.secondary.opacity(0.25))
                    HStack {
                        Toggle("Read-only root", isOn: $readOnly).disabled(session.busy)
                        Spacer()
                        if session.busy {
                            ProgressView().controlSize(.small)
                            Button("Cancel client") { session.cancel() }
                        } else {
                            Button("Run job") {
                                guard let selected = session.selection else { return }
                                session.launch(instance: instance,
                                    action: .run(image: selected, script: script, readOnly: readOnly))
                            }
                            .buttonStyle(.borderedProminent)
                            .keyboardShortcut(.return, modifiers: .command)
                            .disabled(session.selection == nil || session.version.isEmpty || script.isEmpty)
                        }
                    }
                    Text("Output").font(.headline)
                    ScrollView {
                        Text(session.output.isEmpty ? "Output appears when the command ends." : session.output)
                            .font(.system(.callout, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .topLeading)
                            .padding(12)
                    }
                    .frame(maxWidth: .infinity, minHeight: 90, maxHeight: .infinity)
                    .background(Color.secondary.opacity(0.07), in: RoundedRectangle(cornerRadius: 8))
                }.padding(20)
            }
            Divider()
            Text(session.status).font(.callout).foregroundColor(session.failed ? .red : .secondary)
                .frame(maxWidth: .infinity, alignment: .leading).padding(12)
        }
        .onDisappear { session.cancel() }
    }
}
