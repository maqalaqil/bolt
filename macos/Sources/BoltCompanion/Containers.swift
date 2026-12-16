import SwiftUI
import BoltBridge

private extension Service {
    var displayStatus: String {
        status.prefix(1).uppercased() + status.dropFirst() + (info?.health.map { " · " + $0 } ?? "")
    }

    var tone: Color {
        status == "running" && (info?.health == nil || info?.health == "healthy") ? .healthy : .amber
    }

    var canStop: Bool {
        info != nil && status != "stopping" && status != "exited"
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
            if let policy = info.restartPolicy { lines.append("Policy       \(policy)") }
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
    let run: (String) -> Void
    let canRun: Bool
    let availableImages: [String]
    @State private var nextImage: String?
    @State private var items = [Service]()
    @State private var selection: String?
    @State private var query = ContainerQuery()
    @State private var lastUpdate: Date?
    @State private var error = ""
    @State private var launchNotice: String?
    @State private var arrival: ContainerArrival?
    @State private var refresh = 0
    @State private var stopTarget: Service?
    @State private var inspecting = false
    @AppStorage("bolt.follow") private var defaultFollow = true
    @AppStorage("bolt.refresh") private var seconds = 3
    @State private var settingsTarget: Service?
    @State private var follow = true
    @State private var expanded = false

    private struct Request: Equatable {
        let connected: Bool
        let refresh: Int
        let revision: Int
    }

    var body: some View {
        let rows = query.matches(items)
        let chosen = rows.first(where: { $0.identity == selection }) ?? (launchNotice == nil ? rows.first : nil)
        return VStack(spacing: 13) {
            if let name = changes.starting, !items.isEmpty {
                HStack(spacing: 10) {
                    ProgressView().controlSize(.small)
                    Text("Starting \(name)…").lineLimit(1).truncationMode(.middle)
                    Spacer()
                }.padding(.horizontal, 12).frame(minHeight: 36).panel()
            } else if let launchNotice {
                HStack {
                    Image(systemName: "info.circle").foregroundColor(.sky)
                    Text(launchNotice).font(.callout).foregroundColor(.bodyText)
                    Spacer()
                    Tool("xmark.circle", "Dismiss notice") { self.launchNotice = nil }
                }.padding(.horizontal, 12).frame(minHeight: 36).panel()
            }
            if !items.isEmpty && !expanded { searchBar(count: rows.count) }
            if !rows.isEmpty && !expanded { table(rows, active: chosen?.identity) }
            if let selected = chosen {
                ContainerOutput(item: selected, target: target, fontSize: fontSize, changes: changes,
                                refresh: $refresh, inspecting: $inspecting, follow: $follow, expanded: $expanded,
                                settings: { settingsTarget = selected }, stop: { stopTarget = selected })
                    .id(selected.identity)
            } else if !rows.isEmpty {
                Text("Select a container to view its logs and settings.").foregroundColor(.muted)
                    .frame(maxWidth: .infinity, maxHeight: .infinity).panel()
            } else {
                empty
            }
        }
        .onAppear { follow = defaultFollow }
        .onChange(of: defaultFollow) { follow = $0 }
        .onChange(of: chosen?.identity) { _ in expanded = false; follow = defaultFollow }
        .sheet(item: $settingsTarget, onDismiss: {
            if let tag = nextImage {
                nextImage = nil
                run(tag)
            }
        }) { service in
            if let info = service.info {
                ContainerSettings(info: info, canLaunch: canRun && !changes.busy && availableImages.contains(info.image), save: { policy in
                    changes.update(info, policy: policy, on: target)
                }, new: { nextImage = info.image })
            }
        }
        .alert("Stop this container?", isPresented: .init(get: { stopTarget != nil },
               set: { if !$0 { stopTarget = nil } }), presenting: stopTarget) { item in
            Button("Stop container", role: .destructive) {
                guard let info = item.info, connected else { return }
                if arrival?.id == item.id { arrival = nil }
                changes.stop(name: item.name, id: info.id, on: target)
            }
            Button("Cancel", role: .cancel) {}
        } message: { item in
            Text("Stop \(item.name) in \(target.title) (\(String(item.id.prefix(12)))). Its logs and temporary files will be discarded.")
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
                do { try await Task.sleep(nanoseconds: UInt64(min(60, max(1, seconds))) * 1_000_000_000) } catch { break }
            }
        }
    }

