import Foundation
#if canImport(Darwin)
import Darwin
#else
import Glibc
#endif

/// A small client for the Docker API on a local Unix socket. Every request
/// uses its own connection, blocks its thread and has a time limit.
public struct DockerAPI: Sendable, Hashable {
    public let socket: String
    static let version = "/v1.44"
    static let maxReply = 32 * 1024 * 1024

    public init(socket: String) { self.socket = socket }

    public enum Method: String, Sendable { case get = "GET", post = "POST", delete = "DELETE" }

    public func data(_ method: Method, _ path: String, seconds: Int = 30) throws -> Data {
        let fd = try connect(seconds: seconds)
        defer { close(fd) }
        let request = "\(method.rawValue) \(Self.version)\(path) HTTP/1.1\r\nHost: bolt\r\n"
            + "Content-Length: 0\r\nConnection: close\r\n\r\n"
        try Self.send(Array(request.utf8), to: fd)
        var reply = [UInt8]()
        var buffer = [UInt8](repeating: 0, count: 64 * 1024)
        while true {
            let count = read(fd, &buffer, buffer.count)
            if count < 0 && errno == EINTR { continue }
            guard count >= 0 else { throw DockerError.unavailable }
            if count == 0 { break }
            reply += buffer[..<count]
            guard reply.count <= Self.maxReply else { throw DockerError.invalidReply }
        }
        return try Self.parse(Data(reply))
    }

    public func list<T: Decodable>(_ type: T.Type, _ path: String) throws -> T {
        do { return try JSONDecoder().decode(type, from: data(.get, path)) }
        catch is DecodingError { throw DockerError.invalidReply }
    }

    /// The last lines of both output streams.
    public func log(_ container: String, lines: Int = 1000) throws -> String {
        struct Details: Decodable {
            struct Config: Decodable { let Tty: Bool? }
            let Config: Config?
        }
        let path = "/containers/\(DockerChange.segment(container))"
        let details = try list(Details.self, path + "/json")
        let output = try data(.get, path + "/logs?stdout=1&stderr=1&tail=\(lines)")
        return Self.logText(output, terminal: details.Config?.Tty == true)
    }

    private func connect(seconds: Int) throws -> Int32 {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let path = Array(socket.utf8)
        guard !path.isEmpty, path.count < MemoryLayout.size(ofValue: address.sun_path) else { throw DockerError.unavailable }
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: path) }
        #if canImport(Darwin)
        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        #else
        let fd = Glibc.socket(AF_UNIX, Int32(SOCK_STREAM.rawValue), 0)
        #endif
        guard fd >= 0 else { throw DockerError.unavailable }
        _ = fcntl(fd, F_SETFD, FD_CLOEXEC)
        #if canImport(Darwin)
        var enabled: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &enabled, socklen_t(MemoryLayout<Int32>.size))
        #endif
        var limit = timeval(tv_sec: seconds, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &limit, socklen_t(MemoryLayout<timeval>.size))
        let result = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                #if canImport(Darwin)
                Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
                #else
                Glibc.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
                #endif
            }
        }
        guard result == 0 else { close(fd); throw DockerError.unavailable }
        return fd
    }

    private static func send(_ bytes: [UInt8], to fd: Int32) throws {
        var sent = 0
        while sent < bytes.count {
            let count = bytes[sent...].withUnsafeBytes { write(fd, $0.baseAddress, $0.count) }
            if count < 0 && errno == EINTR { continue }
            guard count > 0 else { throw DockerError.unavailable }
            sent += count
        }
    }

    /// Split a complete HTTP/1.1 reply and undo its transfer encoding.
    static func parse(_ reply: Data) throws -> Data {
        guard let end = reply.range(of: Data("\r\n\r\n".utf8)),
              let head = String(data: reply[..<end.lowerBound], encoding: .utf8) else { throw DockerError.invalidReply }
        let lines = head.components(separatedBy: "\r\n")
        let parts = lines[0].split(separator: " ")
        guard parts.count >= 2, parts[0].hasPrefix("HTTP/1."), let status = Int(parts[1]) else { throw DockerError.invalidReply }
        var body = Data(reply[end.upperBound...])
        if lines.dropFirst().contains(where: {
            $0.lowercased().filter { $0 != " " } == "transfer-encoding:chunked"
        }) { body = try unchunk(body) }
        guard (200..<300).contains(status) || status == 304 else {
            let message = (try? JSONDecoder().decode([String: String].self, from: body))?["message"]
            throw DockerError.refused(message ?? "The engine answered with status \(status).")
        }
        return body
    }

    private static func unchunk(_ body: Data) throws -> Data {
        var result = Data()
        var rest = body[...]
        while let line = rest.range(of: Data("\r\n".utf8)) {
            let text = String(decoding: rest[..<line.lowerBound], as: UTF8.self).prefix { $0 != ";" }
            guard let size = Int(text, radix: 16), size >= 0,
                  rest.distance(from: line.upperBound, to: rest.endIndex) >= size + 2 else { throw DockerError.invalidReply }
            if size == 0 { return result }
            let last = rest.index(line.upperBound, offsetBy: size)
            result += rest[line.upperBound..<last]
            rest = rest[rest.index(last, offsetBy: 2)...]
        }
        throw DockerError.invalidReply
    }

    /// Container output without a terminal arrives in frames of both streams.
    public static func logText(_ data: Data, terminal: Bool) -> String {
        guard !terminal else { return String(decoding: data, as: UTF8.self) }
        var text = Data()
        var rest = data[...]
        while rest.count >= 8 {
            let head = Array(rest.prefix(8))
            let size = head[4...].reduce(0) { $0 << 8 | Int($1) }
            rest = rest.dropFirst(8)
            text += rest.prefix(size)
            rest = rest.dropFirst(size)
        }
        return String(decoding: text, as: UTF8.self)
    }
}

