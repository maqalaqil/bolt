import AppKit
import SwiftUI
import BoltBridge

@main
struct BoltCompanion: App {
    var body: some Scene {
        Window("Bolt", id: "bolt") {
            Dashboard()
                .frame(minWidth: 820, minHeight: 565)
                .onAppear {
                    NSApp.setActivationPolicy(.regular)
                    NSApp.activate(ignoringOtherApps: true)
                }
        }
        .defaultSize(width: 1020, height: 690)
        .commands {
            CommandGroup(replacing: .help) {
                Link("Bolt for macOS", destination: guideURL)
            }
        }
        Settings { Preferences() }
    }
}

let guideURL = URL(string: "https://github.com/maqalaqil/bolt/blob/master/docs/macos.md")!

extension Color {
    static let mintAction = Color(red: 0.086, green: 0.639, blue: 0.47)
    static let evergreen = Color(red: 0.071, green: 0.235, blue: 0.208)
    static let console = Color(red: 0.055, green: 0.107, blue: 0.109)
}

extension Outcome {
    var icon: String {
        switch self {
        case .exited(0): return "checkmark.circle.fill"
        case .cancelled: return "stop.circle"
        case .timedOut: return "clock.badge.exclamationmark"
        default: return "exclamationmark.circle.fill"
        }
    }

    var tone: Color {
        switch self {
        case .exited(0): return .mintAction
        case .cancelled: return .secondary
        case .timedOut: return .orange
        default: return .red
        }
    }
}

enum Sample: String, CaseIterable {
    case welcome = "Check environment"
    case temporary = "Write a temporary file"
    case isolation = "Check for previous writes"
    case status = "Return a nonzero exit code"

    var script: String {
        switch self {
        case .welcome: return "echo 'Hello from Bolt'\nuname -sm\nid"
        case .temporary: return "echo 'Temporary data' > /tmp/bolt-example\ncat /tmp/bolt-example"
        case .isolation: return "test ! -e /tmp/bolt-example\necho 'Clean filesystem confirmed'"
        case .status: return "echo 'Example error' >&2\nexit 37"
        }
    }
}

@MainActor
struct Dashboard: View {
    @AppStorage("bolt.lima.instance") private var instance = "bolt"
    @AppStorage("bolt.editorSize") private var editorSize = 14
    @AppStorage("bolt.keepHistory") private var keepHistory = true
    @Environment(\.colorScheme) private var scheme
    @StateObject private var session = Session()
    @State private var script = Sample.welcome.script
    @State private var readOnly = true
    @State private var showingHelp = false
    @State private var showingHistory: RunRecord?
    @State private var confirmingClear = false

    private var currentInstance: String? { session.backend == .offline ? nil : instance }
    private var fontSize: CGFloat { CGFloat(max(11, min(editorSize, 22))) }
    private var canRun: Bool {
        guard session.ready, !session.busy else { return false }
        do { try validateScript(script); return true } catch { return false }
    }

