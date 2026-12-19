import AppKit
import SwiftUI
import BoltBridge

let guideURL = URL(string: "https://github.com/maqalaqil/bolt/blob/master/docs/macos.md")!

enum Appearance: String, CaseIterable {
    case system = "System", light = "Light", dark = "Dark"
    var scheme: ColorScheme? {
        switch self {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }
}

@main
struct BoltCompanion: App {
    @NSApplicationDelegateAdaptor(ApplicationState.self) private var application
    @AppStorage("bolt.appearance") private var appearance = Appearance.system

    var body: some Scene {
        Window("Bolt", id: "bolt") {
            Dashboard(application: application, changes: application.changes)
                .frame(minWidth: 900, minHeight: 640)
                .preferredColorScheme(appearance.scheme)
                .onAppear {
                    NSApp.setActivationPolicy(.regular)
                    NSApp.activate(ignoringOtherApps: true)
                }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1100, height: 760)
        .commands {
            WorkspaceCommands()
            CommandGroup(replacing: .help) {
                Link("Bolt for macOS", destination: guideURL)
            }
        }
        Settings { Preferences().preferredColorScheme(appearance.scheme) }
    }
}

enum Page: String, CaseIterable {
    case services = "Containers", images = "Images", volumes = "Volumes", networks = "Networks", editor = "Scripts", history = "History", mesh = "Mesh"
    var detail: String {
        switch self {
        case .mesh: return "Run models here or share work across trusted devices."
        case .editor: return "Run a one-off shell script in a fresh container."
        case .history: return "Review your recent scripts, results and exit codes."
        case .images: return "Inspect local images or run one as a container."
        case .services: return "View live logs, inspect settings and stop containers."
        case .volumes: return "See the data that Docker containers keep."
        case .networks: return "See how Docker containers reach each other."
        }
    }

    var icon: String {
        switch self {
        case .mesh: return "point.3.connected.trianglepath.dotted"
        case .editor: return "terminal"
        case .history: return "clock.arrow.circlepath"
        case .images: return "shippingbox"
        case .services: return "cube"
        case .volumes: return "externaldrive"
        case .networks: return "network"
        }
    }
}

@MainActor
struct Dashboard: View {
    @AppStorage("bolt.lima.instance") private var instance = "bolt"
    @AppStorage("bolt.editorSize") private var editorSize = 14
    @AppStorage("bolt.keepHistory") private var keepHistory = true
    @ObservedObject private var session: Session
    @State private var page = Page(rawValue: UserDefaults.standard.string(forKey: "bolt.home") ?? "") ?? .services
    @AppStorage("bolt.readOnly") private var defaultReadOnly = true
    @AppStorage("bolt.restart") private var defaultRestart = "no"
    @AppStorage("bolt.scratch") private var defaultScratch = 128
    @ObservedObject var application: ApplicationState
    private var draft: Draft {
        get { application.draft }
        nonmutating set { application.draft = newValue }
    }
    @ObservedObject var changes: ServiceChanges
    @State private var showingSidebar = true
    @State private var showingHelp = false
    @State private var showingRuntime = false
    @State private var pendingLaunch: LaunchRequest?
    @State private var showingHistory: RunRecord?
    @State private var expanded = false
    @AppStorage("bolt.docker") private var docker = false
    @AppStorage("bolt.split") private var split = 0.56
    @GestureState private var resizing: CGFloat = 0
    @State private var fileError: String?
    @State private var pending: Replacement?
    @State private var editorID = UUID()

    init(application: ApplicationState, changes: ServiceChanges) {
        self.application = application
        self.changes = changes
        self.session = application.session
    }

    private struct Replacement: Identifiable {
        let id = UUID()
        let draft: Draft
        let repeatJob: Job?
    }

    private var currentRuntime: Job.Runtime { session.runtime(instance) }
    private var fontSize: CGFloat { CGFloat(max(11, min(editorSize, 22))) }
    private var canRun: Bool {
        session.ready && !session.busy && !changes.busy && (try? validateScript(draft.script)) != nil
    }

