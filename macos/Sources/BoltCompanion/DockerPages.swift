import BoltBridge
import SwiftUI

enum DockerKind: String {
    case containers, images, volumes, networks

    var icon: String {
        switch self {
        case .containers: return "cube"
        case .images: return "shippingbox"
        case .volumes: return "externaldrive"
        case .networks: return "network"
        }
    }

    var hint: String {
        switch self {
        case .containers: return "Containers from docker run and docker compose up appear here."
        case .images: return "Images from docker pull and docker build appear here."
        case .volumes: return "Volumes from Compose files and docker volume create appear here."
        case .networks: return "Networks from Compose files and docker network create appear here."
        }
    }
}

/// One list of Docker resources in Bolt Linux.
struct DockerPage: View {
    let kind: DockerKind
    let connected: Bool
    @ObservedObject var store: DockerStore
    @AppStorage("bolt.refresh") private var seconds = 3
    @State private var query = ""
    @State private var removal: Removal?
    @State private var log: DockerContainer?

    private struct Removal {
        let title: String
        let message: String
        let changes: [DockerChange]
    }

    var body: some View {
        VStack(spacing: 13) {
            search
            if let problem = store.problem, connected {
                Label(problem, systemImage: "exclamationmark.triangle").foregroundColor(.danger)
                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            if isEmpty { empty } else {
                ScrollView { LazyVStack(spacing: 0) { rows } }.panel()
            }
        }
        .task(id: connected) {
            guard connected else { return }
            while !Task.isCancelled {
                await store.refresh()
                do { try await Task.sleep(nanoseconds: UInt64(min(60, max(1, seconds))) * 1_000_000_000) } catch { break }
            }
        }
        .sheet(item: $log) { DockerLog(container: $0, store: store) }
        .alert(removal?.title ?? "", isPresented: .init(get: { removal != nil }, set: { if !$0 { removal = nil } }),
               presenting: removal) { item in
            Button("Remove", role: .destructive) { apply(item.changes) }
            Button("Cancel", role: .cancel) {}
        } message: { Text($0.message) }
        .alert("The change failed", isPresented: .init(get: { store.failure != nil }, set: { if !$0 { store.failure = nil } })) {
            Button("OK") { store.failure = nil }
        } message: { Text(store.failure ?? "") }
    }

    private var search: some View {
        HStack(spacing: 13) {
            HStack(spacing: 10) {
                Image(systemName: "magnifyingglass").foregroundColor(.muted)
                TextField("Search \(kind.rawValue)", text: $query).textFieldStyle(.plain)
                if !query.isEmpty { Tool("xmark.circle", "Clear search") { query = "" } }
            }.padding(.horizontal, 13).frame(height: 39).panel()
            if !store.pending.isEmpty { ProgressView().controlSize(.small) }
            Tool("arrow.clockwise", "Refresh (⌘R)", caption: "Refresh") { Task { await store.refresh() } }
                .disabled(!connected).keyboardShortcut("r", modifiers: .command)
        }
    }

    private var empty: some View {
        VStack(spacing: 13) {
            GuestStack()
            if !connected {
                Text("Bolt Linux is not running").font(.title2.bold())
            } else if !store.loaded {
                ProgressView(store.problem == nil ? "Loading…" : "Trying again…")
            } else if !query.isEmpty {
                Text("No matching \(kind.rawValue)").font(.title2.bold())
                Button("Clear search") { query = "" }
            } else {
                Text("No \(kind.rawValue)").font(.title2.bold())
                Text(kind.hint).foregroundColor(.muted).multilineTextAlignment(.center).frame(maxWidth: 390)
            }
        }.frame(maxWidth: .infinity, maxHeight: .infinity).panel()
    }

    private func matches(_ values: String?...) -> Bool {
        query.isEmpty || values.contains { $0?.localizedCaseInsensitiveContains(query) == true }
    }

    private var containers: [DockerContainer] {
        store.resources.containers.filter { matches($0.name, $0.Image, $0.project, $0.Id) }
    }
    private var images: [DockerImage] {
        store.resources.images.filter { matches($0.RepoTags?.joined(separator: " "), $0.Id) }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }
    private var volumes: [DockerVolume] {
        store.resources.volumes.filter { matches($0.Name) }
            .sorted { $0.Name.localizedStandardCompare($1.Name) == .orderedAscending }
    }
    private var networks: [DockerNetwork] {
        store.resources.networks.filter { matches($0.Name, $0.Driver) }
            .sorted { $0.Name.localizedStandardCompare($1.Name) == .orderedAscending }
    }

    private var isEmpty: Bool {
        guard connected else { return true }
        switch kind {
        case .containers: return containers.isEmpty
        case .images: return images.isEmpty
        case .volumes: return volumes.isEmpty
        case .networks: return networks.isEmpty
        }
    }

    @ViewBuilder private var rows: some View {
        switch kind {
        case .containers:
            ForEach(DockerResources.groups(containers)) { group in
                heading(group)
                ForEach(group.containers) { container($0) }
            }
        case .images: ForEach(images) { image($0) }
        case .volumes: ForEach(volumes) { volume($0) }
        case .networks: ForEach(networks) { network($0) }
        }
    }

    private func heading(_ group: DockerResources.Group) -> some View {
        // A search hides some members. Act on the whole project regardless.
        let all = group.project.map { name in store.resources.containers.filter { $0.project == name } } ?? []
        let running = all.filter(\.running), stopped = all.filter { !$0.running }
        return VStack(spacing: 0) {
            HStack(spacing: 9) {
                Image(systemName: group.project == nil ? "cube" : "square.stack.3d.up")
                Text(group.project ?? "Other containers").font(.system(size: 13, weight: .semibold)).lineLimit(1)
                if group.project != nil { Text("\(running.count) of \(all.count) running").font(.callout) }
                Spacer(minLength: 0)
                if let project = group.project {
                    Tool("play.fill", "Start \(project)") { apply(stopped.map { .start($0.Id) }) }
                        .disabled(stopped.isEmpty || busy(all))
                    Tool("stop.fill", "Stop \(project)") { apply(running.map { .stop($0.Id) }) }
                        .disabled(running.isEmpty || busy(all))
                    Tool("trash", "Remove \(project)") {
                        removal = Removal(title: "Remove \(project)?",
                                          message: "This stops and removes \(all.count) containers with their logs and unsaved files. Volumes and images stay.",
                                          changes: all.map { .removeContainer($0.Id) })
                    }.disabled(busy(all))
                }
            }.foregroundColor(.muted).padding(.horizontal, 19).frame(height: 40).background(Color.rail)
            Rule()
        }
    }

    private func container(_ item: DockerContainer) -> some View {
        row(icon: kind.icon, tone: item.running ? .healthy : .muted, title: item.title,
            detail: ([item.Image, item.Status] + item.published).joined(separator: "  ·  "), help: item.name) {
            Tool("text.alignleft", "Output of \(item.name)") { log = item }
            if item.running {
                Tool("arrow.clockwise", "Restart \(item.name)") { apply([.restart(item.Id)]) }
                Tool("stop.fill", "Stop \(item.name)") { apply([.stop(item.Id)]) }
            } else {
                Tool("play.fill", "Start \(item.name)") { apply([.start(item.Id)]) }
            }
            Tool("trash", "Remove \(item.name)") {
                removal = Removal(title: "Remove \(item.name)?",
                                  message: "Its logs and files outside of volumes will be deleted.",
                                  changes: [.removeContainer(item.Id)])
            }
        }.disabled(busy([item]))
    }

    private func image(_ item: DockerImage) -> some View {
        let digest = item.Id.replacingOccurrences(of: "sha256:", with: "").prefix(12)
        let size = item.Size.map { ByteCountFormatter.string(fromByteCount: $0, countStyle: .file) }
        let created = item.Created.map {
            Date(timeIntervalSince1970: TimeInterval($0)).formatted(date: .abbreviated, time: .omitted)
        }
        let tags = item.RepoTags ?? []
        // Removing an ID fails for several tags, so name each of them.
        let changes = tags.isEmpty ? [DockerChange.removeImage(item.Id)] : tags.map { .removeImage($0) }
        return row(icon: kind.icon, tone: .sky, title: item.name,
                   detail: [String(digest), size, created].compactMap { $0 }.joined(separator: "  ·  "),
                   help: tags.isEmpty ? item.Id : tags.joined(separator: "\n")) {
            Tool("trash", "Remove \(item.name)") {
                removal = Removal(title: "Remove \(item.name)?",
                                  message: tags.count > 1 ? "All of its tags will be removed: \(tags.joined(separator: ", "))."
                                      : "Docker can pull or build it again.", changes: changes)
            }.disabled(!store.pending.isDisjoint(with: changes))
        }
    }

    private func volume(_ item: DockerVolume) -> some View {
        let project = item.Labels?["com.docker.compose.project"]
        let change = DockerChange.removeVolume(item.Name)
        return row(icon: kind.icon, tone: .amber, title: item.Name,
                   detail: [item.Driver, project.map { "Compose project \($0)" }].compactMap { $0 }.joined(separator: "  ·  "),
                   help: item.Name) {
            Tool("trash", "Remove \(item.Name)") {
                removal = Removal(title: "Remove \(item.Name)?",
                                  message: "All data in this volume will be deleted. You cannot undo this.", changes: [change])
            }.disabled(store.pending.contains(change))
        }
    }

    private func network(_ item: DockerNetwork) -> some View {
        let change = DockerChange.removeNetwork(item.Id)
        let detail = [item.Driver, item.Internal == true ? "No internet access" : nil, item.builtIn ? "Built in" : nil]
        return row(icon: kind.icon, tone: .lilac, title: item.Name,
                   detail: detail.compactMap { $0 }.joined(separator: "  ·  "), help: item.Name) {
            if !item.builtIn {
                Tool("trash", "Remove \(item.Name)") {
                    removal = Removal(title: "Remove \(item.Name)?", message: "Containers on it must be removed first.",
                                      changes: [change])
                }.disabled(store.pending.contains(change))
            }
        }
    }

    private func row<Actions: View>(icon: String, tone: Color, title: String, detail: String, help: String,
                                    @ViewBuilder actions: () -> Actions) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 14) {
                Tile(icon: icon, size: 34, tone: tone)
                VStack(alignment: .leading, spacing: 5) {
                    Text(verbatim: title).font(.system(size: 14, weight: .semibold))
                        .lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                    Text(verbatim: detail).font(.callout).foregroundColor(.muted).lineLimit(1).truncationMode(.tail)
                }.help(help)
                Spacer(minLength: 0)
                actions()
            }.padding(.horizontal, 19).frame(height: 63)
            Rule()
        }
    }

    private func busy(_ items: [DockerContainer]) -> Bool {
        items.contains { item in
            !store.pending.isDisjoint(with: [.start(item.Id), .stop(item.Id), .restart(item.Id), .removeContainer(item.Id)])
        }
    }

    private func apply(_ changes: [DockerChange]) { Task { await store.apply(changes) } }
}

