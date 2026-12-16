import Foundation
import BoltBridge

/// Every async request captures its original target. Switching the picker
/// cannot redirect a pending log read, image import, start or stop.
enum RuntimeTarget: Hashable, Sendable {
    case lima(String), managed(ManagedGuest)

    var title: String {
        switch self {
        case let .lima(instance): return "Lima · " + instance
        case .managed: return "Bolt Linux"
        }
    }

    var managed: Bool {
        if case .managed = self { return true }
        return false
    }

    func client(_ action: Action) throws -> Client {
        switch self {
        case let .managed(guest): return try guest.client(action)
        case let .lima(instance):
            return try Client(executable: Lima.executable(), arguments: Lima(instance: instance).arguments(action))
        }
    }
}

struct VMResources {
    static var maxCPUs: Int { max(2, min(16, ProcessInfo.processInfo.activeProcessorCount)) }
    static var maxMemory: Int { max(1, min(32, Int(ProcessInfo.processInfo.physicalMemory >> 31))) }
    let cpus: Int
    let memory: Int
    init(defaults: UserDefaults = .standard) {
        let processors = defaults.integer(forKey: "bolt.vmCPUs")
        let gib = defaults.integer(forKey: "bolt.vmGiB")
        cpus = (1...Self.maxCPUs).contains(processors) ? processors : 2
        memory = (1...Self.maxMemory).contains(gib) ? gib : 1
    }
}

/// The app delegate retains this owner across window closure. A second client
/// may only talk to a helper after this same process observed READY.
@MainActor
final class ManagedRuntime {
    let guest: ManagedGuest
    private(set) var resources = VMResources()
    private var owner: Client?
    private var startupTimeout: Task<Void, Never>?
    private var observer: Task<Void, Never>?
    private(set) var ready = false
    private var stopping = false
    var running: Bool { owner != nil }
    var onChange: ((String?) -> Void)?

    init(guest: ManagedGuest) { self.guest = guest }

    func start() throws {
        guard !running else { return }
        resources = VMResources()
        let client = try guest.start(cpus: resources.cpus, memoryGiB: resources.memory)
        owner = client
        stopping = false
        startupTimeout = Task { [weak self] in
            do { try await Task.sleep(nanoseconds: 60_000_000_000) } catch { return }
            guard let self, self.owner === client, !self.ready else { return }
            client.cancel(graceSeconds: 6)
        }
        observer = Task { [weak self] in
            let result = await Task.detached {
                try client.collect { [weak self] output in
                    guard output.split(whereSeparator: \.isNewline).contains("READY") else { return }
                    Task { @MainActor [weak self] in
                        guard let self, self.owner === client, !self.ready, !self.stopping else { return }
                        self.startupTimeout?.cancel()
                        self.ready = true
                        self.onChange?(nil)
                    }
                }
            }.result
            guard let self, self.owner === client else { return }
            self.owner = nil
            self.ready = false
            self.startupTimeout?.cancel()
            self.observer = nil
            guard !self.stopping else { return }
            let message: String
            switch result {
            case let .failure(error): message = error.localizedDescription
            case let .success(result):
                let text = result.text.split(whereSeparator: \.isNewline)
                    .filter { $0 != "READY" }.joined(separator: "\n")
                message = text.isEmpty ? "Bolt Linux stopped unexpectedly. Open Runtime to try again." : String(text.prefix(500))
            }
            self.onChange?(message)
        }
    }

    func shutdown() async {
        stopping = true
        startupTimeout?.cancel()
        owner?.cancel(graceSeconds: 6)
        await observer?.value
    }
}
