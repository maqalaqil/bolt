import Foundation

/// This session-only data is deliberately not Codable. A run is tied to the
/// exact backend, Lima instance (if any), and image used for the original job.
public struct Job: Sendable {
    public enum Runtime: Sendable, Equatable {
        case isolated, managed, lima(String)
        public var label: String {
            switch self {
            case .isolated: return "Isolated Linux"
            case .managed: return "Bolt Linux"
            case let .lima(instance): return "Lima · " + instance
            }
        }
    }
    public let runtime: Runtime
    public var instance: String? {
        if case let .lima(name) = runtime { return name }
        return nil
    }
    public let image: String
    public let script: String
    public let readOnly: Bool

    public init(instance: String?, image: String, script: String, readOnly: Bool) {
        self.init(runtime: instance.map(Runtime.lima) ?? .isolated, image: image, script: script, readOnly: readOnly)
    }

    public init(runtime: Runtime, image: String, script: String, readOnly: Bool) {
        self.runtime = runtime
        self.image = image
        self.script = script
        self.readOnly = readOnly
    }

    public func canRepeat(on instance: String?, images: [String]) -> Bool {
        canRepeat(on: instance.map(Runtime.lima) ?? .isolated, images: images)
    }

    public func canRepeat(on runtime: Runtime, images: [String]) -> Bool {
        self.runtime == runtime && images.contains(image)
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
