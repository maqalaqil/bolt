import Foundation

/// This session-only data is deliberately not Codable. A run is tied to the
/// exact backend, Lima instance (if any), and image used for the original job.
public struct Job: Sendable {
    public let instance: String?
    public let image: String
    public let script: String
    public let readOnly: Bool

    public init(instance: String?, image: String, script: String, readOnly: Bool) {
        self.instance = instance
        self.image = image
        self.script = script
        self.readOnly = readOnly
    }

    public func canRepeat(on instance: String?, images: [String]) -> Bool {
        self.instance == instance && images.contains(image)
    }
}

public enum Outcome: Equatable, Sendable {
    case exited(Int32), cancelled, timedOut, failed

    public var title: String {
        switch self {
        case let .exited(code): return "Exit \(code)"
        case .cancelled: return "Cancelled"
        case .timedOut: return "Timed out"
        case .failed: return "Failed"
        }
    }
}

public struct RunRecord: Identifiable, Sendable {
    public let id = UUID()
    public let date = Date()
    public let job: Job
    public let outcome: Outcome
    public let seconds: Double
    public let output: String

    public init(job: Job, outcome: Outcome, seconds: Double, output: String) {
        self.job = job
        self.outcome = outcome
        self.seconds = seconds
        self.output = output
    }
}

public struct RunHistory: Sendable {
    public private(set) var records: [RunRecord] = []
    public init() {}

    public mutating func append(_ record: RunRecord) {
        records.insert(record, at: 0)
        if records.count > 20 { records.removeLast() }
    }

    public mutating func clear() { records.removeAll() }
}
