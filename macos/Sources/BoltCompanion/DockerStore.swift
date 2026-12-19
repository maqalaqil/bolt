import BoltBridge
import Foundation

/// What the Docker API of Bolt Linux lists, and the changes sent to it.
@MainActor
final class DockerStore: ObservableObject {
    @Published private(set) var resources = DockerResources()
    @Published private(set) var loaded = false
    @Published private(set) var problem: String?
    @Published private(set) var pending: Set<DockerChange> = []
    @Published var failure: String?
    let api: DockerAPI

    init(guest: ManagedGuest) {
        api = DockerAPI(socket: guest.directory.appendingPathComponent("docker.sock").path)
    }

    func refresh() async {
        let api = api
        do {
            let next = try await Task.detached { try DockerResources(api) }.value
            guard !Task.isCancelled else { return }
            if next != resources { resources = next }
            loaded = true
            problem = nil
        } catch {
            if !Task.isCancelled { problem = error.localizedDescription }
        }
    }

    /// Apply changes one after another. The first refusal ends the group.
    func apply(_ changes: [DockerChange]) async {
        let api = api
        pending.formUnion(changes)
        defer { pending.subtract(changes) }
        do {
            try await Task.detached { for change in changes { try change.apply(to: api) } }.value
        } catch { failure = error.localizedDescription }
        await refresh()
    }

    /// The last lines of a container's output.
    func log(_ container: DockerContainer) async throws -> String {
        let api = api
        return try await Task.detached { try api.log(container.Id) }.value
    }
}
