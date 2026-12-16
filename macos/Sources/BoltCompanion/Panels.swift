import AppKit
import SwiftUI
import BoltBridge

struct Console: View {
    let output: String
    let outcome: Outcome?
    let elapsed: Double?
    let started: Date?
    let hint: String?
    let fontSize: CGFloat
    let onClear: (() -> Void)?
    var expanded = false
    var toggle: (() -> Void)?
    var configure: (() -> Void)?
    var validScript = true
    var follow = true
    var emptyMessage: String?
    var title = "Output"

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Image(systemName: "terminal").foregroundColor(.accentInk).font(.system(size: 14, weight: .medium))
                Text(title).font(.system(size: 13, weight: .semibold))
                if let outcome {
                    Label(outcome.title, systemImage: outcome.icon).font(.system(size: 11.5, weight: .semibold))
                        .foregroundColor(outcome.tone).padding(.horizontal, 8).frame(height: 22)
                        .background(outcome.tone.opacity(0.1), in: Capsule())
                }
                if let elapsed {
                    Text(String(format: "%.2f s", elapsed)).monospacedDigit().foregroundColor(.muted)
                        .help("Includes guest startup and job execution.")
                }
                if let started {
                    ProgressView().controlSize(.small)
                    Text(started, style: .timer).monospacedDigit().fixedSize()
                }
                Spacer(minLength: 4)
                HStack(spacing: 3) {
                    CopyTool(text: output, labeled: true)
                    if let onClear {
                        Tool("trash", "Clear output", caption: "Clear", action: onClear).disabled(outcome == nil || started != nil)
                    }
                    if let toggle {
                        Tool(expanded ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                             expanded ? "Restore editor" : "Expand output", action: toggle)
                    }
                }
            }
            .font(.callout).padding(.leading, 18).padding(.trailing, 11).frame(height: 45)
            Rule().padding(.horizontal, 17)
            if !output.isEmpty {
                ScrollViewReader { reader in
                    ScrollView {
                        VStack(spacing: 0) {
                            Text(verbatim: output).textSelection(.enabled).font(.system(size: fontSize, design: .monospaced))
                                .lineSpacing(5).foregroundColor(.bodyText)
                                .frame(maxWidth: .infinity, alignment: .topLeading).padding(18)
                            Color.clear.frame(height: 1).id("last")
                        }
                    }.onAppear {
                        if started != nil && follow { reader.scrollTo("last", anchor: .bottom) }
                    }.onChange(of: output) { _ in
                        if started != nil && follow { reader.scrollTo("last", anchor: .bottom) }
                    }
                    .onChange(of: follow) { enabled in
                        if enabled { reader.scrollTo("last", anchor: .bottom) }
                    }
                }
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    if let emptyMessage {
                        Text(emptyMessage).foregroundColor(.muted)
                    } else if started != nil {
                        Text(configure == nil ? "Running script…" : "Connecting to Linux…").font(.headline)
                        Text("Waiting for the first line of output.").foregroundColor(.muted)
                    } else if outcome != nil {
                        Text(outcome == .exited(124) ? "Exit 124. Check the job timeout." : "The job produced no output.")
                            .foregroundColor(.muted)
                    } else if let configure {
                        Text(hint ?? "Choose a runtime and a Linux image.")
                            .foregroundColor(.muted).fixedSize(horizontal: false, vertical: true)
                        Button("Open runtime settings", action: configure).buttonStyle(ActionStyle())
                    } else {
                        HStack(spacing: 10) {
                            Text("❯").font(.system(size: 15, weight: .bold, design: .monospaced))
                                .foregroundColor(.accentInk).accessibilityHidden(true)
                            Text(validScript ? "Press ⌘ Return to run your script." : "Enter up to 16 KiB of shell commands.")
                                .font(.system(size: 13.5, design: .monospaced)).foregroundColor(.muted)
                        }
                    }
                }.padding(18).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
        }
        .frame(maxWidth: .infinity, minHeight: 145, maxHeight: .infinity)
        .panel(.console)
        .foregroundColor(.title).environment(\.colorScheme, .dark)
    }
}

struct History: View {
    @ObservedObject var session: Session
    @Binding var showing: RunRecord?
    @State private var query = ""
    @State private var filter = 0
    @State private var confirmingClear = false

