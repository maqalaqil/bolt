import XCTest
@testable import BoltBridge

final class LimaTests: XCTestCase {
    func testOfflineGuestPreservesScriptAndMode() throws {
        let script = "--option 'a b' \"$HOME\"; echo $(uname)\nprintf '☀️'\n"
        for readOnly in [true, false] {
            let request = try OfflineGuest.request(image: "alpine:demo", script: script, readOnly: readOnly)
            XCTAssertEqual(request.arguments, ["run-stdin", readOnly ? "ro" : "rw"])
            XCTAssertEqual(request.input, Data(script.utf8))
        }
    }

    func testOfflineGuestChecksImageAndByteLimit() throws {
        let exact = String(repeating: "é", count: 8192)
        XCTAssertEqual(try OfflineGuest.request(image: OfflineGuest.image, script: exact, readOnly: true).input, Data(exact.utf8))
        for invalid in ["", "   \n\t", "a\0b", exact + "a"] {
            XCTAssertThrowsError(try OfflineGuest.request(image: OfflineGuest.image, script: invalid, readOnly: true))
        }
        for invalid in ["", "other:demo", "--network", "alpine:demo\n"] {
            XCTAssertThrowsError(try OfflineGuest.request(image: invalid, script: "true", readOnly: false))
        }
    }

    func testCommandPreservesBoundaries() throws {
        let script = "printf '%s' \"$HOME\"\ntrue"
        let vm = try Lima(instance: "bolt-work")
        let args = try vm.arguments(.run(image: "alpine:demo", script: script, readOnly: true))
        XCTAssertEqual(args, ["shell", "--workdir=/", "bolt-work", "/usr/bin/timeout", "-k", "2s", "60s",
                              "/bin/sh", "-c", #"exec "$HOME/.local/bin/bolt" "$@""#, "bolt", "run", "--rm", "--network", "none", "--read-only",
                              "--entrypoint", "/bin/sh", "alpine:demo", "-ec", script])
        XCTAssertEqual(try vm.arguments(.version).last, "--version")
        XCTAssertEqual(try vm.arguments(.images).last, "images")
    }

    func testInvalidInputs() throws {
        for bad in ["", "--help", ".", "name /", "one; echo 2", "Å", "x\n"] {
            XCTAssertThrowsError(try Lima(instance: bad))
        }
        let vm = try Lima(instance: "bolt")
        XCTAssertThrowsError(try vm.arguments(.run(image: "--trace", script: "true", readOnly: false)))
        XCTAssertThrowsError(try vm.arguments(.run(image: "a", script: " ", readOnly: false)))
        XCTAssertThrowsError(try vm.arguments(.run(image: "a", script: "a\0b", readOnly: false)))
    }

    func testImageListing() {
        XCTAssertEqual(Lima.imageNames(in: "warn: ignore this\nalpine:demo sha256:abc\n--rm sha256:foo\n"), ["alpine:demo"])
    }

    func testDrainAndExit() throws {
        let result = try Client(executable: URL(fileURLWithPath: "/bin/sh"),
                                    arguments: ["-ec", "printf foo; printf bar >&2; exit 37"]).collect()
        XCTAssertEqual(result.code, 37)
        XCTAssertEqual(result.text, "foobar")
    }

    func testCancel() throws {
        let client = try Client(executable: URL(fileURLWithPath: "/bin/sleep"), arguments: ["10"])
        client.cancel()
        XCTAssertNotEqual(try client.collect().code, 0)
    }

    func testOutputLimit() throws {
        let result = try Client(executable: URL(fileURLWithPath: "/usr/bin/head"),
                                    arguments: ["-c", "300000", "/dev/zero"]).collect()
        XCTAssertEqual(result.code, 0)
        XCTAssertTrue(result.text.hasSuffix("Output capped at 256 KiB."))
        XCTAssertLessThan(result.text.utf8.count, 263000)
    }
}

extension LimaTests {
    func testKernelOrderAndInvalidOverride() throws {
        let resources = URL(fileURLWithPath: "/app/Resources")
        let bundled = "/app/Resources/vmlinuz"
        let docker = "/Applications/Docker.app/Contents/Resources/linuxkit/kernel"
        func kernel(_ override: String?, _ files: [String]) throws -> String {
            try OfflineGuest.kernel(override: override, resources: resources, readable: files.contains)
        }
        XCTAssertEqual(try kernel("/custom", [docker, bundled, "/custom"]), "/custom")
        XCTAssertEqual(try kernel(nil, [docker, bundled, "/app/Resources/initramfs"]), bundled)
        XCTAssertThrowsError(try kernel(nil, [docker, bundled]))
        XCTAssertEqual(try kernel(nil, [docker]), docker)
        XCTAssertThrowsError(try kernel("", [docker]))
        XCTAssertThrowsError(try kernel("relative", ["relative", bundled]))
        XCTAssertThrowsError(try kernel("/not-readable", [bundled]))
        XCTAssertThrowsError(try kernel(nil, []))
    }

    func testBoundedInputIsPreserved() throws {
        let script = String(repeating: "💚", count: 4095) + "end\n"
        let input = Data(script.utf8)
        let cat = URL(fileURLWithPath: "/bin/cat")
        let output = try Client(executable: cat, arguments: [], input: input).collect()
        XCTAssertEqual(output.code, 0)
        XCTAssertEqual(output.text, script)
        XCTAssertThrowsError(try Client(executable: cat, arguments: [], input: input + Data([1])))
        XCTAssertThrowsError(try Client(executable: cat, arguments: [], input: Data()))
    }

    func testImageTagsAreUnique() {
        XCTAssertEqual(Lima.imageNames(in: "one sha256:abc\ntwo sha256:def\none sha256:123"), ["one", "two"])
    }

    func testCancelEscalatesWhenClientIgnoresTermination() throws {
        let ready = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: ready) }
        let client = try Client(executable: URL(fileURLWithPath: "/bin/sh"),
                                arguments: ["-ec", #"trap '' TERM; echo ready > "$1"; exec /bin/sleep 10"#,
                                            "test-client", ready.path])
        let deadline = Date().addingTimeInterval(2)
        while !FileManager.default.fileExists(atPath: ready.path) && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTAssertTrue(FileManager.default.fileExists(atPath: ready.path))
        client.cancel()
        client.cancel()
        XCTAssertEqual(try client.collect().code, 137)
    }

    func testCompletedClientDoesNotWaitForDescendantPipe() throws {
        let client = try Client(executable: URL(fileURLWithPath: "/bin/sh"), arguments: ["-ec", "sleep 4 & exit 0"])
        let start = ProcessInfo.processInfo.systemUptime
        XCTAssertEqual(try client.collect().code, 0)
        XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - start, 3)
    }
}
