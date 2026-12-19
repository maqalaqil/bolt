import XCTest
@testable import BoltBridge

/// Runs only from macos/test-pages.sh, against a running Bolt engine that has
/// the containers, volume and network the script creates.
final class DockerLiveTests: XCTestCase {
    func testPagesAgainstTheEngine() throws {
        guard let socket = ProcessInfo.processInfo.environment["BOLT_TEST_DOCKER_SOCKET"] else {
            throw XCTSkip("set by macos/test-pages.sh")
        }
        let api = DockerAPI(socket: socket)
        let read = try DockerResources(api)
        let groups = DockerResources.groups(read.containers)
        let shop = try XCTUnwrap(groups.first { $0.project == "pagetest" })
        XCTAssertEqual(shop.containers.map(\.title), ["db", "web"])
        XCTAssertEqual(shop.running, 2)
        XCTAssertTrue(read.images.contains { $0.name == "alpine:demo" })
        XCTAssertTrue(read.volumes.contains { $0.Name == "pagetest-data" })
        XCTAssertTrue(read.networks.contains { $0.Name == "pagetest-net" && !$0.builtIn })
        let web = try XCTUnwrap(shop.containers.first { $0.title == "web" })
        // The pages show the last 1,000 of 1,200 lines.
        let log = try api.log(web.Id)
        XCTAssertTrue(log.contains("page test line 1200"))
        XCTAssertTrue(log.contains("page test line 201\n"))
        XCTAssertFalse(log.contains("page test line 200\n"))

        try DockerChange.stop(web.Id).apply(to: api)
        XCTAssertFalse(try state(api, web.Id).running)
        try DockerChange.start(web.Id).apply(to: api)
        XCTAssertTrue(try state(api, web.Id).running)
        try DockerChange.restart(web.Id).apply(to: api)
        XCTAssertTrue(try state(api, web.Id).running)
        XCTAssertThrowsError(try DockerChange.removeVolume("pagetest-data").apply(to: api), "a volume in use was removed")
        for container in shop.containers { try DockerChange.removeContainer(container.Id).apply(to: api) }
        try DockerChange.removeVolume("pagetest-data").apply(to: api)
        let net = try XCTUnwrap(read.networks.first { $0.Name == "pagetest-net" })
        try DockerChange.removeNetwork(net.Id).apply(to: api)
        let after = try DockerResources(api)
        XCTAssertFalse(after.containers.contains { $0.project == "pagetest" })
        XCTAssertFalse(after.volumes.contains { $0.Name == "pagetest-data" })
        XCTAssertFalse(after.networks.contains { $0.Name == "pagetest-net" })
        print("LIVE PAGES OK")
    }

    private func state(_ api: DockerAPI, _ id: String) throws -> DockerContainer {
        try XCTUnwrap(try DockerResources(api).containers.first { $0.Id == id })
    }
}
