import Foundation
import XCTest
@testable import BoltBridge

final class ContainerLaunchTests: XCTestCase {
    private let id = "sha256:" + String(repeating: "a", count: 64)
    private let nextID = "sha256:" + String(repeating: "b", count: 64)
    private let alpine = "alpine:demo"
    private let web = "web:v1"

    private func metadata(_ tag: String, entry: [String] = [], cmd: [String] = [], digest: String? = nil) throws -> ImageCommand {
        let digest = digest ?? id
        let json: [String: Any] = [
            "RepoTags": [tag], "Id": digest, "Config": ["Entrypoint": entry, "Cmd": cmd, "Env": ["SECRET=not shown"]]
        ]
        let bytes = try JSONSerialization.data(withJSONObject: json)
        return try ImageCommand(inspecting: String(decoding: bytes, as: UTF8.self), tag: tag, expectedID: digest)
    }

    private func managedArguments(_ action: Action) throws -> [String] {
        let root = FileManager.default.temporaryDirectory
        let guest = ManagedGuest(directory: root, helper: root.appendingPathComponent("unused"))
        let request = try guest.request(action)
        XCTAssertEqual(request.arguments, ["request-stdin", root.path])
        return try JSONDecoder().decode([String].self, from: request.input)
    }

    func testRawImageNeedsNoScriptAndStartsReadOnly() throws {
        var launch = ContainerLaunch(image: alpine)
        XCTAssertThrowsError(try launch.action(available: [alpine]))
        let inspected = try metadata(alpine)
        launch.accept(inspected, for: alpine)
        XCTAssertEqual(launch.modes, [.keepRunning, .custom])
        XCTAssertEqual(launch.mode, .keepRunning)
        XCTAssertTrue(launch.readOnly)
        XCTAssertTrue(launch.name.hasPrefix("alpine-"))
        XCTAssertTrue(launch.validName)
        let args = try managedArguments(launch.action(rechecking: inspected))
        XCTAssertEqual(args, ["run", "-d", "--name", launch.name, "--network", "none", "--read-only",
                              "--entrypoint", "/bin/sh", alpine, "-ec", ContainerLaunch.clock])
        XCTAssertTrue(ContainerLaunch.clock.contains("date -u"))
        XCTAssertTrue(ContainerLaunch.clock.contains("sleep 5"))
        launch.mode = .imageCommand
        XCTAssertThrowsError(try launch.action(rechecking: inspected))
    }