public enum DockerError: LocalizedError, Equatable {
    case unavailable, invalidReply, refused(String)
    public var errorDescription: String? {
        switch self {
        case .unavailable: return "The engine does not answer. Open Runtime and start Bolt Linux."
        case .invalidReply: return "The engine sent an answer that Bolt does not understand."
        case let .refused(message): return message
        }
    }
}

public struct DockerContainer: Decodable, Identifiable, Hashable, Sendable {
    public struct Port: Decodable, Hashable, Sendable {
        public let PrivatePort: Int
        public let PublicPort: Int?
        public let IP: String?
        public let `Type`: String
    }
    public let Id: String
    public let Names: [String]?
    public let Image: String
    public let Command: String?
    public let State: String
    public let Status: String
    public let Labels: [String: String]?
    public let Ports: [Port]?

    public var id: String { Id }
    public var running: Bool { State == "running" || State == "restarting" }
    public var name: String {
        guard let first = Names?.first else { return String(Id.prefix(12)) }
        return first.hasPrefix("/") ? String(first.dropFirst()) : first
    }
    public var project: String? { Labels?["com.docker.compose.project"].flatMap { $0.isEmpty ? nil : $0 } }
    public var title: String { project == nil ? name : Labels?["com.docker.compose.service"] ?? name }
    public var published: [String] {
        let all = (Ports ?? []).compactMap { port in port.PublicPort.map { "\($0) → \(port.PrivatePort)/\(port.Type)" } }
        return Array(Set(all)).sorted()
    }
}

public struct DockerImage: Decodable, Identifiable, Hashable, Sendable {
    public let Id: String
    public let RepoTags: [String]?
    public let Size: Int64?
    public let Created: Int64?
    public var id: String { Id }
    public var name: String { RepoTags?.first { $0 != "<none>:<none>" } ?? "Untagged image" }
}

public struct DockerVolume: Decodable, Identifiable, Hashable, Sendable {
    public let Name: String
    public let Driver: String
    public let CreatedAt: String?
    public let Labels: [String: String]?
    public var id: String { Name }
    struct List: Decodable { let Volumes: [DockerVolume]? }
}

public struct DockerNetwork: Decodable, Identifiable, Hashable, Sendable {
    public let Id: String
    public let Name: String
    public let Driver: String
    public let Internal: Bool?
    public let Labels: [String: String]?
    public var id: String { Id }
    /// The engine creates these, and they cannot be removed.
    public var builtIn: Bool { ["none", "host", "bridge", "bolt-loopback"].contains(Name) }
}

/// Everything the resource pages show, read in one go.
public struct DockerResources: Sendable, Equatable {
    public var containers: [DockerContainer] = []
    public var images: [DockerImage] = []
    public var volumes: [DockerVolume] = []
    public var networks: [DockerNetwork] = []
    public init() {}

    public init(_ api: DockerAPI) throws {
        containers = try api.list([DockerContainer].self, "/containers/json?all=1")
        images = try api.list([DockerImage].self, "/images/json")
        volumes = try api.list(DockerVolume.List.self, "/volumes").Volumes ?? []
        networks = try api.list([DockerNetwork].self, "/networks")
    }

    public struct Group: Identifiable, Equatable, Sendable {
        public let project: String?
        public let containers: [DockerContainer]
        public var id: String { project ?? "" }
        public var running: Int { containers.filter(\.running).count }
    }

    /// Compose projects in alphabetical order, then all other containers.
    public static func groups(_ containers: [DockerContainer]) -> [Group] {
        let sorted = containers.sorted { $0.title.localizedStandardCompare($1.title) == .orderedAscending }
        let projects = Set(sorted.compactMap(\.project)).sorted { $0.localizedStandardCompare($1) == .orderedAscending }
        let others = sorted.filter { $0.project == nil }
        return projects.map { name in Group(project: name, containers: sorted.filter { $0.project == name }) }
            + (others.isEmpty ? [] : [Group(project: nil, containers: others)])
    }
}

/// A change that a page offers. Names become one escaped path segment.
public enum DockerChange: Hashable, Sendable {
    case start(String), stop(String), restart(String), removeContainer(String)
    case removeImage(String), removeVolume(String), removeNetwork(String)

    public var request: (method: DockerAPI.Method, path: String) {
        switch self {
        case let .start(id): return (.post, "/containers/\(Self.segment(id))/start")
        case let .stop(id): return (.post, "/containers/\(Self.segment(id))/stop")
        case let .restart(id): return (.post, "/containers/\(Self.segment(id))/restart")
        case let .removeContainer(id): return (.delete, "/containers/\(Self.segment(id))?force=1")
        case let .removeImage(id): return (.delete, "/images/\(Self.segment(id))")
        case let .removeVolume(name): return (.delete, "/volumes/\(Self.segment(name))")
        case let .removeNetwork(id): return (.delete, "/networks/\(Self.segment(id))")
        }
    }

    public func apply(to api: DockerAPI) throws {
        _ = try api.data(request.method, request.path, seconds: 60)
    }

    public static func segment(_ text: String) -> String {
        var allowed = CharacterSet(charactersIn: "a"..."z")
        allowed.insert(charactersIn: "A"..."Z")
        allowed.insert(charactersIn: "0"..."9")
        allowed.insert(charactersIn: "-_.:")
        return text.addingPercentEncoding(withAllowedCharacters: allowed) ?? ""
    }
}