    var body: some View {
        HStack(spacing: 0) {
            if showingSidebar {
                Sidebar(session: session, page: $page, showRuntime: $showingRuntime,
                        help: { showingHelp = true })
                Rectangle().fill(Color.line).frame(width: 1)
            }
            VStack(spacing: 0) {
                header
                if session.backend == .managed, page == .services || page == .images {
                    DockerSwitch(docker: $docker)
                }
                switch page {
                case .mesh: MeshPage(session: application.mesh)
                case .editor: workspace
                case .services where showsDocker: dockerPage(.containers)
                case .images where showsDocker: dockerPage(.images)
                case .volumes: dockerPage(.volumes)
                case .networks: dockerPage(.networks)
                case .history:
                    History(session: session, showing: $showingHistory)
                case .images:
                    Images(session: session, changes: changes, instance: instance, configure: { showingRuntime = true },
                           run: { review($0) }) { tag in
                        if session.selection != tag { session.clearOutput() }
                        session.selection = tag
                        page = .editor
                    }
                case .services:
                    if session.backend == .offline {
                        BuiltInContainers(session: session, fontSize: fontSize, workspace: { page = .editor },
                            configure: { showingRuntime = true }, details: { showingHistory = $0 })
                    } else if let target = session.target(instance) {
                        Containers(target: target, connected: !session.version.isEmpty,
                                   starting: session.connecting, image: session.selection, fontSize: fontSize, changes: changes,
                                   configure: { showingRuntime = true },
                                   openImages: { page = .images },
                                   run: { review($0) }, canRun: session.ready && !session.busy, availableImages: session.tags)
                            .id(target)
                    } else {
                        Text(session.notice ?? "Open Runtime to choose a Linux environment.")
                        Button("Open Runtime") { showingRuntime = true }
                        Spacer()
                    }
                }
                statusBar
            }
            .padding(.horizontal, 25)
            .padding(.top, showingSidebar ? 0 : 22)
        }
        .ignoresSafeArea(.container, edges: .top)
        .disabled(session.terminating)
        .foregroundColor(.title).background(Color.base.ignoresSafeArea())
        .tint(.accentInk)
        .focusedSceneValue(\.workspace, WorkspaceActions(
            new: { replace(Draft()) }, open: open, save: { _ = save() },
            show: { page = $0 }, runtime: { showingRuntime = true },
            busy: session.busy || pendingLaunch != nil || showingHistory != nil || showingRuntime || showingHelp || pending != nil))
        .alert("Container command failed", isPresented: .init(get: { changes.failure != nil }, set: { if !$0 { changes.failure = nil } })) {
            Button("OK") { changes.failure = nil }
        } message: { Text(changes.failure ?? "") }
        .onAppear { session.rememberRuns = keepHistory }
        .onChange(of: keepHistory) { active in
            session.rememberRuns = active
            if !active { showingHistory = nil; session.clearHistory() }
        }
        .onDisappear { if session.backend != .managed { session.cancel() } }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in
            session.cancel()
        }
        .sheet(item: $pendingLaunch) { request in
            RunContainer(request: request, changes: changes) { launch in
                guard session.ready, !session.busy, !changes.busy, session.target(instance) == request.target,
                      session.tags.contains(launch.image), let current = session.imageDigests[launch.image],
                      current == request.digests[launch.image], current == launch.defaults?.id else {
                    changes.failure = "The runtime or image changed. Refresh Images and review the container again."
                    return
                }
                changes.start(launch, on: request.target)
                docker = false
                page = .services
            }
        }
        .sheet(isPresented: $showingHelp) { QuickStart() }
        .sheet(isPresented: $showingRuntime) {
            RuntimeSettings(session: session, changes: changes, instance: $instance)
        }
        .sheet(item: $showingHistory) { record in
            RunDetail(record: record, fontSize: fontSize, canRun: !session.busy && session.ready &&
                      record.job.canRepeat(on: currentRuntime, images: session.tags)) { run in
                let job = record.job
                let name = Example.allCases.first { $0.script == job.script }?.filename ?? "history.sh"
                replace(Draft(name: name, script: job.script, readOnly: job.readOnly), repeatJob: run ? job : nil)
            }
        }
        .alert("Replace the edited script?", isPresented: .init(get: { pending != nil }, set: { if !$0 { pending = nil } }),
               presenting: pending) { action in
            Button("Save a copy…") { if save() { apply(action) } }
            Button("Discard changes", role: .destructive) { apply(action) }
            Button("Cancel", role: .cancel) {}
        } message: { _ in Text("You have unsaved changes in \(draft.name).") }
        .alert("Script file error", isPresented: .init(get: { fileError != nil }, set: { if !$0 { fileError = nil } })) {
            Button("OK") { fileError = nil }
        } message: { Text(fileError ?? "") }
    }

