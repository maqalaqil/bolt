import BoltBridge
import Foundation

/// What the Docker API of Bolt Linux lists, and the changes sent to it.
@MainActor
final class DockerStore: ObservableObject {
    @Published private(set) var resources = DockerResources()
    @Published private(set) var loaded = false
    @Published private(set) var containersLoaded = false
    private var generation = 0
    @Published private(set) var problem: String?
    @Published private(set) var pending: Set<DockerChange> = []
    @Published var failure: String?
    let api: DockerAPI?

    init(guest: ManagedGuest?) {
        api = guest.map { DockerAPI(socket: $0.directory.appendingPathComponent("docker.sock").path) }
    }

    func refresh(containersOnly: Bool = false) async {
        guard let api else { return }
        generation += 1
        let request = generation
        do {
            var next: DockerResources
            if containersOnly {
                let rows = try await Task.detached {
                    try api.list([DockerContainer].self, "/containers/json?all=1")
                }.value
                next = resources
                next.containers = rows
            } else {
                next = try await Task.detached { try DockerResources(api) }.value
            }
            guard !Task.isCancelled, request == generation else { return }
            if next != resources { resources = next }
            containersLoaded = true
            if !containersOnly { loaded = true }
            problem = nil
        } catch {
            if !Task.isCancelled && request == generation { problem = error.localizedDescription }
        }
    }

    /// Apply changes one after another. The first refusal ends the group.
    func apply(_ changes: [DockerChange]) async {
        await perform(changes) { api in
            for change in changes { try change.apply(to: api) }
        }
    }

    func applyContainers(_ changes: [ConfirmedContainerChange], members: Set<String>?) async {
        await perform(changes.map(\.change)) { api in
            if let members {
                let rows = try api.list([DockerContainer].self, "/containers/json?all=1")
                guard let name = rows.first(where: { members.contains($0.Id) })?.project,
                      Set(rows.filter { $0.project == name }.map(\.Id)) == members else {
                    throw DockerError.refused("Project membership changed. Refresh and review the project again.")
                }
            }
            for action in changes { try action.apply(to: api) }
        }
    }

    private func perform(_ changes: [DockerChange], operation: @escaping @Sendable (DockerAPI) throws -> Void) async {
        guard let api, pending.isDisjoint(with: changes) else { return }
        generation += 1
        pending.formUnion(changes)
        defer { pending.subtract(changes) }
        do {
            try await Task.detached { try operation(api) }.value
        } catch { failure = error.localizedDescription }
        await refresh()
    }
}
