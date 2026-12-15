import SwiftUI
import BoltBridge

/// Keep pending actions and failures alive across page and window changes.
@MainActor
final class ServiceChanges: ObservableObject {
    @Published private(set) var busy = false
    @Published private(set) var revision = 0
    @Published var failure: String?
    var lastStart: (target: RuntimeTarget, name: String)?

    func perform(_ action: Action, on target: RuntimeTarget) {
        guard !busy else { return }
        busy = true
        Task {
            do {
                _ = try await query(action, on: target)
                if case let .start(name, _, _, _) = action { lastStart = (target, name) }
            }
            catch { failure = target.title + ". " + error.localizedDescription }
            busy = false
            revision += 1
        }
    }

    func containers(on target: RuntimeTarget, timeout: UInt64 = 75) async throws -> [Service] {
        let result: String
        do {
            result = try await query(.containers, on: target, timeout: timeout)
        } catch let error as NSError where error.domain == "Bolt" {
            // Older clients cannot supply a stable ID. Keep actions disabled.
            let message = error.localizedDescription.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !target.managed, ["bolt: usage: bolt ps", "bolt: unknown or pending service"].contains(message)
            else { throw error }
            return try await Service.parse(query(.services, on: target))
        }
        return try Service.parseJSON(result)
    }

    func query(_ action: Action, on target: RuntimeTarget, timeout: UInt64 = 75) async throws -> String {
        try Task.checkCancellation()
        let client = try target.client(action)
        return try await read(client, seconds: timeout)
    }

    func add(_ archive: ImageArchive, tag: String, to guest: ManagedGuest, session: Session) {
        guard !busy, !session.busy, session.managed?.ready == true, session.backend == .managed else { return }
        busy = true
        Task {
            defer { busy = false }
            do {
                let target = RuntimeTarget.managed(guest)
                let current = try await query(.images, on: target)
                guard !Lima.imageNames(in: current).contains(tag) else {
                    session.setImages(current)
                    failure = "The tag \(tag) is already in use. Choose a new tag."
                    return
                }
                _ = try await read(guest.importArchive(archive, tag: tag), seconds: 245)
                let images = try await query(.images, on: target)
                if session.backend == .managed { session.setImages(images, preferred: tag) }
            } catch {
                failure = "Could not finish importing \(tag). \(error.localizedDescription) Refresh Images before retrying."
            }
        }
    }

    private func read(_ client: Client, seconds: UInt64) async throws -> String {
        let timeout = Task {
            do { try await Task.sleep(nanoseconds: seconds * 1_000_000_000) } catch { return }
            client.cancel()
        }
        defer { timeout.cancel() }
        let result = try await withTaskCancellationHandler {
            try await Task.detached { try client.collect() }.value
        } onCancel: { client.cancel() }
        try Task.checkCancellation()
        guard result.code == 0 else {
            throw NSError(domain: "Bolt", code: Int(result.code), userInfo: [
                NSLocalizedDescriptionKey: result.text.isEmpty ? "The Linux command returned exit \(result.code)." : String(result.text.prefix(240))
            ])
        }
        return result.text
    }
}

struct StartContainer: View {
    let target: RuntimeTarget
    let image: String
    let draft: Draft
    let fontSize: CGFloat
    let start: (String) -> Void
    @State private var name = ""
    @Environment(\.dismiss) private var dismiss

    private var valid: Bool {
        let action = Action.start(name: name, image: image, script: draft.script, readOnly: draft.readOnly)
        switch target {
        case .managed(let guest): return (try? guest.request(action)) != nil
        case .lima(let instance): return (try? Lima(instance: instance).arguments(action)) != nil
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Start a container").font(.title2.bold())
            Text(target.managed ? "Start the workspace script in Bolt Linux. It runs until it exits, you stop it or you quit Bolt. Closing the window leaves it running." :
                 "Start the workspace script in \(target.title). It stays in the VM until it exits or you stop it.")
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
