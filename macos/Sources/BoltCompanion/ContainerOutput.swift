import BoltBridge
import SwiftUI

enum ContainerPane: String, CaseIterable {
    case logs = "Logs", inspect = "Inspect", network = "Network", storage = "Storage"
}

struct ContainerOutput: View {
    let item: ContainerEntry
    let target: RuntimeTarget
    let fontSize: CGFloat
    @ObservedObject var changes: ServiceChanges
    let api: DockerAPI?
    let busy: Bool
    @Binding var refresh: Int
    @Binding var pane: ContainerPane
    @Binding var follow: Bool
    @Binding var expanded: Bool
    let settings: () -> Void
    let stop: () -> Void
    let request: (APIAction, [DockerContainer], String?, DockerInspection?) -> Void
    @AppStorage("bolt.refresh") private var seconds = 3
    @AppStorage("bolt.lines") private var lines = 0
    @State private var logs = ""
    @State private var error = ""
    @State private var query = ""
    @State private var loaded = false
    @State private var lastRefresh: Int?
    @State private var inspection: DockerInspection?
    @State private var problem = ""

    private struct Request: Equatable {
        let refresh: Int
        let follow: Bool
        let logs: Bool
    }

    private struct Inspection: Equatable {
        let refresh: Int
        let state: String
    }

    private var native: Bool {
        if case .native = item { return true }
        return false
    }

    private var visible: String {
        if pane != .logs { return details.map { "\($0.label)    \($0.value)" }.joined(separator: "\n") }
        let data = lines > 0 ? Service.tail(logs, count: lines) : logs
        return Service.matchingLines(data, query: query)
    }

    private var hint: String {
        if case .native(let service) = item, service.info == nil {
            return "This older engine cannot verify which container owns these logs."
        }
        if !error.isEmpty { return error }
        if !loaded { return "Reading logs…" }
        return logs.isEmpty ? "No output yet." : "No matching lines."
    }

