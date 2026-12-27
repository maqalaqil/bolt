import Foundation

/// Only display the fields needed for the selected container. In particular,
/// do not pass environment, commands, health logs or host paths to the UI.
public struct DockerInspection: Decodable, Sendable {
    public struct Mount: Decodable, Sendable {
        public let `Type`: String
        public let Name: String?
        public let Destination: String
        public let RW: Bool?
    }

    public struct Endpoint: Decodable, Sendable {
        public let IPAddress, Gateway: String?
        public let DNSNames, Aliases: [String]?
    }

    public struct Host: Decodable, Sendable {
        public struct Policy: Decodable, Sendable {
            public let Name: String?
        }
        public let NetworkMode: String?
        public let ReadonlyRootfs, AutoRemove: Bool?
        public let RestartPolicy: Policy?
        public let Tmpfs: [String: String]?
    }

    public struct Process: Decodable, Sendable {
        public let Status: String
        public let StartedAt: String?
        public let Pid, ExitCode: Int?
        public let OOMKilled: Bool?
    }

    private struct ConfigFields: Decodable, Sendable {
        let User: String?
    }
    private struct NetworkFields: Decodable, Sendable {
        let Networks: [String: Endpoint]?
    }

    private let Config: ConfigFields?
    private let NetworkSettings: NetworkFields?
    public let Id: String
    public let State: Process
    public let RestartCount: Int?
    public let Mounts: [Mount]?
    public let HostConfig: Host?

    public var user: String { Config?.User?.nonempty ?? "Image default" }
    public var networks: [String: Endpoint] { NetworkSettings?.Networks ?? [:] }

    public var lifetime: String {
        guard let autoRemove = HostConfig?.AutoRemove else {
            return "The engine did not report automatic removal. Save important data before stopping."
        }
        if autoRemove { return "Auto-remove deletes this container, its writable files and logs when it exits." }
        return "Stop and restart keep the container ID, writable layer and retained logs until removal."
    }

    public var storage: [String] {
        var rows = (Mounts ?? []).map { mount in
            let access = mount.RW.map { $0 ? "Read/write" : "Read only" } ?? "Access unknown"
            let kind = mount.Type == "volume" ? mount.Name?.nonempty ?? "Volume" : mount.Type
            return "\(kind) → \(mount.Destination) · \(access)"
        }
        // HostConfig.Tmpfs entries are not always included in Mounts.
        for path in (HostConfig?.Tmpfs ?? [:]).keys where !(Mounts ?? []).contains(where: { $0.Destination == path }) {
            rows.append("tmpfs → \(path) · Temporary")
        }
        return rows.sorted()
    }
}

private extension String {
    var nonempty: String? { isEmpty ? nil : self }
}

public extension DockerAPI {
    func inspect(_ id: String) throws -> DockerInspection {
        guard !id.isEmpty else { throw DockerError.invalidReply }
        let details = try list(DockerInspection.self, "/containers/\(DockerChange.segment(id))/json")
        guard details.Id == id else { throw DockerError.invalidReply }
        return details
    }
}

public extension DockerContainer {
    var canStart: Bool { State == "created" || State == "exited" }
    var hostBindings: [String] {
        (Ports ?? []).compactMap { port in
            guard let number = port.PublicPort else { return nil }
            let ip = port.IP ?? ""
            let prefix = ip.isEmpty ? "" : ip.contains(":") ? "[\(ip)]:" : "\(ip):"
            return "\(prefix)\(number) → \(port.PrivatePort)/\(port.Type)"
        }.sorted()
    }

    var exposedOnly: [String] {
        (Ports ?? []).filter { $0.PublicPort == nil }.map { "\($0.PrivatePort)/\($0.Type)" }.sorted()
    }
}

/// IDs are scoped to the engine that can act on them. A native and an API
/// container can have the same name and are refreshed independently.
public enum ContainerEntry: Identifiable, Equatable, Sendable {
    case native(Service), api(DockerContainer)

    public var id: String {
        switch self {
        case .native(let service): return "native:" + (service.info?.id ?? "legacy:\(service.name):\(service.pid ?? 0)")
        case .api(let item): return "api:" + item.Id
        }
    }

    public var shortID: String {
        switch self {
        case .native(let item): return item.info.map { String($0.id.prefix(12)) } ?? "Legacy engine"
        case .api(let item): return String(item.Id.prefix(12))
        }
    }

    public var name: String {
        switch self {
        case .native(let item): return item.name
        case .api(let item): return item.name
        }
    }

    public var owner: String {
        switch self {
        case .native: return "Native CLI"
        case .api(let item): return item.project == nil ? "Bolt API" : "Compose"
        }
    }

    public var state: String {
        switch self {
        case .native(let item): return item.status
        case .api(let item): return item.State
        }
    }

    public var image: String {
        switch self {
        case .native(let item): return item.info?.image ?? "Unknown image"
        case .api(let item): return item.Image
        }
    }

    public var bindings: [String] {
        switch self {
        case .native(let item): return item.info?.ports ?? []
        case .api(let item): return item.hostBindings
        }
    }

    public var portSummary: String {
        let mappings = bindings
        guard let first = mappings.first else { return "—" }
        // Native bindings are container → host. The API uses host → container.
        let host = first.components(separatedBy: " -> ").last ?? first
        let address = host.components(separatedBy: " → ").first ?? host
        let count = mappings.count
        return count > 1 ? "\(address) +\(count - 1)" : address
    }
}

/// Preserve the exact subject of a confirmation. Never substitute a new
/// container that subsequently acquired the same name.
public struct ConfirmedContainerChange: Sendable {
    public let change: DockerChange
    private let target: DockerContainer
    private let shown: DockerInspection?

    public init(_ change: DockerChange, target: DockerContainer, shown: DockerInspection?) {
        self.change = change
        self.target = target
        self.shown = shown
    }

    public func apply(to api: DockerAPI) throws {
        let id = target.Id
        guard id.utf8.count == 64, id.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { throw DockerError.invalidReply }
        let current = try api.inspect(id)
        let stale = DockerError.refused("Container changed. Refresh and review the action again.")
        guard current.State.Status == target.State, let removal = current.HostConfig?.AutoRemove else { throw stale }
        if let shown {
            guard shown.Id == id, shown.State.Status == target.State,
                  shown.State.StartedAt == current.State.StartedAt, shown.State.Pid == current.State.Pid,
                  shown.RestartCount == current.RestartCount, shown.HostConfig?.AutoRemove == removal
            else { throw stale }
        }
        switch change {
        case .start(id) where target.canStart,
             .stop(id) where target.running,
             .restart(id) where !removal && target.State == "running",
             .removeContainer(id):
            try change.apply(to: api)
        default: throw stale
        }
    }
}
