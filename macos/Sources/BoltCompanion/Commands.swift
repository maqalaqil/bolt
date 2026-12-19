import SwiftUI
import BoltBridge

struct WorkspaceActions: FocusedValueKey {
    typealias Value = WorkspaceActions
    let new: () -> Void
    let open: () -> Void
    let save: () -> Void
    let show: (Page) -> Void
    let runtime: () -> Void
    let busy: Bool
}

extension FocusedValues {
    var workspace: WorkspaceActions? {
        get { self[WorkspaceActions.self] }
        set { self[WorkspaceActions.self] = newValue }
    }
}

struct WorkspaceCommands: Commands {
    @FocusedValue(\.workspace) private var actions

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("New Script") { actions?.new() }.keyboardShortcut("n").disabled(actions?.busy != false)
            Button("Open Script…") { actions?.open() }.keyboardShortcut("o").disabled(actions?.busy != false)
        }
        CommandGroup(replacing: .saveItem) {
            Button("Save Script As…") { actions?.save() }.keyboardShortcut("s").disabled(actions?.busy != false)
        }
        CommandMenu("Navigate") {
            Button("Containers") { actions?.show(.services) }.keyboardShortcut("1").disabled(actions == nil)
            Button("Images") { actions?.show(.images) }.keyboardShortcut("2").disabled(actions == nil)
            Button("Volumes") { actions?.show(.volumes) }.keyboardShortcut("6").disabled(actions == nil)
            Button("Networks") { actions?.show(.networks) }.keyboardShortcut("7").disabled(actions == nil)
            Button("Scripts") { actions?.show(.editor) }.keyboardShortcut("3").disabled(actions == nil)
            Button("History") { actions?.show(.history) }.keyboardShortcut("4").disabled(actions == nil)
            Button("Mesh") { actions?.show(.mesh) }.keyboardShortcut("6").disabled(actions == nil)
            Divider()
            Button("Choose Runtime…") { actions?.runtime() }.keyboardShortcut("5").disabled(actions?.busy != false)
        }
    }
}

/// The draft outlives the window. Closing and reopening the window does not
/// discard edits. Only an explicit save writes script contents to disk.
@MainActor
final class ApplicationState: NSObject, NSApplicationDelegate, ObservableObject {
    @Published var draft = Draft(.environment)
    let changes = ServiceChanges()
    let mesh = MeshSession()
    let session: Session
    private let menuBar = MenuBarItem()

    func applicationDidFinishLaunching(_ notification: Notification) {
        menuBar.update()
        NotificationCenter.default.addObserver(forName: UserDefaults.didChangeNotification, object: nil,
                                               queue: .main) { [menuBar] _ in
            MainActor.assumeIsolated { menuBar.update() }
        }
    }

    override init() {
        session = Session()
        super.init()
    }

    func applicationWillTerminate(_ notification: Notification) { mesh.shutdown() }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard !session.terminating else { return .terminateLater }
        if changes.busy {
            let alert = NSAlert()
            alert.messageText = "A container or image command is still running."
            alert.informativeText = "Quitting may interrupt the command or leave a container running in Lima. Check its status before trying again."
            alert.addButton(withTitle: "Wait")
            alert.addButton(withTitle: "Quit Anyway")
            guard alert.runModal() == .alertSecondButtonReturn else { return .terminateCancel }
        }
        guard confirmDraft() == .terminateNow else { return .terminateCancel }
        guard let managed = session.managed, managed.running else { return .terminateNow }
        session.terminating = true
        Task {
            if managed.ready {
                let containers = try? await changes.containers(on: .managed(managed.guest), timeout: 4)
                if containers?.isEmpty != true || session.activeJob?.runtime == .managed {
                    let alert = NSAlert()
                    alert.messageText = "Quit Bolt and stop Bolt Linux?"
                    let names = containers?.prefix(4).map(\.name).joined(separator: ", ")
                    let note = names == nil ? "Bolt could not verify which containers are running." :
                        (names?.isEmpty == true ? "A script is running." : "Running containers include " + (names ?? "") + ".")
                    alert.informativeText = note + " Quitting stops them and discards their logs and temporary files. Imported images remain on disk."
                    alert.addButton(withTitle: "Keep Running")
                    alert.addButton(withTitle: "Quit and Stop")
                    guard alert.runModal() == .alertSecondButtonReturn else {
                        session.terminating = false
                        sender.reply(toApplicationShouldTerminate: false)
                        return
                    }
                }
            }
            session.cancel()
            await managed.shutdown()
            sender.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    private func confirmDraft() -> NSApplication.TerminateReply {
        guard draft.edited else { return .terminateNow }
        let alert = NSAlert()
        alert.messageText = "Save changes to \(draft.name) before quitting?"
        alert.informativeText = "If you discard the changes, your edits will be lost."
        alert.addButton(withTitle: "Save a Copy…")
        alert.addButton(withTitle: "Cancel").keyEquivalent = "\u{1b}"
        alert.addButton(withTitle: "Discard Changes")
        switch alert.runModal() {
        case .alertFirstButtonReturn:
            do { return try draft.saveWithPanel() ? .terminateNow : .terminateCancel }
            catch { NSAlert(error: error).runModal(); return .terminateCancel }
        case .alertThirdButtonReturn: return .terminateNow
        default: return .terminateCancel
        }
    }
}

extension Draft {
    @MainActor mutating func saveWithPanel() throws -> Bool {
        let panel = NSSavePanel()
        panel.title = "Save a copy"
        panel.nameFieldStringValue = name
        guard panel.runModal() == .OK, let url = panel.url else { return false }
        try saveCopy(to: url)
        return true
    }
}