    private var showsDocker: Bool { docker && session.backend == .managed }

    @ViewBuilder private func dockerPage(_ kind: DockerKind) -> some View {
        if session.backend == .managed, let store = session.docker {
            DockerPage(kind: kind, connected: !session.version.isEmpty, store: store).id(kind)
        } else {
            Text("Docker \(kind.rawValue) need Bolt Linux. Choose it in Runtime.")
            Button("Open Runtime") { showingRuntime = true }
            Spacer()
        }
    }

    private var header: some View {
        HStack(spacing: 12) {
            Tool("sidebar.left", showingSidebar ? "Hide sidebar" : "Show sidebar") { showingSidebar.toggle() }
                .keyboardShortcut("s", modifiers: [.command, .control])
            VStack(alignment: .leading, spacing: 4) {
                Text(page.rawValue).font(.system(size: 26, weight: .bold)).kerning(-0.65)
                Text(page == .services && session.backend == .offline ?
                     "Watch the current job and review recent isolated runs." : page.detail)
                    .font(.system(size: 13)).foregroundColor(.muted).lineLimit(2)
            }
            Spacer(minLength: 0)
            if page == .mesh {
                MeshActivity(session: application.mesh)
            } else if session.connecting {
                ProgressView().controlSize(.small)
                Text(session.starting ? "Starting Linux…" : "Connecting…").foregroundColor(.muted)
            } else if session.busy {
                Button { session.cancel() } label: {
                    Label(session.stopping != nil ? "Stopping…" : (session.backend == .offline ? "Stop job" : "Cancel client"), systemImage: "stop.fill")
                }.buttonStyle(ActionStyle(destructive: true)).keyboardShortcut(".", modifiers: .command)
                    .disabled(session.stopping != nil)
            } else if page == .editor && !session.ready {
                Button { showingRuntime = true } label: {
                    Label("Set up runtime", systemImage: "slider.horizontal.3")
                }.buttonStyle(ActionStyle())
            } else if (page == .services || page == .images) && !showsDocker && session.backend != .offline && session.ready {
                Button { if let image = session.selection { review(image) } } label: {
                    Label("Run container…", systemImage: "plus")
                }.buttonStyle(ActionStyle()).fixedSize().disabled(changes.busy)
                    .help("Choose a local image and review its settings")
            } else if page == .editor {
                if session.backend != .offline {
                    Button("Run container…") { if let image = session.selection { review(image, draft: draft) } }
                        .controlSize(.large).disabled(!canRun || changes.busy)
                        .help("Review the script and run it in the background")
                }
                Button { run() } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "play.fill").font(.system(size: 11))
                        Text("Run script").font(.system(size: 14, weight: .semibold))
                        Text("⌘↩").font(.system(size: 12, weight: .medium)).opacity(0.7).accessibilityHidden(true)
                    }
                }
                .buttonStyle(ActionStyle()).keyboardShortcut(.return, modifiers: .command)
                .disabled(!canRun).help("Run script (⌘ Return)").accessibilityLabel("Run script")
            }
        }
        .frame(height: 93).padding(.leading, -5)
    }

    private var launchOptions: some View {
        HStack(spacing: 11) {
            Text("Image")
            Menu {
                ForEach(session.tags, id: \.self) { tag in
                    Button {
                        if tag != session.selection { session.clearOutput() }
                        session.selection = tag
                    } label: {
                        if tag == session.selection { Label(tag, systemImage: "checkmark") } else { Text(tag) }
                    }
                }
                Divider()
                Button("Browse images") { page = .images }
                Button("Runtime settings…") { showingRuntime = true }
            } label: {
                Label(session.selection ?? "Choose a runtime", systemImage: "shippingbox")
                    .lineLimit(1).truncationMode(.middle)
            }.menuStyle(.borderlessButton).menuIndicator(.visible)
                .padding(.horizontal, 10).frame(height: 33)
                .background(Color.surface, in: RoundedRectangle(cornerRadius: 8))
                .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.line).allowsHitTesting(false))
                .help("Choose an image for the next job")
            Spacer(minLength: 0)
            Text("Files").padding(.leading, 9)
            Picker("Files", selection: $application.draft.readOnly) {
                Text("Read only").tag(true)
                Text("Temporary writes").tag(false)
            }.labelsHidden().pickerStyle(.segmented).controlSize(.large).fixedSize()
                .help("Temporary changes disappear when this job exits")
        }.font(.system(size: 13, weight: .semibold)).disabled(session.busy)
    }

    private var workspace: some View {
        VStack(spacing: 13) {
            if !expanded { launchOptions }
            workPanes
        }
    }

    private var workPanes: some View {
        GeometryReader { proxy in
            let available = proxy.size.height - 16
            let preferred = min(available - 173, max(201, available * split))
            let height = min(available - 173, max(201, preferred + resizing))
            VStack(spacing: 0) {
                if !expanded {
                    VStack(spacing: 0) {
                        HStack(spacing: 10) {
                            Image(systemName: "chevron.left.forwardslash.chevron.right").foregroundColor(.accentInk)
                                .font(.system(size: 14, weight: .semibold))
                            Text(draft.name).font(.system(size: 13, weight: .medium, design: .monospaced))
                                .lineLimit(1).truncationMode(.middle).help(draft.name)
                            if draft.edited { Circle().fill(Color.amber).frame(width: 6, height: 6).accessibilityLabel("Edited") }
                            Spacer(minLength: 4)
                            HStack(spacing: 3) {
                                Menu("Examples") {
                                    ForEach(Example.allCases) { sample in
                                        Button(sample.rawValue) { replace(Draft(sample)) }
                                    }
                                }.menuStyle(.borderlessButton).fixedSize().padding(.trailing, 7)
                                Tool("plus", "New script (⌘N)", caption: "New") { replace(Draft()) }
                                Tool("folder", "Open script (⌘O)", caption: "Open") { open() }
                                Tool("square.and.arrow.down", "Save a copy (⌘S)", caption: "Save copy") { _ = save() }
                            }.disabled(session.busy)
                        }
                        .padding(.leading, 18).padding(.trailing, 11).frame(height: 46)
                        Rule()
                        ShellEditor(script: $application.draft.script, editable: !session.busy, pointSize: fontSize).id(editorID)
                        Rule()
                        HStack(spacing: 9) {
                            Label(draft.readOnly ? "Read-only filesystem" : "Changes disappear on exit",
                                  systemImage: draft.readOnly ? "lock" : "clock.arrow.circlepath").lineLimit(1)
                            Spacer(minLength: 0)
                            if draft.script.utf8.count > 16_384 {
                                Text("Script exceeds 16 KiB").foregroundColor(.danger)
                            } else if draft.script.utf8.contains(0) {
                                Text("Remove null characters").foregroundColor(.danger)
                            } else {
                                Text("\(draft.script.utf8.count) B").monospacedDigit()
                            }
                            Text("·")
                            Text("/bin/sh").font(.system(size: 12, design: .monospaced))
                        }
                        .font(.system(size: 12)).foregroundColor(.muted)
                        .padding(.horizontal, 18).frame(height: 38)
                    }
                    .frame(height: height).panel()
                    Capsule().fill(Color.muted.opacity(0.38)).frame(width: 37, height: 3)
                        .frame(maxWidth: .infinity).frame(height: 16).contentShape(Rectangle())
                        .onHover { inside in
                            if inside { NSCursor.resizeUpDown.push() } else { NSCursor.pop() }
                        }
                        .gesture(DragGesture(minimumDistance: 1, coordinateSpace: .global)
                            .updating($resizing) { event, state, _ in state = event.translation.height }
                            .onEnded { event in
                                guard available > 0 else { return }
                                split = min(available - 173, max(201, preferred + event.translation.height)) / available
                            })
                        .onTapGesture(count: 2) { split = 0.56 }
                        .help("Drag to resize or double-click to reset")
                }
                Console(output: session.output, outcome: session.outcome, elapsed: session.elapsed, started: session.started,
                        hint: session.notice, fontSize: fontSize, onClear: { session.clearOutput() },
                        expanded: expanded, toggle: { expanded.toggle() },
                        configure: session.ready ? nil : { showingRuntime = true },
                        validScript: (try? validateScript(draft.script)) != nil,
                        emptyMessage: session.starting ? "Starting Bolt Linux with the bundled Alpine image…" : nil,
                        title: session.showingDemo ? "Live demo output" : "Output")
            }.frame(width: proxy.size.width, height: proxy.size.height)
        }
    }

    private var statusBar: some View {
        HStack(spacing: 18) {
            switch page {
            case .mesh:
                Label("Only devices you pair can connect. Quitting Bolt stops sharing.", systemImage: "lock.shield")
            case .editor:
                Label("Network off", systemImage: "network.slash")
                Label("60 s limit", systemImage: "timer")
                if session.backend != .lima {
                    Label(session.backend == .managed ? "\(session.managed?.resources.memory ?? 1) GiB" : "512 MiB", systemImage: "memorychip")
                    Label("\(session.backend == .managed ? session.managed?.resources.cpus ?? 2 : 2) vCPU", systemImage: "cpu")
                }
            case .history:
                Label(keepHistory ? "Up to 20 runs in memory" : "Session history is off", systemImage: "clock")
            case .images:
                Label(session.tags.count == 1 ? "1 local image" : "\(session.tags.count) local images", systemImage: "shippingbox")
            case .volumes, .networks:
                Label("Shared by all Docker containers in Bolt Linux", systemImage: page.icon)
            case .services:
                Label(session.backend == .offline ? "Isolated jobs end when the script finishes." :
                      session.backend == .managed ? "Closing this window leaves containers running. Quitting Bolt stops them." :
                      "Background containers can outlive this window.", systemImage: "info.circle")
            }
            Spacer(minLength: 0)
            if page == .mesh {
                Text("macOS").font(.system(size: 11, design: .monospaced))
            } else if showingSidebar, session.backend != .lima {
                Text("Linux / arm64").font(.system(size: 11, design: .monospaced))
            } else {
                Button { showingRuntime = true } label: {
                    HStack(spacing: 7) {
                        Text(currentRuntime.label).lineLimit(1)
                        Image(systemName: "chevron.up.chevron.down").font(.system(size: 9, weight: .medium))
                    }
                }.buttonStyle(.plain).disabled(session.busy).help("Runtime settings")
            }
        }
        .font(.system(size: 11.5, weight: .medium)).foregroundColor(.muted).frame(height: 43)
        .lineLimit(1)
    }

    private func review(_ image: String, draft: Draft? = nil) {
        guard session.ready, !session.busy, !changes.busy,
              let target = session.target(instance), session.tags.contains(image) else { return }
        var launch = ContainerLaunch(image: image, draft: draft)
        if draft == nil { launch.readOnly = defaultReadOnly }
        if LaunchSettings.policies.contains(defaultRestart) { launch.settings.restart = defaultRestart }
        if defaultScratch != 128 { launch.settings.scratch = String(defaultScratch) }
        pendingLaunch = LaunchRequest(target: target, images: session.tags, digests: session.imageDigests,
                                      initial: launch)
    }

    private func run() {
        guard canRun else { return }
        session.run(instance: instance, script: draft.script, readOnly: draft.readOnly)
    }

    private func replace(_ next: Draft, repeatJob: Job? = nil) {
        let action = Replacement(draft: next, repeatJob: repeatJob)
        if draft.edited && draft.script != next.script { pending = action } else { apply(action) }
    }

    private func apply(_ action: Replacement) {
        guard !session.busy else { return }
        page = .editor
        expanded = false
        draft = action.draft
        editorID = action.id
        session.clearOutput()
        if let job = action.repeatJob, job.canRepeat(on: currentRuntime, images: session.tags) {
            session.selection = job.image
            run()
        }
    }

    private func open() {
        let panel = NSOpenPanel()
        panel.title = "Open a shell script"
        panel.message = "Open a UTF-8 script up to 16 KiB as a copy. Review it before running."
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do { replace(try Draft(contentsOf: url)) } catch { fileError = error.localizedDescription }
    }

    private func save() -> Bool {
        do { return try draft.saveWithPanel() }
        catch { fileError = error.localizedDescription; return false }
    }
}
