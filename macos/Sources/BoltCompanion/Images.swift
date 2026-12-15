import SwiftUI
import BoltBridge

struct Images: View {
    @ObservedObject var session: Session
    @ObservedObject var changes: ServiceChanges
    let instance: String
    let configure: () -> Void
    let select: (String) -> Void
    @State private var query = ""
    @State private var archive: ImageArchive?
    @State private var inspect: Inspection?
    @State private var fileError: String?

    private struct Inspection: Identifiable {
        let id = UUID()
        let tag: String
        let target: RuntimeTarget
    }

    private var matches: [String] { session.tags.filter { query.isEmpty || $0.localizedCaseInsensitiveContains(query) } }
    private var busy: Bool { changes.busy || session.busy }
    private var help: String {
        if session.connecting { return "Connecting to Linux…" }
        if session.tags.isEmpty { return session.notice ?? "Connect to a runtime to load images." }
        if matches.isEmpty { return "No matching images." }
        switch session.backend {
        case .offline: return "Isolated Linux uses a fresh Alpine image for every job. Choose Bolt Linux in Runtime to add images."
        case .managed: return "Import a trusted ARM64 Linux root filesystem tar or tar.gz with /bin/sh. Imported images stay on this Mac when you quit Bolt."
        case .lima: return "Import images in your Lima VM, then refresh the list."
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                Image(systemName: "magnifyingglass").foregroundColor(.muted)
                TextField("Search images", text: $query).textFieldStyle(.plain)
                if !query.isEmpty { Tool("xmark.circle", "Clear search") { query = "" } }
                if busy { ProgressView().controlSize(.small) }
                if session.backend != .offline && !session.version.isEmpty {
                    Tool("arrow.clockwise", "Refresh images", caption: "Refresh") {
                        session.refreshImages(instance: instance)
                    }.disabled(busy)
                }
                if session.backend == .managed && !session.version.isEmpty {
                    Button("Import archive…", action: open).buttonStyle(ActionStyle()).disabled(busy)
                } else {
                    Button("Runtime settings", action: configure).disabled(busy)
                }
            }.padding(.horizontal, 17).frame(height: 62)
            Rule()
            ScrollView {
                LazyVStack(spacing: 0) {
                    ForEach(matches, id: \.self) { tag in
                        HStack(spacing: 14) {
                            Image(systemName: "shippingbox").font(.system(size: 22)).foregroundColor(.jade)
                            VStack(alignment: .leading, spacing: 5) {
                                Text(verbatim: tag).font(.system(size: 14, weight: .semibold, design: .monospaced))
                                    .lineLimit(1).truncationMode(.middle).help(tag).textSelection(.enabled)
                                let digest = session.imageDigests[tag] ?? ""
                                Text(session.backend == .offline ? "Alpine Linux 3.22.8  ·  arm64  ·  Bundled" :
                                     session.runtime(instance).label + "  ·  " + String(digest.prefix(19)))
                                    .foregroundColor(.muted).font(.callout).lineLimit(1).help(digest)
                            }
                            Spacer()
                            if let target = session.target(instance) {
                                Button("Inspect") { inspect = Inspection(tag: tag, target: target) }.disabled(busy)
                            }
                            Button(tag == session.selection ? "Open workspace" : "Use in workspace") { select(tag) }
                                .buttonStyle(ActionStyle()).disabled(busy)
                        }.padding(20)
                        Rule()
                    }
                    Text(help).foregroundColor(.muted).padding(22).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }.panel()
        .sheet(item: $archive) { file in
            ImportPanel(archive: file, tags: session.tags) { tag in
                guard session.backend == .managed, let guest = session.managed?.guest else { return }
                query = ""
                changes.add(file, tag: tag, to: guest, session: session)
            }
        }
        .sheet(item: $inspect) { details in
            ImageDetails(tag: details.tag, target: details.target, changes: changes)
        }
        .alert("Cannot open the archive", isPresented: .init(get: { fileError != nil }, set: { if !$0 { fileError = nil } })) {
            Button("OK") { fileError = nil }
        } message: { Text(fileError ?? "") }
    }

    private func open() {
        let panel = NSOpenPanel()
        panel.title = "Choose a trusted Linux filesystem"
        panel.message = "Select an ARM64 Linux root filesystem tar or tar.gz up to 512 MiB."
        panel.prompt = "Review"
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do { archive = try ImageArchive(url) }
        catch { fileError = error.localizedDescription }
    }
}

private struct ImportPanel: View {
    let archive: ImageArchive
    let tags: [String]
    let add: (String) -> Void
    @State private var tag = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Import into Bolt Linux").font(.title2.bold())
            Label(archive.name, systemImage: "archivebox").lineLimit(2).truncationMode(.middle)
            Text(ByteCountFormatter.string(fromByteCount: archive.bytes, countStyle: .file) +
                 "  ·  ARM64 root filesystem  ·  Private disk").foregroundColor(.secondary)
            TextField("New local tag, such as tools:dev", text: $tag).textFieldStyle(.roundedBorder)
            if tags.contains(tag) {
                Text("This tag is already in use. Choose a new tag.").foregroundColor(.danger)
            } else {
                Text("Start with a letter or number. Tags may contain dots, colons, hyphens and underscores.")
                    .foregroundColor(.secondary)
            }
            Text("Only import archives you trust. The file will be copied into the VM. Importing an image does not run it.")
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Import image") { dismiss(); add(tag) }.buttonStyle(ActionStyle())
                    .disabled(!ManagedGuest.validTag(tag) || tags.contains(tag))
            }
        }.fixedSize(horizontal: false, vertical: true).padding(25).frame(width: 470)
    }
}

private struct ImageDetails: View {
    let tag: String
    let target: RuntimeTarget
    @ObservedObject var changes: ServiceChanges
    @State private var content = ""
    @State private var error: String?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 13) {
            Text(tag).font(.title2.bold()).lineLimit(1).truncationMode(.middle)
            Text("Image settings can contain secrets. Check before sharing.").foregroundColor(.muted)
            if let error {
                Text(verbatim: error).foregroundColor(.danger).textSelection(.enabled)
                Spacer()
            } else if content.isEmpty {
                ProgressView("Reading image settings…").frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    Text(verbatim: content).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(14)
                }.panel()
            }
            HStack {
                CopyTool(text: content, labeled: true)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.padding(23).frame(width: 600, height: 480)
        .task {
            do {
                let response = try await changes.query(.inspectImage(tag), on: target)
                let object = try JSONSerialization.jsonObject(with: Data(response.utf8))
                let data = try JSONSerialization.data(withJSONObject: object, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
                content = String(decoding: data, as: UTF8.self)
            } catch {
                if !Task.isCancelled { self.error = error.localizedDescription }
            }
        }
    }
}
