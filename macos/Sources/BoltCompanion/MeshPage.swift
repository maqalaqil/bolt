import SwiftUI
import BoltBridge

struct MeshActivity: View {
    @ObservedObject var session: MeshSession
    var body: some View {
        if !session.working.isEmpty {
            ProgressView().controlSize(.small)
            Text(session.working).foregroundColor(.muted).lineLimit(1)
            Button("Cancel") { session.cancel() }
        } else {
            if session.serving {
                Label(session.listener, systemImage: "antenna.radiowaves.left.and.right")
                    .foregroundColor(.healthy).lineLimit(1)
                Button("Stop sharing") { session.stop() }
            }
            Tool("arrow.clockwise", "Refresh devices and models") { session.refresh() }
        }
    }
}

struct MeshPage: View {
    private enum Tab: String, CaseIterable {
        case work = "Run", devices = "Devices", share = "Share this Mac", models = "Models"
    }
    @ObservedObject var session: MeshSession
    @State private var tab = Tab.work
    @State private var mode = MeshPlan.Mode.local
    @State private var targets: [MeshPeer] = []
    @State private var model = "stories"
    @State private var prompt = "Once upon a time"
    @State private var tokens = 32
    @State private var memory = 512
    @State private var gpu = false
    @State private var template = ""
    @State private var replicas = 1
    @State private var name = ""
    @State private var address = ""
    @State private var pin = ""
    @State private var editing: MeshPeer?
    @State private var listen = "127.0.0.1:9443"
    @State private var workerGPU = false
    @State private var workerModel = "stories"
    @State private var workerMemory = 512
    @State private var slots = 1
    @State private var source = ""
    @State private var digest = ""

    var body: some View {
        VStack(spacing: 14) {
            Picker("Mesh", selection: $tab) {
                ForEach(Tab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }.pickerStyle(.segmented).labelsHidden().controlSize(.large)
            if !session.message.isEmpty {
                HStack {
                    Text(verbatim: session.message).font(.callout).textSelection(.enabled).lineLimit(4)
                    Spacer()
                    Tool("xmark", "Dismiss message") { session.message = "" }
                }.padding(.horizontal, 12).padding(.vertical, 4).panel()
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    switch tab {
                    case .work: work
                    case .devices: devices
                    case .share: sharing
                    case .models: models
                    }
                }.padding(.trailing, 4)
            }
        }
        .onAppear { if session.fingerprint.isEmpty { session.refresh() } }
        .onChange(of: session.peers) { peers in
            // Do not quietly drop one stage and send a prompt down a different route.
            if !targets.allSatisfy({ peers.contains($0) }) { targets.removeAll() }
            if !peers.contains(where: { $0.id == source }) { source = "" }
        }
        .onChange(of: session.models) { models in
            if !models.contains(model) { model = "stories" }
            if !models.contains(workerModel) { workerModel = "stories" }
        }
        .sheet(item: $editing) { peer in MeshPermissions(peer: peer, session: session) }
    }

