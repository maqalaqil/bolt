import XCTest
@testable import BoltBridge

final class DockerAPITests: XCTestCase {
    private func reply(_ text: String) throws -> String {
        String(decoding: try DockerAPI.parse(Data(text.utf8)), as: UTF8.self)
    }

    func testReplies() throws {
        XCTAssertEqual(try reply("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]"), "[]")
        XCTAssertEqual(try reply("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n1;x=y\r\nd\r\n0\r\n\r\n"), "abcd")
        XCTAssertEqual(try reply("HTTP/1.1 304 Not Modified\r\n\r\n"), "")
        XCTAssertThrowsError(try reply("HTTP/1.1 409 Conflict\r\n\r\n{\"message\":\"volume is in use\"}")) {
            XCTAssertEqual($0 as? DockerError, .refused("volume is in use"))
        }
        for broken in ["", "HTTP/1.1 200 OK\r\n", "SSH-2.0\r\n\r\n",
                       "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nff\r\nabc"] {
            XCTAssertThrowsError(try reply(broken), broken)
        }
    }

    func testLogFrames() {
        let frames = Data([1, 0, 0, 0, 0, 0, 0, 3]) + Data("one".utf8) + Data([2, 0, 0, 0, 0, 0, 0, 4]) + Data("\ntwo".utf8)
        XCTAssertEqual(DockerAPI.logText(frames, terminal: false), "one\ntwo")
        XCTAssertEqual(DockerAPI.logText(Data("raw".utf8), terminal: true), "raw")
        XCTAssertEqual(DockerAPI.logText(frames.dropLast(2), terminal: false), "one\nt")
    }

    func testComposeGroups() throws {
        let json = """
        [{"Id":"1","Names":["/shop-web-1"],"Image":"web","State":"running","Status":"Up",
          "Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"web"},
          "Ports":[{"IP":"127.0.0.1","PrivatePort":80,"PublicPort":27001,"Type":"tcp"},
                   {"IP":"::1","PrivatePort":80,"PublicPort":27001,"Type":"tcp"},{"PrivatePort":443,"Type":"tcp"}]},
         {"Id":"2","Names":["/alone"],"Image":"redis","State":"exited","Status":"Exited (0)","Labels":{}},
         {"Id":"3","Names":["/shop-db-1"],"Image":"db","State":"exited","Status":"Exited (1)",
          "Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"db"}},
         {"Id":"4","Names":["/blog-web-1"],"Image":"web","State":"running","Status":"Up",
          "Labels":{"com.docker.compose.project":"blog"}}]
        """
        let containers = try JSONDecoder().decode([DockerContainer].self, from: Data(json.utf8))
        let groups = DockerResources.groups(containers)
        XCTAssertEqual(groups.map(\.project), ["blog", "shop", nil])
        XCTAssertEqual(groups[1].containers.map(\.title), ["db", "web"])
        XCTAssertEqual(groups[1].running, 1)
        XCTAssertEqual(containers[0].published, ["27001 → 80/tcp"])
        XCTAssertEqual(groups[0].containers[0].title, "blog-web-1")
    }

