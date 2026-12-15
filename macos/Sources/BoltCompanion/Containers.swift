import SwiftUI
import BoltBridge

private extension Service {
    var displayStatus: String {
        status.prefix(1).uppercased() + status.dropFirst() + (info?.health.map { " · " + $0 } ?? "")
    }

    var tone: Color {
        status == "running" && (info?.health == nil || info?.health == "healthy") ? .jade : .amber
    }

    var identity: String {
        info?.id ?? "legacy:\(name):\(pid ?? 0)"
    }

    func description(in target: RuntimeTarget) -> String {
        var lines = [
            "Container    \(name)", "Runtime      \(target.title)", "Status       \(displayStatus)",
            "Linux PID    \(pid.map(String.init) ?? "—")"
        ]
        if let info {
            let started = Date(timeIntervalSince1970: TimeInterval(info.startedAt))
            lines += [
                "ID           \(info.id)", "Image        \(info.image)",
                "Started      \(started.formatted(date: .abbreviated, time: .standard))",
                "Restarts     \(info.restarts)", "Network      \(info.network)",
                "Root         \(info.readOnly ? "Read only" : "Temporary writes")",
                "TCP ports    \(info.ports.isEmpty ? "None" : info.ports.joined(separator: "\n             "))"
            ]
            if let code = info.exitCode { lines.append("Last exit    \(code)") }
        }
        return lines.joined(separator: "\n")
    }
}

struct Containers: View {
    let target: RuntimeTarget
    let connected: Bool
    let starting: Bool
    let image: String?
    let fontSize: CGFloat
    @ObservedObject var changes: ServiceChanges
    let configure: () -> Void
    let openImages: () -> Void
    let example: () -> Void
    @State private var items = [Service]()
    @State private var selection: String?
    @State private var query = ""
    @State private var lastUpdate: Date?
    @State private var error = ""
    @State private var launchNotice: String?
    @State private var refresh = 0
    @State private var stopTarget: Service?
    @State private var inspecting = false
    @State private var follow = true
    @State private var demo = false

    private struct Request: Equatable {
        let connected: Bool
        let refresh: Int
        let revision: Int
    }

    private var matches: [Service] {
        items.filter {
            query.isEmpty || "\($0.name) \($0.info?.image ?? "") \($0.displayStatus) \($0.pid.map(String.init) ?? "")"
                .localizedCaseInsensitiveContains(query)
        }
    }

    private var selected: Service? {
        let rows = matches
        return rows.first(where: { $0.identity == selection }) ?? rows.first
    }

