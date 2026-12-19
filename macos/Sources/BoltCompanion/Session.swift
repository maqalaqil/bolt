import BoltBridge
import Foundation
import Combine

enum Backend: String {
    // Keep the "Built-in" preference from earlier offline-only bundles.
    case offline = "Built-in", lima = "Lima", managed = "Bolt Linux"
}

@MainActor
final class Session: ObservableObject {
    @Published var backend: Backend {
        didSet {
            guard backend != oldValue else { return }
            defaults.set(backend.rawValue, forKey: "bolt.backend")
            reset()
        }
    }
    @Published var selection: String?
    @Published private(set) var version = ""
    @Published private(set) var tags: [String] = []
    @Published private(set) var notice: String?
    @Published private(set) var available = false
    @Published private(set) var output = ""
    @Published private(set) var activeJob: Job?
    @Published private(set) var showingDemo = false
    @Published private(set) var outcome: Outcome?
    @Published private(set) var started: Date?
    @Published private(set) var elapsed: Double?
    @Published private(set) var stopping: Outcome?
    @Published private(set) var history = RunHistory()
    @Published var rememberRuns = true
    @Published private(set) var starting = false
    @Published var terminating = false
    @Published private(set) var imageDigests: [String: String] = [:]
    let managed: ManagedRuntime?
    let docker: DockerStore?
    private let defaults: UserDefaults
    private var current: Client?
    private var timer: Task<Void, Never>?

    init(directory: URL? = nil, defaults: UserDefaults = .standard) {
        self.defaults = defaults
        managed = (try? ManagedGuest.bundled(directory: directory)).map { ManagedRuntime(guest: $0) }
        docker = managed.map { DockerStore(guest: $0.guest) }
        let saved = defaults.string(forKey: "bolt.backend").flatMap(Backend.init(rawValue:))
        // A previously selected Lima installation may have been removed.
        // Prefer a working bundled guest at startup, without overwriting the preference.
        let hasGuest = (try? OfflineGuest.executable()) != nil
        if let saved, saved != .lima || (try? Lima.executable()) != nil {
            backend = saved
        } else if managed != nil {
            backend = .managed
        } else if hasGuest {
            backend = .offline
        } else {
            backend = saved ?? (Bundle.main.bundleURL.pathExtension == "app" ? .offline : .lima)
        }
        managed?.onChange = { [weak self] message in
            guard let self, self.backend == .managed else { return }
            self.starting = false
            if let message {
                self.available = false
                self.notice = message
                self.tags = []
                self.version = ""
                self.selection = nil
            } else if !self.terminating {
                self.launch(instance: "", action: .version)
            }
        }
        reset()
    }

    var busy: Bool { started != nil || starting }
    var ready: Bool { selection != nil && !version.isEmpty && available }
    var connecting: Bool { starting || (busy && activeJob == nil) }

    func runtime(_ instance: String) -> Job.Runtime {
        switch backend {
        case .managed: return .managed
        case .offline: return .isolated
        case .lima: return .lima(instance)
        }
    }

    func target(_ instance: String) -> RuntimeTarget? {
        switch backend {
        case .managed: return managed.map { .managed($0.guest) }
        case .lima: return .lima(instance)
        case .offline: return nil
        }
    }

    func clearOutput() {
        guard !busy else { return }
        output = ""
        showingDemo = false
        outcome = nil
        elapsed = nil
    }

    func clearHistory() { history.clear() }

    func reset() {
        guard !busy else { return }
        clearOutput()
        notice = nil
        version = ""
        tags = []
        imageDigests = [:]
        selection = nil
        available = false
        do {
            switch backend {
            case .managed:
                guard let managed else { throw BridgeError.missingGuest }
                available = true
                if managed.ready {
                    launch(instance: "", action: .version)
                } else {
                    try managed.start()
                    starting = true
                }
                return
            case .offline:
                _ = try OfflineGuest.executable()
                version = OfflineGuest.version
                tags = [OfflineGuest.image]
                selection = OfflineGuest.image
            case .lima:
                _ = try Lima.executable()
            }
            available = true
        } catch {
            available = false
            notice = error.localizedDescription
        }
    }

    func cancel(_ outcome: Outcome = .cancelled) {
        guard let current, stopping == nil, current.cancel() else { return }
        stopping = outcome
        timer?.cancel()
    }

    func connect(instance: String) {
        guard !busy, backend == .lima else { return }
        reset()
        if available { launch(instance: instance, action: .version) }
    }

    func refreshImages(instance: String) {
        guard !busy, !version.isEmpty, backend != .offline else { return }
        launch(instance: instance, action: .images)
    }

    func run(instance: String, script: String, readOnly: Bool) {
        guard ready, let image = selection else { return }
        launch(instance: instance, action: .run(image: image, script: script, readOnly: readOnly))
    }

