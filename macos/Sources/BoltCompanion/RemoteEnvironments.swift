import SwiftUI

private let remoteHelper = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/bolt-mcp")

private struct RemoteAction: Codable, Identifiable {
    var id: String { op }
    let op: String
    let title: String
    var args: [String: String] = [:]
    var fields: [String] = []
    var confirm = true
}

private struct RemoteRow: Decodable {
    let title: String
    let detail: String
    let actions: [RemoteAction]
}

private struct RemoteReply: Decodable {
    var profiles: [String]?
    var session: String?
    var sections: [String]?
    var production: Bool?
    var context: String?
    var actions: [RemoteAction]?
    var rows: [RemoteRow]?
    var message: String?
    var error: String?
}

private struct RemoteRequest: Encodable {
    let profile: String
    let op: String
    let session: String?
    let args: [String: String]
    let confirmed: Bool

    func send() -> RemoteReply {
        let task = Process(), input = Pipe(), output = Pipe()
        task.executableURL = remoteHelper
        task.arguments = ["--remote-client"]
        task.standardInput = input
        task.standardOutput = output
        task.standardError = FileHandle.nullDevice
        do {
            let data = try JSONEncoder().encode(self)
            try task.run()
            try input.fileHandleForWriting.write(contentsOf: data)
            try input.fileHandleForWriting.close()
            let result = output.fileHandleForReading.readDataToEndOfFile()
            task.waitUntilExit()
            return try JSONDecoder().decode(RemoteReply.self, from: result)
        } catch {
            if task.isRunning { task.terminate() }
            return RemoteReply(error: "Check the bundled Bolt helper. Reconnect to verify remote state before retrying.")
        }
    }
}

struct RemoteEnvironments: View {
    @Environment(\.dismiss) private var dismiss
    @State private var profiles: [String] = []
    @State private var profile = ""
    @State private var panel = RemoteReply()
    @State private var section = "containers"
    @State private var selection: Int?
    @State private var busy = false
    @State private var status = ""
    @State private var detail: String?
    @State private var review: RemoteAction?
    @State private var terminal: RemoteAction?
    @State private var follow: RemoteAction?
    @State private var generation = UUID()
    @State private var showGuide = false

    private var selected: RemoteRow? {
        guard let i = selection, let rows = panel.rows, rows.indices.contains(i) else { return nil }
        return rows[i]
    }

    private var context: String {
        (panel.production == true ? "PRODUCTION  ·  " : "") + (panel.context ?? profile)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Label("Environments", systemImage: "server.rack").font(.title2.bold())
                Spacer()
                if busy { ProgressView().controlSize(.small) }
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            Group {
                HStack {
                    Picker("SSH profile", selection: Binding(get: { profile }, set: { reset(); profile = $0 })) {
                        if profiles.isEmpty { Text("No saved profiles").tag("") }
                        ForEach(profiles, id: \.self) { Text(verbatim: $0).tag($0) }
                    }
                    Button("Add…") {
                        follow = nil
                        review = RemoteAction(op: "save", title: "Save profile", args: ["port": "22", "key": "id_ed25519"],
                            fields: ["name", "environment", "host", "port", "user", "key"])
                    }
                    Button("Forget…") {
                        follow = nil
                        review = RemoteAction(op: "forget", title: "Forget profile")
                    }.disabled(profile.isEmpty)
                    Button(panel.session == nil ? "Connect" : "Reconnect") {
                        reset()
                        send("containers")
                    }.buttonStyle(.borderedProminent).disabled(profile.isEmpty)
                }
                if panel.session != nil { workspace }
                else {
                    Spacer()
                    VStack(spacing: 12) {
                        Image(systemName: "lock.shield").font(.system(size: 36)).foregroundStyle(.secondary)
                        Text("Connect to a Linux environment").font(.title3.bold())
                        Text("Add a profile with a verified SSH key. Your local runtime stays separate.")
                            .foregroundStyle(.secondary)
                        Button("Remote setup and permissions") { showGuide = true }.buttonStyle(.link)
                    }.frame(maxWidth: .infinity)
                    Spacer()
                }
            }.disabled(busy)
            Divider()
            HStack {
                Text(verbatim: status).foregroundStyle(.secondary).lineLimit(3).textSelection(.enabled)
                Spacer()
                if follow != nil { Button("Stop live logs") { follow = nil } }
            }.frame(minHeight: 24)
        }
        .padding(24).frame(minWidth: 830, idealWidth: 960, maxWidth: 1100, minHeight: 520, idealHeight: 620, maxHeight: 750)
        .onAppear { send("profiles") }
        .onDisappear { generation = UUID(); follow = nil }
        .sheet(isPresented: $showGuide) {
            VStack(alignment: .leading, spacing: 15) {
                HStack {
                    Text("Remote setup and permissions").font(.title2.bold())
                    Spacer()
                    Button("Done") { showGuide = false }.keyboardShortcut(.cancelAction)
                }
                ScrollView {
                    let guide = Bundle.main.url(forResource: "remote", withExtension: "md")
                        .flatMap { try? String(contentsOf: $0, encoding: .utf8) }
                    Text(verbatim: guide ?? "Reinstall the complete Bolt app to read the bundled guide.")
                        .font(.system(.body, design: .monospaced)).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }.padding(20).frame(width: 750, height: 480)
        }
        .sheet(item: $review) { action in
            RemoteReview(action: action, context: context, item: selected, production: panel.production == true) { a in
                review = nil
                if a.op == "terminal" { terminal = a }
                else { send(a.op, args: a.args, confirmed: true) }
            }
        }
        .sheet(item: $terminal) { action in
            RemoteTerminal(context: context + "  ·  " + (selected?.title ?? ""),
                arguments: [profile, panel.session ?? "", action.args["id"] ?? ""])
        }
        .task(id: follow?.args["id"]) {
            while !Task.isCancelled, follow != nil {
                do { try await Task.sleep(for: .seconds(5)) } catch { return }
                if !busy, let a = follow { send(a.op, args: a.args) }
            }
        }
    }

