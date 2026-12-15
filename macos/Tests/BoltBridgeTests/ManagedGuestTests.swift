import Foundation
import XCTest
@testable import BoltBridge

final class ManagedGuestTests: XCTestCase {
    private var root: URL!
    private var guest: ManagedGuest!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        guest = ManagedGuest(directory: root.appendingPathComponent("Linux data", isDirectory: true),
                             helper: root.appendingPathComponent("test helper"))
    }
    override func tearDownWithError() throws {
        try FileManager.default.removeItem(at: root)
    }

    func testExistingStoreIsNeverDeletedOrReplaced() throws {
        try guest.prepareDirectory()
        let disk = guest.directory.appendingPathComponent("existing image")
        let bytes = Data("user image".utf8)
        try bytes.write(to: disk)
        try guest.prepareDirectory()
        XCTAssertEqual(try Data(contentsOf: disk), bytes)
        let attributes = try FileManager.default.attributesOfItem(atPath: guest.directory.path)
        XCTAssertEqual(attributes[.posixPermissions] as? Int, 0o700)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: guest.directory.path)
        XCTAssertThrowsError(try guest.prepareDirectory())
        XCTAssertEqual(try Data(contentsOf: disk), bytes)
    }

    func testStateFolderCannotBeRedirected() throws {
        let redirected = root.appendingPathComponent("redirected")
        try FileManager.default.createDirectory(at: redirected, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        try FileManager.default.createSymbolicLink(at: guest.directory, withDestinationURL: redirected)
        XCTAssertThrowsError(try guest.prepareDirectory())
        let nested = ManagedGuest(directory: guest.directory.appendingPathComponent("store"), helper: guest.helper)
        XCTAssertThrowsError(try nested.prepareDirectory())
        XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: redirected.path).isEmpty)
    }

    func testManagedCommandsPreserveArgumentBoundaries() throws {
        func argv(_ action: Action) throws -> [String] {
            let request = try guest.request(action)
            XCTAssertEqual(request.arguments, ["request-stdin", guest.directory.path])
            return try JSONDecoder().decode([String].self, from: request.input)
        }
        let script = "printf '☀\\n'; echo \"$(uname -m)\"\n"
        let id = String(repeating: "a", count: 32)
        XCTAssertEqual(try argv(.start(name: "hello", image: "app:v1", script: script, readOnly: true)), [
            "run", "-d", "--name", "hello", "--network", "none", "--read-only", "--entrypoint", "/bin/sh", "app:v1", "-ec", script
        ])
        XCTAssertEqual(try argv(.run(image: "app", script: script, readOnly: false)),
                       ["run", "--rm", "--network", "none", "--entrypoint", "/bin/sh", "app", "-ec", script])
        XCTAssertEqual(try argv(.containers), ["ps", "--json"])
        XCTAssertEqual(try argv(.stopContainer(name: "a", id: id)), ["stop", "--id", id, "a"])
        XCTAssertEqual(try argv(.containerLogs(name: "a", id: id)), ["logs", "--id", id, "a"])
        XCTAssertEqual(try argv(.inspectImage("tools:dev")), ["image", "inspect", "tools:dev"])
        XCTAssertThrowsError(try argv(.logs("a")))
        XCTAssertThrowsError(try argv(.stop("a")))
        XCTAssertThrowsError(try argv(.inspectImage("../bad")))
        XCTAssertThrowsError(try argv(.containerLogs(name: "a", id: "--id")))
    }

    func testEscapedRequestStillFitsAndDoesNotLeakToArgv() throws {
        let script = String(repeating: "\u{01}", count: 16_384)
        let request = try guest.request(.run(image: "demo", script: script, readOnly: true))
        XCTAssertTrue(request.input.count > 65_536)
        XCTAssertFalse(request.arguments.contains(script))
        let cat = URL(fileURLWithPath: "/bin/cat")
        let result = try Client(executable: cat, arguments: [], input: request.input, managedRequest: true).collect()
        XCTAssertEqual(result.code, 0)
        XCTAssertEqual(Data(result.text.utf8), request.input)
        XCTAssertThrowsError(try Client(executable: cat, arguments: [], input: Data(count: 131_073), managedRequest: true))
    }

    func testImporterUsesTheOriginallySelectedFile() throws {
        let source = root.appendingPathComponent("Root fs $(echo).tar.gz")
        let bytes = Data("original".utf8)
        try bytes.write(to: source)
        let file = try ImageArchive(source)
        try Data("replacement".utf8).write(to: source, options: .atomic)
        try Data("#!/bin/sh\nprintf '%s\\n' \"$@\"\ncat\n".utf8).write(to: guest.helper)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: guest.helper.path)
        XCTAssertThrowsError(try guest.importArchive(file, tag: "--bad"))
        let result = try guest.importArchive(file, tag: "local:dev").collect()
        XCTAssertEqual(result.code, 0)
        XCTAssertEqual(result.text, "import\n\(guest.directory.path)\nlocal:dev\noriginal")
    }

    func testUnsafeArchivesAreRejectedBeforeLaunch() throws {
        XCTAssertThrowsError(try ImageArchive(root))
        let file = root.appendingPathComponent("archive")
        try Data().write(to: file)
        XCTAssertThrowsError(try ImageArchive(file))
        let handle = try FileHandle(forWritingTo: file)
        try handle.truncate(atOffset: 512 * 1024 * 1024 + 1)
        try handle.close()
        XCTAssertThrowsError(try ImageArchive(file))
        let link = root.appendingPathComponent("link")
        try Data("nonempty".utf8).write(to: file)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: file)
        XCTAssertThrowsError(try ImageArchive(link))
        XCTAssertThrowsError(try ImageArchive(URL(fileURLWithPath: "/dev/null")))
    }

    func testHistoryKeepsAllThreeRuntimesSeparate() {
        let job = Job(runtime: .managed, image: "alpine:demo", script: "date", readOnly: true)
        XCTAssertTrue(job.canRepeat(on: .managed, images: [job.image]))
        XCTAssertFalse(job.canRepeat(on: .isolated, images: [job.image]))
        XCTAssertFalse(job.canRepeat(on: .lima("bolt"), images: [job.image]))
        XCTAssertFalse(job.canRepeat(on: nil, images: [job.image]))
    }
}
