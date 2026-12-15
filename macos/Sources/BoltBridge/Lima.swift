import Foundation

public enum BridgeError: LocalizedError {
    case invalidVM, invalidImage, invalidCommand, missingLima
    case missingGuest, missingKernel, unsupportedMac, invalidOfflineImage
    public var errorDescription: String? {
        switch self {
        case .invalidVM: return "Enter a Lima instance name, for example bolt."
        case .invalidImage: return "Choose a valid local image tag in this VM."
        case .invalidCommand: return "Enter a shell command of up to 16 KiB."
        case .missingLima: return "Install Lima with brew install lima, or set BOLT_LIMACTL to the full path of limactl."
        case .missingGuest: return "This build is missing BoltGuest or guest.img. Open the complete Bolt app or use Lima."
        case .missingKernel: return "The built-in guest needs the Linux kernel from Docker Desktop in /Applications/Docker.app. You can also use Lima."
        case .unsupportedMac: return "The built-in guest requires an Apple Silicon Mac. Use Lima on Intel Macs."
        case .invalidOfflineImage: return "The built-in guest runs alpine:demo. Use Lima to select another image."
        }
    }
}

func validateScript(_ script: String) throws {
    guard script.utf8.count <= 16_384, !script.utf8.contains(0),
          !script.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    else { throw BridgeError.invalidCommand }
}

/// The local image and version are bundled with the app. Only an actual job
/// launches the helper, and the entire script remains a single argument.
public enum OfflineGuest {
    public static let image = "alpine:demo"
    public static let version = "Bolt 0.2.0-rc.1"

    public static func executable() throws -> URL {
        #if os(macOS) && arch(arm64)
        let contents = Bundle.main.bundleURL.appendingPathComponent("Contents")
        let helper = contents.appendingPathComponent("MacOS/BoltGuest")
        let disk = contents.appendingPathComponent("Resources/guest.img")
        let kernel = URL(fileURLWithPath: "/Applications/Docker.app/Contents/Resources/linuxkit/kernel")
        let files = FileManager.default
        guard files.isExecutableFile(atPath: helper.path), files.isReadableFile(atPath: disk.path)
        else { throw BridgeError.missingGuest }
        guard files.isReadableFile(atPath: kernel.path) else { throw BridgeError.missingKernel }
        return helper
        #else
        throw BridgeError.unsupportedMac
        #endif
    }

    public static func arguments(image: String, script: String, readOnly: Bool) throws -> [String] {
        guard image == Self.image else { throw BridgeError.invalidOfflineImage }
        try validateScript(script)
        return ["run", readOnly ? "ro" : "rw", script]
    }
}

public enum Action: Sendable {
    case version, images
    case run(image: String, script: String, readOnly: Bool)
}

public struct Lima: Sendable {
    public let instance: String
    public init(instance: String) throws {
        guard Self.valid(instance, extras: "._-", max: 63) else { throw BridgeError.invalidVM }
        self.instance = instance
    }

    static func valid(_ s: String, extras: String, max: Int) -> Bool {
        let basic = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"
        return !s.isEmpty && s.utf8.count <= max && basic.contains(s.first!)
            && s.allSatisfy { basic.contains($0) || extras.contains($0) }
    }

    public static func executable() throws -> URL {
        let override = ProcessInfo.processInfo.environment["BOLT_LIMACTL"]
        let paths = override.map { [$0] } ?? ["/opt/homebrew/bin/limactl", "/usr/local/bin/limactl"]
        guard let found = paths.first(where: { $0.hasPrefix("/") && FileManager.default.isExecutableFile(atPath: $0) })
        else { throw BridgeError.missingLima }
        return URL(fileURLWithPath: found)
    }

    public func arguments(_ action: Action) throws -> [String] {
        // Lima preserves command arguments after INSTANCE. Never run the payload
        // through a shell on the Mac. The shell script is a single guest argv item.
        let base = ["shell", "--workdir=/", instance, "/usr/bin/timeout", "-k", "2s", "60s", "/bin/sh", "-c", #"exec "$HOME/.local/bin/bolt" "$@""#, "bolt"]
        switch action {
        case .version: return base + ["--version"]
        case .images: return base + ["images"]
        case let .run(image, script, readOnly):
            guard Self.valid(image, extras: "_.:-", max: 128) else { throw BridgeError.invalidImage }
            try validateScript(script)
            var args = base + ["run", "--rm", "--network", "none"]
            if readOnly { args.append("--read-only") }
            return args + [image, "/bin/sh", "-ec", script]
        }
    }

    public static func imageNames(in output: String) -> [String] {
        output.split(whereSeparator: \.isNewline).compactMap { row in
            let parts = row.split(whereSeparator: \.isWhitespace)
            guard parts.count == 2, parts[1].hasPrefix("sha256:"),
                  valid(String(parts[0]), extras: "_.:-", max: 128) else { return nil }
            return String(parts[0])
        }
    }
}

public struct Output: Sendable {
    public let text: String
    public let code: Int32
}

public final class Client {
    private let pipe = Pipe()
    private let process = Process()

    public init(executable: URL, arguments: [String]) throws {
        process.executableURL = executable
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = pipe
        process.standardError = pipe
        try process.run()
        try? pipe.fileHandleForWriting.close()
    }

    public func cancel() {
        if process.isRunning { process.terminate() }
    }

    /// Call once on a worker queue. Drain combined stdout and stderr, capping
    /// retained output while continuing to read so the child never blocks.
    public func collect() throws -> Output {
        defer {
            if process.isRunning { process.terminate() }
            try? pipe.fileHandleForReading.close()
        }
        var retained = Data()
        var omitted = false
        let limit = 256 * 1024
        while let chunk = try pipe.fileHandleForReading.read(upToCount: 8192), !chunk.isEmpty {
            let left = limit - retained.count
            if chunk.count > left { omitted = true }
            retained.append(chunk.prefix(left))
        }
        process.waitUntilExit()
        let suffix = omitted ? "\n… Output capped at 256 KiB." : ""
        return Output(text: String(decoding: retained, as: UTF8.self) + suffix, code: process.terminationStatus)
    }
}
