import XCTest
@testable import BoltBridge

final class MeshPlanTests: XCTestCase {
    let a = MeshPeer(name: "studio", address: "10.0.0.1:9443", fingerprint: String(repeating: "a", count: 64))
    let b = MeshPeer(name: "server", address: "10.0.0.2:9443", fingerprint: String(repeating: "b", count: 64))

    func testSplitPreservesPinOrderAndKeepsPromptOutOfArguments() throws {
        let plan = try MeshPlan(mode: .split, peers: [b, a], prompt: "private\nmessage", gpu: true)
        XCTAssertEqual(Array(plan.arguments.suffix(5)), ["--split", "server,studio", "--pins", b.id + "," + a.id, "--gpu"])
        XCTAssertEqual(String(decoding: plan.input, as: UTF8.self), "private\nmessage")
        XCTAssertFalse(plan.arguments.joined().contains("private"))
    }

    func testRejectAmbiguousOrOversizedRoutes() throws {
        XCTAssertThrowsError(try MeshPlan(mode: .local, peers: [a], prompt: "hi"))
        XCTAssertThrowsError(try MeshPlan(mode: .route, peers: [], prompt: "hi"))
        XCTAssertThrowsError(try MeshPlan(mode: .split, peers: [a, a], prompt: "hi"))
        let peers = (0...7).map { MeshPeer(name: "a\($0)", address: "localhost:9443", fingerprint: String(repeating: String($0), count: 64)) }
        XCTAssertThrowsError(try MeshPlan.targets(peers, split: true))
        XCTAssertNoThrow(try MeshPlan.targets(Array(peers.prefix(7)), split: true))
        XCTAssertThrowsError(try MeshPlan(mode: .local, peers: [], prompt: String(repeating: "é", count: 4097)))
        XCTAssertThrowsError(try MeshPlan(mode: .local, peers: [], model: "--on", prompt: "hi"))
        XCTAssertThrowsError(try MeshPlan(mode: .jobs, peers: [a], template: "--help"))
        XCTAssertFalse(MeshPlan.label("lab\n"))
        XCTAssertFalse(MeshPlan.label("lab,two"))
        XCTAssertFalse(MeshPlan.digest(String(repeating: "x", count: 64)))
    }

    func testEndpointUsesReviewedPinsAndNeverStartsAJob() throws {
        let args = try MeshPlan.api(mode: .split, peers: [b, a], memory: 16384, gpu: true)
        XCTAssertEqual(args, ["api", "--parent-stdin", "--memory", "16384", "--split", "server,studio",
                              "--pins", b.id + "," + a.id, "--gpu"])
        XCTAssertThrowsError(try MeshPlan.api(mode: .local, peers: [a], memory: 512, gpu: false))
        XCTAssertThrowsError(try MeshPlan.api(mode: .jobs, peers: [a], memory: 512, gpu: false))
        XCTAssertThrowsError(try MeshPlan.api(mode: .route, peers: [], memory: 512, gpu: false))
    }

    func testJobsRequirePinsAndAcceptNoRawCommand() throws {
        let plan = try MeshPlan(mode: .jobs, peers: [a], template: "check", replicas: 4)
        XCTAssertEqual(plan.arguments, ["run", "--on", "studio", "--pins", a.id, "--replicas", "4", "check"])
        XCTAssertTrue(plan.input.isEmpty)
        XCTAssertThrowsError(try MeshPlan(mode: .jobs, peers: [a], template: "echo hi"))
        let local = try MeshPlan(mode: .local, peers: [], prompt: "hello")
        XCTAssertFalse(local.arguments.contains("--gpu"))
        XCTAssertFalse(local.arguments.contains("--on"))
    }
}