    func runDemo() {
        guard backend == .offline, ready, !busy else { return }
        run(instance: "", script: LiveDemo.script, readOnly: true)
    }

    private func launch(instance: String, action: Action) {
        guard !busy, !terminating else { return }
        switch action {
        case .images: break
        default: clearOutput()
        }
        notice = nil
        var job: Job?
        if case let .run(image, script, readOnly) = action {
            showingDemo = script == LiveDemo.script
            job = Job(runtime: runtime(instance), image: image,
                      script: script, readOnly: readOnly)
        }
        let start = ProcessInfo.processInfo.systemUptime
        do {
            let client: Client
            switch backend {
            case .offline:
                guard let job else { return }
                let request = try OfflineGuest.request(image: job.image, script: job.script, readOnly: job.readOnly)
                client = try Client(executable: OfflineGuest.executable(), arguments: request.arguments, input: request.input)
            case .lima, .managed:
                guard let endpoint = target(instance), backend != .managed || managed?.ready == true
                else { throw ManagedError.unavailable }
                client = try endpoint.client(action)
            }
            current = client
            activeJob = job
            started = Date()
            timer = Task { [weak self] in
                do { try await Task.sleep(nanoseconds: 80_000_000_000) } catch { return }
                guard let self, self.current === client else { return }
                self.cancel(.timedOut)
            }
            Task { [weak self, job] in
                // Keep one pending update even if a large burst arrives while
                // the window is busy. Late callbacks cannot affect another job.
                let (updates, sink) = AsyncStream<String>.makeStream(bufferingPolicy: .bufferingNewest(1))
                let display = Task { @MainActor [weak self] in
                    for await text in updates {
                        guard let self, self.current === client else { break }
                        self.output = text
                    }
                }
                let result = await Task.detached {
                    guard job != nil else { return try client.collect() }
                    return try client.collect { text in sink.yield(text) }
                }.result
                sink.finish()
                await display.value
                guard let self, self.current === client else { return }
                self.current = nil
                self.activeJob = nil
                self.timer?.cancel()
                self.timer = nil
                self.started = nil
                let duration = ProcessInfo.processInfo.systemUptime - start
                if let stopped = self.stopping {
                    self.stopping = nil
                    let info = self.backend == .offline ? "The disposable guest has stopped." :
                        "The client disconnected. A job in the VM may continue until its timeout."
                    let prior = (try? result.get().text) ?? self.output
                    self.finish(job, outcome: stopped, seconds: duration,
                                text: prior.isEmpty ? info : prior + "\n" + info)
                    return
                }
                do {
                    let result = try result.get()
                    if let job {
                        self.finish(job, outcome: .exited(result.code), seconds: duration, text: result.text)
                    } else if result.code != 0 {
                        self.notice = self.backend == .managed ? "Could not read Bolt Linux state. Open Runtime to retry." :
                            "Check that \(instance) is running and Bolt is installed."
                        self.finish(nil, outcome: .exited(result.code), seconds: duration, text: result.text)
                    } else if case .version = action {
                        self.version = result.text.trimmingCharacters(in: .whitespacesAndNewlines)
                        self.launch(instance: instance, action: .images)
                    } else {
                        self.setImages(result.text)
                    }
                } catch {
                    self.finish(job, outcome: .failed, seconds: duration, text: error.localizedDescription)
                }
            }
        } catch {
            finish(job, outcome: .failed, seconds: ProcessInfo.processInfo.systemUptime - start,
                   text: error.localizedDescription)
        }
    }

    func setImages(_ text: String, preferred: String? = nil) {
        let previous = preferred ?? selection
        let names = Lima.imageNames(in: text)
        var digests = [String: String]()
        for line in text.split(whereSeparator: \.isNewline) {
            let fields = line.split(whereSeparator: \.isWhitespace)
            if fields.count == 2, fields[1].hasPrefix("sha256:") {
                digests[String(fields[0])] = String(fields[1])
            }
        }
        let next = previous.flatMap { names.contains($0) ? $0 : nil } ??
            (names.contains(OfflineGuest.image) ? OfflineGuest.image : names.first)
        if let selection, next != selection || imageDigests[selection] != digests[selection] {
            clearOutput()
        }
        tags = names
        imageDigests = digests
        selection = next
        if names.isEmpty {
            notice = backend == .managed ? "Open Images to import a Linux filesystem." :
                "Import an image in the Lima VM, then refresh the list."
        } else {
            notice = nil
        }
    }

    private func finish(_ job: Job?, outcome: Outcome, seconds: Double, text: String) {
        self.outcome = outcome
        elapsed = seconds
        output = text
        if rememberRuns, let job {
            history.append(RunRecord(job: job, outcome: outcome, seconds: seconds, output: text))
        }
    }
}
