import BoltBridge
import SwiftUI

struct MeshReport: Decodable {
    let name: String
    let online: Bool
    let os: String
    let arch: String
    let free_cpus: Int
    let free_memory_mib: Int
    let gpu: String?
    let status_ms: Int
    let models: [String]?

    var detail: String {
        guard online else { return "Unavailable or status denied" }
        let accelerator = gpu.flatMap { $0.isEmpty ? nil : $0 } ?? "CPU"
        return "\(os) · \(arch) · \(free_cpus) slots · \(free_memory_mib) MiB · \(accelerator) · \(status_ms) ms"
    }
}

struct MeshHint: Decodable, Identifiable {
    let address: String
    let fingerprint: String
    let code: String
    var id: String { code }
}

private struct MeshCatalog: Decodable { let stories: String; let ids: [String] }
private struct MeshOutput: Decodable { let worker: String; let text: String }
private struct MeshGPU: Decodable { let available: Bool; let name: String; let error: String? }
private struct MeshFailure: LocalizedError {
    let errorDescription: String?
    init(_ text: String) { errorDescription = text }
}

/// Owns Mesh independently of guest selection. It never starts a listener on launch.
@MainActor
final class MeshSession: ObservableObject {
    @Published var fingerprint = ""
    @Published var peers: [MeshPeer] = []
    @Published var lanAddresses: [MeshHint] = []
    @Published var nearby: [MeshHint] = []
    @Published var reports: [String: String] = [:]
    @Published var models = ["stories"]
    private var storiesID = ""
    @Published var gpu = ""
    @Published var output = ""
    @Published var source = ""
    @Published var message = ""
    @Published var working = ""
    @Published var listener = ""
    @Published var serving = false

    @Published private(set) var apiRoute = ""
    @Published private(set) var apiReady = false
    private var apiKey = ""
    private var apiProcess: Process?
    private var apiInput: Pipe?

    private var process: Process?
    private var worker: Process?
    private var workerInput: Pipe?
    private var cancelled = false
    private var stopping = false
    private var quitting = false

    private func helper(_ args: [String]) -> Process {
        let process = Process()
        process.executableURL = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/bolt-mesh")
        process.arguments = args
        return process
    }

    private func execute(_ args: [String], input: Data = Data()) async throws -> Data {
        guard !quitting, !cancelled else { throw CancellationError() }
        let task = helper(args), stdout = Pipe(), stdin = Pipe()
        task.standardInput = stdin
        task.standardOutput = stdout
        task.standardError = stdout
        do { try task.run() }
        catch { throw MeshFailure("Mesh is missing or blocked. Reinstall the complete Bolt app.") }
        process = task
        defer { process = nil }
        let data = await Task.detached {
            try? stdin.fileHandleForWriting.write(contentsOf: input)
            try? stdin.fileHandleForWriting.close()
            // Keep draining even when the UI's output limit is reached.
            var result = Data()
            while true {
                let bytes = stdout.fileHandleForReading.availableData
                if bytes.isEmpty { break }
                result.append(bytes.prefix(max(0, (2 << 20) - result.count)))
            }
            task.waitUntilExit()
            return result
        }.value
        guard !cancelled, !quitting else { throw CancellationError() }
        guard task.terminationStatus == 0 else {
            let note = String(decoding: data.prefix(1000), as: UTF8.self)
            throw MeshFailure(note.isEmpty ? "The Mesh operation failed." : note)
        }
        guard data.count < 2 << 20 else { throw MeshFailure("Output exceeded 2 MiB. Check the worker before retrying.") }
        return data
    }

    private func perform(_ label: String, _ action: @escaping @MainActor () async throws -> Void) {
        guard working.isEmpty, !quitting else { return }
        cancelled = false
        working = label
        message = ""
        Task {
            defer { working = "" }
            do { try await action() }
            catch is CancellationError { message = "Cancelled. Check the worker before repeating a job." }
            catch { message = error.localizedDescription }
        }
    }

