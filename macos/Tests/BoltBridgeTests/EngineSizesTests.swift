import XCTest
@testable import BoltBridge

final class EngineSizesTests: XCTestCase {
    /// A helper that prints its arguments for `set` and a fixed status.
    private func guest(_ body: String) throws -> ManagedGuest {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("bolt-sizes-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: folder) }
        let helper = folder.appendingPathComponent("helper")
        try "#!/bin/sh\n\(body)\n".write(to: helper, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: helper.path)
        return ManagedGuest(directory: folder.appendingPathComponent("data"), helper: helper)
    }

    func testSizesComeFromTheHelper() throws {
        let saved = try guest(#"[ "$1 $2 $3" = "engine status --json" ] && echo '{"settings":{"diskGiB":100},"state":"stopped"}'"#)
        let sizes = try saved.sizes()
        XCTAssertEqual(sizes, EngineSizes(disk: 100, swap: 0))
        XCTAssertEqual(sizes.choices, [100, 128, 256, 512, 1024, 2048])
        XCTAssertEqual(try guest(#"echo '{"settings":{}}'"#).sizes(), EngineSizes())
    }

    func testSavingNamesBothSizesAndReportsARefusal() throws {
        let guest = try guest(#"echo "$*" > "$(dirname "$0")/seen""#)
        try guest.save(EngineSizes(disk: 64, swap: 2))
        let seen = guest.helper.deletingLastPathComponent().appendingPathComponent("seen")
        XCTAssertEqual(try String(contentsOf: seen, encoding: .utf8),
                       "engine set --swap 2 --disk 64 \(guest.directory.path)\n")
        XCTAssertThrowsError(try self.guest("echo 'The disk can only grow.' >&2; exit 1").save(EngineSizes())) {
            XCTAssertEqual($0.localizedDescription, "The disk can only grow.")
        }
    }

    func testStateAndControlNeverMixUp() throws {
        let guest = try guest(#"echo "$*" >> "$(dirname "$0")/seen"; echo '{"state":"sleeping"}'"#)
        XCTAssertEqual(try guest.engineState(), "sleeping")
        try guest.startEngine()
        try guest.stopEngine()
        let seen = guest.helper.deletingLastPathComponent().appendingPathComponent("seen")
        let data = guest.directory.path
        XCTAssertEqual(try String(contentsOf: seen, encoding: .utf8),
                       "engine status --json \(data)\nengine start \(data)\nengine stop \(data)\n")
    }
}