private struct DockerLog: View {
    let container: DockerContainer
    let store: DockerStore
    @State private var text: String?
    @State private var problem: String?
    @State private var revision = 0
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 13) {
            Text(container.name).font(.title2.bold()).lineLimit(1).truncationMode(.middle)
            if let problem { Text(verbatim: problem).foregroundColor(.danger).textSelection(.enabled) }
            ScrollView {
                Text(verbatim: text.map { $0.isEmpty ? "No output yet." : $0 } ?? "Loading…")
                    .font(.system(.body, design: .monospaced)).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(14)
            }.frame(maxHeight: .infinity).panel()
            HStack {
                CopyTool(text: text ?? "", labeled: true)
                Tool("arrow.clockwise", "Refresh output", caption: "Refresh") { revision += 1 }
                Text("Last 1,000 lines").foregroundColor(.muted).font(.callout)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.padding(23).frame(width: 720, height: 520)
        .task(id: revision) {
            do { text = try await store.log(container); problem = nil }
            catch { if !Task.isCancelled { problem = error.localizedDescription } }
        }
    }
}

/// Bolt's own background containers and Docker's are separate lists.
struct DockerSwitch: View {
    @Binding var docker: Bool

    var body: some View {
        Picker("List", selection: $docker) {
            Text("Bolt").tag(false)
            Text("Docker and Compose").tag(true)
        }.pickerStyle(.segmented).labelsHidden().fixedSize().frame(maxWidth: .infinity, alignment: .leading)
    }
}
