import XCTest
@testable import BoltBridge

final class RunHistoryTests: XCTestCase {
    private let job = Job(instance: "test-vm", image: "alpine:demo", script: "whoami", readOnly: true)

    func testRunCanRepeatOnlyOnOriginalTarget() {
        XCTAssertTrue(job.canRepeat(on: "test-vm", images: ["other", job.image]))
        XCTAssertFalse(job.canRepeat(on: nil, images: [job.image]))
        XCTAssertFalse(job.canRepeat(on: "other", images: [job.image]))
        XCTAssertFalse(job.canRepeat(on: "test-vm", images: ["other"]))
        let local = Job(instance: nil, image: job.image, script: job.script, readOnly: false)
        XCTAssertTrue(local.canRepeat(on: nil, images: [job.image]))
        XCTAssertFalse(local.canRepeat(on: "test-vm", images: [job.image]))
    }

    func testHistoryIsBoundedNewestFirstAndClearable() throws {
        var history = RunHistory()
        for index in 0..<30 {
            history.append(RunRecord(job: job, outcome: .exited(Int32(index)), seconds: 1, output: String(index)))
        }
        XCTAssertEqual(history.records.count, 20)
        XCTAssertEqual(history.records.first?.output, "29")
        XCTAssertEqual(history.records.last?.outcome, .exited(10))
        XCTAssertEqual(Set(history.records.map(\.id)).count, 20)
        history.clear()
        XCTAssertTrue(history.records.isEmpty)
    }
}