    func testImageCommandIsNeverReparsedOrPassedThroughTheShell() throws {
        let entry = ["/usr/local/bin/app", "two words", "$HOME", "a&b"]
        let cmd = ["", "$(touch file)", "\n", "--name"]
        let settings = try metadata(web, entry: entry, cmd: cmd)
        XCTAssertEqual(settings.entrypoint, entry)
        XCTAssertEqual(settings.command, cmd)
        XCTAssertTrue(settings.preview.contains(#"["/usr/local/bin/app","two words","$HOME","a&b"]"#))
        XCTAssertTrue(settings.preview.contains(#""$(touch file)""#))
        XCTAssertFalse(settings.preview.contains("SECRET"))
        for configuration in [settings, try metadata(web, entry: entry), try metadata(web, cmd: ["app"])] {
            var launch = ContainerLaunch(image: web)
            launch.accept(configuration, for: web)
            XCTAssertEqual(launch.mode, .imageCommand)
            XCTAssertEqual(launch.modes, [.imageCommand, .keepRunning, .custom])
            launch.name = "app-1"
            for readOnly in [true, false] {
                launch.readOnly = readOnly
                let expected = ["run", "-d", "--name", "app-1", "--network", "none"] +
                    (readOnly ? ["--read-only"] : []) + [web]
                let action = try launch.action(rechecking: configuration)
                XCTAssertEqual(try managedArguments(action), expected)
                XCTAssertEqual(Array(try Lima(instance: "test").arguments(action).suffix(expected.count)), expected)
            }
        }
    }

    func testReviewRejectsMissingOrChangedMetadataAndUninstalledTags() throws {
        let current = try metadata(web, cmd: ["server"])
        var launch = ContainerLaunch(image: web)
        launch.accept(current, for: web)
        XCTAssertTrue(ImageCommand.installed(web, id: id, in: "\(alpine) \(nextID)\n\(web) \(id)\n"))
        for text in ["", "\(web) \(nextID)", "\(web) \(id) bad", "\(web) \(id)\n\(web) \(nextID)", "\(alpine) \(id)"] {
            XCTAssertFalse(ImageCommand.installed(web, id: id, in: text))
        }
        XCTAssertFalse(ImageCommand.installed(web, id: nil, in: "\(web) \(id)"))
        XCTAssertThrowsError(try launch.action(available: [alpine]))
        XCTAssertThrowsError(try launch.action(rechecking: metadata(web, cmd: ["server"], digest: nextID)))
        XCTAssertThrowsError(try launch.action(rechecking: metadata(web, cmd: ["something-else"])))
        XCTAssertThrowsError(try launch.action(rechecking: metadata(alpine, cmd: ["server"])))
        for config in [#"{"Cmd":"server"}"#, #"{"Entrypoint":[3]}"#, #"{"Cmd":[""]}"#, #"{"Cmd":["bad\u0000"]}"#] {
            let text = #"{"Id":"\#(id)","RepoTags":["\#(web)"],"Config":\#(config)}"#
            XCTAssertThrowsError(try ImageCommand(inspecting: text, tag: web, expectedID: id))
        }
        let valid = #"{"Id":"\#(id)","RepoTags":["\#(web)"],"Config":{"Cmd":null,"Entrypoint":[]}}"#
        XCTAssertThrowsError(try ImageCommand(inspecting: valid, tag: web, expectedID: nil))
        XCTAssertThrowsError(try ImageCommand(inspecting: valid, tag: web, expectedID: nextID))
        XCTAssertThrowsError(try ImageCommand(inspecting: valid, tag: alpine, expectedID: id))
        XCTAssertFalse(try ImageCommand(inspecting: valid, tag: web, expectedID: id).configured)
    }

    func testChangingImagesClearsDefaultsAndIgnoresDelayedResponses() throws {
        var launch = ContainerLaunch(image: web)
        let initial = try metadata(web, entry: ["server"])
        launch.accept(initial, for: web)
        launch.select(alpine)
        XCTAssertTrue(launch.name.hasPrefix("alpine-"))
        XCTAssertNil(launch.defaults)
        launch.accept(initial, for: web)
        launch.accept(initial, for: alpine)
        XCTAssertNil(launch.defaults)
        XCTAssertThrowsError(try launch.action(rechecking: initial))
        launch.accept(try metadata(alpine), for: alpine)
        XCTAssertEqual(launch.mode, .keepRunning)
        launch.name = "custom-name"
        launch.select(web)
        XCTAssertEqual(launch.name, "custom-name")
        launch.generateName()
        XCTAssertTrue(launch.name.hasPrefix("web-"))
        launch.accept(initial, for: web)
        XCTAssertEqual(launch.mode, .imageCommand)
    }

    func testOnlyExplicitScriptsActionReadsTheDraft() throws {
        let settings = try metadata(web, cmd: ["server"])
        for script in ["", "  \n", "bad\0text", String(repeating: "a", count: 16_385)] {
            let draft = Draft(script: script, readOnly: false)
            var custom = ContainerLaunch(image: web, draft: draft)
            custom.accept(settings, for: web)
            XCTAssertEqual(custom.mode, .custom)
            XCTAssertFalse(custom.validCommand)
            XCTAssertThrowsError(try custom.action(rechecking: settings))
            var independent = ContainerLaunch(image: web)
            independent.accept(settings, for: web)
            XCTAssertTrue(independent.readOnly)
            XCTAssertEqual(independent.command, "")
            XCTAssertNoThrow(try independent.action(rechecking: settings))
        }
        let script = #"printf '%s\n' "$HOME" && sleep 15"#
        var custom = ContainerLaunch(image: web, draft: Draft(script: script, readOnly: false))
        custom.accept(settings, for: web)
        XCTAssertFalse(custom.readOnly)
        let args = try managedArguments(custom.action(rechecking: settings))
        XCTAssertEqual(Array(args.suffix(5)), ["--entrypoint", "/bin/sh", web, "-ec", script])
        XCTAssertFalse(args.contains("--read-only"))
    }

    func testNamesStayValidForLongTagsAndUnsafeNamesAreRejected() throws {
        let long = String(repeating: "v", count: 128)
        var launch = ContainerLaunch(image: long)
        let settings = try metadata(long, cmd: ["server"])
        launch.accept(settings, for: long)
        XCTAssertTrue(launch.validName)
        XCTAssertLessThanOrEqual(launch.name.utf8.count, 128)
        for name in ["", "-d", "name:1", "no spaces", "../path", "a\nb", long + "x"] {
            launch.name = name
            XCTAssertFalse(launch.validName)
            XCTAssertThrowsError(try launch.action(rechecking: settings))
            XCTAssertThrowsError(try managedArguments(.startImage(name: name, image: web, readOnly: true)))
        }
        XCTAssertThrowsError(try managedArguments(.startImage(name: "web", image: "--network", readOnly: true)))
    }

    private func rows() throws -> [Service] {
        try Service.parseJSON("""
        [{"name":"app","id":"11111111111111111111111111111111","pid":1234,"image":"web:v1","status":"running",
          "network":"none","read_only":true,"ports":[],"started_at":10,"restarts":0,"health":"healthy"},
         {"name":"clock","id":"22222222222222222222222222222222","pid":4567,"image":"alpine:demo","status":"restarting",
          "network":"none","read_only":true,"ports":[],"started_at":21,"restarts":1}]
        """)
    }

    func testSearchAndSortUseRealMetadata() throws {
        let list = try rows()
        var query = ContainerQuery()
        XCTAssertEqual(query.matches(list).map(\.name), ["app", "clock"])
        query.sort(.name)
        XCTAssertEqual(query.matches(list).map(\.name), ["clock", "app"])
        query.sort(.image)
        XCTAssertEqual(query.matches(list).first?.name, "clock")
        query.sort(.started)
        XCTAssertEqual(query.matches(list).first?.name, "clock")
        query.sort(.started)
        XCTAssertEqual(query.matches(list).first?.name, "app")
        query.sort(.status)
        XCTAssertEqual(query.matches(list).first?.name, "clock")
        for token in ["web:V1", "1234", "HEALTHY", "1111111", " app "] {
            query.search = token
            XCTAssertEqual(query.matches(list).map(\.name), ["app"])
        }
        query.search = "not present"
        XCTAssertTrue(query.matches(list).isEmpty)
    }

    func testQuickExitDoesNotSelectAnotherContainerOrReusedName() throws {
        let list = try rows()
        var missing = ContainerArrival(name: "already-gone")
        XCTAssertNil(missing.resolve(in: list))
        var started = ContainerArrival(name: "clock")
        XCTAssertEqual(started.resolve(in: list)?.id, list.last?.id)
        XCTAssertNil(started.resolve(in: [list[0]]))
        let changed = try Service.parse("NAME\tPID\tSTATUS\nclock\t1\trunning\n")
        XCTAssertNil(started.resolve(in: changed))
        var exited = ContainerArrival(name: "done")
        XCTAssertNil(exited.resolve(in: try Service.parse("NAME\tPID\tSTATUS\ndone\t-\texited\n")))
    }
}
