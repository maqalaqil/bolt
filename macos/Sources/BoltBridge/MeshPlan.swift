import Foundation

/// The displayed certificate travels with the selection. A later peer with
/// the same label never inherits a prompt or a queued job.
public struct MeshPeer: Decodable, Identifiable, Hashable, Sendable {
    public let name: String
    public let address: String
    public let fingerprint: String
    public let grants: [String]?
    public var id: String { fingerprint }

    public init(name: String, address: String, fingerprint: String, grants: [String]? = nil) {
        self.name = name
        self.address = address
        self.fingerprint = fingerprint
        self.grants = grants
    }
}

public struct MeshPlan: Equatable, Sendable {
    public enum Mode: String, CaseIterable, Sendable {
        case local = "This Mac", route = "Remote", split = "Split model", jobs = "Container jobs"
    }
    public enum Invalid: LocalizedError {
        case destination, model, prompt, job
        public var errorDescription: String? {
            switch self {
            case .destination: return "Review the selected devices and their fingerprints."
            case .model: return "Choose Stories or enter the full SHA-256 model ID."
            case .prompt: return "Enter a prompt up to 8,192 UTF-8 bytes and choose 1 to 512 tokens."
            case .job: return "Choose a valid template name and 1 to 256 replicas."
            }
        }
    }
    public let arguments: [String]
    public let input: Data

    public static func digest(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
    public static func label(_ value: String) -> Bool {
        value.range(of: #"\A[A-Za-z0-9][A-Za-z0-9_-]{0,62}\z"#, options: .regularExpression) != nil
    }
    public static func targets(_ peers: [MeshPeer], split: Bool = false) throws -> [String] {
        guard (1...(split ? 7 : 32)).contains(peers.count),
              Set(peers.map(\.fingerprint)).count == peers.count, Set(peers.map(\.name)).count == peers.count,
              peers.allSatisfy({ label($0.name) && $0.name != "local" && digest($0.fingerprint) }) else {
            throw Invalid.destination
        }
        return [split ? "--split" : "--on", peers.map(\.name).joined(separator: ","),
                "--pins", peers.map(\.fingerprint).joined(separator: ",")]
    }

    public static func api(mode: Mode, peers: [MeshPeer], memory: Int, gpu: Bool) throws -> [String] {
        guard mode != .jobs, mode != .local || peers.isEmpty else { throw Invalid.destination }
        var args = ["api", "--parent-stdin", "--memory", String(memory)]
        if mode != .local { args += try targets(peers, split: mode == .split) }
        if gpu { args.append("--gpu") }
        return args
    }

    public init(mode: Mode, peers: [MeshPeer], model: String = "stories", prompt: String = "",
                tokens: Int = 32, gpu: Bool = false, template: String = "", replicas: Int = 1,
                memory: Int = 512, chat: Bool = false) throws {
        if mode == .jobs {
            guard Self.label(template), (1...256).contains(replicas) else { throw Invalid.job }
            arguments = ["run"] + (try Self.targets(peers)) + ["--replicas", String(replicas), template]
            input = Data()
            return
        }
        guard model == "stories" || Self.digest(model) else { throw Invalid.model }
        guard !prompt.isEmpty, prompt.utf8.count <= 8192, (1...512).contains(tokens) else { throw Invalid.prompt }
        guard mode != .local || peers.isEmpty else { throw Invalid.destination }
        var args = ["generate", "--model", model, "--tokens", String(tokens), "--memory", String(memory)]
        if chat { args.append("--chat") }
        if mode != .local { args += try Self.targets(peers, split: mode == .split) }
        if gpu { args.append("--gpu") }
        arguments = args
        input = Data(prompt.utf8)
    }
}