    private var matches: [RunRecord] {
        session.history.records.filter {
            (filter == 0 || ($0.outcome == .exited(0)) == (filter == 1)) && $0.matches(query)
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 14) {
                Image(systemName: "magnifyingglass").foregroundColor(.muted)
                TextField("Search scripts and output", text: $query).textFieldStyle(.plain)
                if !query.isEmpty { Tool("xmark.circle", "Clear search") { query = "" } }
                Picker("Filter", selection: $filter) {
                    Text("All").tag(0)
                    Text("Passed").tag(1)
                    Text("Other").tag(2)
                }.labelsHidden().pickerStyle(.segmented).frame(width: 180)
                Tool("trash", "Clear run history", caption: "Clear history") { confirmingClear = true }.disabled(session.history.records.isEmpty)
            }.padding(.horizontal, 17).frame(height: 54)
            Rule()
            if matches.isEmpty {
                VStack(spacing: 10) {
                    Image(systemName: "clock.arrow.circlepath").font(.system(size: 32)).foregroundColor(.accentInk)
                    Text(!session.rememberRuns ? "History is off" : (session.history.records.isEmpty ? "No runs yet" : "No matching runs"))
                        .font(.title3.weight(.semibold))
                    Text(!session.rememberRuns ? "Enable history in Settings to review jobs." :
                            (session.history.records.isEmpty ? "The last 20 runs stay here until you quit Bolt." : "Try a different filter or search."))
                        .foregroundColor(.muted)
                }.frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(matches) { record in
                            Button { showing = record } label: {
                                HStack(spacing: 14) {
                                    Image(systemName: record.outcome.icon).font(.system(size: 18)).foregroundColor(record.outcome.tone)
                                    VStack(alignment: .leading, spacing: 5) {
                                        Text(verbatim: record.label).lineLimit(1)
                                            .font(.system(size: 13, weight: .medium, design: .monospaced))
                                        Text("\(record.job.image)  ·  \(record.job.runtime.label)")
                                            .lineLimit(1).font(.callout).foregroundColor(.muted)
                                    }
                                    Spacer()
                                    Text(record.outcome.title).foregroundColor(record.outcome.tone)
                                    Text(String(format: "%.2f s", record.seconds)).monospacedDigit().foregroundColor(.muted)
                                    Text(record.date, style: .time).foregroundColor(.muted)
                                    Image(systemName: "chevron.right").foregroundColor(.muted)
                                }.font(.callout).frame(height: 67).padding(.horizontal, 18).contentShape(Rectangle())
                            }.buttonStyle(.plain).disabled(session.busy)
                            Rule()
                        }
                    }
                }
            }
        }.panel()
        .alert("Clear recent runs?", isPresented: $confirmingClear) {
            Button("Clear history", role: .destructive) { session.clearHistory() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("The editor and current output will stay visible.")
        }
    }
}

struct RunDetail: View {
    @Environment(\.dismiss) private var dismiss
    let record: RunRecord
    let fontSize: CGFloat
    let canRun: Bool
    let restore: (Bool) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("Run details").font(.title2.bold())
                Spacer()
                Text(record.date, style: .time).foregroundStyle(.secondary)
            }
            HStack(spacing: 13) {
                Label(record.job.runtime.label, systemImage: "desktopcomputer")
                Label(record.job.image, systemImage: "shippingbox")
                Label(record.job.readOnly ? "Read only" : "Temporary writes", systemImage: "internaldrive")
            }
            .lineLimit(1).truncationMode(.middle).font(.callout).foregroundStyle(.secondary)
            ScrollView {
                Text(verbatim: record.job.script).textSelection(.enabled)
                    .font(.system(size: fontSize, design: .monospaced))
                    .frame(maxWidth: .infinity, alignment: .leading).padding(13)
            }
            .frame(height: 110)
            .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 9))
            Console(output: record.output, outcome: record.outcome, elapsed: record.seconds, started: nil,
                    hint: "The job produced no output.", fontSize: fontSize, onClear: nil)
            if !canRun {
                Text("Select the original runtime and load its image to run again.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            HStack {
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Use script") { dismiss(); restore(false) }.help("Replace the editor script and root setting")
                Button("Run again") { dismiss(); restore(true) }
                    .buttonStyle(.borderedProminent).disabled(!canRun)
                    .help("Replace the draft and repeat this job on its original runtime and image")
            }
        }
        .padding(22).frame(width: 625, height: 500)
    }
}

struct Preferences: View {
    @AppStorage("bolt.appearance") private var appearance = Appearance.system
    @AppStorage("bolt.editorSize") private var editorSize = 14
    @AppStorage("bolt.keepHistory") private var keepHistory = true
    @AppStorage("bolt.home") private var home = Page.services
    @AppStorage("bolt.follow") private var follow = true
    @AppStorage("bolt.refresh") private var refresh = 3
    @AppStorage("bolt.lines") private var lines = 0
    @AppStorage("bolt.readOnly") private var readOnly = true
    @AppStorage("bolt.restart") private var restart = "no"
    @AppStorage("bolt.scratch") private var scratch = 128
    @AppStorage("bolt.vmCPUs") private var cpus = 2
    @AppStorage("bolt.vmGiB") private var memory = 1
    @State private var section = "General"
    @State private var resetting = false

