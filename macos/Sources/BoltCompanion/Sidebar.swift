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
            .padding(.horizontal, 12).frame(height: 37)
            .background(selected ? Color.jade.opacity(0.12) : Color.muted.opacity(hovering ? 0.1 : 0),
                        in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .contentShape(Rectangle())
        }.buttonStyle(.plain).onHover { hovering = $0 }.accessibilityAddTraits(selected ? .isSelected : [])
    }
}

struct Sidebar: View {
    @ObservedObject var session: Session
    @Binding var page: Page
    @Binding var showRuntime: Bool
    let help: () -> Void
    let load: (Example) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Brand().padding(.leading, 5).padding(.top, 36).padding(.bottom, 23)
            ScrollView(showsIndicators: false) {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(Page.allCases, id: \.self) { item in
                        if item != .services || session.backend == .lima {
                            RailButton(text: item.rawValue, icon: item.icon, selected: page == item,
                                       count: item == .history ? session.history.records.count : nil) { page = item }
                        }
                    }
                    Rule().padding(.horizontal, 11).padding(.vertical, 16)
                    Text("EXAMPLES").font(.system(size: 10.5, weight: .semibold)).tracking(1.1)
                        .foregroundColor(.muted).padding(.leading, 13).padding(.bottom, 7)
                    ForEach(Example.allCases) { sample in
                        RailButton(text: sample.rawValue, icon: sample.symbol.0, tint: sample.symbol.1) {
                            load(sample)
                        }.disabled(session.busy).help("Load \(sample.filename) in the editor")
                    }
                }
            }
            Button { showRuntime = true } label: {
                HStack(spacing: 10) {
                    Image(systemName: "server.rack").font(.system(size: 17))
                        .frame(width: 30, height: 30).foregroundColor(.bodyText)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(session.backend == .offline ? "Built-in" : "Lima")
                            .font(.system(size: 13, weight: .semibold))
                        HStack(spacing: 5) {
                            Circle().fill(session.busy ? Color.amber : session.ready ? .jade : .muted)
                                .frame(width: 6, height: 6)
                            Text(session.busy ? "Busy" : session.ready ? "Ready" : "Set up runtime")
                                .font(.system(size: 11.5, weight: .medium)).foregroundColor(.muted)
                        }
                    }
                    Spacer()
                    Image(systemName: "chevron.up.chevron.down").font(.system(size: 10)).foregroundColor(.muted)
                }
                .padding(.horizontal, 11).frame(height: 59).panel(.base.opacity(0.65))
                .contentShape(Rectangle())
            }.buttonStyle(.plain).disabled(session.busy).help("Choose or configure a runtime")
            HStack(spacing: 2) {
                if #available(macOS 14, *) {
                    SettingsLink {
                        Image(systemName: "gearshape").font(.system(size: 15)).frame(width: 29, height: 29)
                    }.buttonStyle(.plain).accessibilityLabel("Settings").help("Settings (⌘,)")
                } else {
                    Tool("gearshape", "Settings (⌘,)") {
                        NSApp.sendAction(Selector(("showSettingsWindow:")), to: nil, from: nil)
                    }
                }
                Tool("questionmark.circle", "Quick start", action: help)
                Spacer()
                Text(OfflineGuest.version.replacingOccurrences(of: "Bolt ", with: "v"))
                    .font(.system(size: 10.5, design: .monospaced)).lineLimit(1)
            }.foregroundColor(.muted).padding(.horizontal, 4).frame(height: 53)
        }
        .padding(.horizontal, 13).frame(width: 219).background(Color.rail)
    }
}

struct RuntimeSettings: View {
    @ObservedObject var session: Session
    @Binding var instance: String
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Label("Runtime", systemImage: "server.rack").font(.title2.bold())
            Picker("Runtime", selection: $session.backend) {
                Text("Built-in").tag(Backend.offline)
                Text("Lima").tag(Backend.lima)
            }.pickerStyle(.segmented).labelsHidden().disabled(session.busy)
            if session.backend == .offline {
                Text("Every job starts in a new Alpine Linux VM. It has two virtual CPUs, 512 MiB of memory, no network and no shared Mac folders.")
            } else if session.available {
                Text("Connect to a running Lima VM with Bolt installed. The script will appear in the Lima command’s arguments.")
                HStack {
                    TextField("Lima instance", text: $instance)
                        .textFieldStyle(.roundedBorder).onChange(of: instance) { _ in session.reset() }
                        .onSubmit { session.connect(instance: instance) }
                    Button(session.version.isEmpty ? "Connect" : "Refresh images") { session.connect(instance: instance) }
                        .disabled(instance.isEmpty)
                }.disabled(session.busy)
            }
            if let notice = session.notice {
                Text(notice).foregroundColor(.secondary).textSelection(.enabled)
                if !session.available { Button("Check again") { session.reset() } }
            }
            if session.busy {
                HStack { ProgressView().controlSize(.small); Text("Connecting…"); Button("Cancel") { session.cancel() } }
            } else if session.ready {
                Label(session.version, systemImage: "checkmark.circle.fill").foregroundColor(.jade)
            }
            HStack {
                Link("Installation guide", destination: guideURL)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.fixedSize(horizontal: false, vertical: true).padding(26).frame(width: 445)
    }
}
