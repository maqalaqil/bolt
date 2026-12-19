import AppKit
import BoltBridge

/// Bolt Linux in the menu bar. The state is read when the menu opens, so the
/// item costs nothing in between and never wakes a sleeping VM.
@MainActor
final class MenuBarItem: NSObject, NSMenuDelegate {
    static let setting = "bolt.menuBar"
    private let guest = try? ManagedGuest.bundled()
    private var item: NSStatusItem?
    private var busy: String?

    func update() {
        let wanted = UserDefaults.standard.object(forKey: Self.setting) as? Bool ?? true
        guard wanted, guest != nil else {
            if let item { NSStatusBar.system.removeStatusItem(item) }
            item = nil
            return
        }
        guard item == nil else { return }
        let new = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        new.button?.image = NSImage(systemSymbolName: "bolt.fill", accessibilityDescription: "Bolt")
        let menu = NSMenu()
        menu.delegate = self
        menu.autoenablesItems = false
        new.menu = menu
        item = new
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        fill(menu, state: busy ?? (try? guest?.engineState()) ?? "unknown")
    }

    func fill(_ menu: NSMenu, state: String) {
        menu.removeAllItems()
        menu.addItem(withTitle: "Bolt Linux is \(state)", action: nil, keyEquivalent: "").isEnabled = false
        switch state {
        case "running", "sleeping": add("Stop Bolt Linux…", #selector(stop), to: menu)
        case "stopped": add("Start Bolt Linux", #selector(start), to: menu)
        default: break
        }
        menu.addItem(.separator())
        add("Open Bolt", #selector(open), to: menu)
        add("Quit Bolt", #selector(quit), to: menu)
    }

    private func add(_ title: String, _ action: Selector, to menu: NSMenu) {
        menu.addItem(withTitle: title, action: action, keyEquivalent: "").target = self
    }

    @objc private func start() { run("starting") { try $0.startEngine() } }

    @objc private func stop() {
        let alert = NSAlert()
        alert.messageText = "Stop Bolt Linux?"
        alert.informativeText = "Running containers stop. Images, volumes and stopped containers stay."
        alert.addButton(withTitle: "Stop")
        alert.addButton(withTitle: "Cancel")
        NSApp.activate(ignoringOtherApps: true)
        if alert.runModal() == .alertFirstButtonReturn { run("stopping") { try $0.stopEngine() } }
    }

    /// Opening the app again also brings back a closed window.
    @objc private func open() { NSWorkspace.shared.open(Bundle.main.bundleURL) }

    @objc private func quit() { NSApp.terminate(nil) }

    private func run(_ state: String, _ work: @escaping @Sendable (ManagedGuest) throws -> Void) {
        guard let guest, busy == nil else { return }
        busy = state
        Task {
            do { try await Task.detached { try work(guest) }.value } catch {
                let alert = NSAlert()
                alert.messageText = "Bolt Linux did not finish \(state)."
                alert.informativeText = error.localizedDescription
                NSApp.activate(ignoringOtherApps: true)
                alert.runModal()
            }
            busy = nil
        }
    }
}
