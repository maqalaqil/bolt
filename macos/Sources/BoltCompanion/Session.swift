import BoltBridge
import Foundation
import Combine

enum Backend: String {
    case offline = "Built-in", lima = "Lima"
}

@MainActor
final class Session: ObservableObject {
    @Published var backend: Backend {
        didSet {
            guard backend != oldValue else { return }
            UserDefaults.standard.set(backend.rawValue, forKey: "bolt.backend")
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
    private var current: Client?
    private var timer: Task<Void, Never>?

    init() {
        let saved = UserDefaults.standard.string(forKey: "bolt.backend").flatMap(Backend.init(rawValue:))
        // A previously selected Lima installation may have been removed.
        // Prefer a working bundled guest at startup, without overwriting the preference.
        let hasGuest = (try? OfflineGuest.executable()) != nil
        if hasGuest && (saved != .lima || (try? Lima.executable()) == nil) {
            backend = .offline
        } else {
            backend = saved ?? (Bundle.main.bundleURL.pathExtension == "app" ? .offline : .lima)
        }
        reset()
    }

    var busy: Bool { started != nil }
    var ready: Bool { selection != nil && !version.isEmpty && available }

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
        selection = nil
        available = false
        do {
            switch backend {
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

    func run(instance: String, script: String, readOnly: Bool) {
        guard ready, let image = selection else { return }
        launch(instance: instance, action: .run(image: image, script: script, readOnly: readOnly))
    }

    func runDemo() {
        guard backend == .offline, ready, !busy else { return }
        run(instance: "", script: LiveDemo.script, readOnly: true)
    }

    private func launch(instance: String, action: Action) {
        guard !busy else { return }
        clearOutput()
        notice = nil
        var job: Job?
        if case let .run(image, script, readOnly) = action {
            showingDemo = script == LiveDemo.script
            job = Job(instance: backend == .offline ? nil : instance, image: image,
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
            case .lima:
                client = try Client(executable: Lima.executable(), arguments: Lima(instance: instance).arguments(action))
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
                        "The Lima client disconnected. A remote job may continue until its timeout."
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
                        self.notice = "Check that \(instance) is running and Bolt is installed."
                        self.finish(nil, outcome: .exited(result.code), seconds: duration, text: result.text)
                    } else if case .version = action {
                        self.version = result.text.trimmingCharacters(in: .whitespacesAndNewlines)
                        self.launch(instance: instance, action: .images)
                    } else {
                        self.tags = Lima.imageNames(in: result.text)
                        self.selection = self.tags.first
                        if self.tags.isEmpty { self.notice = "Import an image in the VM, then refresh." }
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

    private func finish(_ job: Job?, outcome: Outcome, seconds: Double, text: String) {
        self.outcome = outcome
        elapsed = seconds
        output = text
        if rememberRuns, let job {
            history.append(RunRecord(job: job, outcome: outcome, seconds: seconds, output: text))
        }
    }
}
