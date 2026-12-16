import SwiftUI
import BoltBridge

/// Keep pending actions and failures alive across page and window changes.
@MainActor
final class ServiceChanges: ObservableObject {
    @Published private(set) var busy = false
    @Published private(set) var starting: String?
    @Published private(set) var revision = 0
    @Published var failure: String?
    var lastStart: (target: RuntimeTarget, name: String)?

    func inspect(_ tag: String, expectedID: String?, on target: RuntimeTarget) async throws -> (ImageCommand, String) {
        let listing = try await query(.images, on: target)
        guard ImageCommand.installed(tag, id: expectedID, in: listing) else { throw BridgeError.changedImage }
        let text = try await query(.inspectImage(tag), on: target)
        let command = try ImageCommand(inspecting: text, tag: tag, expectedID: expectedID)
        return (command, text)
    }

    func start(_ launch: ContainerLaunch, on target: RuntimeTarget) {
        perform(on: target, starting: launch.name) {
            // A Lima CLI can replace a tag while the run sheet is open.
            // Check again as close as possible to run. The CLI still takes a tag.
            let (current, _) = try await self.inspect(launch.image, expectedID: launch.defaults?.id, on: target)
            let action = try launch.action(rechecking: current)
            _ = try await self.query(action, on: target)
            self.lastStart = (target, launch.name)
        }
    }

    func update(_ info: ContainerInfo, policy: String, on target: RuntimeTarget) {
        perform(on: target) {
            _ = try await self.query(.updatePolicy(name: info.name, id: info.id, policy: policy), on: target)
        }
    }

    func stop(name: String, id: String, on target: RuntimeTarget) {
        perform(on: target) {
            _ = try await self.query(.stopContainer(name: name, id: id), on: target)
        }
    }

    private func perform(on target: RuntimeTarget, starting name: String? = nil,
                         _ change: @escaping @MainActor () async throws -> Void) {
        guard !busy else { return }
        busy = true
        starting = name
        Task {
            do { try await change() }
            catch { failure = target.title + ". " + error.localizedDescription }
            starting = nil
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
