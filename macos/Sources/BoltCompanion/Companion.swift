import AppKit
import SwiftUI
import BoltBridge

@main
struct BoltCompanion: App {
    var body: some Scene {
        Window("Bolt", id: "bolt") {
            Dashboard()
                .frame(minWidth: 790, minHeight: 555)
                .onAppear {
                    NSApp.setActivationPolicy(.regular)
                    NSApp.activate(ignoringOtherApps: true)
                }
        }
        .defaultSize(width: 960, height: 650)
    }
}

enum Backend: Hashable {
    case offline, lima
}

@MainActor
final class Session: ObservableObject {
    @Published var backend: Backend {
        didSet { if backend != oldValue { reset() } }
    }
    @Published var selection: String?
    @Published private(set) var version = ""
    @Published private(set) var tags: [String] = []
    @Published private(set) var status = ""
    @Published private(set) var output = ""
    @Published private(set) var availability: String?
    @Published private(set) var failed = false
    @Published private(set) var busy = false
    @Published private(set) var elapsed: String?
    private var current: Client?
    private var timer: Task<Void, Never>?

    init() {
        backend = (try? OfflineGuest.executable()) == nil ? .lima : .offline
        reset()
    }

    func reset() {
        guard !busy else { return }
        version = ""
        tags = []
        selection = nil
        output = ""
        failed = false
        elapsed = nil
        availability = nil
        do {
            switch backend {
            case .offline:
                _ = try OfflineGuest.executable()
                version = OfflineGuest.version
                tags = [OfflineGuest.image]
                selection = OfflineGuest.image
                status = "Ready to run offline"
            case .lima:
                _ = try Lima.executable()
                status = "Connect to a running Lima instance."
            }
        } catch {
            availability = error.localizedDescription
            status = backend == .offline ? "Built-in guest unavailable" : "Lima unavailable"
            failed = true
        }
    }

    func cancel(_ message: String? = nil) {
        guard let client = current else { return }
        current = nil
        timer?.cancel()
        client.cancel()
        busy = false
        failed = true
        status = message ?? (backend == .offline ? "Cancelled the local guest." :
            "Disconnected. The job may run until its 60-second deadline.")
    }

    func connect(instance: String) {
        guard !busy else { return }
        reset()
        if backend == .lima && availability == nil {
            launch(instance: instance, action: .version)
        }
    }

    func run(instance: String, script: String, readOnly: Bool) {
        guard let image = selection, !version.isEmpty else { return }
        launch(instance: instance, action: .run(image: image, script: script, readOnly: readOnly))
    }

