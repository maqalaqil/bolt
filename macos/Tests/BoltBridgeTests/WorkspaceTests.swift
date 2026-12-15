import XCTest
@testable import BoltBridge

final class WorkspaceTests: XCTestCase {
    func testExamplesFitAndRequireOnlyOneWritableRoot() throws {
        XCTAssertEqual(Example.allCases.filter { !$0.readOnly }, [.temporary])
        for item in Example.allCases {
            let source = Draft(item)
            XCTAssertFalse(source.edited)
            try validateScript(source.script)
            XCTAssertEqual(source.name, item.filename)
            XCTAssertEqual(source.readOnly, item.readOnly)
        }
    }

    func testFileRoundTripIsExplicitAndByteExact() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }
        let input = directory.appendingPathComponent("work.sh")
        let copy = directory.appendingPathComponent("new file.sh")
        let content = Data("echo '✓'\ncat <<'END'\nbody\nEND\n\n".utf8)
        try content.write(to: input)
        var draft = try Draft(contentsOf: input)
        XCTAssertTrue(draft.readOnly)
        XCTAssertFalse(draft.edited)
        draft.script += "echo done\n"
        XCTAssertTrue(draft.edited)
        try draft.saveCopy(to: copy)
        XCTAssertEqual(draft.name, "new file.sh")
        XCTAssertFalse(draft.edited)
        XCTAssertEqual(try Data(contentsOf: input), content)
        XCTAssertEqual(try Data(contentsOf: copy), content + Data("echo done\n".utf8))
        for invalid in [String(repeating: "A", count: 16_385), "echo\0"] {
            draft.script = invalid
            XCTAssertThrowsError(try draft.saveCopy(to: input))
            XCTAssertTrue(draft.edited)
            XCTAssertEqual(try Data(contentsOf: input), content)
        }
        XCTAssertThrowsError(try Draft(contentsOf: directory))
        for invalid in [Data([0xff]), Data([65, 0, 66]), Data(repeating: 65, count: 16_385)] {
            try invalid.write(to: input)
            XCTAssertThrowsError(try Draft(contentsOf: input))
        }
        try Data(repeating: 65, count: 16_384).write(to: input)
        XCTAssertEqual(try Draft(contentsOf: input).script.utf8.count, 16_384)
    }

    func testTokensUseUTF16RangesAndRespectQuotes() {
        let script = "echo '🐧 # $no' \"$(uname) $yes\" # echo ignore\nexit 37"
        let spans = ShellToken.spans(in: script)
        XCTAssertEqual(spans.map(\.0), [.command, .string, .string, .substitution, .substitution, .comment, .keyword, .number])
        XCTAssertEqual(spans.map { (script as NSString).substring(with: $0.1) },
                       ["echo", "'🐧 # $no'", "\"$(uname) $yes\"", "$(uname)", "$yes", "# echo ignore", "exit", "37"])
        XCTAssertTrue(ShellToken.spans(in: String(repeating: "é", count: 8_193)).isEmpty)
    }

    func testHistorySearchIncludesOutputStatusAndTarget() {
        let record = RunRecord(job: Job(instance: "dev-vm", image: "alpine:demo", script: "# header\necho hello", readOnly: true),
                               outcome: .exited(37), seconds: 0.5, output: "Unexpected result\n")
        XCTAssertEqual(record.label, "echo hello")
        for query in ["", "HELLO", " dev-VM ", "unexpected", "exit 37", "header", "alpine:demo"] {
            XCTAssertTrue(record.matches(query))
        }
        XCTAssertFalse(record.matches("success"))
    }

    func testServiceCommandsUseSeparateArguments() throws {
        let table = "NAME\tPID\tSTATUS\nworker\t12\trunning (healthy) [restarts=1]\nqueue-2\t-\trestarting (exit 2)\n"
        let services = try Service.parse(table)
        XCTAssertEqual(services.map(\.name), ["worker", "queue-2"])
        XCTAssertEqual(services[0].pid, 12)
        XCTAssertNil(services[1].pid)
        XCTAssertEqual(services[0].status, "running (healthy) [restarts=1]")
        let lima = try Lima(instance: "local")
        XCTAssertEqual(try lima.arguments(.services).last, "ps")
        XCTAssertEqual(try lima.arguments(.logs(services[1].id)).suffix(2), ["logs", "queue-2"])
        XCTAssertEqual(try lima.arguments(.stop("queue-2")).suffix(2), ["stop", "queue-2"])
        let script = "echo 'hello'; exec sleep 300"
        let start = try lima.arguments(.start(name: "job", image: "alpine:demo", script: script, readOnly: true))
        XCTAssertEqual(start.suffix(12), ["run", "-d", "--name", "job", "--network", "none", "--read-only",
                                          "--entrypoint", "/bin/sh", "alpine:demo", "-ec", script])
        XCTAssertThrowsError(try lima.arguments(.start(name: "job", image: "bad/tag", script: "true", readOnly: true)))
        XCTAssertThrowsError(try lima.arguments(.start(name: "job", image: "demo", script: "", readOnly: true)))
        XCTAssertThrowsError(try Service.parse("unrecognized output"))
        XCTAssertThrowsError(try Service.parse(table + "worker\t5\trunning"))
        for invalid in ["--help", "a b", "a;ls", "é", String(repeating: "a", count: 129)] {
            XCTAssertThrowsError(try lima.arguments(.logs(invalid)))
            XCTAssertThrowsError(try lima.arguments(.stop(invalid)))
            XCTAssertThrowsError(try lima.arguments(.start(name: invalid, image: "demo", script: "true", readOnly: false)))
            XCTAssertThrowsError(try Service.parse(table + invalid + "\t1\trunning"))
        }
    }
}
