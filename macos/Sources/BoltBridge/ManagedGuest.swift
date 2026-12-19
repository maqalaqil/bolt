import Foundation
#if canImport(Darwin)
import Darwin
#else
import Glibc
#endif

/// The managed helper accepts a bounded array of Linux argv values. Neither
/// shell programs nor host filenames belong on its command line.
public struct ManagedGuest: Sendable, Hashable {
    public let directory: URL
    public let helper: URL

    public init(directory: URL, helper: URL) {
        self.directory = directory
        self.helper = helper
    }

    public static func bundled(directory: URL? = nil) throws -> Self {
        #if os(macOS) && arch(arm64)
        let contents = Bundle.main.bundleURL.appendingPathComponent("Contents")
        let helper = contents.appendingPathComponent("MacOS/BoltGuest")
        let files = FileManager.default
        guard files.isExecutableFile(atPath: helper.path),
              ["guest.img", "vmlinuz", "initramfs", "store.seed", "store-64.seed"].allSatisfy({
                  files.isReadableFile(atPath: contents.appendingPathComponent("Resources/" + $0).path)
              }) else { throw BridgeError.missingGuest }
        let support = try files.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                    appropriateFor: nil, create: false)
        // The same variable selects the folder of `bolt engine`.
        let chosen = ProcessInfo.processInfo.environment["BOLT_ENGINE_DIR"]
            .flatMap { $0.hasPrefix("/") ? URL(fileURLWithPath: $0, isDirectory: true) : nil }
        return Self(directory: directory ?? chosen ?? support.appendingPathComponent("Bolt/Linux", isDirectory: true),
                    helper: helper)
        #else
        throw BridgeError.unsupportedMac
        #endif
    }

    /// Existing data is never deleted, repaired or replaced on launch.
    public func prepareDirectory() throws {
        guard directory.isFileURL, directory.path.hasPrefix("/") else { throw ManagedError.unsafeDirectory }
        let parent = directory.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        let fd = open(parent.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw ManagedError.unsafeDirectory }
        defer { close(fd) }
        var statInfo = stat()
        guard fstat(fd, &statInfo) == 0, statInfo.st_uid == geteuid(), statInfo.st_mode & 0o022 == 0
        else { throw ManagedError.unsafeDirectory }
        let leaf = directory.lastPathComponent
        guard !["", ".", "..", "/"].contains(leaf),
              mkdirat(fd, leaf, 0o700) == 0 || errno == EEXIST else { throw ManagedError.unsafeDirectory }
        let data = openat(fd, leaf, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard data >= 0 else { throw ManagedError.unsafeDirectory }
        defer { close(data) }
        guard fstat(data, &statInfo) == 0, statInfo.st_uid == geteuid(), statInfo.st_mode & 0o777 == 0o700
        else { throw ManagedError.unsafeDirectory }
    }

    public func start(cpus: Int = 2, memoryGiB: Int = 1) throws -> Client {
        try prepareDirectory()
        return try Client(executable: helper, arguments: ["managed", directory.path, String(cpus), String(memoryGiB)])
    }

    public func request(_ action: Action) throws -> (arguments: [String], input: Data) {
        switch action {
        case let .configured(_, _, _, readOnly, options):
            _ = try options.arguments(readOnly: readOnly, managed: true)
        case .logs, .stop: throw BridgeError.invalidService
        default: break
        }
        let payload = try JSONEncoder().encode(Lima.command(action))
        guard payload.count <= 131_072 else { throw BridgeError.invalidCommand }
        return (["request-stdin", directory.path], payload)
    }

    public func client(_ action: Action) throws -> Client {
        let request = try request(action)
        return try Client(executable: helper, arguments: request.arguments, input: request.input, managedRequest: true)
    }

    public func importArchive(_ archive: ImageArchive, tag: String) throws -> Client {
        guard Self.validTag(tag) else { throw BridgeError.invalidImage }
        return try Client(executable: helper, arguments: ["import", directory.path, tag], archive: archive.file)
    }

    public static func validTag(_ tag: String) -> Bool {
        Lima.valid(tag, extras: "_.:-", max: 128)
    }
}

public enum ManagedError: LocalizedError {
    case unsafeDirectory, invalidArchive, unavailable
    public var errorDescription: String? {
        switch self {
        case .unsafeDirectory: return "Bolt needs a private Linux data folder owned by your account. Check the folder permissions in Application Support. Your existing data has been left in place."
        case .invalidArchive: return "Choose a regular, nonempty ARM64 Linux root filesystem archive up to 512 MiB."
        case .unavailable: return "Bolt Linux is unavailable. Open Runtime and try starting it again."
        }
    }
}

/// Pin the file the person selected before showing the confirmation. Do not
/// reopen a path that may later resolve to another file, a link, or a device.
public final class ImageArchive: Identifiable {
    public let id = UUID()
    public let name: String
    public let bytes: Int64
    fileprivate let file: FileHandle

    public init(_ url: URL) throws {
        guard url.isFileURL else { throw ManagedError.invalidArchive }
        let fd = open(url.path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { throw ManagedError.invalidArchive }
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              info.st_size > 0, info.st_size <= 512 * 1024 * 1024 else {
            close(fd)
            throw ManagedError.invalidArchive
        }
        file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        name = url.lastPathComponent
        bytes = Int64(info.st_size)
    }
}
