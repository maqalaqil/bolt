import SwiftUI
import BoltBridge

/// A sheet always belongs to the exact runtime and image list that opened it.
struct LaunchRequest: Identifiable {
    let id = UUID()
    let target: RuntimeTarget
    let images: [String]
    let digests: [String: String]
    let initial: ContainerLaunch
}

struct RunContainer: View {
    let request: LaunchRequest
    @ObservedObject var changes: ServiceChanges
    let run: (ContainerLaunch) -> Void
    @State private var launch: ContainerLaunch
    @State private var inspectionError: String?
    @State private var retry = 0
    @State private var section = "General"
    private var optionError: String? {
        do {
            _ = try launch.settings.arguments(readOnly: launch.readOnly, managed: request.target.managed)
            return nil
        } catch { return error.localizedDescription }
    }
    @Environment(\.dismiss) private var dismiss

    init(request: LaunchRequest, changes: ServiceChanges, run: @escaping (ContainerLaunch) -> Void) {
        self.request = request
        self.changes = changes
        self.run = run
        _launch = State(initialValue: request.initial)
    }

    private var valid: Bool {
        optionError == nil && launch.defaults != nil && !changes.busy && (try? launch.action(available: request.images)) != nil
    }

    private var title: some View {
        HStack(spacing: 13) {
            Tile(icon: "cube.fill", size: 42)
            VStack(alignment: .leading, spacing: 4) {
                Text("Run container").font(.system(size: 22, weight: .bold)).kerning(-0.4)
                Text("Native CLI · " + request.target.title).font(.callout).foregroundColor(.muted)
            }
            Spacer()
            Label(launch.settings.network == "none" ? "Offline" : launch.settings.network.capitalized, systemImage: launch.settings.network == "none" ? "network.slash" : "network").foregroundColor(.muted).font(.callout)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 17) {
            title
            Picker("Container settings", selection: $section) {
                ForEach(["General", "Process", "Network & storage", "Resources", "Lifecycle"], id: \.self) { Text($0).tag($0) }
            }.pickerStyle(.segmented).labelsHidden()
            Group {
                if section == "General" { ScrollView { general.padding(3) } }
                else { LaunchPanel(launch: $launch, managed: request.target.managed, section: section) }
            }.frame(maxWidth: .infinity, maxHeight: .infinity)
            if let optionError { Text(optionError).foregroundColor(.danger).font(.callout) }
            Rule()
            footer
        }.padding(22).frame(width: 610, height: 568)
            .background(Color.base).foregroundColor(.title).tint(.accentInk)
            .task(id: "\(launch.image)/\(retry)") { await inspect(launch.image) }
    }

    private var general: some View {
        VStack(alignment: .leading, spacing: 15) {
            VStack(alignment: .leading, spacing: 7) {
                Text("Image").font(.headline)
                Picker("Image", selection: Binding(get: { launch.image }, set: { value in
                    guard value != launch.image else { return }
                    inspectionError = nil
                    launch.select(value)
                })) {
                    ForEach(request.images, id: \.self) { tag in Text(verbatim: tag).tag(tag) }
                }.labelsHidden().controlSize(.large).lineLimit(1).truncationMode(.middle)
                    .frame(maxWidth: .infinity, alignment: .leading).help(launch.image)
            }
            VStack(alignment: .leading, spacing: 7) {
                Text("Container name").font(.headline)
                HStack(spacing: 8) {
                    TextField("Container name", text: $launch.name)
                        .textFieldStyle(.roundedBorder).controlSize(.large)
                    Tool("shuffle", "Generate a new name") { launch.generateName() }
                }
                if !launch.validName {
                    Text("Use up to 128 letters, numbers, dots, underscores or hyphens. Start with a letter or number.")
                        .font(.callout).foregroundColor(.danger).fixedSize(horizontal: false, vertical: true)
                }
            }
            commandOptions
            Toggle("Read-only filesystem", isOn: $launch.readOnly).toggleStyle(.checkbox)
                .help("Turn this off for temporary writes. Changes disappear when the container stops.")
        }
    }

    private var footer: some View {
            HStack(spacing: 12) {
                Text(request.target.managed ? "Quitting Bolt stops this container." :
                     "This container can keep running after you quit Bolt.")
                    .foregroundColor(.muted).font(.callout).fixedSize(horizontal: false, vertical: true)
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction).controlSize(.large)
                Button {
                    guard valid else { return }
                    dismiss()
                    run(launch)
                } label: {
                    Label("Run", systemImage: "play.fill")
                }.buttonStyle(ActionStyle()).disabled(!valid)
            }
    }

    @ViewBuilder private var commandOptions: some View {
        if let settings = launch.defaults {
            VStack(alignment: .leading, spacing: 10) {
                Picker("Command", selection: $launch.mode) {
                    ForEach(launch.modes, id: \.self) { mode in Text(mode.rawValue).tag(mode) }
                }.pickerStyle(.segmented).controlSize(.large).labelsHidden()
                switch launch.mode {
                case .imageCommand:
                    Text("Use the startup command saved in this image.").foregroundColor(.muted)
                    ScrollView {
                        Text(verbatim: settings.preview).textSelection(.enabled).lineSpacing(3)
                            .font(.system(size: 12, design: .monospaced))
                            .frame(maxWidth: .infinity, alignment: .leading).padding(11)
                    }.frame(height: 84).panel(.rail)
                case .keepRunning:
                    Text(settings.configured ? "Replace the image command with a clock that prints to Logs every five seconds." :
                         "This image has no startup command. Bolt will print the time in Logs every five seconds until you stop the container.")
                        .foregroundColor(.bodyText).fixedSize(horizontal: false, vertical: true)
                    Text("Requires /bin/sh, date and sleep in the image.").foregroundColor(.muted).font(.callout)
                    DisclosureGroup("Show command") {
                        Text(verbatim: ContainerLaunch.clock).font(.system(size: 12, design: .monospaced))
                            .lineSpacing(3).textSelection(.enabled).foregroundColor(.bodyText)
                            .padding(11).frame(maxWidth: .infinity, alignment: .leading).panel(.rail)
                    }
                case .custom:
                    ShellEditor(script: $launch.command, editable: true, pointSize: 13).frame(height: 91)
                        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.line).allowsHitTesting(false))
                    Text(launch.validCommand ? "Runs with /bin/sh -ec. The container exits when this command finishes." :
                            "Enter a shell command up to 16 KiB without null characters.")
                        .foregroundColor(launch.validCommand ? .muted : .danger)
                        .font(.callout).fixedSize(horizontal: false, vertical: true)
                }
            }
        } else if let inspectionError {
            VStack(alignment: .leading, spacing: 8) {
                Text("Could not verify the image command.").font(.headline)
                Text(verbatim: inspectionError).lineLimit(3).foregroundColor(.danger)
                Button("Try again") { self.inspectionError = nil; retry += 1 }
            }.frame(minHeight: 117)
        } else {
            ProgressView("Reading image settings…").frame(maxWidth: .infinity, minHeight: 117)
        }
    }

    @MainActor private func inspect(_ image: String) async {
        do {
            let (settings, _) = try await changes.inspect(image, expectedID: request.digests[image], on: request.target)
            try Task.checkCancellation()
            launch.accept(settings, for: image)
        } catch {
            guard !Task.isCancelled, launch.image == image else { return }
            inspectionError = error.localizedDescription
        }
    }
}