    private func card<Content: View>(_ title: String, _ icon: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 13) {
            Label(title, systemImage: icon).font(.headline)
            content()
        }.padding(18).frame(maxWidth: .infinity, alignment: .leading).panel()
    }

    private func note(_ text: String) -> some View {
        Text(verbatim: text).font(.callout).foregroundColor(.muted).fixedSize(horizontal: false, vertical: true)
    }

    private func modelPicker(_ title: String, _ value: Binding<String>) -> some View {
        Picker(title, selection: value) {
            ForEach(session.models, id: \.self) { id in
                Text(id == "stories" ? "Stories · 260K" : String(id.prefix(16)) + "…").tag(id)
            }
        }.help(value.wrappedValue)
    }

    private var work: some View {
        Group {
            card("Workload", "cpu") {
                Picker("Mode", selection: $mode) {
                    ForEach(MeshPlan.Mode.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }.pickerStyle(.segmented).labelsHidden().onChange(of: mode) { _ in targets = [] }
                if mode != .local { route }
                if mode == .jobs {
                    HStack {
                        TextField("Approved template name", text: $template).textFieldStyle(.roundedBorder)
                        Stepper("\(replicas) replicas", value: $replicas, in: 1...256).fixedSize()
                    }
                    note("Only a Linux worker’s approved templates can run. Check the result before retrying a disconnected job.")
                } else {
                    HStack {
                        modelPicker("Model", $model)
                        Stepper("\(tokens) tokens", value: $tokens, in: 1...512, step: 1).fixedSize()
                        Toggle("Require GPU", isOn: $gpu)
                    }
                    if mode != .route { memoryPicker($memory) }
                    if gpu { note("Every stage must have GPU acceleration enabled. A missing GPU stops the request.") }
                    if model == "stories" { note("Stories is a small text completion demo. Try a story opening.") }
                    TextEditor(text: $prompt).font(.body).scrollContentBackground(.hidden)
                        .padding(8).frame(minHeight: 80, idealHeight: 96).panel(.base).accessibilityLabel("Prompt")
                }
                HStack {
                    if mode == .local { Label("Stays on this Mac", systemImage: "lock").foregroundColor(.muted) }
                    Spacer()
                    Button(mode == .jobs ? "Run jobs…" : "Generate", action: submit)
                        .buttonStyle(ActionStyle())
                        .disabled(mode != .local && targets.isEmpty || mode == .jobs && template.isEmpty || mode != .jobs && prompt.isEmpty)
                }
            }.disabled(!session.working.isEmpty)
            if !session.output.isEmpty {
                card("Result · " + session.source, "text.alignleft") {
                    Text(verbatim: session.output).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    HStack {
                        CopyTool(text: session.output, labeled: true)
                        Spacer()
                        Button("Clear") { session.output = ""; session.source = "" }
                    }
                }
            }
        }
    }

    @ViewBuilder private var route: some View {
        if session.peers.isEmpty {
            Button("Pair a device…") { tab = .devices }
        } else {
            HStack {
                Menu("Add worker") {
                    ForEach(session.peers.filter { !targets.contains($0) }) { peer in
                        Button(peer.name + " · " + String(peer.id.prefix(12))) { targets.append(peer) }
                    }
                }.fixedSize().disabled(targets.count >= min(mode == .split ? 7 : 32, session.peers.count))
                Text((mode == .split ? ["This Mac"] : []) .joined() +
                     (mode == .split && !targets.isEmpty ? " → " : "") +
                     targets.map(\.name).joined(separator: mode == .split ? " → " : ", "))
                    .font(.callout).lineLimit(3)
                Spacer()
                if !targets.isEmpty { Button("Clear") { targets = [] } }
            }
            if mode == .split {
                note("Add devices in layer order. Every stage needs the same model. Intermediate data may reveal your prompt.")
            } else if mode == .route {
                note("Any selected worker can receive the full prompt. A failed request may restart on another selection.")
            }
        }
    }

    private func submit() {
        do {
            let plan = try MeshPlan(mode: mode, peers: targets, model: model, prompt: prompt, tokens: tokens,
                                    gpu: gpu, template: template, replicas: replicas, memory: memory)
            if mode == .jobs, !review("Run \(replicas) × \(template)?",
                                      "Selected workers\n" + targets.map(\.name).joined(separator: ", "), "Run jobs") { return }
            session.run(plan)
        } catch { session.message = error.localizedDescription }
    }

    private var devices: some View {
        Group {
            card("This Mac’s fingerprint", "lock.shield") {
                HStack { fingerprint(session.fingerprint); CopyTool(text: session.fingerprint) }
                note("Compare the full fingerprint on both devices using a trusted, independent channel. Pairing alone grants no incoming access.")
            }
            ForEach(session.peers) { peer in
                card(peer.name + " · " + peer.address, "desktopcomputer") {
                    fingerprint(peer.id)
                    note(peer.grants?.isEmpty == false ? "Incoming permissions · " + (peer.grants ?? []).joined(separator: ", ") : "No incoming permissions")
                    if let report = session.reports[peer.id] { Text(verbatim: report).font(.callout) }
                    HStack {
                        Button("Check status") { session.probe(peer) }
                        Button("Permissions…") { editing = peer }
                        Spacer()
                        Button("Revoke…", role: .destructive) {
                            if review("Remove \(peer.name) from this Mac?", peer.id + "\n\nAlready delivered data stays on the other device.", "Revoke") {
                                session.update(["revoke", "--pin", peer.id, peer.name], success: "Removed \(peer.name).")
                            }
                        }
                    }.disabled(!session.working.isEmpty)
                }
            }
            card("Pair a device", "plus.circle") {
                HStack {
                    TextField("Name", text: $name).frame(width: 160)
                    TextField("Address and port, e.g. 192.168.1.20:9443", text: $address)
                }
                TextField("Full device fingerprint", text: $pin)
                Button("Review pairing…") {
                    let value = pin.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
                    guard MeshPlan.label(name), name != "local", MeshPlan.digest(value) else {
                        session.message = "Use a short device name and a 64-character hexadecimal fingerprint."
                        return
                    }
                    if review("Trust \(name) at \(address)?", "Verify this entire fingerprint on the device before pairing.\n\n" + value, "Verified, pair") {
                        session.update(["pair", name, address, value], success: "Device paired. Incoming access is off.")
                        name = ""; address = ""; pin = ""
                    }
                }.disabled(name.isEmpty || address.isEmpty || pin.isEmpty || !session.working.isEmpty)
            }.textFieldStyle(.roundedBorder)
        }
    }

    private func fingerprint(_ value: String) -> some View {
        Text(verbatim: value).font(.system(.callout, design: .monospaced)).textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
    }

    private func memoryPicker(_ value: Binding<Int>) -> some View {
        Picker("Memory budget", selection: value) {
            ForEach([128, 256, 512, 1024, 2048, 4096, 8192], id: \.self) { Text("\($0) MiB").tag($0) }
        }.fixedSize()
    }

    private var sharing: some View {
        Group {
            card(session.serving ? "Worker · " + session.listener : "Sharing is off", "antenna.radiowaves.left.and.right") {
                note("Only paired devices with incoming permissions can use this worker. Closing the window keeps it running. Stop sharing or quit Bolt to disconnect.")
                Group {
                    TextField("Private IP and port", text: $listen).textFieldStyle(.roundedBorder)
                    note("127.0.0.1 works on this Mac only. For a trusted network, enter this Mac’s private IP and port.")
                    HStack { modelPicker("Share model", $workerModel); Toggle("Share GPU", isOn: $workerGPU) }
                    HStack {
                        memoryPicker($workerMemory)
                        Spacer()
                        Stepper("\(slots) CPU slots", value: $slots, in: 1...max(1, ProcessInfo.processInfo.activeProcessorCount))
                    }
                }.disabled(session.serving)
                if session.serving {
                    Button("Stop sharing") { session.stop() }.buttonStyle(ActionStyle(destructive: true))
                } else {
                    Button("Review sharing…") {
                        let info = "\(listen)\n\(workerModel)\n\(slots) CPU slots · \(workerMemory) MiB · GPU " + (workerGPU ? "on" : "off")
                        guard review("Start a Mesh worker?", info + "\n\nDevices with cache permission can retain a copy of this model.", "Start sharing") else { return }
                        session.start(["serve", "--parent-stdin", "--listen", listen, "--share", workerModel,
                                       "--memory", String(workerMemory), "--cpus", String(slots)] + (workerGPU ? ["--gpu"] : []))
                    }.buttonStyle(ActionStyle()).disabled(listen.isEmpty || !session.working.isEmpty)
                }
            }
            card("GPU acceleration", "memorychip") {
                note("Sharing enables model projections on this Mac’s GPU. Peers cannot run their own GPU programs.")
                HStack {
                    Button("Check GPU") { session.checkGPU() }.disabled(!session.working.isEmpty)
                    Text(verbatim: session.gpu).font(.callout)
                }
            }
        }
    }

    private var models: some View {
        Group {
            card("Local models", "internaldrive") {
                note("Stories is bundled. Import a trusted FP32 llama2.c v0 checkpoint and matching binary tokenizer.")
                ForEach(session.models, id: \.self) { id in
                    HStack { fingerprint(id); CopyTool(text: id) }
                }
                Button("Import model…") {
                    guard let checkpoint = file("Choose checkpoint"), let tokenizer = file("Choose tokenizer") else { return }
                    session.update(["import", checkpoint, tokenizer], success: "Model imported.")
                }
            }
            card("Copy from a paired worker", "arrow.down.circle") {
                Picker("Worker", selection: $source) {
                    Text("Choose a device").tag("")
                    ForEach(session.peers) { Text($0.name).tag($0.id) }
                }
                TextField("Verified 64-character model ID", text: $digest).textFieldStyle(.roundedBorder)
                note("Verify the model ID independently. Downloading needs cache permission and may use up to 4 GiB for the checkpoint.")
                Button("Download model…") {
                    guard let peer = session.peers.first(where: { $0.id == source }),
                          review("Copy model from \(peer.name)?", digest, "Download") else { return }
                    session.update(["pull", "--pins", peer.id, peer.name, digest], success: "Model cached and verified.")
                }.disabled(source.isEmpty || !MeshPlan.digest(digest))
            }
        }.disabled(!session.working.isEmpty)
    }

    private func file(_ title: String) -> String? {
        let dialog = NSOpenPanel()
        dialog.message = title
        dialog.allowsMultipleSelection = false
        return dialog.runModal() == .OK ? dialog.url?.path : nil
    }
}

