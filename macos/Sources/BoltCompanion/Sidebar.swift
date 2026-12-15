import SwiftUI
import BoltBridge

private extension Example {
    var symbol: (String, Color) {
        switch self {
        case .environment: return ("cpu", .sky)
        case .temporary: return ("doc.badge.plus", .lilac)
        case .isolation: return ("square.3.layers.3d", .jade)
        case .status: return ("exclamationmark.triangle", .amber)
        }
    }
}

private struct RailButton: View {
    let text: String
    let icon: String
    var tint: Color = .muted
    var selected = false
    var count: Int?
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 11) {
                Image(systemName: icon).font(.system(size: 15, weight: .medium))
                    .foregroundColor(selected ? .jade : tint).frame(width: 19)
                Text(text).font(.system(size: 13.5, weight: selected ? .semibold : .medium))
                    .foregroundColor(selected ? .jade : .bodyText).lineLimit(1)
                Spacer(minLength: 0)
                if let count, count > 0 {
                    Text("\(count)").font(.system(size: 11, weight: .medium)).monospacedDigit()
                        .foregroundColor(.muted).padding(.horizontal, 6).frame(height: 19)
                        .background(Color.muted.opacity(0.12), in: RoundedRectangle(cornerRadius: 5))
                }
            }
            .padding(.horizontal, 12).frame(height: 39)
            .background(selected ? Color.jade.opacity(0.12) : Color.muted.opacity(hovering ? 0.1 : 0),
                        in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .contentShape(Rectangle())
        }.buttonStyle(.plain).onHover { hovering = $0 }.accessibilityAddTraits(selected ? .isSelected : [])
    }
}

struct Sidebar: View {
    @AppStorage("bolt.lima.instance") private var instance = "bolt"
    @ObservedObject var session: Session
    @Binding var page: Page
    @Binding var showRuntime: Bool
    let help: () -> Void
    let load: (Example) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Brand().padding(.leading, 5).padding(.top, 33).padding(.bottom, 20)
            ScrollView(showsIndicators: false) {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(Page.allCases, id: \.self) { item in
                        RailButton(text: item.rawValue, icon: item.icon, selected: page == item,
                                   count: item == .history ? session.history.records.count : nil) { page = item }
                    }
                    RailButton(text: "Runtime", icon: "slider.horizontal.3") { showRuntime = true }
                        .disabled(session.busy)
                    Rule().padding(.horizontal, 11).padding(.vertical, 12)
                    Text("STARTER SCRIPTS").font(.system(size: 10.5, weight: .semibold)).tracking(1.1)
                        .foregroundColor(.muted).padding(.leading, 13).padding(.bottom, 7)
                    ForEach(Example.allCases) { sample in
                        RailButton(text: sample.rawValue, icon: sample.symbol.0, tint: sample.symbol.1) {
                            load(sample)
                        }.disabled(session.busy).help("Load \(sample.filename) in the editor")
                    }
                }
            }
            RailButton(text: "Quick start", icon: "book", action: help)
                .padding(.vertical, 5)
            Button { showRuntime = true } label: {
                HStack(spacing: 10) {
                    Image(systemName: "server.rack").font(.system(size: 17))
                        .frame(width: 30, height: 30).foregroundColor(.bodyText)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(session.runtime(instance).label)
                            .font(.system(size: 13, weight: .semibold)).lineLimit(1).truncationMode(.middle)
                        HStack(spacing: 5) {
                            Circle().fill(session.busy ? Color.amber : session.ready ? .jade : .muted)
                                .frame(width: 6, height: 6)
                            Text(session.starting ? "Starting…" : session.busy ? "Busy" : session.ready ? "Ready" : "Set up runtime")
                                .font(.system(size: 11.5, weight: .medium)).foregroundColor(.muted)
                        }
                    }
                    Spacer()
                    Image(systemName: "chevron.up.chevron.down").font(.system(size: 10)).foregroundColor(.muted)
                }
                .padding(.horizontal, 11).frame(height: 59).panel()
                .contentShape(Rectangle())
            }.buttonStyle(.plain).disabled(session.busy).help("Choose or configure a runtime")
            HStack(spacing: 2) {
                if #available(macOS 14, *) {
                    SettingsLink {
                        Label("Settings", systemImage: "gearshape")
                            .font(.system(size: 12.5, weight: .medium)).frame(minHeight: 29)
                    }.buttonStyle(.plain).accessibilityLabel("Settings").help("Settings (⌘,)")
                } else {
                    Tool("gearshape", "Settings (⌘,)", caption: "Settings") {
                        NSApp.sendAction(Selector(("showSettingsWindow:")), to: nil, from: nil)
                    }
                }
                Spacer()
                Text(OfflineGuest.version.replacingOccurrences(of: "Bolt ", with: "v"))
                    .font(.system(size: 10.5, design: .monospaced)).lineLimit(1)
            }.foregroundColor(.muted).padding(.horizontal, 11).frame(height: 49)
        }
        .padding(.horizontal, 13).frame(width: 224).background(Color.rail)
    }
}