    var body: some View {
        VStack(spacing: 12) {
            Picker("Settings", selection: $section) {
                ForEach(["General", "Containers", "Resources", "Logs", "Agents"], id: \.self) { Text($0).tag($0) }
            }.labelsHidden().pickerStyle(.segmented)
            Form {
                switch section {
                case "General":
                    Section {
                        Picker("Open on launch", selection: $home) {
                            ForEach(Page.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                        }
                        Picker("Appearance", selection: $appearance) {
                            ForEach(Appearance.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                        }
                        Stepper("Editor and output text  ·  \(editorSize) pt", value: $editorSize, in: 11...22)
                    }
                    Section {
                        Toggle("Keep recent runs in memory", isOn: $keepHistory)
                        Text("Bolt keeps up to 20 scripts and their output until you quit. Turning this off clears recent runs.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                case "Containers":
                    Section("New background containers") {
                        Toggle("Read-only filesystem", isOn: $readOnly)
                        Picker("Restart policy", selection: $restart) {
                            Text("Never").tag("no")
                            Text("On failure").tag("on-failure")
                            Text("Always").tag("always")
                            Text("Unless stopped").tag("unless-stopped")
                        }
                        Stepper("Writable layer  ·  \(scratch) MiB", value: $scratch, in: 16...65536, step: 16)
                        Text("These defaults apply to new containers. Read-only launches ignore the writable layer size. Scripts retain their own access setting.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                case "Resources":
                    Section("Bolt Linux virtual machine") {
                        Stepper("Virtual CPUs  ·  \(cpus)", value: $cpus, in: 1...VMResources.maxCPUs)
                        Stepper("Memory  ·  \(memory) GiB", value: $memory, in: 1...VMResources.maxMemory)
                        Text("Applies the next time Bolt Linux starts. Quitting Bolt stops its running containers. Isolated jobs and Lima use their own budgets.")
                            .font(.callout).foregroundStyle(.secondary)
                    }
                    Section("Storage") {
                        LabeledContent("Private image disk", value: "4 GiB maximum")
                        Button("Show data folder in Finder") {
                            if let guest = try? ManagedGuest.bundled() { NSWorkspace.shared.open(guest.directory) }
                        }
                    }
                case "Logs":
                    Section {
                        Stepper("Refresh every \(refresh) s", value: $refresh, in: 1...60)
                        Toggle("Follow logs when opening a container", isOn: $follow)
                        Picker("Show latest", selection: $lines) {
                            Text("All retained lines").tag(0)
                            ForEach([100, 500, 1000, 5000], id: \.self) { Text("\($0) lines").tag($0) }
                        }
                        Text("The display limit applies before searching and copying. It does not delete engine logs.").font(.callout).foregroundStyle(.secondary)
                    }
                default:
                    Section { AgentConnection() }
                }
            }.formStyle(.grouped)
            HStack {
                Button("Restore defaults…") { resetting = true }
                Spacer()
                Text("Changes save automatically").font(.callout).foregroundStyle(.secondary)
            }
        }.padding(18).frame(width: 550, height: 426)
            .alert("Restore desktop defaults?", isPresented: $resetting) {
                Button("Restore defaults") {
                    editorSize = 14; keepHistory = true; appearance = .system; home = .services
                    follow = true; refresh = 3; lines = 0; readOnly = true; restart = "no"
                    scratch = 128; cpus = 2; memory = 1
                }
                Button("Cancel", role: .cancel) {}
            } message: { Text("Running containers, images and agent connections stay unchanged.") }
    }
}

struct QuickStart: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 17) {
            Text("Run your first container").font(.title.bold())
            step("cube", "Choose a local image", "Open Containers and choose Run container. Bolt Linux includes alpine:demo on Apple silicon. Use Images to inspect or import a trusted filesystem.")
            step("play.fill", "Review and run", "Keep the suggested name or enter your own. Keep running prints the time every five seconds. Choose Run when you’re ready.")
            step("list.bullet.rectangle", "Watch the logs", "Select a container to follow its output or inspect its settings. Stop removes the container, its logs and any temporary files.")
            step("terminal", "Run a short command", "Open Scripts and choose Examples or enter a shell command. Run script (⌘ Return) keeps the result in History when enabled.")
            Text("Use trusted scripts only. Keep secrets out of scripts and output, especially with Lima, which puts commands in process arguments.")
                .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Link("Open documentation", destination: guideURL)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.padding(25).frame(width: 490)
    }

    private func step(_ icon: String, _ title: String, _ detail: String) -> some View {
        HStack(alignment: .top, spacing: 13) {
            Image(systemName: icon).font(.body.weight(.medium)).foregroundStyle(Color.accentInk).frame(width: 24)
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(.headline)
                Text(detail).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}