    @ViewBuilder private var workspace: some View {
        HStack {
            Text(verbatim: context).font(.headline).foregroundColor(panel.production == true ? .orange : .primary)
            Spacer()
            if panel.production == true { Text("Changes require approval").font(.callout) }
        }
        HStack {
            Picker("Section", selection: Binding(get: { section }, set: { refresh($0) })) {
                ForEach(panel.sections ?? [], id: \.self) { Text($0.capitalized).tag($0) }
            }.labelsHidden().pickerStyle(.segmented)
            Button { refresh(section) } label: { Label("Refresh", systemImage: "arrow.clockwise") }
            ForEach(panel.actions ?? []) { action in actionButton(action) }
        }
        HSplitView {
            List(selection: Binding(get: { selection }, set: { selection = $0; follow = nil; detail = nil })) {
                ForEach(Array((panel.rows ?? []).enumerated()), id: \.offset) { i, item in
                    VStack(alignment: .leading, spacing: 4) {
                        Text(verbatim: item.title).fontWeight(.medium).lineLimit(2)
                        if section == "containers" {
                            Text(verbatim: item.detail.components(separatedBy: "  ·  ").prefix(3).joined(separator: " · "))
                                .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                        }
                    }.padding(.vertical, 5).tag(i)
                }
            }.frame(minWidth: 210, idealWidth: 260, maxWidth: 330)
            VStack(alignment: .leading, spacing: 14) {
                if let row = selected {
                    Text(verbatim: row.title).font(.title3.bold()).textSelection(.enabled)
                    ScrollView {
                        Text(verbatim: detail ?? row.detail).font(.system(.callout, design: .monospaced))
                            .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                    }.frame(maxHeight: .infinity)
                    HStack { ForEach(row.actions) { action in actionButton(action) } }
                } else {
                    Text(busy ? "Loading…" : "No items in this environment.").foregroundStyle(.secondary)
                }
            }.padding(16).frame(minWidth: 430, maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }.background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 10))
    }

    private func actionButton(_ action: RemoteAction) -> some View {
        Button(action.title) {
            follow = nil
            if action.confirm { review = action }
            else {
                if ["logs", "serviceLogs"].contains(action.op) { follow = action }
                send(action.op, args: action.args)
            }
        }
    }

    private func reset() {
        panel = RemoteReply()
        status = ""
        section = "containers"
        selection = nil
        follow = nil
        detail = nil
    }

    private func refresh(_ next: String, notice: String = "") {
        selection = nil
        detail = nil
        follow = nil
        section = next
        send(next, notice: notice)
    }

    private func send(_ op: String, args: [String: String] = [:], confirmed: Bool = false, notice: String = "") {
        guard !busy else { return }
        let token = generation
        let request = RemoteRequest(profile: profile, op: op, session: panel.session, args: args, confirmed: confirmed)
        busy = true
        Task {
            let reply = await Task.detached { request.send() }.value
            guard generation == token else { return }
            busy = false
            if let error = reply.error {
                reset()
                status = error
            } else if let names = reply.profiles {
                reset()
                profiles = names
                let desired = args["name"] ?? profile
                profile = names.contains(desired) ? desired : names.first ?? ""
            } else if let message = reply.message {
                if confirmed { refresh(section, notice: message) }
                else {
                    detail = message.isEmpty ? "No output yet." : message
                    status = follow == nil ? "Snapshot" : "Live logs · Refreshing every 5 seconds"
                }
            } else {
                panel = reply
                selection = reply.rows?.isEmpty == false ? 0 : nil
                status = notice.isEmpty ? "\(reply.rows?.count ?? 0) items" : notice
            }
        }
    }
}