struct RuntimeSettings: View {
    @ObservedObject var session: Session
    @ObservedObject var changes: ServiceChanges
    @Binding var instance: String
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text("Choose a runtime").font(.title2.bold())
            Text("Your runtime determines which images and containers are available.")
                .foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            Picker("Runtime", selection: $session.backend) {
                Text("Bolt Linux").tag(Backend.managed)
                Text("Isolated Linux").tag(Backend.offline)
                Text("Lima").tag(Backend.lima)
            }.pickerStyle(.segmented).labelsHidden().disabled(session.busy || changes.busy)
            if session.backend == .managed {
                VStack(alignment: .leading, spacing: 10) {
                    Label("Bolt Linux", systemImage: "server.rack").font(.headline)
                    Text("Run scripts and background containers without downloads or setup. This VM has 2 CPUs, 1 GiB of memory, no network and no shared Mac folders.")
                    Text("Closing the window or switching runtimes keeps containers running. Quitting Bolt stops them. Imported images stay on a private disk that grows up to 4 GiB.")
                        .foregroundColor(.secondary)
                    if !session.version.isEmpty {
                        Button("Refresh images") { session.refreshImages(instance: instance) }
                            .disabled(session.busy || changes.busy)
                    } else if !session.busy && session.managed != nil {
                        Button("Try again") { session.reset() }.disabled(changes.busy)
                    }
                }.fixedSize(horizontal: false, vertical: true)
            } else if session.backend == .offline {
                VStack(alignment: .leading, spacing: 10) {
                    Label("Offline Alpine Linux", systemImage: "shippingbox").font(.headline)
                    Text("Each script gets a fresh virtual machine with 2 CPUs and 512 MiB of memory. It has no network or shared Mac folders. The VM disappears when the job finishes.")
                        .fixedSize(horizontal: false, vertical: true)
                    Text("Choose Bolt Linux to import images or run background containers.").foregroundColor(.secondary)
                }
            } else if session.available {
                Text("Enter the name of a running Lima VM with Bolt installed. Scripts can appear in the Lima command’s arguments.")
                    .fixedSize(horizontal: false, vertical: true)
                HStack {
                    TextField("Lima instance", text: $instance)
                        .textFieldStyle(.roundedBorder).onChange(of: instance) { _ in session.reset() }
                        .onSubmit { session.connect(instance: instance) }
                    Button(session.version.isEmpty ? "Connect" : "Refresh images") { session.connect(instance: instance) }
                        .disabled(instance.isEmpty)
                }.disabled(session.busy || changes.busy)
            }
            if let notice = session.notice {
                Text(notice).foregroundColor(.secondary).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if !session.available && session.backend != .managed { Button("Check again") { session.reset() } }
            }
            if session.busy {
                HStack {
                    ProgressView().controlSize(.small)
                    Text(session.starting ? "Starting Bolt Linux…" : "Connecting…")
                    if !session.starting { Button("Cancel") { session.cancel() } }
                }
            } else if session.ready {
                Label("Ready · \(session.version)", systemImage: "checkmark.circle.fill")
                    .foregroundColor(.jade).lineLimit(1)
            } else if !session.output.isEmpty {
                Text(verbatim: String(session.output.prefix(300))).textSelection(.enabled)
                    .font(.callout).foregroundColor(.danger).lineLimit(5)
            }
            HStack {
                Link("Installation guide", destination: guideURL)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.fixedSize(horizontal: false, vertical: true).padding(26).frame(width: 475)
    }
}