    var body: some View {
        VStack(spacing: 12) {
            HStack(spacing: 12) {
                Image(systemName: "magnifyingglass").foregroundColor(.muted)
                TextField("Find a container, image or status", text: $query)
                    .textFieldStyle(.plain).disabled(items.isEmpty)
                if !query.isEmpty { Tool("xmark.circle", "Clear search") { query = "" } }
                if changes.busy { ProgressView().controlSize(.small) }
                Tool("arrow.clockwise", "Refresh containers and logs", caption: "Refresh") { refresh += 1 }
                    .disabled(!connected || changes.busy)
                    .keyboardShortcut("r", modifiers: .command)
            }.padding(.horizontal, 13).frame(height: 41).panel()
            if let launchNotice {
                HStack {
                    Text(launchNotice).font(.callout).foregroundColor(.muted)
                    Spacer()
                    Tool("xmark.circle", "Dismiss notice") { self.launchNotice = nil }
                }
            }
            if let lastUpdate, !items.isEmpty {
                HStack(spacing: 5) {
                    Text("\(matches.count) of \(items.count) active   ·   Updated")
                    Text(lastUpdate, style: .time)
                    Text("  ·   Every 3 seconds")
                    Spacer()
                }.font(.callout).foregroundColor(.muted)
            }
            if let selected {
                table
                ContainerOutput(item: selected, target: target, fontSize: fontSize, changes: changes,
                                refresh: refresh, inspecting: $inspecting, follow: $follow,
                                stop: { stopTarget = selected })
                    .id(selected.identity)
            } else {
                empty
            }
        }
        .alert("Stop this container?", isPresented: .init(get: { stopTarget != nil },
               set: { if !$0 { stopTarget = nil } }), presenting: stopTarget) { item in
            Button("Stop container", role: .destructive) {
                guard let info = item.info, connected else { return }
                changes.perform(.stopContainer(name: item.name, id: info.id), on: target)
            }
            Button("Cancel", role: .cancel) {}
        } message: { item in
            Text("Stop \(item.name) in \(target.title) (\(String(item.id.prefix(12)))). Its logs and temporary files will be discarded.")
        }
        .alert("Run the live logs demo?", isPresented: $demo) {
            Button("Run demo") {
                guard let image, connected else { return }
                let name = "clock-" + String(UUID().uuidString.prefix(8)).lowercased()
                changes.perform(.start(name: name, image: image, script: LiveDemo.script, readOnly: true), on: target)
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("A read-only \(image ?? "") container in \(target.title) will print the time for 15 seconds without network access. Its logs disappear on exit. Your workspace script stays untouched.")
        }
        .task(id: Request(connected: connected, refresh: refresh, revision: changes.revision)) {
            guard connected else {
                items = []
                selection = nil
                lastUpdate = nil
                error = ""
                return
            }
            while !Task.isCancelled {
                await update()
                do { try await Task.sleep(nanoseconds: 3_000_000_000) } catch { break }
            }
        }
    }

    private var table: some View {
        let active = selected?.identity
        return VStack(spacing: 0) {
            HStack(spacing: 12) {
                Text("Container").frame(maxWidth: .infinity, alignment: .leading)
                Text("Image").frame(maxWidth: .infinity, alignment: .leading)
                Text("Status").frame(width: 156, alignment: .leading)
                Text("PID").frame(width: 65, alignment: .trailing)
            }.font(.system(size: 12, weight: .semibold)).foregroundColor(.muted)
                .padding(.horizontal, 17).frame(height: 35).background(Color.rail)
            ScrollViewReader { reader in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(matches, id: \.identity) { item in
                            Button { selection = item.identity } label: {
                                HStack(spacing: 12) {
                                    Text(item.name).fontWeight(.medium).help(item.name)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                    Text(item.info?.image ?? "—").foregroundColor(.bodyText)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                    HStack(spacing: 6) {
                                        Circle().fill(item.tone).frame(width: 7, height: 7)
                                        Text(item.displayStatus).foregroundColor(item.tone)
                                    }.frame(width: 156, alignment: .leading).help(item.displayStatus)
                                    Text(item.pid.map(String.init) ?? "—").monospacedDigit()
                                        .frame(width: 65, alignment: .trailing)
                                }.lineLimit(1).truncationMode(.middle)
                                    .padding(.horizontal, 17).frame(height: 40)
                                    .background(active == item.identity ? Color.jade.opacity(0.11) : .clear)
                                    .contentShape(Rectangle())
                            }.buttonStyle(.plain)
                                .accessibilityAddTraits(active == item.identity ? .isSelected : [])
                            Rule()
                        }
                    }
                }.onChange(of: active) { value in
                    if let value { reader.scrollTo(value) }
                }
            }
        }.frame(minHeight: 90, maxHeight: 207).panel()
    }

    private var empty: some View {
        VStack(spacing: 12) {
            Image(systemName: "server.rack").font(.system(size: 32)).foregroundColor(.jade)
            if starting {
                ProgressView("Connecting to \(target.title)…")
            } else if !connected {
                Text(target.managed ? "Start Bolt Linux" : "Connect to a running Lima VM").font(.title3.bold())
                Button("Open Runtime", action: configure).buttonStyle(ActionStyle())
            } else if !error.isEmpty {
                Text("Could not refresh containers").font(.headline)
                Text(verbatim: String(error.prefix(240))).foregroundColor(.muted).textSelection(.enabled)
                Button("Try again") { refresh += 1 }
            } else if lastUpdate == nil {
                ProgressView("Reading containers…")
            } else if !items.isEmpty {
                Text("No matching containers").font(.headline)
                Button("Clear search") { query = "" }
            } else {
                Text("No active containers").font(.title3.bold())
                if image != nil {
                    Text("Watch a clock print a line every second for 15 seconds, or start the script in Workspace.")
                        .foregroundColor(.muted)
                    Button("Run live demo…") { demo = true }.buttonStyle(ActionStyle()).disabled(changes.busy)
                    Button("Open clock example in Workspace", action: example).disabled(changes.busy)
                } else if target.managed {
                    Text("Import a trusted Linux image to run your first container.").foregroundColor(.muted)
                    Button("Open Images", action: openImages).buttonStyle(ActionStyle())
                } else {
                    Text("Import an image in your Lima VM and refresh the list in Runtime.").foregroundColor(.muted)
                    Button("Open Runtime", action: configure).buttonStyle(ActionStyle())
                }
            }
        }.multilineTextAlignment(.center).padding(22)
            .frame(maxWidth: .infinity, maxHeight: .infinity).panel()
    }

    @MainActor private func update() async {
        do {
            let result = try await changes.containers(on: target)
            try Task.checkCancellation()
            items = result
            lastUpdate = Date()
            error = ""
            if let launch = changes.lastStart, launch.target == target {
                changes.lastStart = nil
                query = ""
                inspecting = false
                follow = true
                selection = items.first { $0.name == launch.name }?.identity
                launchNotice = selection == nil ?
                    "\(launch.name) already exited. Use Run script to capture short commands." : nil
            }
        } catch {
            guard !Task.isCancelled else { return }
            self.error = error.localizedDescription
            items = []
            selection = nil
        }
    }
}

