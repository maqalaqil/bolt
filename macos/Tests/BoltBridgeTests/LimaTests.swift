import XCTest
@testable import BoltBridge

final class LimaTests: XCTestCase {
    func testOfflineGuestPreservesScriptAndMode() throws {
        let script = "--option 'a b' \"$HOME\"; echo $(uname)\nprintf '☀️'\n"
        for readOnly in [true, false] {
            let args = try OfflineGuest.arguments(image: "alpine:demo", script: script, readOnly: readOnly)
            XCTAssertEqual(args, ["run", readOnly ? "ro" : "rw", script])
        }
    }

    func testOfflineGuestChecksImageAndByteLimit() throws {
        let exact = String(repeating: "é", count: 8192)
        XCTAssertEqual(try OfflineGuest.arguments(image: OfflineGuest.image, script: exact, readOnly: true).last, exact)
        for invalid in ["", "   \n\t", "a\0b", exact + "a"] {
            XCTAssertThrowsError(try OfflineGuest.arguments(image: OfflineGuest.image, script: invalid, readOnly: true))
        }
        for invalid in ["", "other:demo", "--network", "alpine:demo\n"] {
            XCTAssertThrowsError(try OfflineGuest.arguments(image: invalid, script: "true", readOnly: false))
        }
    }

    func testCommandPreservesBoundaries() throws {
        let script = "printf '%s' \"$HOME\"\ntrue"
        let vm = try Lima(instance: "bolt-work")
        let args = try vm.arguments(.run(image: "alpine:demo", script: script, readOnly: true))
        XCTAssertEqual(args, ["shell", "--workdir=/", "bolt-work", "/usr/bin/timeout", "-k", "2s", "60s",
                              "/bin/sh", "-c", #"exec "$HOME/.local/bin/bolt" "$@""#, "bolt", "run", "--rm", "--network", "none", "--read-only",
                              "alpine:demo", "/bin/sh", "-ec", script])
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