private struct RemoteReview: View {
    @Environment(\.dismiss) private var dismiss
    @State var action: RemoteAction
    let context: String
    let item: RemoteRow?
    let production: Bool
    let accept: (RemoteAction) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(action.title).font(.title2.bold())
            if action.op == "save" {
                Text("Use the environment ID from your administrator. Verify the host in ~/.ssh/known_hosts first. Enter only the key filename.")
            } else if action.op == "forget" {
                Text("Remove this local profile? The SSH key stays on disk.")
                Text(verbatim: context)
            } else {
                Text(verbatim: context).fontWeight(.semibold)
                if action.op == "approve" { Text("Approval executes this request immediately.").foregroundColor(.orange) }
                else if production && action.op != "reject" { Text("Another administrator must approve this change.") }
                if let item, action.fields.isEmpty || action.op == "tag" {
                    ScrollView {
                        Text(verbatim: item.title + "\n" + item.detail).font(.system(.body, design: .monospaced))
                            .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
                    }.frame(maxHeight: 220)
                }
            }
            ForEach(action.fields, id: \.self) { key in
                let value = Binding(get: { action.args[key] ?? "" }, set: { action.args[key] = $0 })
                if key == "script" {
                    Text("Shell script · offline, read-only root")
                    TextEditor(text: value).font(.system(.body, design: .monospaced)).frame(height: 106)
                } else {
                    LabeledContent(key == "key" ? "Key in ~/.ssh" : key.capitalized) {
                        TextField(key.capitalized, text: value).frame(width: 315)
                    }
                }
            }
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button(action.title) { accept(action) }
                    .disabled(action.fields.contains { action.args[$0, default: ""].isEmpty })
            }
        }.padding(24).frame(width: 530)
    }
}

private struct RemoteTerminal: View {
    let context: String
    let arguments: [String]
    @Environment(\.dismiss) private var dismiss
    @State private var task = Process()
    @State private var input = Pipe()
    @State private var output = Pipe()
    @State private var screen = ""
    @State private var command = ""
    @State private var ended = false

    var body: some View {
        VStack(alignment: .leading) {
            Text(verbatim: context).font(.headline)
            ScrollViewReader { proxy in
                ScrollView {
                    Text(verbatim: screen).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Color.clear.frame(height: 1).id("end")
                }.onChange(of: screen) { _ in proxy.scrollTo("end") }
            }
            if ended { Text("Session closed. Check terminal permissions if unexpected.") }
            HStack {
                TextField("Enter a shell command", text: $command).disabled(ended)
                    .onSubmit { write(command + "\n"); command = "" }
                Button("Interrupt") { write("\u{03}") }.disabled(ended)
                Button("Disconnect") { dismiss() }.keyboardShortcut(.cancelAction)
            }
        }.padding(20).frame(width: 750, height: 450)
        .onAppear {
            task.executableURL = remoteHelper
            task.arguments = ["--remote-shell"] + arguments
            task.standardInput = input
            task.standardOutput = output
            task.standardError = FileHandle.nullDevice
            output.fileHandleForReading.readabilityHandler = { handle in
                let bytes = handle.availableData
                if bytes.isEmpty { handle.readabilityHandler = nil }
                DispatchQueue.main.async {
                    if bytes.isEmpty { ended = true }
                    else { screen = String((screen + String(decoding: bytes, as: UTF8.self)).suffix(65536)) }
                }
            }
            do { try task.run() } catch { ended = true }
        }
        .onDisappear {
            output.fileHandleForReading.readabilityHandler = nil
            try? input.fileHandleForWriting.close()
            if task.isRunning { task.terminate() }
        }
    }

    private func write(_ value: String) {
        guard !ended, task.isRunning, value.utf8.count <= 4096 else { return }
        try? input.fileHandleForWriting.write(contentsOf: Data(value.utf8))
    }
}
