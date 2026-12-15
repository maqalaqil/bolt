import SwiftUI
import BoltBridge

/// Each bundled guest hosts one foreground container. Its history consists of
/// in-memory results and cannot be used to reconnect to a stopped guest.
struct BuiltInContainers: View {
    @ObservedObject var session: Session
    let fontSize: CGFloat
    let workspace: () -> Void
    let configure: () -> Void
    let details: (RunRecord) -> Void
    @State private var selectedID: UUID?
    @State private var query = ""
    @State private var follow = true
    @State private var confirmDemo = false
    @State private var confirmSwitch = false

    private var records: [RunRecord] { session.history.records.filter { $0.job.runtime == .isolated } }
    private var record: RunRecord? {
        if let selectedID, let selected = records.first(where: { $0.id == selectedID }) { return selected }
        return session.activeJob == nil ? records.first : nil
    }

    var body: some View {
        VStack(spacing: 12) {
            HStack(spacing: 13) {
                Image(systemName: "desktopcomputer").foregroundColor(.accentInk)
                Text("Isolated Linux").font(.headline)
                if !records.isEmpty && !session.busy {
                    Button("Run live demo…") { confirmDemo = true }.disabled(!session.ready)
                } else {
                    Text("One disposable VM per run").foregroundColor(.muted).lineLimit(1)
                }
                Spacer(minLength: 0)
                Button("Scripts", action: workspace)
                Button("Change runtime…", action: configure).disabled(session.busy)
                    .help("Connect to a persistent VM to run background containers")
            }.padding(.horizontal, 15).frame(height: 48).panel()
            if session.activeJob == nil && records.isEmpty {
                VStack(spacing: 13) {
                    GuestStack()
                    Text("No active container").font(.title2.bold())
                    Text(session.ready ?
                         "Try a 15-second demo. Watch a new line appear every second and use Stop job at any time. Your script stays untouched." :
                         "Choose a runtime to watch a container and read its output.")
                        .foregroundColor(.muted).multilineTextAlignment(.center).lineSpacing(3)
                        .frame(maxWidth: 390).fixedSize(horizontal: false, vertical: true)
                    if session.ready {
                        Button("Run live demo…") { confirmDemo = true }.buttonStyle(ActionStyle())
                    } else {
                        Button("Set up runtime", action: configure).buttonStyle(ActionStyle())
                    }
                    if session.managed != nil {
                        Button("Use Bolt Linux for background containers…") { confirmSwitch = true }
                            .disabled(session.busy)
                    }
                    if !session.rememberRuns { Text("History is off. Open Scripts to see the last output.")
                        .foregroundColor(.muted).font(.callout) }
                }.frame(maxWidth: .infinity, maxHeight: .infinity).panel()
            } else {
                ScrollView {
                    LazyVStack(spacing: 0) {
                        if let job = session.activeJob {
                            Button { selectedID = nil } label: {
                                HStack(spacing: 12) {
                                    ProgressView().controlSize(.small)
                                    Text(session.showingDemo ? "Live logs demo" : job.image).fontWeight(.semibold)
                                    Text(job.readOnly ? "Read only" : "Temporary writes").foregroundColor(.muted)
                                    Spacer()
                                    Text(session.stopping == nil ? "Running" : "Stopping…").foregroundColor(session.stopping == nil ? .healthy : .amber)
                                    if let start = session.started { Text(start, style: .timer).monospacedDigit().fixedSize() }
                                }.padding(.horizontal, 16).frame(height: 43)
                                    .background(record == nil ? Color.accentInk.opacity(0.11) : .clear)
                                    .contentShape(Rectangle())
                            }.buttonStyle(.plain)
                            Rule()
                        }
                        ForEach(records) { item in
                            Button { selectedID = item.id } label: {
                                HStack(spacing: 12) {
                                    Image(systemName: item.outcome.icon).foregroundColor(item.outcome.tone)
                                    Text(verbatim: item.label).font(.system(.body, design: .monospaced)).lineLimit(1)
                                    Spacer()
                                    Text(item.job.image).foregroundColor(.muted)
                                    Text(item.outcome.title).foregroundColor(item.outcome.tone)
                                    Text(item.date, style: .time).foregroundColor(.muted)
                                }.lineLimit(1).padding(.horizontal, 16).frame(height: 42)
                                    .background(record?.id == item.id ? Color.accentInk.opacity(0.11) : .clear)
                                    .contentShape(Rectangle())
                            }.buttonStyle(.plain)
                            Rule()
                        }
                    }
                }
                .frame(height: min(CGFloat(records.count + (session.activeJob == nil ? 0 : 1)) * 44, 146))
                .panel()
                HStack(spacing: 10) {
                    Image(systemName: "magnifyingglass").foregroundColor(.muted)
                    TextField("Search output lines", text: $query).textFieldStyle(.plain)
                    if !query.isEmpty { Tool("xmark.circle", "Clear search") { query = "" } }
                    if let record {
                        Button("Run details…") { details(record) }.disabled(session.busy)
                    } else {
                        Toggle("Follow", isOn: $follow).toggleStyle(.switch).controlSize(.small)
                    }
                }.padding(.horizontal, 15).frame(height: 39).panel()
                Console(output: Service.matchingLines(record?.output ?? session.output, query: query),
                        outcome: record?.outcome, elapsed: record?.seconds,
                        started: record == nil ? session.started : nil, hint: nil, fontSize: fontSize,
                        onClear: nil, follow: follow, emptyMessage: query.isEmpty ? nil : "No matching output lines.")
            }
        }
        .alert("Switch to Bolt Linux?", isPresented: $confirmSwitch) {
            Button("Use Bolt Linux") { if !session.busy { session.backend = .managed } }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("Bolt will start a private Linux VM for background containers. Imported images stay on this Mac. You can switch back to Isolated Linux from Runtime.")
        }
        .alert("Run the live logs demo?", isPresented: $confirmDemo) {
            Button("Run demo") { session.runDemo() }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("A new read-only Alpine container will print the time every second for 15 seconds. It has no network or shared Mac folders. Demo output will replace the current output.")
        }
        .onChange(of: selectedID) { _ in query = "" }
        .onChange(of: session.started) { date in
            if date != nil { selectedID = nil; query = ""; follow = true }
        }
    }
}