    private func launch(instance: String, action: Action) {
        guard !busy else { return }
        output = ""
        elapsed = nil
        failed = false
        let start = ProcessInfo.processInfo.systemUptime
        do {
            let executable: URL
            let arguments: [String]
            switch backend {
            case .offline:
                guard case let .run(image, script, readOnly) = action else { return }
                executable = try OfflineGuest.executable()
                arguments = try OfflineGuest.arguments(image: image, script: script, readOnly: readOnly)
                status = "Starting the local guest and running your job…"
            case .lima:
                executable = try Lima.executable()
                arguments = try Lima(instance: instance).arguments(action)
                status = "Waiting for \(instance)…"
            }
            let client = try Client(executable: executable, arguments: arguments)
            current = client
            busy = true
            timer = Task { [weak self] in
                do { try await Task.sleep(nanoseconds: 80_000_000_000) } catch { return }
                guard let self, self.current === client else { return }
                self.cancel(self.backend == .offline ? "The local guest timed out." :
                    "Lima timed out. Check the guest connection.")
            }
            Task { [weak self] in
                let result = await Task.detached { try client.collect() }.result
                guard let self, self.current === client else { return }
                self.current = nil
                self.timer?.cancel()
                self.busy = false
                do {
                    let response = try result.get()
                    if case .run = action {
                        let seconds = ProcessInfo.processInfo.systemUptime - start
                        self.elapsed = String(format: "%.2f s", seconds)
                        self.output = response.text
                    }
                    if response.code != 0 {
                        self.output = response.text
                        self.failed = true
                        switch action {
                        case .run:
                            self.status = response.code == 124 ? "Exit 124 · Check the job timeout." :
                                "Job failed · Exit \(response.code)"
                        case .version, .images:
                            self.status = "Check that \(instance) is running and Bolt is installed in the guest."
                        }
                        return
                    }
                    switch action {
                    case .version:
                        self.version = response.text.trimmingCharacters(in: .whitespacesAndNewlines)
                        self.launch(instance: instance, action: .images)
                    case .images:
                        self.tags = Lima.imageNames(in: response.text)
                        self.selection = self.tags.first
                        self.status = self.tags.isEmpty ? "Import an image in the guest, then refresh." :
                            "Connected to \(instance)"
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

// Shell syntax must survive macOS's smart quotes, dash substitution and
// automatic spell correction. Keep the editor in plain text mode.
private struct ShellEditor: NSViewRepresentable {
    @Binding var script: String
    let editable: Bool

    final class Coordinator: NSObject, NSTextViewDelegate {
        let text: Binding<String>
        init(_ text: Binding<String>) { self.text = text }
        func textDidChange(_ notification: Notification) {
            if let editor = notification.object as? NSTextView { text.wrappedValue = editor.string }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator($script) }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        guard let editor = scroll.documentView as? NSTextView else { return scroll }
        editor.isRichText = false
        editor.allowsUndo = true
        editor.isAutomaticQuoteSubstitutionEnabled = false
        editor.isAutomaticDashSubstitutionEnabled = false
        editor.isAutomaticTextReplacementEnabled = false
        editor.isAutomaticSpellingCorrectionEnabled = false
        editor.isContinuousSpellCheckingEnabled = false
        editor.font = .monospacedSystemFont(ofSize: 13, weight: .regular)
        editor.textContainerInset = NSSize(width: 10, height: 12)
        editor.delegate = context.coordinator
        editor.setAccessibilityLabel("Shell command")
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let editor = scroll.documentView as? NSTextView else { return }
        if editor.string != script { editor.string = script }
        editor.isEditable = editable
    }
}

@MainActor
struct Dashboard: View {
    private static let example = "echo 'Hello from Bolt'\nuname -sm\nid"
    @AppStorage("bolt.lima.instance") private var instance = "bolt"
    @StateObject private var session = Session()
    @State private var script = Dashboard.example
    @State private var readOnly = true

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                sidebar
                    .frame(width: 230)
                    .background(Color(nsColor: .controlBackgroundColor))
                Divider()
                VStack(alignment: .leading, spacing: 16) {
                    jobHeader
                    command
                    console
                }
                .padding(22)
            }
            Divider()
            HStack(spacing: 8) {
                if session.busy {
                    ProgressView().controlSize(.small)
                } else {
                    Circle().fill(indicator).frame(width: 8, height: 8)
                }
                Text(session.status).lineLimit(2).textSelection(.enabled)
                Spacer()
                Text(session.version).foregroundStyle(.secondary).lineLimit(1)
            }
            .font(.callout)
            .padding(.horizontal, 18).padding(.vertical, 10)
        }
        .onDisappear { session.cancel() }
    }

    private var indicator: Color {
        if session.failed { return .red }
        return session.version.isEmpty ? .secondary : .green
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 9) {
                Image(systemName: "bolt.fill").font(.title3).foregroundStyle(.white)
                    .frame(width: 30, height: 30)
                    .background(Color.orange.gradient, in: RoundedRectangle(cornerRadius: 8))
                Text("Bolt").font(.title2.bold())
            }
            VStack(alignment: .leading, spacing: 8) {
                Text("Runtime").font(.headline)
                Picker("Runtime", selection: $session.backend) {
                    Text("Built-in").tag(Backend.offline)
                    Text("Lima").tag(Backend.lima)
                }
                .pickerStyle(.segmented).labelsHidden().disabled(session.busy)
                if session.backend == .lima {
                    TextField("Instance name", text: $instance)
                        .textFieldStyle(.roundedBorder).disabled(session.busy)
                        .onChange(of: instance) { _ in session.reset() }
                        .onSubmit { session.connect(instance: instance) }
                }
                if let reason = session.availability {
                    Text(reason).font(.callout).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                    Button("Check again") { session.reset() }
                } else if session.backend == .lima {
                    Button(session.version.isEmpty ? "Connect" : "Refresh images") {
                        session.connect(instance: instance)
                    }.disabled(session.busy)
                } else {
                    Text("A fresh Linux guest starts for each job. No Lima setup is needed.")
                        .font(.callout).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Divider()
            Text("Local images").font(.headline)
            if session.tags.isEmpty {
                Text(session.version.isEmpty ? "Choose an available runtime to load images." :
                        "Import an image in the guest, then refresh.")
                    .font(.callout).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer()
            } else {
                ScrollView {
                    VStack(spacing: 4) {
                        ForEach(session.tags, id: \.self) { tag in
                            Button { session.selection = tag } label: {
                                HStack {
                                    Image(systemName: "shippingbox")
                                    Text(tag).lineLimit(1).truncationMode(.middle)
                                    Spacer()
                                    if session.selection == tag { Image(systemName: "checkmark") }
                                }
                                .padding(9)
                                .background(session.selection == tag ? Color.accentColor.opacity(0.14) : Color.clear,
                                            in: RoundedRectangle(cornerRadius: 7))
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain).help(tag).disabled(session.busy)
                        }
                    }
                }
            }
        }
        .padding(17)
        .frame(maxHeight: .infinity, alignment: .top)
    }

    private var jobHeader: some View {
        HStack {
            VStack(alignment: .leading, spacing: 5) {
                Text(session.selection ?? "Select an image").font(.title2.bold())
                    .lineLimit(1).truncationMode(.middle)
                Label("External networking off", systemImage: "network.slash")
                    .font(.callout).foregroundStyle(.secondary)
            }
            Spacer()
            if session.busy {
                Button(session.backend == .offline ? "Cancel job" : "Cancel client") { session.cancel() }
                    .controlSize(.large)
            } else {
                Button {
                    session.run(instance: instance, script: script, readOnly: readOnly)
                } label: {
                    Label("Run job", systemImage: "play.fill").padding(.horizontal, 6)
                }
                .buttonStyle(.borderedProminent).controlSize(.large)
                .keyboardShortcut(.return, modifiers: .command)
                .help("Run this job (⌘ Return)")
                .disabled(session.selection == nil || session.version.isEmpty ||
                          script.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
    }

    private var command: some View {
        VStack(alignment: .leading, spacing: 9) {
            HStack {
                Text("Shell command").font(.headline)
                Text("/bin/sh").font(.system(.caption, design: .monospaced)).foregroundStyle(.secondary)
                Spacer()
                Menu("Examples") {
                    Button("Check environment") {
                        script = Self.example
                        readOnly = true
                    }
                    Button("Write a temporary file") {
                        script = "echo 'Temporary data' > /tmp/bolt-example\ncat /tmp/bolt-example"
                        readOnly = false
                    }
                }.fixedSize().disabled(session.busy)
            }
            ShellEditor(script: $script, editable: !session.busy)
                .frame(minHeight: 110, idealHeight: 145, maxHeight: 185)
                .clipShape(RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).stroke(Color.secondary.opacity(0.25)))
            HStack(spacing: 10) {
                Toggle("Read-only root", isOn: $readOnly).disabled(session.busy)
                Text(readOnly ? "Root filesystem writes are blocked." : "Changes are discarded on exit.")
                    .font(.callout).foregroundStyle(.secondary)
            }
        }
    }

    private var console: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Label("Output", systemImage: "terminal").font(.headline)
                if let elapsed = session.elapsed {
                    Text(elapsed).monospacedDigit().foregroundStyle(.secondary)
                        .help("Total time including guest startup and command execution")
                }
                Spacer()
                Button {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(session.output, forType: .string)
                } label: {
                    Label("Copy", systemImage: "doc.on.doc")
                }
                .buttonStyle(.borderless)
                .disabled(session.output.isEmpty)
            }
            .padding(.bottom, 9)
            ScrollView {
                Text(verbatim: session.output.isEmpty ? outputHint : session.output)
                    .font(.system(.body, design: .monospaced))
                    .foregroundColor(session.output.isEmpty ? .white.opacity(0.68) : .white)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .topLeading)
                    .padding(14)
            }
            .frame(maxWidth: .infinity, minHeight: 120, maxHeight: .infinity)
            .background(Color(red: 0.085, green: 0.10, blue: 0.13), in: RoundedRectangle(cornerRadius: 9))
        }
    }

    private var outputHint: String {
        if session.busy { return "Waiting for output…" }
        if session.elapsed != nil { return "The job produced no output." }
        if session.failed { return session.availability ?? session.status }
        if session.selection == nil { return "Connect to a guest and select an image to run a job." }
        return "Press ⌘ Return to run the command."
    }
}
