import Foundation
#if canImport(Darwin)
import Darwin
#else
import Glibc
#endif

public enum BridgeError: LocalizedError {
    case invalidVM, invalidImage, invalidCommand, missingLima, invalidService, changedImage
    case missingGuest, missingKernel, missingRamdisk, invalidKernel, unsupportedMac, invalidOfflineImage
    public var errorDescription: String? {
        switch self {
        case .invalidService: return "Choose a valid container name."
        case .changedImage: return "This image changed or is no longer installed. Refresh Images and review it again."
        case .invalidVM: return "Enter a Lima instance name, for example bolt."
        case .invalidImage: return "Choose a valid local image tag in this VM."
        case .invalidCommand: return "Enter a shell command of up to 16 KiB."
        case .missingLima: return "Install Lima with brew install lima, or set BOLT_LIMACTL to the full path of limactl."
        case .missingGuest: return "This build is missing BoltGuest or guest.img. Open the complete Bolt app or use Lima."
        case .missingKernel: return "No Linux kernel found. Reinstall the complete Bolt app or set BOLT_KERNEL to a compatible ARM64 kernel."
        case .missingRamdisk: return "The built-in Linux boot files are incomplete. Reinstall the complete Bolt app."
        case .invalidKernel: return "BOLT_KERNEL must be an absolute path to a readable ARM64 Linux kernel file."
        case .unsupportedMac: return "The built-in guest requires an Apple Silicon Mac. Use Lima on Intel Macs."
        case .invalidOfflineImage: return "The isolated guest runs alpine:demo. Choose Bolt Linux for other images."
        }
    }
}

public func validateScript(_ script: String) throws {
    guard script.utf8.count <= 16_384, !script.utf8.contains(0),
          !script.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    else { throw BridgeError.invalidCommand }
}

/// The local image and version are bundled with the app. Send shell text over
/// a private input descriptor so it will not appear in the Mac process list.
public enum OfflineGuest {
    public static let image = "alpine:demo"
    public static var version: String {
        let info = Bundle.main.infoDictionary
        let number = info?["BoltEngineVersion"] as? String ?? info?["CFBundleShortVersionString"] as? String
        return number.map { "Bolt " + $0 } ?? "Bolt"
    }

    static func kernel(override: String?, resources: URL, readable: (String) -> Bool) throws -> String {
        if let override {
            guard override.hasPrefix("/"), readable(override) else { throw BridgeError.invalidKernel }
            return override
        }
        let bundled = resources.appendingPathComponent("vmlinuz").path
        if readable(bundled) {
            guard readable(resources.appendingPathComponent("initramfs").path) else { throw BridgeError.missingRamdisk }
            return bundled
        }
        let fallback = "/Applications/Docker.app/Contents/Resources/linuxkit/kernel"
        guard readable(fallback) else { throw BridgeError.missingKernel }
        return fallback
    }

    public static func executable() throws -> URL {
        #if os(macOS) && arch(arm64)
        let contents = Bundle.main.bundleURL.appendingPathComponent("Contents")
        let helper = contents.appendingPathComponent("MacOS/BoltGuest")
        let disk = contents.appendingPathComponent("Resources/guest.img")
        let files = FileManager.default
        guard files.isExecutableFile(atPath: helper.path), files.isReadableFile(atPath: disk.path)
        else { throw BridgeError.missingGuest }
        _ = try kernel(override: ProcessInfo.processInfo.environment["BOLT_KERNEL"],
                       resources: contents.appendingPathComponent("Resources")) { path in
            var directory: ObjCBool = false
            return files.fileExists(atPath: path, isDirectory: &directory)
                && !directory.boolValue && files.isReadableFile(atPath: path)
        }
        return helper
        #else
        throw BridgeError.unsupportedMac
        #endif
    }

    public static func request(image: String, script: String, readOnly: Bool) throws -> (arguments: [String], input: Data) {
        guard image == Self.image else { throw BridgeError.invalidOfflineImage }
        try validateScript(script)
        return (["run-stdin", readOnly ? "ro" : "rw"], Data(script.utf8))
    }
}