    private func searchBar(count: Int) -> some View {
        HStack(spacing: 13) {
            HStack(spacing: 10) {
                Image(systemName: "magnifyingglass").foregroundColor(.muted)
                TextField("Search name, image, ID or status", text: $query.search).textFieldStyle(.plain)
                if !query.search.isEmpty { Tool("xmark.circle", "Clear search") { query.search = "" } }
            }.padding(.horizontal, 13).frame(height: 39).panel()
            if changes.busy {
                ProgressView().controlSize(.small)
            } else {
                HStack(spacing: 6) {
                    Circle().fill(Color.healthy).frame(width: 7, height: 7)
                    Text(query.search.isEmpty ? "\(items.count) active" : "\(count) of \(items.count) active")
                        .font(.system(size: 12.5, weight: .medium)).monospacedDigit()
                }.foregroundColor(.bodyText).help("The container list updates every \(seconds) s.")
            }
            Tool("arrow.clockwise", "Refresh containers and logs (⌘R)", caption: "Refresh") { refresh += 1 }
                .disabled(!connected || changes.busy).keyboardShortcut("r", modifiers: .command)
        }
    }

    private func heading(_ column: ContainerQuery.Column) -> some View {
        Button { query.sort(column) } label: {
            HStack(spacing: 5) {
                Text(column.rawValue)
                if query.column == column {
                    Image(systemName: query.ascending ? "chevron.up" : "chevron.down").font(.system(size: 9))
                }
            }.foregroundColor(column == query.column ? .accentInk : .muted).contentShape(Rectangle())
        }.buttonStyle(.plain).help("Sort by \(column.rawValue.lowercased())")
            .accessibilityValue(query.column != column ? "Unsorted" : query.ascending ? "Ascending" : "Descending")
    }

