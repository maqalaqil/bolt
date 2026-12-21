import Foundation
import XCTest
@testable import BoltBridge

private final class Updates: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [String] = []
    func append(_ text: String) {
        lock.lock()
        defer { lock.unlock() }
        values.append(text)
    }
    var snapshots: [String] {
        lock.lock()
        defer { lock.unlock() }
        return values
    }
}

final class ContainerTests: XCTestCase {
    private let id = "19ef23d430be47e499aaaa9e0f6b30da"
    private func row(id: String, name: String = "web", pid: String = "120", status: String = "running") -> String {
        """
        {"id":"\(id)","name":"\(name)","pid":\(pid),"status":"\(status)","health":null,
         "started_at":1735488000,"restarts":2,"exit_code":null,"image":"alpine:demo",
         "ports":["80/tcp -> 127.0.0.1:31234"],"network":"loopback","read_only":true}
        """
    }

    func testGuardedCommandsAndInspection() throws {
        let client = try Lima(instance: "dev")
        XCTAssertEqual(try client.arguments(.containers).suffix(2), ["ps", "--json"])
        let parsed = try Service.parseJSON("[\(row(id: id))]")
        let entry = try XCTUnwrap(parsed.first)
        XCTAssertEqual(entry.id, id)
        XCTAssertEqual(entry.info?.image, "alpine:demo")
        XCTAssertEqual(entry.info?.restarts, 2)
        XCTAssertEqual(entry.info?.readOnly, true)
        XCTAssertEqual(entry.info?.ports, ["80/tcp -> 127.0.0.1:31234"])
        XCTAssertEqual(try client.arguments(.containerLogs(name: entry.name, id: entry.id)).suffix(4),
                       ["logs", "--id", id, "web"])
        XCTAssertEqual(try client.arguments(.stopContainer(name: entry.name, id: entry.id)).suffix(4),
                       ["stop", "--id", id, "web"])
        let pending = try Service.parseJSON("[\(row(id: id, pid: "null", status: "restarting"))]")
        XCTAssertNil(pending.first?.pid)
        XCTAssertTrue(try Service.parseJSON("[]").isEmpty)
        XCTAssertNil(try Service.parse("NAME\tPID\tSTATUS\nlegacy\t1\trunning\n").first?.info)
    }

    func testRegistryReferencesInServiceMetadataDoNotAuthorizeLaunch() throws {
        let digest = "@sha256:" + String(repeating: "a", count: 64)
        let client = try Lima(instance: "dev")
        let other = row(id: String(repeating: "a", count: 32), name: "other")
        for image in ["postgres" + digest, "team/repo:tag", "example.test:5000/team/app:v1" + digest,
                      "[::1]:5000/team/db:16", "org/team__db:Test"] {
            let service = row(id: id).replacingOccurrences(of: "alpine:demo", with: image)
            let entries = try Service.parseJSON("[\(service),\(other)]")
            XCTAssertEqual(entries.map(\.info?.image), [image, "alpine:demo"])
            XCTAssertFalse(ManagedGuest.validTag(image))
            XCTAssertThrowsError(try client.arguments(.run(image: image, script: "true", readOnly: false)))
            XCTAssertEqual(Lima.imageNames(in: "\(image) sha256:abc\nalpine:demo sha256:def"), ["alpine:demo"])
        }
        for image in ["one/../two", "/abs", "team//db", "team/db:--bad", "team/db;id", "team/db$HOME",
                      "team/repo:tag bad", "host:65536/team/db", "[broken]:88/team/db", "db@sha256:abc",
                      "db" + digest + "1", "db" + digest + digest, "team/" + String(repeating: "x", count: 251)] {
            let entry = row(id: id).replacingOccurrences(of: "alpine:demo", with: image)
            XCTAssertThrowsError(try Service.parseJSON("[\(entry)]"), image)
        }
    }

