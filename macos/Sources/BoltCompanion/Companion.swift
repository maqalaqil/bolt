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
                .frame(minWidth: 840, minHeight: 595)
                .preferredColorScheme(appearance.scheme)
                .onAppear {
                    NSApp.setActivationPolicy(.regular)
                    NSApp.activate(ignoringOtherApps: true)
                }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1080, height: 740)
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
    case editor = "Workspace", history = "Run history", images = "Images", services = "Services"
    var icon: String {
        switch self {
        case .editor: return "terminal"
        case .history: return "clock.arrow.circlepath"
        case .images: return "shippingbox"
        case .services: return "server.rack"
        }
    }
}

@MainActor
struct Dashboard: View {
    @AppStorage("bolt.lima.instance") private var instance = "bolt"
    @AppStorage("bolt.editorSize") private var editorSize = 14
    @AppStorage("bolt.keepHistory") private var keepHistory = true
    @StateObject private var session = Session()
    @State private var page = Page.editor
    @ObservedObject var application: ApplicationState
    private var draft: Draft {
        get { application.draft }
        nonmutating set { application.draft = newValue }
    }
    @ObservedObject var changes: ServiceChanges
    @State private var showingSidebar = true
    @State private var showingHelp = false
    @State private var showingRuntime = false
    @State private var showingHistory: RunRecord?
    @State private var expanded = false
    @AppStorage("bolt.split") private var split = 0.56
    @GestureState private var resizing: CGFloat = 0
    @State private var fileError: String?
    @State private var pending: Replacement?
    @State private var editorID = UUID()

    private struct Replacement: Identifiable {
        let id = UUID()
        let draft: Draft
        let repeatJob: Job?
    }

    private var currentInstance: String? { session.backend == .offline ? nil : instance }
    private var fontSize: CGFloat { CGFloat(max(11, min(editorSize, 22))) }
    private var canRun: Bool {
        session.ready && !session.busy && (try? validateScript(draft.script)) != nil
    }