private struct ContainerOutput: View {
    let item: Service
    let target: RuntimeTarget
    let fontSize: CGFloat
    @ObservedObject var changes: ServiceChanges
    let refresh: Int
    @Binding var inspecting: Bool
    @Binding var follow: Bool
    let stop: () -> Void
    @State private var logs = ""
    @State private var error = ""
    @State private var query = ""
    @State private var loaded = false
    @State private var lastRefresh: Int?

    private struct Request: Equatable {
        let refresh: Int
        let follow: Bool
        let inspect: Bool
    }

    private var visible: String {
        inspecting ? item.description(in: target) : Service.matchingLines(logs, query: query)
    }

    private var hint: String {
        if item.info == nil { return "The current engine cannot verify which container owns these logs." }
        if !error.isEmpty { return error }
        if !loaded { return "Reading logs…" }
        return logs.isEmpty ? "Waiting for the first log line." : "No matching lines."
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Text(item.name).font(.headline).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 0)
                Picker("Container details", selection: $inspecting) {
                    Text("Logs").tag(false)
                    Text("Inspect").tag(true)
                }.labelsHidden().pickerStyle(.segmented).frame(width: 144)
                CopyTool(text: visible, labeled: true)
                Button("Stop…", role: .destructive, action: stop)
                    .disabled(changes.busy || item.info == nil || ["stopping", "exited"].contains(item.status))
            }.padding(.horizontal, 16).frame(height: 44)
            Rule()
            if !inspecting {
                HStack(spacing: 10) {
                    Image(systemName: "magnifyingglass").foregroundColor(.muted)
                    TextField("Search log lines", text: $query).textFieldStyle(.plain)
                    if !query.isEmpty { Tool("xmark.circle", "Clear log search") { query = "" } }
                    Toggle("Follow", isOn: $follow).toggleStyle(.switch).controlSize(.small)
                }.padding(.horizontal, 16).frame(height: 37)
            }
            ScrollViewReader { reader in
                ScrollView {
                    VStack(spacing: 0) {
                        Text(verbatim: visible.isEmpty ? hint : visible)
                            .font(.system(size: fontSize, design: .monospaced)).lineSpacing(4).textSelection(.enabled)
                            .foregroundColor(visible.isEmpty ? .muted : .bodyText)
                            .frame(maxWidth: .infinity, alignment: .leading).padding(16)
                        Color.clear.frame(height: 1).id("end")
                    }
                }.onAppear {
                    if !inspecting && follow { reader.scrollTo("end", anchor: .bottom) }
                }.onChange(of: follow) { enabled in
                    if !inspecting && enabled { reader.scrollTo("end", anchor: .bottom) }
                }.onChange(of: visible) { _ in
                    if !inspecting && follow { reader.scrollTo("end", anchor: .bottom) }
                }
            }
            if item.info == nil {
                Text("Older engine · Update Bolt and recreate old containers for logs and safe stop.")
                    .font(.callout).foregroundColor(.muted).padding(.bottom, 9)
            } else if !inspecting {
                Text(follow ? "Following latest output" : "Paused · Refresh to read the latest output")
                    .font(.callout).foregroundColor(.muted).padding(.horizontal, 16).padding(.bottom, 10)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(maxWidth: .infinity, minHeight: 163, maxHeight: .infinity).panel(.console)
        .foregroundColor(.title).environment(\.colorScheme, .dark)
        .task(id: Request(refresh: refresh, follow: follow, inspect: inspecting)) {
            guard !inspecting, let info = item.info else { return }
            guard follow || lastRefresh != refresh else { return }
            repeat {
                do {
                    let action = Action.containerLogs(name: item.name, id: info.id)
                    let result = try await changes.query(action, on: target)
                    try Task.checkCancellation()
                    logs = result
                    error = ""
                } catch {
                    guard !Task.isCancelled else { return }
                    self.error = error.localizedDescription
                    logs = ""
                }
                loaded = true
                lastRefresh = refresh
                guard follow else { return }
                do { try await Task.sleep(nanoseconds: 3_000_000_000) } catch { return }
            } while !Task.isCancelled
        }
    }
}
