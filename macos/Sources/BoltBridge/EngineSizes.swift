import Foundation

/// Disk and swap of Bolt Linux, saved by `bolt engine set` for its next start.
public struct EngineSizes: Equatable, Sendable {
    public var disk: Int
    public var swap: Int
    public static let leastDisk = 4, mostSwap = 64
    static let disks = [4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048]

    public init(disk: Int = leastDisk, swap: Int = 0) {
        self.disk = disk
        self.swap = swap
    }

    init(status: Data) throws {
        struct Status: Decodable {
            struct Settings: Decodable { let diskGiB: Int?, swapGiB: Int? }
            let settings: Settings?
        }
        let saved = try JSONDecoder().decode(Status.self, from: status).settings
        self.init(disk: saved?.diskGiB ?? Self.leastDisk, swap: saved?.swapGiB ?? 0)
    }

    /// A disk can only grow, so offer its present size and larger ones.
    public var choices: [Int] { [disk] + Self.disks.filter { $0 > disk } }

    var arguments: [String] { ["--swap", String(swap), "--disk", String(disk)] }
}

extension ManagedGuest {
    public func sizes() throws -> EngineSizes {
        try EngineSizes(status: engine("status", ["--json"]))
    }

    public func save(_ sizes: EngineSizes) throws {
        try prepareDirectory()
        _ = try engine("set", sizes.arguments)
    }

    /// "running", "sleeping" or "stopped". Asking never starts or wakes Linux.
    public func engineState() throws -> String {
        struct Status: Decodable { let state: String }
        return try JSONDecoder().decode(Status.self, from: engine("status", ["--json"])).state
    }

    public func startEngine() throws { _ = try engine("start", []) }

    /// Ends every container.
    public func stopEngine() throws { _ = try engine("stop", []) }

    private func engine(_ command: String, _ options: [String]) throws -> Data {
        let process = Process(), output = Pipe(), errors = Pipe()
        process.executableURL = helper
        process.arguments = ["engine", command] + options + [directory.path]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = output
        process.standardError = errors
        try process.run()
        // Both replies are a single short line and fit in the pipes.
        let reply = output.fileHandleForReading.readDataToEndOfFile()
        let problem = errors.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            let text = String(decoding: problem, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            throw EngineSizesError(errorDescription: text.isEmpty ? "The Linux helper did not answer." : text)
        }
        return reply
    }
}

struct EngineSizesError: LocalizedError { let errorDescription: String? }