public enum Action: Sendable {
    case version, images, inspectImage(String), services, logs(String), stop(String)
    case containers, containerLogs(name: String, id: String), stopContainer(name: String, id: String)
    case updatePolicy(name: String, id: String, policy: String)
    case configured(name: String, image: String, script: String?, readOnly: Bool, settings: LaunchSettings)
    case start(name: String, image: String, script: String, readOnly: Bool)
    case startImage(name: String, image: String, readOnly: Bool)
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
        return try base + Self.command(action)
    }

    static func command(_ action: Action) throws -> [String] {
        switch action {
        case .version: return ["--version"]
        case .images: return ["images"]
        case .inspectImage(let image):
            guard valid(image, extras: "_.:-", max: 128) else { throw BridgeError.invalidImage }
            return ["image", "inspect", image]
        case .services: return ["ps"]
        case .containers: return ["ps", "--json"]
        case let .containerLogs(name, id), let .stopContainer(name, id):
            guard Self.valid(name, extras: "._-", max: 128), ContainerInfo.validID(id)
            else { throw BridgeError.invalidService }
            let verb: String
            if case .stopContainer = action { verb = "stop" } else { verb = "logs" }
            return [verb, "--id", id, name]
        case let .stop(name):
            guard Self.valid(name, extras: "._-", max: 128) else { throw BridgeError.invalidService }
            return ["stop", name]
        case let .logs(name):
            guard Self.valid(name, extras: "._-", max: 128) else { throw BridgeError.invalidService }
            return ["logs", name]
        case let .updatePolicy(name, id, policy):
            guard valid(name, extras: "._-", max: 128), ContainerInfo.validID(id), LaunchSettings.validPolicy(policy)
            else { throw BridgeError.invalidService }
            return ["update", "--id", id, "--restart", policy, name]
        case let .configured(name, image, script, readOnly, settings):
            guard valid(name, extras: "._-", max: 128), ManagedGuest.validTag(image) else { throw BridgeError.invalidService }
            let options = try settings.arguments(readOnly: readOnly, managed: false)
            var argv = ["run", "-d", "--name", name] + options
            if let script {
                try validateScript(script)
                argv += ["--entrypoint", "/bin/sh", image, "-ec", script]
            } else { argv.append(image) }
            return argv
        case let .startImage(name, image, readOnly):
            guard valid(name, extras: "._-", max: 128) else { throw BridgeError.invalidService }
            guard valid(image, extras: "_.:-", max: 128) else { throw BridgeError.invalidImage }
            return ["run", "-d", "--name", name, "--network", "none"] +
                (readOnly ? ["--read-only"] : []) + [image]
        case let .start(name, image, script, readOnly):
            guard Self.valid(name, extras: "._-", max: 128) else { throw BridgeError.invalidService }
            return try shell(["run", "-d", "--name", name], image, script, readOnly)
        case let .run(image, script, readOnly):
            return try shell(["run", "--rm"], image, script, readOnly)
        }
    }

    private static func shell(_ prefix: [String], _ image: String, _ script: String, _ readOnly: Bool) throws -> [String] {
        guard Self.valid(image, extras: "_.:-", max: 128) else { throw BridgeError.invalidImage }
        try validateScript(script)
        var args = prefix + ["--network", "none"]
        if readOnly { args.append("--read-only") }
        // An image entrypoint must not reinterpret the user's shell program.
        return args + ["--entrypoint", "/bin/sh", image, "-ec", script]
    }

    public static func imageNames(in output: String) -> [String] {
        var seen = Set<String>()
        return output.split(whereSeparator: \.isNewline).compactMap { row in
            let parts = row.split(whereSeparator: \.isWhitespace)
            guard parts.count == 2, parts[1].hasPrefix("sha256:"),
                  valid(String(parts[0]), extras: "_.:-", max: 128) else { return nil }
            let name = String(parts[0])
            return seen.insert(name).inserted ? name : nil
        }
    }
}

public struct Output: Sendable {
    public let text: String
    public let code: Int32
}

/// A client owns one child process and one output reader. Call collect() once
/// off the main thread. cancel() can run concurrently and is idempotent.
public final class Client: @unchecked Sendable {
    private let pipe = Pipe()
    private let process = Process()
    private let lock = NSLock()
    private var cancelling = false

    public init(executable: URL, arguments: [String], input: Data? = nil, archive: FileHandle? = nil,
                managedRequest: Bool = false) throws {
        process.executableURL = executable
        process.arguments = arguments
        guard archive == nil || input == nil else { throw BridgeError.invalidCommand }
        let stdin = try input.map { try Self.inputHandle($0, maxBytes: managedRequest ? 131_072 : 16_384) }
        defer { try? stdin?.close() }
        process.standardInput = stdin ?? archive ?? FileHandle.nullDevice
        process.standardOutput = pipe
        process.standardError = pipe
        try process.run()
        try? pipe.fileHandleForWriting.close()
    }

