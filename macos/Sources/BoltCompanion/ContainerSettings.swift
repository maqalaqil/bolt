import SwiftUI
import BoltBridge

struct PolicyField: View {
    @Binding var value: String
    private var kind: String { value.hasPrefix("on-failure") ? "on-failure" : value }
    var body: some View {
        Picker("Restart policy", selection: Binding(get: { kind }, set: { value = $0 })) {
            Text("Never").tag("no")
            Text("On failure").tag("on-failure")
            Text("Always").tag("always")
            Text("Unless stopped").tag("unless-stopped")
        }
        if kind == "on-failure" {
            TextField("Maximum retries", text: Binding(get: {
                value.split(separator: ":").dropFirst().first.map(String.init) ?? ""
            }, set: { value = $0.isEmpty ? "on-failure" : "on-failure:" + $0 }), prompt: Text("Unlimited"))
        }
    }
}

struct LaunchPanel: View {
    @Binding var launch: ContainerLaunch
    let managed: Bool
    let section: String

    private func lines(_ name: String, _ hint: String, _ value: Binding<String>) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(name).font(.headline)
            TextEditor(text: value).font(.system(.body, design: .monospaced))
                .frame(height: 70).padding(5).background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 6))
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.line)).accessibilityLabel(name)
            Text(hint).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }
    }

    var body: some View {
        Form {
            switch section {
            case "Process":
                Section {
                    TextField("Hostname", text: $launch.settings.hostname, prompt: Text("bolt"))
                    TextField("User and group", text: $launch.settings.user, prompt: Text("Image default or user:group"))
                    TextField("Working directory", text: $launch.settings.workdir, prompt: Text("/app"))
                    Toggle("Prevent programs from gaining new privileges", isOn: $launch.settings.secure)
                }
                lines("Environment", "One NAME=value per line. Avoid secrets. Arguments may be visible to local processes.", $launch.settings.environment)
            case "Network & storage":
                Section {
                    Picker("Network", selection: $launch.settings.network) {
                        Text("Offline").tag("none")
                        Text("Loopback").tag("loopback")
                        if !managed {
                            Text("Bridge").tag("bridge")
                            Text("Outbound (slirp)").tag("slirp")
                        }
                    }
                    if managed {
                        Text("Loopback connects processes in this container only. The managed VM has no host port forwarding or shared Mac folders.")
                            .font(.callout).foregroundStyle(.secondary)
                    } else {
                        lines("TCP ports", "One host:container pair per line, such as 8080:80. A single port chooses a free port on the Linux guest.", $launch.settings.ports)
                    }
                }
                lines("Persistent volumes", (managed
                      ? "One name:/path per line, such as data:/mnt. Named volumes stay in the VM after stop."
                      : "One data:/mnt or /linux/source:/path per line. Use Linux guest paths.")
                      + " Add :ro to prevent writes. On read-only roots, target directories must already exist.", $launch.settings.mounts)
            case "Resources":
                Section {
                    TextField("Writable layer (MiB)", text: $launch.settings.scratch, prompt: Text("128"))
                        .disabled(launch.readOnly)
                    Text(launch.readOnly ? "Turn off Read-only filesystem in General to allow temporary writes." : "Temporary files disappear when this container stops.")
                        .font(.callout).foregroundStyle(.secondary)
                }
                if managed {
                    Section("Bolt Linux") {
                        Text("CPU and memory are shared by all containers in this VM. Set the VM budget in Bolt Settings → Resources. Per-container cgroup limits require a Linux host with delegated controllers.")
                            .foregroundStyle(.secondary)
                    }
                } else {
                    Section("Delegated cgroup v2 limits") {
                        TextField("CPU cores", text: $launch.settings.cpus, prompt: Text("No limit"))
                        TextField("Memory (MiB)", text: $launch.settings.memory, prompt: Text("No limit"))
                        TextField("Task limit", text: $launch.settings.pids, prompt: Text("No limit"))
                        Text("If the guest cannot enforce the requested limits, the container will not start.").font(.callout).foregroundStyle(.secondary)
                    }
                }
            default:
                Section {
                    PolicyField(value: $launch.settings.restart)
                    Text("An explicit stop always ends the container.").font(.callout).foregroundStyle(.secondary)
                }
                Section("Health check") {
                    TextField("Shell command", text: $launch.settings.health, prompt: Text("test -f /tmp/ready"))
                    TextField("Interval (seconds)", text: $launch.settings.interval, prompt: Text("Default"))
                    TextField("Failure threshold", text: $launch.settings.retries, prompt: Text("Default"))
                    Text("Runs inside the container. An unhealthy result alone does not trigger a restart.").font(.callout).foregroundStyle(.secondary)
                }
            }
        }.formStyle(.grouped)
    }
}