    private func table(_ rows: [Service], active: String?) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                heading(.name).frame(maxWidth: .infinity, alignment: .leading)
                heading(.image).frame(maxWidth: .infinity, alignment: .leading)
                heading(.status).frame(width: 110, alignment: .leading)
                heading(.started).frame(width: 79, alignment: .leading)
                Text("Actions").frame(width: 64)
            }.font(.system(size: 12, weight: .semibold)).foregroundColor(.muted)
                .padding(.horizontal, 16).frame(height: 35).background(Color.rail)
            Rule()
            ScrollViewReader { reader in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(rows, id: \.identity) { item in
                            VStack(spacing: 0) {
                                row(item, selected: active == item.identity)
                                Rule()
                            }.id(item.identity)
                        }
                    }
                }.onChange(of: active) { value in
                    if let value { reader.scrollTo(value) }
                }.onAppear { if let active { reader.scrollTo(active) } }
            }
        }.frame(minHeight: 93, idealHeight: CGFloat(min(4, rows.count)) * 57 + 36,
                maxHeight: CGFloat(min(4, rows.count)) * 57 + 36)
            .panel()
    }

    private func row(_ item: Service, selected: Bool) -> some View {
        HStack(spacing: 10) {
            Button { select(item) } label: {
                HStack(spacing: 10) {
                    HStack(spacing: 10) {
                        Tile(icon: "cube.fill", size: 32, tone: selected ? .accentInk : .muted)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(verbatim: item.name).fontWeight(.semibold).help(item.name)
                            Text(item.info.map { String($0.id.prefix(12)) } ?? "Legacy engine")
                                .font(.system(size: 11, design: .monospaced)).foregroundColor(.muted)
                                .help(item.info?.id ?? "No ID available")
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                    Text(item.info?.image ?? "—").foregroundColor(.bodyText).help(item.info?.image ?? "")
                        .frame(maxWidth: .infinity, alignment: .leading)
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Circle().fill(item.tone).frame(width: 6, height: 6)
                            Text(item.status.capitalized).font(.system(size: 12, weight: .medium)).foregroundColor(item.tone)
                        }.padding(.horizontal, 9).frame(height: 24).background(item.tone.opacity(0.09), in: Capsule())
                        if let health = item.info?.health {
                            Text(health.capitalized).font(.caption).foregroundColor(.muted).padding(.leading, 9)
                        }
                    }.frame(width: 110, alignment: .leading).help(item.displayStatus)
                    Group {
                        if let info = item.info {
                            let date = Date(timeIntervalSince1970: TimeInterval(info.startedAt))
                            Text(Self.relative(date, now: lastUpdate ?? Date())).help(date.formatted(date: .abbreviated, time: .standard))
                        } else { Text("—") }
                    }.foregroundColor(.muted).font(.system(size: 12)).frame(width: 79, alignment: .leading)
                }.lineLimit(1).truncationMode(.middle).frame(height: 56).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
            HStack(spacing: 4) {
                Tool("text.alignleft", "View logs for \(item.name)") {
                    select(item)
                    inspecting = false
                    follow = defaultFollow
                }.disabled(item.info == nil)
                Tool("stop.fill", "Stop \(item.name)…") { stopTarget = item }
                    .disabled(changes.busy || !item.canStop)
            }.frame(width: 64)
        }.padding(.horizontal, 16).background(selected ? Color.accentInk.opacity(0.08) : .clear)
            .overlay(alignment: .leading) {
                if selected { Rectangle().fill(Color.signal).frame(width: 3).allowsHitTesting(false) }
            }
    }

    private func select(_ item: Service) {
        if arrival?.id != item.id { arrival = nil }
        selection = item.identity
        launchNotice = nil
    }

    private static func relative(_ date: Date, now: Date) -> String {
        let seconds = max(0, Int(now.timeIntervalSince(date)))
        if seconds < 5 { return "Just now" }
        if seconds < 60 { return "\(seconds)s ago" }
        if seconds < 3_600 { return "\(seconds / 60)m ago" }
        if seconds < 86_400 { return "\(seconds / 3_600)h ago" }
        return "\(seconds / 86_400)d ago"
    }

    private var empty: some View {
        VStack(spacing: 12) {
            ContainerArt().padding(.bottom, 4)
            if starting {
                ProgressView("Connecting to \(target.title)…")
            } else if let name = changes.starting {
                ProgressView("Starting \(name)…").lineLimit(1).truncationMode(.middle)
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
                Button("Clear search") { query.search = "" }
            } else {
                Text("No running containers").font(.system(size: 22, weight: .bold)).kerning(-0.35)
                if let image {
                    Text("Choose a local image to start a container. Its status, live logs and settings will appear here.")
                        .foregroundColor(.muted).lineSpacing(3).frame(maxWidth: 355).fixedSize(horizontal: false, vertical: true)
                    HStack(spacing: 14) {
                        Button {
                            run(image)
                        } label: {
                            Label("Run \(image)…", systemImage: "play.fill").lineLimit(1).truncationMode(.middle)
                        }.buttonStyle(ActionStyle()).disabled(!canRun || changes.busy).help(image)
                        Button("View images", action: openImages).controlSize(.large)
                    }.padding(.top, 9)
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
            .overlay(alignment: .topTrailing) {
                if connected && items.isEmpty {
                    Tool("arrow.clockwise", "Refresh containers (⌘R)", caption: "Refresh") { refresh += 1 }
                        .keyboardShortcut("r", modifiers: .command).disabled(changes.busy).padding(12)
                }
            }
    }

    @MainActor private func update() async {
        let revision = changes.revision
        do {
            let result = try await changes.containers(on: target)
            try Task.checkCancellation()
            guard revision == changes.revision else { return }
            items = result
            lastUpdate = Date()
            error = ""
            if let launch = changes.lastStart, launch.target == target {
                changes.lastStart = nil
                query.search = ""
                expanded = false
                inspecting = false
                follow = defaultFollow
                launchNotice = nil
                arrival = ContainerArrival(name: launch.name)
            }
            if var current = arrival {
                if let started = current.resolve(in: items) {
                    selection = started.identity
                    arrival = current
                } else {
                    selection = nil
                    arrival = nil
                    launchNotice = "\(current.name) exited. For short shell commands, use Run script in Scripts to keep the output."
                }
            }
        } catch {
            guard !Task.isCancelled, revision == changes.revision else { return }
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
    @Binding var refresh: Int
    @Binding var inspecting: Bool
    @Binding var follow: Bool
    @Binding var expanded: Bool
    let settings: () -> Void
    let stop: () -> Void
    @AppStorage("bolt.refresh") private var seconds = 3
    @AppStorage("bolt.lines") private var lines = 0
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
        if inspecting { return item.description(in: target) }
        let data = lines > 0 ? Service.tail(logs, count: lines) : logs
        return Service.matchingLines(data, query: query)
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
                Tile(icon: "cube", size: 28)
                Text(item.name).font(.headline).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 0)
                Picker("Container details", selection: $inspecting) {
                    Text("Logs").tag(false)
                    Text("Inspect").tag(true)
                }.labelsHidden().pickerStyle(.segmented).frame(width: 144)
                Tool("gearshape", "Container settings", caption: "Settings", action: settings)
                    .disabled(changes.busy || item.info == nil)
                CopyTool(text: visible, labeled: true)
                Button("Stop…", role: .destructive, action: stop)
                    .disabled(changes.busy || !item.canStop)
                Tool(expanded ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                     expanded ? "Show container list" : "Expand details") { expanded.toggle() }
            }.padding(.horizontal, 16).frame(height: 49)
            Rule()
            if !inspecting {
                HStack(spacing: 10) {
                    Image(systemName: "magnifyingglass").foregroundColor(.muted)
                    TextField("Search log lines", text: $query).textFieldStyle(.plain)
                    if !query.isEmpty { Tool("xmark.circle", "Clear log search") { query = "" } }
                    if expanded {
                        Tool("arrow.clockwise", "Refresh containers and logs (⌘R)") { refresh += 1 }
                            .keyboardShortcut("r", modifiers: .command)
                    }
                    Toggle("Follow", isOn: $follow).toggleStyle(.switch).controlSize(.small)
                }.padding(.horizontal, 16).frame(height: 37)
                Rule()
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
                do { try await Task.sleep(nanoseconds: UInt64(min(60, max(1, seconds))) * 1_000_000_000) } catch { return }
            } while !Task.isCancelled
        }
    }
}