    private func load() async throws {
        let pin = String(decoding: try await execute(["init"]), as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        guard MeshPlan.digest(pin) else { throw MeshFailure("Could not read this device’s identity.") }
        fingerprint = pin
        let decoder = JSONDecoder()
        peers = try decoder.decode([MeshPeer].self, from: await execute(["peers"]))
        reports = [:]
        let catalog = try decoder.decode(MeshCatalog.self, from: await execute(["models"]))
        storiesID = catalog.stories
        models = ["stories"] + catalog.ids.filter { $0 != catalog.stories }
    }

    func refresh() { perform("Reading devices") { try await self.load() } }

    func update(_ args: [String], success: String) {
        perform("Updating Mesh") {
            _ = try await self.execute(args)
            try await self.load()
            self.message = success
        }
    }

    func listAddresses(port: String) {
        perform("Looking up local addresses") {
            self.nearby = []
            self.lanAddresses = []
            let args = ["pair-code", "--port", port]
            self.lanAddresses = try JSONDecoder().decode([MeshHint].self, from: await self.execute(args))
            if self.lanAddresses.isEmpty { self.message = "No private IPv4 address found. You can still enter a device manually." }
        }
    }

    func discover(_ hint: MeshHint) {
        perform("Looking for nearby devices for 15 seconds") {
            self.nearby = []
            let parts = hint.address.components(separatedBy: ":")
            guard parts.count == 2 else { throw MeshFailure("Refresh LAN addresses.") }
            let args = ["nearby", "--ip", parts[0], "--port", parts[1]]
            self.nearby = try JSONDecoder().decode([MeshHint].self, from: await self.execute(args))
            if self.nearby.isEmpty { self.message = "No devices found. Search on both devices at once or exchange pairing codes." }
        }
    }

    func readPairingCode(_ code: String, then use: @escaping (MeshHint) -> Void) {
        guard code.hasPrefix("BM1/"), code.utf8.count <= 96, !code.utf8.contains(0) else {
            message = "Copy a Bolt pairing code from the other device."
            return
        }
        perform("Reading pairing code") {
            let hint = try JSONDecoder().decode(MeshHint.self, from: await self.execute(["pair-code", "--read", code]))
            use(hint)
        }
    }

    func probe(_ peer: MeshPeer) {
        perform("Checking \(peer.name)") {
            let args = ["status"] + (try MeshPlan.targets([peer]))
            let reports = try JSONDecoder().decode([MeshReport].self, from: await self.execute(args))
            self.reports[peer.id] = reports.first?.detail ?? "No status available."
        }
    }

    func capacity(_ peers: [MeshPeer], model: String, memory: Int, gpu: Bool) {
        perform("Checking the selected workers") {
            let args = ["status"] + (try MeshPlan.targets(peers))
            let results = try JSONDecoder().decode([MeshReport].self, from: await self.execute(args))
            let id = model == "stories" ? self.storiesID : model
            var issues: [String] = []
            var total = memory
            for worker in results {
                let name = worker.name
                if !worker.online { issues.append("\(name) unavailable or status denied") }
                else if worker.models?.contains(id) != true { issues.append("\(name) is missing this model") }
                else if worker.free_cpus < 1 { issues.append("\(name) is busy") }
                else if gpu && (worker.gpu ?? "").isEmpty { issues.append("\(name) needs GPU sharing") }
                else { total += worker.free_memory_mib }
            }
            self.message = issues.isEmpty
                ? "\(total) MiB across \(results.count + 1) devices including this Mac’s budget. Each layer range must fit its device. Capacity is checked again at generation."
                : issues.joined(separator: " · ")
        }
    }

    func checkGPU() {
        perform("Checking this Mac") {
            let info = try JSONDecoder().decode(MeshGPU.self, from: await self.execute(["gpu"]))
            self.gpu = info.available ? info.name : (info.error ?? "No supported GPU")
        }
    }

    func run(_ plan: MeshPlan) {
        perform(plan.arguments.first == "run" ? "Running jobs" : "Generating") {
            self.output = ""
            self.source = ""
            let result = try await self.execute(plan.arguments, input: plan.input)
            if plan.arguments.first == "run" {
                self.source = "Container results"
                self.output = String(decoding: result, as: UTF8.self)
            } else {
                let response = try JSONDecoder().decode(MeshOutput.self, from: result)
                self.source = response.worker
                self.output = response.text.isEmpty ? "End of sequence" : response.text
            }
        }
    }

    func cancel() {
        cancelled = true
        if let process, process.isRunning { process.terminate() }
    }

    func start(_ args: [String]) {
        guard worker == nil, !quitting else { return }
        let task = helper(args), input = Pipe(), output = Pipe()
        task.standardInput = input
        task.standardOutput = FileHandle.nullDevice
        task.standardError = output
        do { try task.run() }
        catch { message = "Could not launch the bundled Mesh worker."; return }
        worker = task
        workerInput = input
        serving = true
        stopping = false
        message = ""
        listener = "Starting…"
        Task.detached { [weak self] in
            var first = Data()
            var announced = false
            while true {
                let bytes = output.fileHandleForReading.availableData
                if bytes.isEmpty { break }
                if announced { continue }
                first.append(bytes.prefix(max(0, 1024 - first.count)))
                if let end = first.firstIndex(of: 10) {
                    first = first.prefix(upTo: end)
                    announced = true
                    let line = String(decoding: first, as: UTF8.self)
                    if line.hasPrefix("Mesh worker "), let address = line.split(separator: " ").dropFirst(2).first {
                        await self?.ready(task, address: String(address))
                    }
                }
            }
            task.waitUntilExit()
            await self?.finished(task, line: String(decoding: first, as: UTF8.self))
        }
    }

    private func ready(_ task: Process, address: String) {
        if worker === task, !stopping { listener = address }
    }

    private func finished(_ task: Process, line: String) {
        guard worker === task else { return }
        if !stopping {
            message = line.isEmpty || line.hasPrefix("Mesh worker ") ? "The Mesh worker stopped unexpectedly." : line
        }
        worker = nil
        workerInput = nil
        listener = ""
        serving = false
    }

    func stop() {
        guard worker != nil else { return }
        stopping = true
        listener = "Stopping…"
        try? workerInput?.fileHandleForWriting.close()
        workerInput = nil
        if let worker, worker.isRunning { worker.terminate() }
    }

    func startAPI(_ args: [String], route: String) {
        guard apiProcess == nil, !quitting else { return }
        let task = helper(args), input = Pipe(), output = Pipe()
        task.standardInput = input
        task.standardOutput = output
        task.standardError = FileHandle.nullDevice
        do { try task.run() }
        catch { message = "Could not launch the bundled Mesh API."; return }
        apiProcess = task
        apiInput = input
        apiRoute = route
        message = ""
        Task.detached { [weak self] in
            let reader = output.fileHandleForReading
            let key = String(decoding: reader.readData(ofLength: 65), as: UTF8.self)
            await self?.receivedKey(task, key)
            task.waitUntilExit()
            await self?.apiFinished(task)
        }
    }

    private func receivedKey(_ task: Process, _ line: String) {
        guard apiProcess === task, apiInput != nil else { return }
        let key = String(line.dropLast())
        guard line.hasSuffix("\n"), MeshPlan.digest(key) else {
            message = "API unavailable. Check port 9401, GPU support and selected devices."
            stopAPI()
            return
        }
        apiKey = key
        apiReady = true
    }

    func copyAPIKey() {
        guard apiReady else { return }
        let board = NSPasteboard.general
        board.clearContents()
        board.setString(apiKey, forType: .string)
        board.setData(Data(), forType: NSPasteboard.PasteboardType("org.nspasteboard.ConcealedType"))
        let change = board.changeCount
        Task {
            try? await Task.sleep(nanoseconds: 60_000_000_000)
            if board.changeCount == change { board.clearContents() }
        }
    }

    private func apiFinished(_ task: Process) {
        guard apiProcess === task else { return }
        if apiInput != nil { message = "Mesh API stopped unexpectedly." }
        apiProcess = nil
        apiInput = nil
        apiReady = false
        apiKey = ""
        apiRoute = ""
    }

    func stopAPI() {
        apiReady = false
        apiKey = ""
        try? apiInput?.fileHandleForWriting.close()
        apiInput = nil
        if let apiProcess, apiProcess.isRunning { apiProcess.terminate() }
    }

    func shutdown() {
        stopAPI()
        quitting = true
        cancel()
        stop()
    }
}