struct ContainerSettings: View {
    let info: ContainerInfo
    let canLaunch: Bool
    let save: (String) -> Void
    let new: () -> Void
    @State private var policy: String
    @Environment(\.dismiss) private var dismiss

    init(info: ContainerInfo, canLaunch: Bool, save: @escaping (String) -> Void, new: @escaping () -> Void) {
        self.info = info
        self.canLaunch = canLaunch
        self.save = save
        self.new = new
        _policy = State(initialValue: info.restartPolicy ?? "no")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Container settings").font(.title2.bold())
            Text("\(info.name)  ·  \(info.image)  ·  \(info.id.prefix(12))").lineLimit(1).truncationMode(.middle).foregroundStyle(.secondary)
            Form {
                Section("Lifecycle") {
                    if info.status == "running", info.restartPolicy != nil {
                        PolicyField(value: $policy)
                        Text(LaunchSettings.validPolicy(policy) ? "Applies on next exit. Previous retries count toward the limit. Stopping explicitly ends the container." : "Use a positive retry count or leave it blank.")
                            .foregroundColor(LaunchSettings.validPolicy(policy) ? .secondary : .danger)
                    } else {
                        Text("Live changes require a running container on Bolt dev.19 or later.")
                    }
                    LabeledContent("Restarts", value: String(info.restarts))
                    LabeledContent("Health", value: info.health ?? "No health check")
                }
                Section("Configuration") {
                    LabeledContent("Network", value: info.network)
                    LabeledContent("TCP ports", value: info.ports.isEmpty ? "None" : info.ports.joined(separator: "\n"))
                    LabeledContent("Root filesystem", value: info.readOnly ? "Read only" : "Temporary writes")
                    if let mb = info.scratchMb, !info.readOnly { LabeledContent("Writable layer", value: "\(mb) MiB") }
                    if let n = info.mountCount { LabeledContent("Mounts", value: String(n)) }
                    if let n = info.envCount { LabeledContent("Environment entries", value: String(n)) }
                    if let n = info.cpus { LabeledContent("CPU quota", value: String(n)) }
                    if let n = info.memoryMb { LabeledContent("Memory limit", value: "\(n) MiB") }
                    if let n = info.pidsLimit { LabeledContent("Task limit", value: String(n)) }
                }
            }.formStyle(.grouped)
            Text("Start a new container from this image to change launch settings. The original stays running. Commands, variables, mounts and ports are not copied.")
                .foregroundStyle(.secondary).font(.callout).fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("New from image…") { new(); dismiss() }.disabled(!canLaunch)
                    .help(canLaunch ? "Review a separate launch" : "Check that the engine is ready and this image is still available.")
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Apply policy") { dismiss(); save(policy) }
                    .disabled(info.status != "running" || info.restartPolicy == nil || policy == info.restartPolicy || !LaunchSettings.validPolicy(policy))
                    .buttonStyle(.borderedProminent)
            }
        }.padding(22).frame(width: 530, height: 545)
    }
}
