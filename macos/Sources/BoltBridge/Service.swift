import Foundation

/// A supervisor identity persists through restarts and changes on recreation.
public struct ContainerInfo: Decodable, Equatable, Sendable {
    public let id, name, image, status, network: String
    public let pid, exitCode: Int?
    public let startedAt, restarts: Int
    public let health: String?
    public let readOnly: Bool
    public let ports: [String]
    public let restartPolicy: String?
    public let memoryMb, scratchMb, pidsLimit, mountCount, envCount: Int?
    public let cpus: Double?

    public static func validID(_ id: String) -> Bool {
        id.utf8.count == 32 && id.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    // Metadata from 'bolt ps' can include registry paths and immutable digests.
    // Keep launch, import and script selection restricted to native tags.
    private static func displayImage(_ value: String) -> Bool {
        if ManagedGuest.validTag(value) { return true }
        guard (1...255).contains(value.utf8.count),
              value.utf8.allSatisfy({ (33...126).contains($0) }) else { return false }
        let fields = value.split(separator: "@", maxSplits: 1, omittingEmptySubsequences: false)
        if fields.count == 2 {
            guard fields[1].range(of: #"^sha256:[0-9a-f]{64}$"#, options: .regularExpression) != nil
            else { return false }
        }
        var path = fields[0].split(separator: "/", omittingEmptySubsequences: false)
        if path.count > 1, let first = path.first,
           first == "localhost" || first.contains(".") || first.contains(":") || first.contains(where: \.isUppercase) {
            let host = path.removeFirst()
            let port: Substring
            if host.hasPrefix("[") {
                var ip = in6_addr()
                guard let end = host.firstIndex(of: "]"),
                      inet_pton(AF_INET6, String(host[..<end].dropFirst()), &ip) == 1 else { return false }
                port = host[host.index(after: end)...]
            } else {
                let domain = host.prefix { $0 != ":" }
                for label in domain.split(separator: ".", omittingEmptySubsequences: false) {
                    guard label.range(of: #"^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?$"#,
                                      options: .regularExpression) != nil else { return false }
                }
                port = host.dropFirst(domain.count)
            }
            if !port.isEmpty && (!port.hasPrefix(":") || !port.dropFirst().allSatisfy(\.isNumber) ||
                                 UInt16(port.dropFirst()) == nil) { return false }
        }
        if let last = path.last, let colon = last.firstIndex(of: ":") {
            let tag = last[last.index(after: colon)...]
            guard tag.range(of: #"^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,127}$"#, options: .regularExpression) != nil else { return false }
            path[path.count - 1] = last[..<colon]
        }
        return path.allSatisfy {
            $0.range(of: #"^[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*$"#, options: .regularExpression) != nil
        }
    }

    var valid: Bool {
        (restartPolicy.map(LaunchSettings.validPolicy) ?? true) && Self.validID(id) && Lima.valid(name, extras: "._-", max: 128) &&
        Self.displayImage(image) &&
        ["pending", "starting", "running", "restarting", "stopping", "exited"].contains(status) &&
        ["none", "loopback", "bridge", "slirp"].contains(network) &&
        [nil, "starting", "healthy", "unhealthy"].contains(health) &&
        (pid == nil || (1...Int(Int32.max)).contains(pid ?? 0)) && restarts >= 0 &&
        (0...32_503_680_000).contains(startedAt) &&
        ports.allSatisfy { $0.utf8.count <= 128 && $0.rangeOfCharacter(from: .controlCharacters) == nil }
    }
}

/// Legacy listings are usable for display, never as guarded command IDs.
public struct Service: Identifiable, Equatable, Sendable {
    public var id: String { info?.id ?? name }
    public let name: String
    public let pid: Int?
    public let status: String
    public let info: ContainerInfo?

    public static func parseJSON(_ text: String) throws -> [Service] {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let entries = try decoder.decode([ContainerInfo].self, from: Data(text.utf8))
        var ids = Set<String>(), names = Set<String>()
        return try entries.map { item in
            guard item.valid, ids.insert(item.id).inserted, names.insert(item.name).inserted
            else { throw BridgeError.invalidService }
            return Service(name: item.name, pid: item.pid, status: item.status, info: item)
        }
    }

    public static func tail(_ text: String, count: Int) -> String {
        guard count > 0 else { return text }
        var end = text.endIndex
        if text.last?.isNewline == true { end = text.index(before: end) }
        for _ in 0..<count {
            guard let index = text[..<end].lastIndex(where: \.isNewline) else { return text }
            end = index
        }
        return String(text[text.index(after: end)...])
    }

    public static func matchingLines(_ text: String, query: String) -> String {
        guard !query.isEmpty else { return text }
        return text.split(whereSeparator: \.isNewline)
            .filter { $0.localizedCaseInsensitiveContains(query) }.joined(separator: "\n")
    }

    public static func parse(_ text: String) throws -> [Service] {
        let rows = text.split(whereSeparator: \.isNewline)
        guard let start = rows.firstIndex(of: "NAME\tPID\tSTATUS") else { throw BridgeError.invalidService }
        var seen = Set<String>()
        return try rows.dropFirst(start + 1).map { row in
            let fields = row.split(separator: "\t", omittingEmptySubsequences: false)
            guard fields.count == 3,
                  Lima.valid(String(fields[0]), extras: "._-", max: 128),
                  seen.insert(String(fields[0])).inserted,
                  fields[1] == "-" || (Int(fields[1]) ?? 0) > 0,
                  !fields[2].isEmpty else { throw BridgeError.invalidService }
            return Service(name: String(fields[0]), pid: Int(fields[1]), status: String(fields[2]), info: nil)
        }
    }
}