    func testInspectionIncludesNetworkAndStorageAndChecksIdentity() throws {
        let reply = Data(("HTTP/1.1 200 OK\r\n\r\n" + """
        {"Id":"full/id","State":{"Status":"running","Pid":456},"RestartCount":2,
         "Config":{"User":"1001:1002","Env":["PRIVATE=secret"]},
         "HostConfig":{"AutoRemove":false,"ReadonlyRootfs":true,"Tmpfs":{"/tmp":"rw","/cache":"rw"}},
         "Mounts":[{"Type":"volume","Name":"saved","Source":"/private/source","Destination":"/data","RW":false},
                   {"Type":"bind","Source":"/private/file","Destination":"/dir","RW":true},
                   {"Type":"tmpfs","Destination":"/cache","RW":true}],
         "NetworkSettings":{"Networks":{"internal":{"IPAddress":"10.0.0.4","DNSNames":["web","alias"]}}}}
        """).utf8)
        let requests = try serve([reply, reply]) { api in
            let details = try api.inspect("full/id")
            XCTAssertEqual(details.user, "1001:1002")
            XCTAssertEqual(details.State.Pid, 456)
            XCTAssertEqual(details.RestartCount, 2)
            XCTAssertEqual(details.HostConfig?.AutoRemove, false)
            XCTAssertEqual(details.HostConfig?.ReadonlyRootfs, true)
            XCTAssertEqual(details.networks["internal"]?.IPAddress, "10.0.0.4")
            XCTAssertEqual(details.networks["internal"]?.DNSNames, ["web","alias"])
            XCTAssertEqual(details.storage, ["bind → /dir · Read/write", "saved → /data · Read only",
                                             "tmpfs → /cache · Read/write", "tmpfs → /tmp · Temporary"])
            XCTAssertFalse(String(describing: details).contains("secret"))
            XCTAssertFalse(String(describing: details).contains("/private/"))
            XCTAssertThrowsError(try api.inspect("other")) { XCTAssertEqual($0 as? DockerError, .invalidReply) }
        }
        XCTAssertEqual(requests.first, "GET /v1.44/containers/full%2Fid/json HTTP/1.1")
    }

    func testConfirmedActionsRejectStaleTargetsBeforeWriting() throws {
        let id = String(repeating: "7", count: 64)
        let web = try JSONDecoder().decode(DockerContainer.self, from: Data("""
            {"Id":"\(id)","Names":["/web"],"State":"running","Image":"web","Status":"Up"}
            """.utf8))
        func reply(_ state: String, started: String = "first", remove: Bool = false) -> Data {
            Data(("HTTP/1.1 200 OK\r\n\r\n" + """
              {"Id":"\(id)","State":{"Status":"\(state)","StartedAt":"\(started)"},
               "HostConfig":{"AutoRemove":\(remove)}}
              """).utf8)
        }
        let requests = try serve([reply("running"), reply("exited"), reply("running", started: "second"),
                                  reply("running", remove: true), reply("running", remove: true), reply("running")]) { api in
            let shown = try api.inspect(id)
            for change in [DockerChange.stop(id), .removeContainer(id), .stop(id)] {
                XCTAssertThrowsError(try ConfirmedContainerChange(change, target: web, shown: shown).apply(to: api))
            }
            XCTAssertThrowsError(try ConfirmedContainerChange(.restart(id), target: web, shown: nil).apply(to: api))
            XCTAssertThrowsError(try ConfirmedContainerChange(.removeContainer("web"), target: web, shown: shown).apply(to: api))
        }
        XCTAssertEqual(requests, Array(repeating: "GET /v1.44/containers/\(id)/json HTTP/1.1", count: 6))
    }

