import SwiftUI
import BoltBridge

struct Images: View {
    @ObservedObject var session: Session
    @ObservedObject var changes: ServiceChanges
    let instance: String
    let configure: () -> Void
    let run: (String) -> Void
    let select: (String) -> Void
    @State private var query = ""
    @State private var archive: ImageArchive?
    @State private var inspect: Inspection?
    @State private var fileError: String?

    private struct Inspection: Identifiable {
        let id = UUID()
        let tag: String
        let digest: String?
        let target: RuntimeTarget
    }

    private var matches: [String] {
        session.tags.filter {
            query.isEmpty || $0.localizedCaseInsensitiveContains(query) ||
                session.imageDigests[$0]?.localizedCaseInsensitiveContains(query) == true
        }
    }
    private var busy: Bool { changes.busy || session.busy }
    private var help: String {
        if session.connecting { return "Connecting to Linux…" }
        if session.tags.isEmpty { return session.notice ?? "Connect to a runtime to load images." }
        if matches.isEmpty { return "No matching images." }
        switch session.backend {
        case .offline: return "Isolated Linux uses a fresh Alpine image for every job. Choose Bolt Linux in Runtime to add images."
        case .managed: return "Import a trusted ARM64 root filesystem (.tar or .tar.gz) up to 512 MiB. Your images stay on this Mac when you quit Bolt."
        case .lima: return "Import images in your Lima VM, then refresh the list."
        }
    }

    var body: some View {
        VStack(spacing: 13) {
            HStack(spacing: 13) {
                HStack(spacing: 10) {
                    Image(systemName: "magnifyingglass").foregroundColor(.muted)
                    TextField("Search by image or digest", text: $query).textFieldStyle(.plain)
                    if !query.isEmpty { Tool("xmark.circle", "Clear search") { query = "" } }
                }.padding(.horizontal, 13).frame(height: 39).panel()
                if busy { ProgressView().controlSize(.small) }
                if session.backend != .offline && !session.version.isEmpty {
                    Tool("arrow.clockwise", "Refresh images (⌘R)", caption: "Refresh") {
                        session.refreshImages(instance: instance)
                    }.disabled(busy).keyboardShortcut("r", modifiers: .command)
                }
                if session.backend == .managed && !session.version.isEmpty {
                    Button(action: open) {
                        Label("Import archive…", systemImage: "square.and.arrow.down")
                    }.controlSize(.large).disabled(busy)
                } else {
                    Button("Runtime settings", action: configure).controlSize(.large).disabled(busy)
                }
            }
            if matches.isEmpty {
                VStack(spacing: 13) {
                    GuestStack()
                    Text(session.connecting ? "Loading images" : session.tags.isEmpty ? "No local images" : "No matching images")
                        .font(.title2.bold())
                    if !query.isEmpty {
                        Button("Clear search") { query = "" }
                    } else if !session.connecting {
                        Text(help).foregroundColor(.muted).multilineTextAlignment(.center).frame(maxWidth: 390)
                        if session.backend == .managed && !session.version.isEmpty {
                            Button("Import archive…", action: open).buttonStyle(ActionStyle()).disabled(busy)
                        } else {
                            Button("Open Runtime", action: configure).buttonStyle(ActionStyle()).disabled(busy)
                        }
                    }
                }.frame(maxWidth: .infinity, maxHeight: .infinity).panel()
            } else {
                VStack(spacing: 0) {
                    HStack {
                        Text("Local images").font(.system(size: 12, weight: .semibold))
                        Spacer()
                        Text(session.runtime(instance).label).font(.callout)
                    }.foregroundColor(.muted).padding(.horizontal, 19).frame(height: 36).background(Color.rail)
                    Rule()
                    ScrollView {
                        LazyVStack(spacing: 0) {
                            ForEach(matches, id: \.self) { tag in
                                row(tag)
                                Rule()
                            }
                        }
                    }
                }.panel()
                Label(help, systemImage: session.backend == .managed ? "internaldrive" : "info.circle")
                    .font(.callout).foregroundColor(.muted).lineSpacing(2)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 4)
            }
        }
        .sheet(item: $archive) { file in
            ImportPanel(archive: file, tags: session.tags) { tag in
                guard session.backend == .managed, let guest = session.managed?.guest else { return }
                query = ""
                changes.add(file, tag: tag, to: guest, session: session)
            }
        }
        .sheet(item: $inspect) { details in
            ImageDetails(tag: details.tag, digest: details.digest, target: details.target, changes: changes)
        }
        .alert("Cannot open the archive", isPresented: .init(get: { fileError != nil }, set: { if !$0 { fileError = nil } })) {
            Button("OK") { fileError = nil }
        } message: { Text(fileError ?? "") }
    }

    private func row(_ tag: String) -> some View {
        let digest = session.imageDigests[tag] ?? ""
        return HStack(spacing: 15) {
            Tile(icon: "shippingbox.fill", size: 38, tone: .sky)
            VStack(alignment: .leading, spacing: 6) {
                Text(verbatim: tag).font(.system(size: 14.5, weight: .semibold))
                    .lineLimit(1).truncationMode(.middle).help(tag).textSelection(.enabled)
                if session.backend == .offline {
                    Text("Alpine Linux 3.22.8  ·  arm64  ·  Bundled").font(.callout).foregroundColor(.muted)
                } else if !digest.isEmpty {
                    Text(verbatim: String(digest.prefix(23))).font(.system(size: 11.5, design: .monospaced))
                        .lineLimit(1).foregroundColor(.muted).help(digest)
                }
            }
            Spacer(minLength: 0)
            if let target = session.target(instance) {
                Button("Inspect") { inspect = Inspection(tag: tag, digest: session.imageDigests[tag], target: target) }.controlSize(.large)
                Button { run(tag) } label: { Label("Run…", systemImage: "play.fill") }
                    .buttonStyle(ActionStyle()).help("Run \(tag) as a container")
                Menu {
                    Button("Open in Scripts") { select(tag) }
                    if !digest.isEmpty {
                        Button("Copy image digest") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(digest, forType: .string)
                        }
                    }
                } label: {
                    Image(systemName: "ellipsis").font(.system(size: 15, weight: .semibold)).frame(width: 26, height: 30)
                }.menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
                    .accessibilityLabel("More actions for \(tag)").help("More image actions")
            } else {
                Button("Open in Scripts") { select(tag) }.buttonStyle(ActionStyle())
            }
        }.padding(.horizontal, 19).frame(height: 77).disabled(busy)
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
    let digest: String?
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
                let (_, response) = try await changes.inspect(tag, expectedID: digest, on: target)
                let object = try JSONSerialization.jsonObject(with: Data(response.utf8))
                let data = try JSONSerialization.data(withJSONObject: object, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
                content = String(decoding: data, as: UTF8.self)
            } catch {
                if !Task.isCancelled { self.error = error.localizedDescription }
            }
        }
    }
}
