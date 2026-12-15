import SwiftUI
import BoltBridge

/// Keep pending actions and failures alive across page and window changes.
@MainActor
final class ServiceChanges: ObservableObject {
    @Published private(set) var busy = false
    @Published private(set) var revision = 0
    @Published var failure: String?
    var lastStart: (instance: String, name: String)?

    func perform(_ action: Action, on instance: String) {
        guard !busy else { return }
        busy = true
        Task {
            do {
                _ = try await query(action, on: instance)
                if case let .start(name, _, _, _) = action { lastStart = (instance, name) }
            }
            catch { failure = "Lima instance \(instance). " + error.localizedDescription }
            busy = false
            revision += 1
        }
    }

    func containers(on instance: String) async throws -> [Service] {
        let result: String
        do {
            result = try await query(.containers, on: instance)
        } catch let error as NSError where error.domain == "Bolt" {
            // Older clients cannot supply a stable ID. Keep actions disabled.
            let message = error.localizedDescription.trimmingCharacters(in: .whitespacesAndNewlines)
            guard ["bolt: usage: bolt ps", "bolt: unknown or pending service"].contains(message)
            else { throw error }
            return try await Service.parse(query(.services, on: instance))
        }
        return try Service.parseJSON(result)
    }

    func query(_ action: Action, on instance: String) async throws -> String {
        try Task.checkCancellation()
        let client = try Client(executable: Lima.executable(), arguments: Lima(instance: instance).arguments(action))
        let timeout = Task {
            do { try await Task.sleep(nanoseconds: 75_000_000_000) } catch { return }
            client.cancel()
        }
        defer { timeout.cancel() }
        let result = try await withTaskCancellationHandler {
            try await Task.detached { try client.collect() }.value
        } onCancel: { client.cancel() }
        try Task.checkCancellation()
        guard result.code == 0 else {
            throw NSError(domain: "Bolt", code: Int(result.code), userInfo: [
                NSLocalizedDescriptionKey: result.text.isEmpty ? "Lima returned exit \(result.code)." : String(result.text.prefix(240))
            ])
        }
        return result.text
    }
}

struct StartContainer: View {
    let instance: String
    let image: String
    let draft: Draft
    let fontSize: CGFloat
    let start: (String) -> Void
    @State private var name = ""
    @Environment(\.dismiss) private var dismiss

    private var valid: Bool {
        (try? Lima(instance: instance).arguments(.start(name: name, image: image, script: draft.script, readOnly: draft.readOnly))) != nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Start a container").font(.title2.bold())
            Text("Use the workspace script in \(instance). This job stays in the VM until it exits or you stop it. There is no 60-second job limit.")
                .fixedSize(horizontal: false, vertical: true)
            HStack(spacing: 12) {
                Label(image, systemImage: "shippingbox")
                Label("Network off", systemImage: "network.slash")
                Label(draft.readOnly ? "Read-only" : "Temporary writes", systemImage: "internaldrive")
            }.foregroundColor(.secondary).font(.callout)
            ScrollView {
                Text(verbatim: draft.script).font(.system(size: fontSize, design: .monospaced))
                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading).padding(14)
            }.frame(height: 123).panel()
            if (try? validateScript(draft.script)) == nil {
                Text("Enter a valid script in Workspace first.").foregroundColor(.danger)
            }
            TextField("Unique container name", text: $name).textFieldStyle(.roundedBorder)
            Text("Start with a letter or number. Use up to 128 ASCII letters, numbers, dots, hyphens and underscores.")
                .font(.callout).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Start container") { dismiss(); start(name) }.buttonStyle(ActionStyle()).disabled(!valid)
            }
        }.padding(24).frame(width: 510)
    }
}