    func testUnknownAutoRemovalNeverPromisesPersistence() throws {
        func decode(_ host: String) throws -> DockerInspection {
            try JSONDecoder().decode(DockerInspection.self,
                from: Data(#"{"Id":"a","State":{"Status":"created"},"HostConfig":\#(host)}"#.utf8))
        }
        XCTAssertTrue(try decode("{}").lifetime.contains("did not report"))
        XCTAssertTrue(try decode(#"{"AutoRemove":true}"#).lifetime.contains("deletes"))
        XCTAssertTrue(try decode(#"{"AutoRemove":false}"#).lifetime.contains("until removal"))
    }

    func testWorkspaceKeepsContainersWithTheSameNameAndIDSeparate() throws {
        let id = String(repeating: "a", count: 32)
        let native = try XCTUnwrap(Service.parseJSON("""
        [{"name":"web","id":"\(id)","image":"one","status":"running","network":"loopback",
          "ports":["80/tcp -> 127.0.0.1:3030"],"read_only":true,"started_at":12,"restarts":0}]
        """).first)
        let api = try JSONDecoder().decode(DockerContainer.self, from: Data("""
        {"Id":"\(id)","Names":["/web"],"State":"exited","Status":"Exited","Image":"two",
         "Ports":[{"IP":"::1","PrivatePort":53,"PublicPort":5353,"Type":"udp"},
                  {"PrivatePort":80,"Type":"tcp"}]}
        """.utf8))
        XCTAssertNotEqual(ContainerEntry.native(native).id, ContainerEntry.api(api).id)
        XCTAssertEqual(ContainerEntry.native(native).portSummary, "127.0.0.1:3030")
        XCTAssertEqual(ContainerEntry.api(api).portSummary, "[::1]:5353")
        XCTAssertEqual(api.hostBindings, ["[::1]:5353 → 53/udp"])
        XCTAssertEqual(api.exposedOnly, ["80/tcp"])
        XCTAssertTrue(api.canStart)
        var query = ContainerQuery()
        query.search = "3030"
        XCTAssertEqual(query.matches([native]), [native])
    }

    func testNamesStayOneSegment() {
        XCTAssertEqual(DockerChange.removeVolume("../a?b#c/%2f").request.path, "/volumes/..%2Fa%3Fb%23c%2F%252f")
        XCTAssertEqual(DockerChange.removeImage("sha256:ab").request.path, "/images/sha256:ab")
    }

    func testMissingSocket() {
        XCTAssertThrowsError(try DockerAPI(socket: "/nonexistent/docker.sock").data(.get, "/info")) {
            XCTAssertEqual($0 as? DockerError, .unavailable)
        }
        XCTAssertThrowsError(try DockerAPI(socket: "/" + String(repeating: "a", count: 200)).data(.get, "/info"))
    }

    /// A server that answers one connection after another and keeps the request lines.
    private func serve(_ replies: [Data], _ body: (DockerAPI) throws -> Void) throws -> [String] {
        let path = NSTemporaryDirectory() + "bolt-\(UUID().uuidString.prefix(8)).sock"
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: Array(path.utf8)) }
        let listener = socket(AF_UNIX, SOCK_STREAM, 0)
        defer { close(listener); unlink(path) }
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(listener, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        XCTAssertEqual(bound, 0)
        XCTAssertEqual(listen(listener, 4), 0)
        var lines: [String] = []
        let done = expectation(description: "served")
        Thread.detachNewThread {
            for reply in replies {
                let client = accept(listener, nil, nil)
                var request = [UInt8](repeating: 0, count: 4096)
                let count = read(client, &request, request.count)
                lines.append(String(decoding: request.prefix(max(0, count)), as: UTF8.self).components(separatedBy: "\r\n")[0])
                _ = reply.withUnsafeBytes { write(client, $0.baseAddress, $0.count) }
                close(client)
            }
            done.fulfill()
        }
        try body(DockerAPI(socket: path))
        wait(for: [done], timeout: 5)
        return lines
    }

    func testLogFollowsTheTerminalSetting() throws {
        let head = Data("HTTP/1.1 200 OK\r\n\r\n".utf8)
        let frame = Data([1, 0, 0, 0, 0, 0, 0, 2]) + Data("hi".utf8)
        let lines = try serve([head + Data("{\"Config\":{\"Tty\":false}}".utf8), head + frame,
                               head + Data("{\"Config\":{\"Tty\":true}}".utf8), head + Data("raw".utf8)]) { api in
            XCTAssertEqual(try api.log("a/b"), "hi")
            XCTAssertEqual(try api.log("c", lines: 5), "raw")
        }
        XCTAssertEqual(lines, ["GET /v1.44/containers/a%2Fb/json HTTP/1.1",
                               "GET /v1.44/containers/a%2Fb/logs?stdout=1&stderr=1&tail=1000 HTTP/1.1",
                               "GET /v1.44/containers/c/json HTTP/1.1",
                               "GET /v1.44/containers/c/logs?stdout=1&stderr=1&tail=5 HTTP/1.1"])
    }
}
