import SwiftUI
import BoltBridge

extension Service {
    var displayStatus: String {
        status.prefix(1).uppercased() + status.dropFirst() + (info?.health.map { " · " + $0 } ?? "")
    }

    var tone: Color {
        status == "running" && (info?.health == nil || info?.health == "healthy") ? .healthy : .amber
    }

    var canStop: Bool {
        info != nil && status != "stopping" && status != "exited"
    }
}

enum APIAction: String {
    case start = "Start", stop = "Stop", restart = "Restart", remove = "Remove"
}

struct Containers: View {
    let target: RuntimeTarget
    @ObservedObject var docker: DockerStore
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
    @State private var loaded = false
    @State private var error = ""
    @State private var launchNotice: String?
    @State private var arrival: ContainerArrival?
    @State private var refresh = 0
    @State private var stopTarget: Service?
    @State private var scope = Scope.all
    @State private var pane = ContainerPane.logs
    @State private var logOwner: String?
    @State private var apiChange: Confirmation?

    private enum Scope: String, CaseIterable {
        case all = "All", native = "Bolt", api = "Docker and Compose"
    }

    private struct Confirmation {
        let title: String
        let action: APIAction
        let message: String
        let changes: [ConfirmedContainerChange]
        let selectedID: String?
        let projectMembers: Set<String>?
    }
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

    private var apiItems: [DockerContainer] {
        guard connected, target.managed, docker.problem == nil else { return [] }
        return docker.resources.containers
    }

    private var groups: [DockerResources.Group] {
        guard scope != .native else { return [] }
        let search = query.search.trimmingCharacters(in: .whitespacesAndNewlines)
        return DockerResources.groups(apiItems.filter { item in
            let fields = [item.name, item.title, item.project ?? "", item.Id, item.State, item.Status, item.Image]
            return search.isEmpty || (fields + item.hostBindings + item.exposedOnly)
                .contains { $0.localizedCaseInsensitiveContains(search) }
        })
    }

    var body: some View {
        let native = !connected || scope == .api ? [] : query.matches(items)
        let projects = groups
        let rows = native.map(ContainerEntry.native) + projects.flatMap { $0.containers.map(ContainerEntry.api) }
        let chosen = rows.first(where: { $0.id == selection }) ?? (launchNotice == nil ? rows.first : nil)
        return VStack(spacing: 11) {
            notices
            if !expanded && ((connected && target.managed) || !items.isEmpty) {
                searchBar(rows: rows)
            }
            if !rows.isEmpty && !expanded { table(native, groups: projects, active: chosen?.id) }
            if let selected = chosen {
                ContainerOutput(item: selected, target: target, fontSize: fontSize, changes: changes,
                                api: target.managed ? docker.api : nil, busy: !docker.pending.isEmpty,
                                refresh: $refresh, pane: selectedPane(selected), follow: $follow, expanded: $expanded,
                                settings: { if case .native(let item) = selected { settingsTarget = item } },
                                stop: { if case .native(let item) = selected { stopTarget = item } },
                                request: confirm)
                    .id(selected.id)
            } else if !rows.isEmpty {
                Text("Select a container to view its logs and settings.").foregroundColor(.muted)
                    .frame(maxWidth: .infinity, maxHeight: .infinity).panel()
            } else {
                empty
            }
        }
        .onAppear { follow = defaultFollow }
        .onChange(of: defaultFollow) { follow = $0 }
        .onChange(of: chosen?.id) { id in
            expanded = false
            follow = defaultFollow
            if logOwner != id { logOwner = nil }
        }
        .alert(apiChange?.title ?? "", isPresented: .init(get: { apiChange != nil },
               set: { if !$0 { apiChange = nil } }), presenting: apiChange) { change in
            Button(change.action.rawValue, role: change.action == .start ? nil : .destructive) {
                guard target.managed, connected, docker.pending.isEmpty else { return }
                if let id = change.selectedID, chosen?.id != id {
                    docker.failure = "Selection changed. Review the selected container again."
                    return
                }
                Task {
                    await docker.applyContainers(change.changes, members: change.projectMembers)
                    refresh += 1
                }
            }
            Button("Cancel", role: .cancel) {}
        } message: { Text($0.message) }
        .alert("Container change failed", isPresented: .init(get: { target.managed && docker.failure != nil },
               set: { if !$0 { docker.failure = nil } })) {
            Button("OK") { docker.failure = nil }
        } message: { Text(docker.failure ?? "") }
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
        .task(id: Request(connected: connected, refresh: refresh, revision: 0)) {
            guard target.managed, connected else { return }
            while !Task.isCancelled {
                if docker.pending.isEmpty { await docker.refresh(containersOnly: true) }
                do { try await Task.sleep(nanoseconds: UInt64(min(60, max(1, seconds))) * 1_000_000_000) } catch { return }
            }
        }
        .task(id: Request(connected: connected, refresh: refresh, revision: changes.revision)) {
            guard connected else {
                items = []
                selection = nil
                loaded = false
                error = ""
                return
            }
            while !Task.isCancelled {
                await update()
                do { try await Task.sleep(nanoseconds: UInt64(min(60, max(1, seconds))) * 1_000_000_000) } catch { break }
            }
        }
    }

