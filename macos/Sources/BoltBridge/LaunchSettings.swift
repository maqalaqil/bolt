import Foundation

public struct SettingsError: LocalizedError {
    public let message: String
    public init(_ message: String) { self.message = message }
    public var errorDescription: String? { message }
}

/// No client can insert raw flags. Each validated field becomes a separate argv value.
public struct LaunchSettings: Equatable, Sendable {
    public static let policies = ["no", "on-failure", "always", "unless-stopped"]
    public var restart = "no"
    public var network = "none"
    public var hostname = ""
    public var user = ""
    public var workdir = ""
    public var environment = ""
    public var mounts = ""
    public var ports = ""
    public var health = ""
    public var interval = ""
    public var retries = ""
    public var scratch = ""
    public var memory = ""
    public var cpus = ""
    public var pids = ""
    public var secure = false
    public init() {}

    public static func validPolicy(_ value: String) -> Bool {
        if policies.contains(value) { return true }
        guard value.hasPrefix("on-failure:") else { return false }
        let count = value.dropFirst("on-failure:".count)
        return count.first != "0" && count.utf8.allSatisfy { (48...57).contains($0) } && UInt32(count) != nil
    }

    public func arguments(readOnly: Bool, managed: Bool) throws -> [String] {
        func matches(_ text: String, _ pattern: String) -> Bool {
            text.range(of: "\\A" + pattern + "\\z", options: .regularExpression) != nil
        }
        func path(_ value: String) -> Bool {
            let pieces = value.dropFirst().split(separator: "/", omittingEmptySubsequences: false)
            return value.hasPrefix("/") && !pieces.contains(where: { $0 == "" || $0 == "." || $0 == ".." })
                && !["sys", "dev", "proc"].contains(String(pieces.first ?? ""))
        }
        guard Self.validPolicy(restart) else { throw SettingsError("Enter a positive retry limit or leave it blank.") }
        guard ["none", "loopback", "bridge", "slirp"].contains(network) else { throw SettingsError("Choose a network.") }
        guard !managed || (["none", "loopback"].contains(network) && ports.isEmpty &&
                           memory.isEmpty && pids.isEmpty && cpus.isEmpty) else {
            throw SettingsError("Bolt Linux supports offline and loopback networking with VM-wide CPU and memory settings.")
        }
        var args = ["--network", network]
        if readOnly { args.append("--read-only") }
        if restart != "no" { args += ["--restart", restart] }
        if !hostname.isEmpty {
            guard matches(hostname, "[a-zA-Z0-9][a-zA-Z0-9.-]{0,63}") else { throw SettingsError("Check the hostname. Use up to 64 letters, digits, dots and hyphens.") }
            args += ["--hostname", hostname]
        }
        if !user.isEmpty {
            guard matches(user, "[a-zA-Z0-9_.-]+(?::[a-zA-Z0-9_.-]+)?") else { throw SettingsError("Use a user or user:group from the image.") }
            args += ["--user", user]
        }
        if !workdir.isEmpty {
            guard workdir.hasPrefix("/") else { throw SettingsError("Working directory must start with /.") }
            args += ["--workdir", workdir]
        }
        var keys = Set<String>()
        for line in environment.split(whereSeparator: \.isNewline) {
            let pair = line.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
            guard pair.count == 2, matches(String(pair[0]), "[A-Za-z_][A-Za-z_0-9]*"),
                  keys.insert(String(pair[0])).inserted else { throw SettingsError("Use one unique NAME=value per environment line.") }
            args += ["--env", String(line)]
        }
        for line in mounts.split(whereSeparator: \.isNewline) {
            let parts = line.split(separator: ":", omittingEmptySubsequences: false).map(String.init)
            guard (parts.count == 2 || (parts.count == 3 && ["ro", "rw"].contains(parts[2]))),
                  Lima.valid(parts[0], extras: "._-", max: 128) || (!managed && path(parts[0])),
                  path(parts[1]) else { throw SettingsError("Use volume:/path or volume:/path:ro. System paths are reserved.") }
            args += ["--volume", String(line)]
        }
        for line in ports.split(whereSeparator: \.isNewline) {
            let parts = line.split(separator: ":", omittingEmptySubsequences: false)
            guard network != "none", parts.count <= 2, parts.allSatisfy({ (UInt16($0) ?? 0) > 0 && $0.allSatisfy(\.isNumber) })
            else { throw SettingsError("Select a network and enter one port or host:container pair per line.") }
            args += ["--publish", String(line)]
        }
        if secure { args += ["--security-opt", "no-new-privileges"] }
        if !health.isEmpty { args += ["--health-cmd", health] }
        else if !interval.isEmpty || !retries.isEmpty { throw SettingsError("Enter a health command before its interval or retries.") }
        if !cpus.isEmpty {
            guard let value = Double(cpus), (0.01...100000).contains(value) else { throw SettingsError("Use 0.01 to 100000 CPU cores.") }
            args += ["--cpus", cpus]
        }
        for (flag, value, max) in [("scratch-mb", readOnly ? "" : scratch, 65536), ("memory-mb", memory, 8796093022207),
                                   ("pids-limit", pids, 2147483647), ("health-interval", interval, 86400), ("health-retries", retries, 255)] where !value.isEmpty {
            guard let n = Int(value), (1...max).contains(n) else { throw SettingsError("Use a whole number from 1 to \(max) for \(flag).") }
            args += ["--" + flag, String(n) + (flag == "health-interval" ? "s" : "")]
        }
        guard args.count <= 116, !args.contains(where: { $0.utf8.contains(0) }),
              args.reduce(0, { $0 + $1.utf8.count + 1 }) <= 12000 else { throw SettingsError("Use fewer than 116 arguments, 12 KB and no null characters.") }
        return args
    }
}