    var body: some View {
        HStack(spacing: 0) {
            sidebar
                .frame(width: 238)
                .background(Color(nsColor: .windowBackgroundColor))
            Divider()
            VStack(alignment: .leading, spacing: 18) {
                header
                scriptPanel
                Console(output: session.output, outcome: session.outcome, elapsed: session.elapsed,
                        started: session.started, hint: outputHint, fontSize: fontSize,
                        onClear: { session.clearOutput() })
            }
            .padding(22)
            .background(scheme == .light ? Color.white : Color(nsColor: .controlBackgroundColor))
        }
        .tint(scheme == .light ? .evergreen : .mintAction)
        .onAppear { session.rememberRuns = keepHistory }
        .onChange(of: keepHistory) { active in
            session.rememberRuns = active
            if !active { showingHistory = nil; session.clearHistory() }
        }
        .onDisappear { session.cancel() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in
            session.cancel()
        }
        .sheet(isPresented: $showingHelp) { QuickStart() }
        .sheet(item: $showingHistory) { record in
            RunDetail(record: record, fontSize: fontSize,
                      canRun: session.ready && !session.busy && record.job.canRepeat(on: currentInstance, images: session.tags)) { run in
                let job = record.job
                script = job.script
                readOnly = job.readOnly
                session.clearOutput()
                if run {
                    session.selection = job.image
                    session.run(instance: instance, script: script, readOnly: readOnly)
                }
            }
        }
        .alert("Clear recent runs?", isPresented: $confirmingClear) {
            Button("Clear history", role: .destructive) { session.clearHistory() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This removes this window’s history. The editor and current output stay visible.")
        }
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 9) {
                Image(nsImage: NSApplication.shared.applicationIconImage)
                    .resizable().frame(width: 41, height: 41).accessibilityHidden(true)
                Text("Bolt").font(.system(size: 23, weight: .bold)).kerning(-0.6)
                Spacer()
                if session.ready {
                    Label(session.busy ? "Running" : "Ready", systemImage: "circle.fill")
                        .font(.system(size: 11, weight: .medium))
                        .labelStyle(ReadyLabel()).foregroundStyle(.secondary)
                }
            }
            .padding(.bottom, 21)
            runtime
            Divider().padding(.vertical, 17)
            HStack {
                sectionTitle("Recent runs")
                Spacer()
                if !session.history.records.isEmpty {
                    Button { confirmingClear = true } label: {
                        Image(systemName: "trash").foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain).help("Clear recent runs").accessibilityLabel("Clear recent runs")
                }
            }
            .padding(.bottom, 9)
            history
            Divider().padding(.vertical, 12)
            HStack {
                Button { showingHelp = true } label: {
                    Label("Quick start", systemImage: "questionmark.circle")
                }
                .buttonStyle(.plain)
                Spacer()
                if !session.version.isEmpty {
                    Text(session.version.replacingOccurrences(of: "Bolt ", with: ""))
                        .font(.system(size: 11, design: .monospaced)).lineLimit(1).foregroundStyle(.secondary)
                        .help(session.version)
                }
            }
        }
        .padding(.horizontal, 17).padding(.top, 19).padding(.bottom, 15)
    }

    private func sectionTitle(_ title: String) -> some View {
        Text(title.uppercased()).font(.system(size: 11, weight: .semibold)).tracking(0.75)
            .foregroundStyle(.secondary)
    }

    private var runtime: some View {
        VStack(alignment: .leading, spacing: 10) {
            sectionTitle("Runtime")
            Picker("Runtime", selection: $session.backend) {
                Text("Built-in").tag(Backend.offline)
                Text("Lima").tag(Backend.lima)
            }
            .pickerStyle(.segmented).labelsHidden().disabled(session.busy)
            if session.backend == .lima, session.available {
                TextField("Lima instance", text: $instance)
                    .textFieldStyle(.roundedBorder)
                    .onChange(of: instance) { _ in session.reset() }
                    .onSubmit { session.connect(instance: instance) }
                    .disabled(session.busy)
                Button(session.version.isEmpty ? "Connect" : "Refresh images") { session.connect(instance: instance) }
                    .disabled(session.busy || instance.isEmpty)
            }
            if let reason = session.notice {
                Text(reason).font(.callout).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                if !session.available {
                    Button("Check again") { session.reset() }.disabled(session.busy)
                }
            } else if session.backend == .offline {
                Text("A fresh Linux VM for every run. Changes disappear on exit.")
                    .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            if !session.tags.isEmpty {
                sectionTitle("Image").padding(.top, 8)
                if session.backend == .offline {
                    HStack(spacing: 8) {
                        Image(systemName: "shippingbox.fill")
                        Text(OfflineGuest.image).font(.system(.body, design: .monospaced).weight(.medium))
                        Spacer()
                        Image(systemName: "checkmark").font(.caption.bold())
                    }
                    .padding(.horizontal, 11).frame(height: 35)
                    .foregroundStyle(scheme == .light ? Color.evergreen : Color.mint)
                    .background(Color.mintAction.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
                } else {
                    Picker("Image", selection: $session.selection) {
                        ForEach(session.tags, id: \.self) { tag in
                            Text(tag).tag(Optional(tag))
                        }
                    }.labelsHidden().frame(maxWidth: .infinity).disabled(session.busy)
                        .help(session.selection ?? "Select an image")
                }
            }
        }
    }

    @ViewBuilder private var history: some View {
        if session.history.records.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                Text(keepHistory ? "No runs yet" : "History is off").font(.body.weight(.medium))
                Text(keepHistory ? "Run a job to see its script and output here until you quit Bolt." :
                        "Enable session history in Settings to revisit jobs.")
                    .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }.padding(.top, 5)
            Spacer(minLength: 0)
        } else {
            ScrollView {
                LazyVStack(spacing: 2) {
                    ForEach(session.history.records) { record in
                        HistoryRow(record: record) { showingHistory = record }.disabled(session.busy)
                    }
                }
            }
        }
    }

    private var header: some View {
        HStack(alignment: .center, spacing: 12) {
            VStack(alignment: .leading, spacing: 7) {
                Text("Shell job").font(.system(size: 25, weight: .bold)).kerning(-0.5)
                HStack(spacing: 16) {
                    Label("Network off", systemImage: "network.slash")
                    Label("60 s limit", systemImage: "timer")
                    if session.backend == .offline { Label("512 MiB", systemImage: "memorychip") }
                }
                .font(.callout).foregroundStyle(.secondary)
            }
            Spacer(minLength: 4)
            if session.busy {
                Button { session.cancel() } label: {
                    Label(session.backend == .offline ? "Cancel job" : "Cancel client", systemImage: "stop.fill")
                }.controlSize(.large).keyboardShortcut(".", modifiers: .command).disabled(session.stopping != nil)
            } else {
                Button {
                    session.run(instance: instance, script: script, readOnly: readOnly)
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "play.fill").font(.system(size: 11))
                        Text("Run job").font(.body.weight(.semibold))
                        Text("⌘↩").font(.system(size: 12, weight: .medium)).foregroundStyle(.white.opacity(0.8))
                            .accessibilityHidden(true)
                    }
                    .padding(.horizontal, 17).frame(height: 36).foregroundColor(.white)
                    .background(canRun ? Color.evergreen : Color.gray.opacity(0.65), in: RoundedRectangle(cornerRadius: 9))
                    .overlay(RoundedRectangle(cornerRadius: 9).stroke(Color.mintAction.opacity(scheme == .dark && canRun ? 0.65 : 0)))
                }
                .buttonStyle(.plain).keyboardShortcut(.return, modifiers: .command)
                .disabled(!canRun).help("Run this job (⌘ Return)").accessibilityLabel("Run job")
            }
        }
    }

    private var scriptPanel: some View {
        VStack(spacing: 0) {
            HStack(spacing: 9) {
                Label("Script", systemImage: "chevron.left.forwardslash.chevron.right").font(.headline)
                Text("/bin/sh").font(.system(.callout, design: .monospaced)).foregroundStyle(.secondary)
                Spacer()
                Menu("Examples") {
                    ForEach(Sample.allCases, id: \.self) { sample in
                        Button(sample.rawValue) {
                            script = sample.script
                            readOnly = sample != .temporary
                            session.clearOutput()
                        }
                    }
                }.fixedSize().disabled(session.busy)
            }
            .padding(.horizontal, 14).frame(height: 42)
            Divider()
            ShellEditor(script: $script, editable: !session.busy, pointSize: fontSize)
                .frame(minHeight: 105, idealHeight: 157, maxHeight: 280)
            Divider()
            HStack(spacing: 9) {
                Toggle("Read-only root", isOn: $readOnly).disabled(session.busy)
                if !readOnly {
                    Text("Writes disappear on exit").font(.callout).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                if script.utf8.count > 16_384 {
                    Text("Script exceeds 16 KiB").foregroundStyle(.red)
                } else if script.utf8.contains(0) {
                    Text("Remove null characters").foregroundStyle(.red)
                } else {
                    Text("\(script.utf8.count) / 16,384 B").monospacedDigit().foregroundStyle(.secondary)
                }
            }.font(.callout).padding(.horizontal, 14).frame(height: 39)
        }
        .background(Color(nsColor: .windowBackgroundColor).opacity(0.7))
        .clipShape(RoundedRectangle(cornerRadius: 11))
        .overlay(RoundedRectangle(cornerRadius: 11).stroke(Color(nsColor: .separatorColor), lineWidth: 1))
    }

    private var outputHint: String {
        if session.stopping != nil { return "Stopping…" }
        if session.busy { return session.ready ? "Waiting for the job to finish…" : "Connecting to Lima…" }
        if let outcome = session.outcome {
            if outcome == .exited(124) { return "Exit 124. Check the job timeout." }
            return "The job produced no output."
        }
        if !session.ready { return session.notice ?? "Connect to a Lima VM and select an image." }
        return "Press ⌘ Return to run this script."
    }
}

private struct ReadyLabel: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 5) {
            configuration.icon.font(.system(size: 7)).foregroundStyle(Color.mintAction)
            configuration.title
        }
    }
}