    var body: some View {
        HStack(spacing: 0) {
            if showingSidebar {
                Sidebar(session: session, page: $page, showRuntime: $showingRuntime,
                        help: { showingHelp = true }, load: { replace(Draft($0)) })
                Rectangle().fill(Color.line).frame(width: 1)
            }
            VStack(spacing: 0) {
                header
                switch page {
                case .editor: workspace
                case .history:
                    History(session: session, showing: $showingHistory)
                case .images:
                    Images(session: session, configure: { showingRuntime = true }) { tag in
                        if session.selection != tag { session.clearOutput() }
                        session.selection = tag
                        page = .editor
                    }
                case .services:
                    Services(instance: instance, connected: !session.version.isEmpty,
                             configure: { showingRuntime = true }, fontSize: fontSize,
                             image: session.selection, draft: draft, changes: changes).id(instance)
                }
                statusBar
            }
            .padding(.horizontal, 22)
            .padding(.top, showingSidebar ? 0 : 22)
        }
        .ignoresSafeArea(.container, edges: .top)
        .foregroundColor(.title).background(Color.base.ignoresSafeArea())
        .tint(.jade)
        .focusedSceneValue(\.workspace, WorkspaceActions(
            new: { replace(Draft()) }, open: open, save: { _ = save() },
            show: { page = $0 }, runtime: { showingRuntime = true },
            busy: session.busy || showingHistory != nil || showingRuntime || showingHelp || pending != nil))
        .alert("Service command failed", isPresented: .init(get: { changes.failure != nil }, set: { if !$0 { changes.failure = nil } })) {
            Button("OK") { changes.failure = nil }
        } message: { Text(changes.failure ?? "") }
        .onAppear { session.rememberRuns = keepHistory }
        .onChange(of: session.backend) { backend in
            if backend == .offline && page == .services { page = .editor }
        }
        .onChange(of: keepHistory) { active in
            session.rememberRuns = active
            if !active { showingHistory = nil; session.clearHistory() }
        }
        .onDisappear { session.cancel() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in
            session.cancel()
        }
        .sheet(isPresented: $showingHelp) { QuickStart() }
        .sheet(isPresented: $showingRuntime) {
            RuntimeSettings(session: session, instance: $instance)
        }
        .sheet(item: $showingHistory) { record in
            RunDetail(record: record, fontSize: fontSize, canRun: !session.busy && session.ready &&
                      record.job.canRepeat(on: currentInstance, images: session.tags)) { run in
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

    private var header: some View {
        HStack(spacing: 12) {
            Tool("sidebar.left", showingSidebar ? "Hide sidebar" : "Show sidebar") { showingSidebar.toggle() }
                .keyboardShortcut("s", modifiers: [.command, .control])
            Text(page.rawValue).font(.system(size: 21, weight: .semibold)).kerning(-0.45)
            Spacer(minLength: 0)
            if page == .editor {
                Button {
                    if session.ready { page = .images } else { showingRuntime = true }
                } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "shippingbox").foregroundColor(.muted)
                        Text(session.selection ?? "Choose runtime").lineLimit(1).truncationMode(.middle)
                            .font(.system(size: 12, weight: .medium, design: .monospaced))
                        Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold)).foregroundColor(.muted)
                    }
                    .padding(.horizontal, 12).frame(height: 34)
                    .background(Color.surface, in: RoundedRectangle(cornerRadius: 9))
                    .overlay(RoundedRectangle(cornerRadius: 9).strokeBorder(Color.line))
                }
                .buttonStyle(.plain).disabled(session.busy).help("Choose the image for this job")
            }
            if session.busy {
                Button { session.cancel() } label: {
                    Label(session.stopping != nil ? "Stopping…" : (session.backend == .offline ? "Stop job" : "Cancel client"), systemImage: "stop.fill")
                }.buttonStyle(ActionStyle(destructive: true)).keyboardShortcut(".", modifiers: .command)
                    .disabled(session.stopping != nil)
            } else if page == .editor {
                Button { run() } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "play.fill").font(.system(size: 11))
                        Text("Run").font(.system(size: 14, weight: .semibold))
                        Text("⌘↩").font(.system(size: 12, weight: .medium)).opacity(0.7).accessibilityHidden(true)
                    }
                }
                .buttonStyle(ActionStyle()).keyboardShortcut(.return, modifiers: .command)
                .disabled(!canRun).help("Run script (⌘ Return)").accessibilityLabel("Run script")
            }
        }
        .frame(height: 72).padding(.leading, -5)
    }

    private var workspace: some View {
        GeometryReader { proxy in
            let available = proxy.size.height - 16
            let preferred = min(available - 173, max(201, available * split))
            let height = min(available - 173, max(201, preferred + resizing))
            VStack(spacing: 0) {
                if !expanded {
                    VStack(spacing: 0) {
                        HStack(spacing: 10) {
                            Image(systemName: "chevron.left.forwardslash.chevron.right").foregroundColor(.jade)
                                .font(.system(size: 14, weight: .semibold))
                            Text(draft.name).font(.system(size: 13, weight: .medium, design: .monospaced))
                                .lineLimit(1).truncationMode(.middle).help(draft.name)
                            if draft.edited { Circle().fill(Color.amber).frame(width: 6, height: 6).accessibilityLabel("Edited") }
                            Spacer(minLength: 4)
                            HStack(spacing: 3) {
                                Tool("plus", "New script (⌘N)") { replace(Draft()) }
                                Tool("folder", "Open script (⌘O)") { open() }
                                Tool("square.and.arrow.down", "Save a copy (⌘S)") { _ = save() }
                            }.disabled(session.busy)
                        }
                        .padding(.leading, 18).padding(.trailing, 11).frame(height: 46)
                        Rule()
                        ShellEditor(script: $application.draft.script, editable: !session.busy, pointSize: fontSize).id(editorID)
                        Rule()
                        HStack(spacing: 9) {
                            Toggle("Read-only root", isOn: $application.draft.readOnly).toggleStyle(.switch).controlSize(.mini)
                                .disabled(session.busy).help("Disable to allow temporary writes that disappear on exit")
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
                    Rectangle().fill(Color.clear).frame(height: 16).contentShape(Rectangle())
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
                        validScript: (try? validateScript(draft.script)) != nil)
            }.frame(width: proxy.size.width, height: proxy.size.height)
        }
    }

    private var statusBar: some View {
        HStack(spacing: 18) {
            switch page {
            case .editor:
                Label("Network off", systemImage: "network.slash")
                Label("60 s limit", systemImage: "timer")
                if session.backend == .offline {
                    Label("512 MiB", systemImage: "memorychip")
                    Label("2 vCPU", systemImage: "cpu")
                }
            case .history:
                Label(keepHistory ? "Up to 20 runs in memory" : "Session history is off", systemImage: "clock")
            case .images:
                Label(session.tags.count == 1 ? "1 local image" : "\(session.tags.count) local images", systemImage: "shippingbox")
            case .services:
                Label("Detached CLI jobs continue after you quit Bolt.", systemImage: "info.circle")
            }
            Spacer(minLength: 0)
            if showingSidebar, session.backend == .offline {
                Text("Linux / arm64").font(.system(size: 11, design: .monospaced))
            } else {
                Button { showingRuntime = true } label: {
                    HStack(spacing: 7) {
                        Text(session.backend == .offline ? "Built-in VM" : "Lima · \(instance)").lineLimit(1)
                        Image(systemName: "chevron.up.chevron.down").font(.system(size: 9, weight: .medium))
                    }
                }.buttonStyle(.plain).disabled(session.busy).help("Runtime settings")
            }
        }
        .font(.system(size: 11.5, weight: .medium)).foregroundColor(.muted).frame(height: 43)
        .lineLimit(1)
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
        if let job = action.repeatJob, job.canRepeat(on: currentInstance, images: session.tags) {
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
