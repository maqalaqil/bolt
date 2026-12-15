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
        CommandMenu("Workspace") {
            Button("Script Editor") { actions?.show(.editor) }.keyboardShortcut("1").disabled(actions == nil)
            Button("Run History") { actions?.show(.history) }.keyboardShortcut("2").disabled(actions == nil)
            Button("Images") { actions?.show(.images) }.keyboardShortcut("3").disabled(actions == nil)
            Button("Containers") { actions?.show(.services) }.keyboardShortcut("4").disabled(actions == nil)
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

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if changes.busy {
            let alert = NSAlert()
            alert.messageText = "A container command is still running."
            alert.informativeText = "Quitting can leave the container running in Lima. Check its status before trying again."
            alert.addButton(withTitle: "Wait")
            alert.addButton(withTitle: "Quit Anyway")
            guard alert.runModal() == .alertSecondButtonReturn else { return .terminateCancel }
        }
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
