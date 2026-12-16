import XCTest
@testable import BoltBridge

final class SettingsTests: XCTestCase {
    private let guest = ManagedGuest(directory: URL(fileURLWithPath: "/tmp/bolt-settings"),
                                     helper: URL(fileURLWithPath: "/usr/bin/true"))

    func testConfiguredLaunchUsesLiteralArguments() throws {
        var settings = LaunchSettings()
        settings.network = "loopback"
        settings.restart = "on-failure:2"
        settings.environment = "KEY=a = $(echo host)\nEMPTY="
        settings.mounts = "data:/app:ro"
        settings.health = "test -f /app/ready"
        settings.interval = "5"
        settings.scratch = "128"
        let request = try guest.request(.configured(name: "test", image: "demo", script: "echo hello",
                                                    readOnly: true, settings: settings))
        XCTAssertEqual(try JSONDecoder().decode([String].self, from: request.input),
                       ["run", "-d", "--name", "test", "--network", "loopback", "--read-only",
                        "--restart", "on-failure:2", "--env", "KEY=a = $(echo host)", "--env", "EMPTY=",
                        "--volume", "data:/app:ro", "--health-cmd", "test -f /app/ready", "--health-interval",
                        "5s", "--entrypoint", "/bin/sh", "demo", "-ec", "echo hello"])
    }

    func testVMRestrictionsAndValidation() throws {
        var settings = LaunchSettings()
        for (field, value) in [(\LaunchSettings.environment, "A=1\nA=2"), (\.workdir, "relative"),
                               (\.mounts, "data:/../etc"), (\.interval, "3"), (\.pids, "0"),
                               (\.cpus, "nan"), (\.ports, "99999:80"), (\.restart, "on-failure:0")] {
            settings = LaunchSettings()
            settings[keyPath: field] = value
            XCTAssertThrowsError(try settings.arguments(readOnly: false, managed: false))
        }
        for (field, value) in [(\LaunchSettings.mounts, "/tmp:/mnt"), (\.network, "bridge"),
                               (\.cpus, "0.75"), (\.ports, "8080:80")] {
            settings = LaunchSettings()
            settings.network = "loopback"
            settings[keyPath: field] = value
            XCTAssertNoThrow(try settings.arguments(readOnly: false, managed: false))
            XCTAssertThrowsError(try settings.arguments(readOnly: false, managed: true))
        }
    }

    func testUpdatesRequireTheOriginalIDAndPolicy() throws {
        let id = String(repeating: "a", count: 32)
        XCTAssertEqual(try Lima.command(.updatePolicy(name: "app", id: id, policy: "always")),
                       ["update", "--id", id, "--restart", "always", "app"])
        XCTAssertThrowsError(try Lima.command(.updatePolicy(name: "app", id: "short", policy: "no")))
        for policy in ["on-failure:", "on-failure:4294967296", "on-failure:-1", "sometimes"] {
            XCTAssertThrowsError(try Lima.command(.updatePolicy(name: "app", id: id, policy: policy)))
        }
    }

    func testLogDisplayLimitKeepsLineEndings() {
        XCTAssertEqual(Service.tail("first\nsecond\n", count: 1), "second\n")
        XCTAssertEqual(Service.tail("first\nsecond", count: 1), "second")
        XCTAssertEqual(Service.tail("first\nsecond", count: 0), "first\nsecond")
        XCTAssertEqual(Service.tail("", count: 3), "")
    }
}