    private var lifetime: String {
        if native { return "Stopping removes this service, its logs and temporary files. Named volumes survive." }
        return inspection?.lifetime ?? "Auto-remove containers lose their writable files and logs on exit."
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 9) {
                Text(verbatim: item.name).font(.headline).lineLimit(1).truncationMode(.middle).help(item.name)
                Text(item.shortID).font(.system(.caption, design: .monospaced)).foregroundColor(.muted)
                Spacer(minLength: 0)
                actions
                if expanded {
                    Tool("arrow.clockwise", "Refresh containers and details (⌘R)") { refresh += 1 }
                        .keyboardShortcut("r", modifiers: .command)
                }
                Tool(expanded ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                     expanded ? "Show container list" : "Expand details") { expanded.toggle() }
            }.padding(.horizontal, 14).frame(height: 41)
            HStack {
                Picker("Container details", selection: $pane) {
                    ForEach(ContainerPane.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }.labelsHidden().pickerStyle(.segmented).fixedSize()
                Spacer()
                CopyTool(text: visible, labeled: true)
            }.padding(.horizontal, 14).padding(.bottom, 8)
            Rule()
            if pane == .logs {
                logViewer
            } else {
                metadata.id(pane)
            }
            Rule()
            Label(lifetime, systemImage: "info.circle").font(.callout).foregroundColor(.muted)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 14).padding(.vertical, 8)
        }
        .frame(maxWidth: .infinity, minHeight: 206, maxHeight: .infinity).panel()
        .task(id: Request(refresh: refresh, follow: native && follow, logs: pane == .logs)) {
            guard pane == .logs, (native && follow) || lastRefresh != refresh else { return }
            repeat {
                do {
                    let result: String
                    switch item {
                    case .native(let service):
                        guard let info = service.info else { return }
                        result = try await changes.query(.containerLogs(name: service.name, id: info.id), on: target)
                    case .api(let container):
                        guard let api else { return }
                        result = try await Task.detached { try api.log(container.Id) }.value
                    }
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
                guard native && follow else { return }
                do { try await Task.sleep(nanoseconds: UInt64(min(60, max(1, seconds))) * 1_000_000_000) } catch { return }
            } while !Task.isCancelled
        }
        .task(id: Inspection(refresh: refresh, state: item.state)) {
            guard case .api(let container) = item, let api else { return }
            repeat {
                do {
                    let data = try await Task.detached { try api.inspect(container.Id) }.value
                    try Task.checkCancellation()
                    guard data.State.Status == container.State else { throw DockerError.refused("State changed. Refresh the list.") }
                    inspection = data
                    problem = ""
                } catch {
                    guard !Task.isCancelled else { return }
                    inspection = nil
                    problem = error.localizedDescription
                }
                do { try await Task.sleep(nanoseconds: UInt64(min(60, max(1, seconds))) * 1_000_000_000) } catch { return }
            } while !Task.isCancelled
        }
    }

    @ViewBuilder private var actions: some View {
        switch item {
        case .native(let service):
            Tool("gearshape", "Container settings", caption: "Settings", action: settings)
                .disabled(changes.busy || service.info == nil)
            Button("Stop…", role: .destructive, action: stop).disabled(changes.busy || !service.canStop)
        case .api(let container):
            HStack(spacing: 8) {
                if container.running {
                    Button("Restart…") { request(.restart, [container], nil, inspection) }
                        .disabled(inspection?.HostConfig?.AutoRemove != false || container.State != "running")
                    Button("Stop…") { request(.stop, [container], nil, inspection) }
                } else if container.canStart {
                    Button("Start…") { request(.start, [container], nil, inspection) }
                }
                Tool("trash", "Remove \(container.name)…") { request(.remove, [container], nil, inspection) }
            }.disabled(busy || inspection?.State.Status != container.State)
        }
    }

    private var logViewer: some View {
        VStack(spacing: 0) {
            HStack(spacing: 9) {
                Image(systemName: "magnifyingglass").foregroundColor(.muted)
                TextField("Search log lines", text: $query).textFieldStyle(.plain)
                if !query.isEmpty { Tool("xmark.circle", "Clear log search") { query = "" } }
                if native {
                    Toggle("Follow", isOn: $follow).toggleStyle(.switch).controlSize(.small)
                        .help("Pause to keep the current snapshot. Refresh for newer output.")
                } else {
                    Text("Up to \(lines > 0 ? min(1000, lines) : 1000) lines").font(.caption).foregroundColor(.muted)
                    Tool("arrow.clockwise", "Read latest output", caption: "Read logs") { refresh += 1 }
                }
            }.padding(.horizontal, 14).frame(height: 36)
            Rule()
            ScrollViewReader { reader in
                ScrollView {
                    VStack(spacing: 0) {
                        Text(verbatim: visible.isEmpty ? hint : visible)
                            .font(.system(size: fontSize, design: .monospaced)).lineSpacing(4).textSelection(.enabled)
                            .foregroundColor(visible.isEmpty ? .muted : .bodyText)
                            .frame(maxWidth: .infinity, alignment: .leading).padding(14)
                        Color.clear.frame(height: 1).id("end")
                    }
                }.onAppear {
                    if follow { reader.scrollTo("end", anchor: .bottom) }
                }.onChange(of: follow) { enabled in
                    if enabled { reader.scrollTo("end", anchor: .bottom) }
                }.onChange(of: visible) { _ in
                    if follow { reader.scrollTo("end", anchor: .bottom) }
                }
            }
        }.background(Color.console).foregroundColor(.title).environment(\.colorScheme, .dark)
    }

    private struct Field {
        let label, value: String
        init(_ label: String, _ value: String) { self.label = label; self.value = value }
    }

    private var metadata: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                if !problem.isEmpty { Text(verbatim: problem).foregroundColor(.danger) }
                ForEach(Array(details.enumerated()), id: \.offset) { _, field in
                    HStack(alignment: .firstTextBaseline, spacing: 14) {
                        Text(field.label).foregroundColor(.muted).frame(width: 122, alignment: .leading)
                        Text(verbatim: field.value).font(.system(.callout, design: .monospaced))
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                if !native && inspection == nil && problem.isEmpty { ProgressView("Inspecting…").controlSize(.small) }
            }.font(.callout).textSelection(.enabled).padding(15).frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var details: [Field] {
        var rows: [Field] = []
        if pane == .inspect {
            rows = [Field("Container", item.name), Field("Managed by", item.owner), Field("Runtime", target.title),
                    Field("Image", item.image)]
        }
        switch item {
        case .native(let service):
            guard let info = service.info else {
                return rows + [Field("Legacy engine", "Update Bolt and recreate this service for verified controls.")]
            }
            let mode = info.readOnly ? "Read only" : "Temporary writes"
            switch pane {
            case .logs: break
            case .inspect:
                let started = Date(timeIntervalSince1970: TimeInterval(info.startedAt))
                rows += [Field("ID", info.id), Field("Status", service.displayStatus),
                         Field("Linux PID", info.pid.map(String.init) ?? "—"),
                         Field("Started", started.formatted(date: .abbreviated, time: .standard)),
                         Field("Restarts", String(info.restarts)), Field("Network", info.network),
                         Field("Root", mode), Field("Ports", info.ports.isEmpty ? "None" : info.ports.joined(separator: "\n"))]
                if let policy = info.restartPolicy { rows.append(Field("Policy", policy)) }
                if let code = info.exitCode { rows.append(Field("Last exit", String(code))) }
            case .network:
                rows.append(Field("Network", info.network == "none" ? "Offline" : info.network))
                rows.append(Field("Port mappings", info.ports.isEmpty ? "None published" : info.ports.joined(separator: "\n")))
            case .storage:
                rows.append(Field("Root filesystem", mode))
                if !info.readOnly, let scratch = info.scratchMb { rows.append(Field("Temporary space", "\(scratch) MiB")) }
                rows.append(Field("Mount count", info.mountCount.map(String.init) ?? "Not reported"))
            }
        case .api(let container):
            switch pane {
            case .logs: break
            case .inspect:
                rows += [Field("ID", container.Id), Field("Status", container.Status)]
                if let project = container.project { rows.append(Field("Project", project)) }
                if let data = inspection {
                    rows.append(Field("User", data.user))
                    if let pid = data.State.Pid, pid > 0 { rows.append(Field("Linux PID", String(pid))) }
                    if let code = data.State.ExitCode, container.State == "exited" { rows.append(Field("Exit code", String(code))) }
                    if data.State.OOMKilled == true { rows.append(Field("Out of memory", "Yes")) }
                    if let count = data.RestartCount { rows.append(Field("Restarts", String(count))) }
                    if let policy = data.HostConfig?.RestartPolicy?.Name { rows.append(Field("Policy", policy)) }
                    if let auto = data.HostConfig?.AutoRemove { rows.append(Field("Auto-remove", auto ? "Yes" : "No")) }
                }
            case .network:
                if let mode = inspection?.HostConfig?.NetworkMode { rows.append(Field("Mode", mode)) }
                rows.append(Field("Port mappings", item.bindings.isEmpty ? "None published" : item.bindings.joined(separator: "\n")))
                if !container.exposedOnly.isEmpty { rows.append(Field("Exposed only", container.exposedOnly.joined(separator: "\n"))) }
                for (name, endpoint) in (inspection?.networks ?? [:]).sorted(by: { $0.key < $1.key }) {
                    rows.append(Field("Network", name))
                    if let ip = endpoint.IPAddress, !ip.isEmpty { rows.append(Field("IP address", ip)) }
                    if let gateway = endpoint.Gateway, !gateway.isEmpty { rows.append(Field("Gateway", gateway)) }
                    if let dns = endpoint.DNSNames, !dns.isEmpty { rows.append(Field("DNS names", dns.joined(separator: ", "))) }
                    if let aliases = endpoint.Aliases, !aliases.isEmpty { rows.append(Field("Aliases", aliases.joined(separator: ", "))) }
                }
            case .storage:
                if let data = inspection {
                    let mode = data.HostConfig?.ReadonlyRootfs.map { $0 ? "Read only" : "Writable layer" }
                    rows.append(Field("Root filesystem", mode ?? "Not reported"))
                    let mounts = data.storage
                    rows.append(Field("Mounts", mounts.isEmpty ? (data.Mounts == nil ? "Not reported" : "None") : mounts.joined(separator: "\n")))
                }
            }
        }
        return rows
    }
}