    func testInvalidOrAmbiguousIdentityFailsClosed() throws {
        let client = try Lima(instance: "dev")
        for value in ["", "--id", id.uppercased(), id + "0", String(id.dropFirst()), String(repeating: "x", count: 32)] {
            XCTAssertThrowsError(try client.arguments(.containerLogs(name: "web", id: value)))
            XCTAssertThrowsError(try client.arguments(.stopContainer(name: "web", id: value)))
            XCTAssertThrowsError(try Service.parseJSON("[\(row(id: value))]"))
        }
        for name in ["", "--id", "a b", "job/token", "bad;name"] {
            XCTAssertThrowsError(try client.arguments(.stopContainer(name: name, id: id)))
            XCTAssertThrowsError(try Service.parseJSON("[\(row(id: id, name: name))]"))
        }
        let other = String(repeating: "a", count: 32)
        XCTAssertThrowsError(try Service.parseJSON("[\(row(id: id)),\(row(id: other))]"))
        XCTAssertThrowsError(try Service.parseJSON("[\(row(id: id)),\(row(id: id, name: "other"))]"))
        XCTAssertThrowsError(try Service.parseJSON("[\(row(id: id, pid: "-1"))]"))
        XCTAssertThrowsError(try Service.parseJSON("[\(row(id: id, status: "unknown"))]"))
        XCTAssertThrowsError(try Service.parseJSON("[{}]"))
    }

    func testLogFilterPreservesPlainText() {
        let log = "<b>first</b>\nItem ☀\nITEM 2\n"
        XCTAssertEqual(Service.matchingLines(log, query: ""), log)
        XCTAssertEqual(Service.matchingLines(log, query: "item"), "Item ☀\nITEM 2")
        XCTAssertEqual(Service.matchingLines(log, query: "<b>"), "<b>first</b>")
        XCTAssertEqual(Service.matchingLines(log, query: "missing"), "")
    }

    func testSnapshotArrivesBeforeTheProcessExits() throws {
        let marker = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: marker) }
        // The child can only finish successfully after the first callback.
        let script = """
        printf 'ready\\n'
        n=0
        while test ! -f "$1"; do
            n=$((n + 1))
            if test "$n" -ge 100; then exit 99; fi
            sleep 0.03
        done
        printf 'done ☀\\n' >&2
        exit 37
        """
        let updates = Updates()
        let client = try Client(executable: URL(fileURLWithPath: "/bin/sh"),
                                arguments: ["-c", script, "test", marker.path])
        let result = try client.collect { snapshot in
            updates.append(snapshot)
            if snapshot == "ready\n" { try? Data().write(to: marker) }
        }
        XCTAssertEqual(result.code, 37)
        XCTAssertEqual(result.text, "ready\ndone ☀\n")
        XCTAssertEqual(updates.snapshots.first, "ready\n")
        XCTAssertEqual(updates.snapshots.last, result.text)
    }

    func testLiveOutputUsesTheSameBoundAsTheFinalResult() throws {
        let client = try Client(executable: URL(fileURLWithPath: "/bin/sh"),
                                arguments: ["-c", "head -c 320000 /dev/zero"])
        let updates = Updates()
        let result = try client.collect { updates.append($0) }
        XCTAssertEqual(result.code, 0)
        XCTAssertTrue(result.text.hasSuffix("Output capped at 256 KiB."))
        XCTAssertEqual(updates.snapshots.last, result.text)
        XCTAssertTrue(updates.snapshots.allSatisfy { $0.utf8.count <= 262_200 })
    }

    func testLateCancelLeavesACompletedResultIntact() throws {
        let client = try Client(executable: URL(fileURLWithPath: "/bin/sh"),
                                arguments: ["-c", "sleep 0.1; printf 'complete'"])
        let result = try client.collect()
        XCTAssertFalse(client.cancel())
        XCTAssertEqual(result.code, 0)
        XCTAssertEqual(result.text, "complete")
    }

    func testDemoIsBoundedAndUsesTheOfflineTransport() throws {
        let request = try OfflineGuest.request(image: OfflineGuest.image, script: LiveDemo.script, readOnly: true)
        XCTAssertEqual(request.arguments, ["run-stdin", "ro"])
        XCTAssertTrue(LiveDemo.script.contains("-le 15"))
        XCTAssertTrue(LiveDemo.script.contains("sleep 1"))
        XCTAssertFalse(request.arguments.contains(LiveDemo.script))
    }
}
