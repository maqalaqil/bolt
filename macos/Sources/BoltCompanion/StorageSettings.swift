import BoltBridge
import SwiftUI

/// Disk and swap of Bolt Linux. The helper keeps them, so the command line and
/// the app always show the same values.
struct StorageSettings: View {
    private let guest = try? ManagedGuest.bundled()
    @State private var saved: EngineSizes?
    @State private var sizes = EngineSizes()
    @State private var problem: String?

    var body: some View {
        Section("Storage") {
            if let saved {
                Picker("Largest disk size", selection: $sizes.disk) {
                    ForEach(saved.choices, id: \.self) { Text("\($0) GiB").tag($0) }
                }
                Stepper("Swap  ·  \(sizes.swap == 0 ? "Off" : "\(sizes.swap) GiB")", value: $sizes.swap,
                        in: 0...EngineSizes.mostSwap)
                Text("The disk only uses the space that Linux needs and returns it when you remove images. Growing keeps all images and volumes. It cannot shrink, and Bolt versions before 0.3.0-dev.21 cannot open a disk that is not 4 GiB. Both apply the next time Bolt Linux starts.")
                    .font(.callout).foregroundStyle(.secondary)
                if sizes != saved {
                    HStack {
                        Button("Cancel") { sizes = saved; problem = nil }
                        Button("Save") { save() }
                    }
                }
            }
            if let problem { Text(verbatim: problem).foregroundStyle(Color.danger).textSelection(.enabled) }
            Button("Show data folder in Finder") {
                if let guest { NSWorkspace.shared.open(guest.directory) }
            }.disabled(guest == nil)
        }
        .task { await load() }
    }

    private func load() async {
        guard let guest else { return }
        do {
            let found = try await Task.detached { try guest.sizes() }.value
            saved = found
            sizes = found
        } catch { problem = error.localizedDescription }
    }

    private func save() {
        guard let guest else { return }
        let wanted = sizes
        Task {
            do {
                try await Task.detached { try guest.save(wanted) }.value
                saved = wanted
                problem = nil
            } catch { problem = error.localizedDescription }
        }
    }
}