    @ViewBuilder private var notices: some View {
        if let name = changes.starting, !items.isEmpty || !apiItems.isEmpty {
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
        if target.managed, connected, scope != .native, let problem = docker.problem {
            Label("Docker API · " + problem, systemImage: "exclamationmark.triangle")
                .foregroundColor(.danger).lineLimit(2).help(problem)
        }
        if !error.isEmpty, !apiItems.isEmpty, scope == .all {
            Label("Bolt CLI · " + error, systemImage: "exclamationmark.triangle")
                .foregroundColor(.danger).lineLimit(2).help(error)
        }
    }

    private func searchBar(rows: [ContainerEntry]) -> some View {
        VStack(spacing: 10) {
            if target.managed {
                HStack(spacing: 12) {
                    Picker("Managed by", selection: $scope) {
                        ForEach(Scope.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }.labelsHidden().pickerStyle(.segmented).fixedSize()
                    Spacer(minLength: 0)
                    let running = rows.filter { $0.state == "running" }.count
                    Text("\(running) running · \(rows.count) total").font(.callout).monospacedDigit().foregroundColor(.muted)
                }
            }
            HStack(spacing: 12) {
                HStack(spacing: 9) {
                    Image(systemName: "magnifyingglass").foregroundColor(.muted)
                    TextField("Search name, image, ID, status or port", text: $query.search).textFieldStyle(.plain)
                    if !query.search.isEmpty { Tool("xmark.circle", "Clear search") { query.search = "" } }
                }.padding(.horizontal, 13).frame(height: 36).panel()
                if changes.busy || (target.managed && !docker.pending.isEmpty) { ProgressView().controlSize(.small) }
                if scope != .api {
                    Menu {
                        ForEach(ContainerQuery.Column.allCases, id: \.self) { column in
                            Button { query.sort(column) } label: {
                                if query.column == column {
                                    Label(column.rawValue, systemImage: query.ascending ? "arrow.up" : "arrow.down")
                                } else { Text(column.rawValue) }
                            }
                        }
                    } label: {
                        Label("Sort Bolt", systemImage: "arrow.up.arrow.down")
                    }.fixedSize().help("Sort native services. Choose the same field again to reverse the order.")
                }
                Tool("arrow.clockwise", "Refresh containers and details (⌘R)", caption: "Refresh") { refresh += 1 }
                    .disabled(!connected || changes.busy).keyboardShortcut("r", modifiers: .command)
            }
        }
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
            } else if !error.isEmpty && scope != .api {
                Text("Could not refresh containers").font(.headline)
                Text(verbatim: String(error.prefix(240))).foregroundColor(.muted).textSelection(.enabled)
                Button("Try again") { refresh += 1 }
            } else if (scope != .api && !loaded) || (scope != .native && target.managed && !docker.containersLoaded && docker.problem == nil) {
                ProgressView("Reading containers…")
            } else if !query.search.isEmpty {
                Text("No matching containers").font(.headline)
                Button("Clear search") { query.search = "" }
            } else if scope == .api {
                Text(docker.problem == nil ? "No Docker or Compose containers" : "Could not load Docker containers").font(.title3.bold())
                Text("Containers created with docker run and docker compose up appear here.").foregroundColor(.muted)
                Button("Show all containers") { scope = .all }
            } else {
                Text(scope == .native ? "No native services" : "No running containers").font(.system(size: 22, weight: .bold)).kerning(-0.35)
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
                if connected && items.isEmpty && !target.managed {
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
            loaded = true
            error = ""
            if let launch = changes.lastStart, launch.target == target {
                changes.lastStart = nil
                query.search = ""
                expanded = false
                scope = .all
                pane = .logs
                follow = defaultFollow
                launchNotice = nil
                arrival = ContainerArrival(name: launch.name)
            }
            if var current = arrival {
                if let started = current.resolve(in: items) {
                    selection = ContainerEntry.native(started).id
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

private extension Containers {
    func table(_ native: [Service], groups: [DockerResources.Group], active: String?) -> some View {
        let count = native.count + groups.reduce(0) { $0 + $1.containers.count }
        let projects = groups.filter { $0.project != nil }.count
        let height = CGFloat(min(3, count) * 53 + min(2, projects) * 39 + 34)
        return VStack(spacing: 0) {
            HStack(spacing: 10) {
                Text("Container").frame(maxWidth: .infinity, alignment: .leading)
                Text("Managed by").frame(width: 82, alignment: .leading)
                Text("Status").frame(width: 95, alignment: .leading)
                Text("Host port").frame(width: 121, alignment: .leading)
                Text("Logs").frame(width: 33)
            }.font(.system(size: 12, weight: .semibold)).foregroundColor(.muted)
                .padding(.horizontal, 14).frame(height: 33).background(Color.rail)
            Rule()
            ScrollViewReader { reader in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        ForEach(native.map(ContainerEntry.native)) { row($0, active: active) }
                        ForEach(groups) { group in
                            if let project = group.project { groupHeading(project) }
                            ForEach(group.containers.map(ContainerEntry.api)) { row($0, active: active) }
                        }
                    }
                }.onChange(of: active) { id in if let id { reader.scrollTo(id) } }
            }
        }.frame(minHeight: min(height, projects > 0 ? 126 : 87), idealHeight: height, maxHeight: height).panel()
    }

    func groupHeading(_ project: String) -> some View {
        // Act on the complete project, including members outside the filter.
        let all = apiItems.filter { $0.project == project }
        let running = all.filter(\.running), stopped = all.filter(\.canStart)
        return VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "square.stack.3d.up").foregroundColor(.lilac)
                Text(verbatim: project).fontWeight(.semibold).lineLimit(1).help(project)
                Text("\(running.count) of \(all.count) running").font(.caption).foregroundColor(.muted)
                Spacer(minLength: 0)
                Tool("play.fill", "Start stopped members of \(project)") {
                    confirm(.start, stopped, project)
                }.disabled(stopped.isEmpty)
                Tool("stop.fill", "Stop all running members of \(project)") {
                    confirm(.stop, running, project)
                }.disabled(running.isEmpty)
                Tool("trash", "Remove all members of \(project)") { confirm(.remove, all, project) }
            }.disabled(!docker.pending.isEmpty).padding(.horizontal, 16).frame(height: 38).background(Color.rail.opacity(0.7))
            Rule()
        }
    }

    func row(_ item: ContainerEntry, active: String?) -> some View {
        let selected = item.id == active
        let tone = stateColor(item)
        let tip = item.bindings.joined(separator: "\n")
        return VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button { select(item) } label: {
                    HStack(spacing: 10) {
                        HStack(spacing: 10) {
                            Tile(icon: "cube.fill", size: 29, tone: selected ? .accentInk : .muted)
                            VStack(alignment: .leading, spacing: 3) {
                                Text(verbatim: item.name).fontWeight(.semibold).help(item.name)
                                Text(verbatim: item.image).font(.caption).foregroundColor(.muted).help(item.image)
                            }
                        }.frame(maxWidth: .infinity, alignment: .leading)
                        Text(item.owner).font(.callout).foregroundColor(.bodyText)
                            .frame(width: 82, alignment: .leading)
                        HStack(spacing: 6) {
                            Circle().fill(tone).frame(width: 6, height: 6)
                            VStack(alignment: .leading, spacing: 1) {
                                Text(item.state.capitalized).font(.system(size: 12, weight: .medium)).foregroundColor(tone)
                                if case .native(let native) = item, let health = native.info?.health {
                                    Text(health.capitalized).font(.caption).foregroundColor(.muted)
                                }
                            }
                        }.frame(width: 95, alignment: .leading)
                        Text(verbatim: item.portSummary).font(.system(size: 11.5, design: .monospaced))
                            .foregroundColor(tip.isEmpty ? .muted : .bodyText).help(tip.isEmpty ? "No active mapping" : tip)
                            .frame(width: 121, alignment: .leading)
                    }.lineLimit(1).truncationMode(.middle).frame(height: 52).contentShape(Rectangle())
                }.buttonStyle(.plain).accessibilityAddTraits(selected ? .isSelected : [])
                Tool("text.alignleft", "View logs for \(item.name)") {
                    select(item)
                    logOwner = item.id
                    pane = .logs
                    follow = defaultFollow
                }.frame(width: 33)
            }.padding(.horizontal, 14).background(selected ? Color.accentInk.opacity(0.08) : .clear)
                .overlay(alignment: .leading) {
                    if selected { Rectangle().fill(Color.signal).frame(width: 3).allowsHitTesting(false) }
                }
            Rule()
        }.id(item.id)
    }