    // Stage the complete small script in a socket buffer before spawning the
    // helper. A partial write fails closed, without executing a partial script.
    private static func inputHandle(_ data: Data, maxBytes: Int) throws -> FileHandle {
        guard !data.isEmpty, data.count <= maxBytes else { throw BridgeError.invalidCommand }
        var pair = [Int32](repeating: -1, count: 2)
        #if canImport(Darwin)
        let stream = SOCK_STREAM
        #else
        let stream = Int32(SOCK_STREAM.rawValue)
        #endif
        guard socketpair(AF_UNIX, stream, 0, &pair) == 0 else { throw POSIXError(.EIO) }
        let reader = FileHandle(fileDescriptor: pair[0], closeOnDealloc: true)
        defer { close(pair[1]) }
        var capacity = Int32(max(65_536, data.count + 8192))
        guard setsockopt(pair[1], SOL_SOCKET, SO_SNDBUF, &capacity, socklen_t(MemoryLayout<Int32>.size)) == 0
        else { throw POSIXError(.ENOBUFS) }
        let written = data.withUnsafeBytes { send(pair[1], $0.baseAddress, $0.count, Int32(MSG_DONTWAIT)) }
        guard written == data.count else { throw POSIXError(.EIO) }
        return reader
    }

    @discardableResult public func cancel(graceSeconds: Int = 2) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !cancelling, process.isRunning, kill(process.processIdentifier, SIGTERM) == 0 else { return false }
        cancelling = true
        DispatchQueue.global().asyncAfter(deadline: .now() + .seconds(graceSeconds)) { [weak self] in
            guard let self, self.process.isRunning else { return }
            kill(self.process.processIdentifier, SIGKILL)
        }
        return true
    }

    /// Drain stdout and stderr together, including buffered bytes at exit.
    /// A descendant holding the pipe open must not keep the client alive.
    public func collect(onOutput: (@Sendable (String) -> Void)? = nil) throws -> Output {
        defer {
            if process.isRunning { cancel() }
            try? pipe.fileHandleForReading.close()
        }
        var retained = Data()
        var omitted = false
        let limit = 256 * 1024
        var published = 0
        var publishedLimit = false
        var nextReport: TimeInterval = 0
        func text() -> String {
            String(decoding: retained, as: UTF8.self) + (omitted ? "\n… Output capped at 256 KiB." : "")
        }
        func publish(final: Bool = false) {
            guard let onOutput, retained.count != published || omitted != publishedLimit else { return }
            let now = ProcessInfo.processInfo.systemUptime
            guard final || now >= nextReport else { return }
            // Snapshot the retained bytes together so a split UTF-8 sequence
            // is reconstructed when its remaining bytes arrive.
            onOutput(text())
            published = retained.count
            publishedLimit = omitted
            nextReport = now + 0.1
        }
        var buffer = [UInt8](repeating: 0, count: 8192)
        var descriptor = pollfd(fd: pipe.fileHandleForReading.fileDescriptor, events: Int16(POLLIN), revents: 0)
        var drainingExit = false
        while true {
            publish()
            let ready = poll(&descriptor, 1, drainingExit ? 0 : 100)
            if ready < 0 {
                if errno == EINTR { continue }
                throw POSIXError(.EIO)
            }
            if ready == 0 {
                if drainingExit { break }
                // The child could have written and exited after poll timed out.
                // Check again without blocking on inherited writers.
                if !process.isRunning { drainingExit = true }
                continue
            }
            let count = read(descriptor.fd, &buffer, buffer.count)
            if count == 0 { break }
            if count < 0 {
                if errno == EINTR || errno == EAGAIN { continue }
                throw POSIXError(.EIO)
            }
            let left = limit - retained.count
            if count > left { omitted = true }
            retained.append(contentsOf: buffer.prefix(min(count, left)))
            if omitted && !process.isRunning { break }
        }
        process.waitUntilExit()
        publish(final: true)
        let code = process.terminationStatus + (process.terminationReason == .uncaughtSignal ? 128 : 0)
        return Output(text: text(), code: code)
    }
}