@MainActor private func review(_ title: String, _ note: String, _ action: String) -> Bool {
    let alert = NSAlert()
    alert.messageText = title
    alert.informativeText = note
    alert.addButton(withTitle: "Cancel")
    alert.addButton(withTitle: action)
    return alert.runModal() == .alertSecondButtonReturn
}

private struct MeshPermissions: View {
    let peer: MeshPeer
    @ObservedObject var session: MeshSession
    @Environment(\.dismiss) var dismiss
    @State private var grants: Set<String> = []
    private let options = [
        ("status", "Inspect capacity and shared model IDs"),
        ("infer", "Run inference with shared models"),
        ("shard", "Compute model layers for split requests"),
        ("cache", "Download and keep shared model files")
    ]

    var body: some View {
        VStack(alignment: .leading, spacing: 15) {
            Text("Incoming access for \(peer.name)").font(.title2.bold())
            Text(verbatim: peer.id).font(.system(.callout, design: .monospaced)).textSelection(.enabled)
            Text("Changes replace all incoming permissions for this device and affect a running worker immediately. This Mac cannot host container jobs.")
                .foregroundColor(.muted).fixedSize(horizontal: false, vertical: true)
            ForEach(options, id: \.0) { key, label in
                Toggle(label, isOn: Binding(get: { grants.contains(key) }, set: { on in
                    if on { grants.insert(key) } else { grants.remove(key) }
                }))
            }
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Review changes…") {
                    let selected = grants.sorted().joined(separator: ",")
                    let detail = selected.isEmpty ? "No incoming access" : selected
                    guard review("Replace permissions for \(peer.name)?", peer.id + "\n\n" + detail, "Apply") else { return }
                    let command = ["grant", peer.name, peer.address, peer.id] + (selected.isEmpty ? [] : [selected])
                    session.update(command, success: "Updated access for \(peer.name).")
                    dismiss()
                }.disabled(!session.working.isEmpty)
            }
        }.padding(24).frame(width: 485)
            .onAppear { grants = Set(peer.grants ?? []).intersection(options.map(\.0)) }
    }
}
