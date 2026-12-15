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
                Image(systemName: "terminal").foregroundColor(.jade).font(.system(size: 14, weight: .medium))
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
                        Text(configure == nil ? "Running script…" : "Connecting to Lima…").font(.headline)
                        Text("Waiting for the first line of output.").foregroundColor(.muted)
                    } else if outcome != nil {
                        Text(outcome == .exited(124) ? "Exit 124. Check the job timeout." : "The job produced no output.")
                            .foregroundColor(.muted)
                    } else if let configure {
                        Text(hint ?? "Connect to a Lima instance and choose an image.")
                            .foregroundColor(.muted).fixedSize(horizontal: false, vertical: true)
                        Button("Open runtime settings", action: configure).buttonStyle(ActionStyle())
                    } else {
                        HStack(spacing: 10) {
                            Text("❯").font(.system(size: 15, weight: .bold, design: .monospaced))
                                .foregroundColor(.jade).accessibilityHidden(true)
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
                    Image(systemName: "clock.arrow.circlepath").font(.system(size: 32)).foregroundColor(.jade)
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
                                        Text("\(record.job.image)  ·  \(record.job.instance ?? "Built-in")")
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

struct Images: View {
    @ObservedObject var session: Session
    let configure: () -> Void
    let select: (String) -> Void
    @State private var query = ""
    private var matches: [String] { session.tags.filter { query.isEmpty || $0.localizedCaseInsensitiveContains(query) } }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Image(systemName: "magnifyingglass").foregroundColor(.muted)
                TextField("Search images", text: $query).textFieldStyle(.plain)
                if !query.isEmpty { Tool("xmark.circle", "Clear search") { query = "" } }
                Button("Runtime settings", action: configure).disabled(session.busy)
            }.padding(.horizontal, 17).frame(height: 54)
            Rule()
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(matches, id: \.self) { tag in
                        HStack(spacing: 14) {
                            Image(systemName: "shippingbox").font(.system(size: 22)).foregroundColor(.jade)
                            VStack(alignment: .leading, spacing: 5) {
                                Text(tag).font(.system(size: 14, weight: .semibold, design: .monospaced)).textSelection(.enabled)
                                Text(session.backend == .offline ? "Alpine Linux 3.22.8  ·  arm64  ·  Bundled" : "Lima  ·  Local image")
                                    .foregroundColor(.muted).font(.callout)
                            }
                            Spacer()
                            Button(tag == session.selection ? "Open workspace" : "Use in workspace") { select(tag) }
                                .buttonStyle(ActionStyle()).disabled(session.busy)
                        }.padding(22)
                        Rule()
                    }
                    Text(session.tags.isEmpty ? session.notice ?? "Connect to a runtime to load images." :
                            matches.isEmpty ? "No matching images." : session.backend == .offline ?
                            "The built-in VM starts from this image for every job. Connect to Lima to use other images." :
                            "Import images in your Lima VM, then refresh them in Runtime settings.")
                        .foregroundColor(.muted).padding(22).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }.panel()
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
                Label(record.job.instance.map { "Lima · " + $0 } ?? "Built-in", systemImage: "desktopcomputer")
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

    var body: some View {
        Form {
            Section("Workspace") {
                Picker("Appearance", selection: $appearance) {
                    ForEach(Appearance.allCases, id: \.self) { item in Text(item.rawValue).tag(item) }
                }.pickerStyle(.segmented)
                Stepper("Editor and output font size: \(editorSize) pt", value: $editorSize, in: 11...22)
                Toggle("Keep recent runs in memory", isOn: $keepHistory)
                Text("Bolt keeps up to 20 scripts and their output until you quit. Turning this off clears recent runs.")
                    .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Button("Restore defaults") { editorSize = 14; keepHistory = true; appearance = .system }
        }.formStyle(.grouped).frame(width: 410, height: 300)
    }
}

struct QuickStart: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 17) {
            Text("Run a Linux job").font(.title.bold())
            step("desktopcomputer", "Choose a runtime", "Built-in Linux starts a clean Alpine VM on Apple silicon. To use other images or background containers, choose Lima in Runtime and connect to a running instance with Bolt installed.")
            step("chevron.left.forwardslash.chevron.right", "Write a shell script", "Choose a starter script or open a local copy. Keep Files set to Read only, or choose Temporary writes for changes that disappear on exit.")
            step("play.fill", "Run with ⌘ Return", "Workspace jobs have no external network and a 60-second limit. Open Containers to watch your job. Review or repeat a job from Run history.")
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
            Image(systemName: icon).font(.body.weight(.medium)).foregroundStyle(Color.jade).frame(width: 24)
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(.headline)
                Text(detail).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}