    func selectedPane(_ item: ContainerEntry) -> Binding<ContainerPane> {
        // API logs are opt-in, including when the selected row changes while filtering.
        Binding(get: {
            if case .api = item, pane == .logs && logOwner != item.id { return .inspect }
            return pane
        }, set: { next in
            pane = next
            logOwner = next == .logs ? item.id : nil
        })
    }

    func select(_ item: ContainerEntry) {
        if case .native(let service) = item {
            if arrival?.id != service.id { arrival = nil }
        } else { arrival = nil }
        selection = item.id
        launchNotice = nil
    }

    func stateColor(_ entry: ContainerEntry) -> Color {
        switch entry {
        case .native(let service): return service.tone
        case .api(let item):
            if item.State == "running" { return .healthy }
            return item.State == "exited" || item.State == "created" ? .muted : .amber
        }
    }

    func confirm(_ action: APIAction, _ items: [DockerContainer], _ project: String?, _ shown: DockerInspection? = nil) {
        guard let first = items.first else { return }
        let effect: String
        let change: (String) -> DockerChange
        switch action {
        case .remove:
            effect = "This stops and removes containers, logs and writable layers. Volumes and images stay."
            change = DockerChange.removeContainer
        case .start:
            effect = "This runs the configured command with its existing mounts and permissions."
            change = DockerChange.start
        case .restart:
            effect = "The process will restart. An automatically assigned port may change."
            change = DockerChange.restart
        case .stop:
            effect = "This stops running processes. Auto-remove deletes the container, logs and writable files on exit."
            change = DockerChange.stop
        }
        let title = "\(action.rawValue) \(project ?? first.name)?"
        let subject = project == nil ? "\(first.Image) · \(first.Id)" :
            "This applies to \(items.count) containers in the project, including any hidden by search."
        apiChange = Confirmation(title: title, action: action, message: "Bolt Linux · \(subject)\n\n\(effect)",
                                 changes: items.map { ConfirmedContainerChange(change($0.Id), target: $0, shown: shown) },
                                 selectedID: project == nil ? ContainerEntry.api(first).id : nil,
                                 projectMembers: project.map { name in
                                     Set(apiItems.filter { $0.project == name }.map(\.Id))
                                 })
    }
}
