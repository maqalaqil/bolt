import AppKit
import SwiftUI
import BoltBridge

struct Console: View {
    let output: String
    let outcome: Outcome?
    let elapsed: Double?
    let started: Date?
    let hint: String
    let fontSize: CGFloat
    let onClear: (() -> Void)?
    @State private var copied = false

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 13) {
                Label("Output", systemImage: "terminal").font(.headline)
                if let outcome {
                    HStack(spacing: 6) {
                        Image(systemName: outcome.icon)
                            .foregroundStyle(outcome == .exited(0) ? Color.mint : .white)
                        Text(outcome.title)
                    }.font(.system(size: 12, weight: .medium))
                }
                if let elapsed {
                    Text(String(format: "%.2f s", elapsed)).monospacedDigit().foregroundStyle(.white.opacity(0.7))
                        .help("Elapsed time includes guest startup and job execution.")
                }
                if let started {
                    ProgressView().controlSize(.small)
                    Text(started, style: .timer).monospacedDigit().fixedSize()
                }
                Spacer(minLength: 4)
                if let onClear {
                    Button(action: onClear) { Image(systemName: "trash") }
                        .help("Clear output").accessibilityLabel("Clear output")
                        .disabled(outcome == nil || started != nil)
                }
                Button {
                    NSPasteboard.general.clearContents()
                    copied = NSPasteboard.general.setString(output, forType: .string)
                } label: {
                    Label(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc")
                }
                .help("Copy output").disabled(output.isEmpty)
                .task(id: copied) {
                    guard copied else { return }
                    do { try await Task.sleep(nanoseconds: 1_500_000_000) } catch { return }
                    copied = false
                }
            }
            .font(.callout).buttonStyle(.plain)
            .padding(.horizontal, 16).frame(height: 43)
            .background(Color.white.opacity(0.05))
            Divider().overlay(Color.white.opacity(0.08))
            ScrollView {
                Text(verbatim: output.isEmpty ? hint : output)
                    .textSelection(.enabled).font(.system(size: fontSize, design: .monospaced))
                    .lineSpacing(3)
                    .foregroundStyle(output.isEmpty ? Color.white.opacity(0.65) : Color(red: 0.86, green: 0.97, blue: 0.93))
                    .frame(maxWidth: .infinity, alignment: .topLeading)
                    .padding(16)
            }.id(started)
        }
        .frame(maxWidth: .infinity, minHeight: 145, maxHeight: .infinity)
        .foregroundStyle(.white).background(Color.console, in: RoundedRectangle(cornerRadius: 11))
        .clipShape(RoundedRectangle(cornerRadius: 11))
        .environment(\.colorScheme, .dark)
        .onChange(of: output) { _ in copied = false }
    }
}

struct HistoryRow: View {
    let record: RunRecord
    let show: () -> Void
    @State private var hovered = false

    var body: some View {
        Button(action: show) {
            HStack(alignment: .top, spacing: 8) {
                Image(systemName: record.outcome.icon).foregroundStyle(record.outcome.tone)
                VStack(alignment: .leading, spacing: 4) {
                    Text(verbatim: String(record.job.script.split(whereSeparator: \.isNewline).first ?? "Shell job"))
                        .font(.system(size: 12, weight: .medium, design: .monospaced)).lineLimit(1)
                    HStack(spacing: 3) {
                        Text(record.date, style: .time)
                        Text("·")
                        Text(record.outcome.title)
                    }
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.vertical, 7).padding(.horizontal, 5)
            .background(Color.secondary.opacity(hovered ? 0.12 : 0), in: RoundedRectangle(cornerRadius: 7))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).onHover { hovered = $0 }
        .help("Review this run and its output")
    }
}

struct RunDetail: View {
    @Environment(\.dismiss) private var dismiss
    let record: RunRecord
    let fontSize: CGFloat
    let canRun: Bool
    let restore: (Bool) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Text("Run details").font(.title2.bold())
                Spacer()
                Text(record.date, style: .time).foregroundStyle(.secondary)
            }
            HStack(spacing: 13) {
                Label(record.job.instance.map { "Lima · " + $0 } ?? "Built-in", systemImage: "desktopcomputer")
                Label(record.job.image, systemImage: "shippingbox")
                Label(record.job.readOnly ? "Read-only" : "Disposable writes", systemImage: "internaldrive")
            }
            .lineLimit(1).truncationMode(.middle).font(.callout).foregroundStyle(.secondary)
            ScrollView {
                Text(verbatim: record.job.script).textSelection(.enabled)
                    .font(.system(size: fontSize, design: .monospaced))
                    .frame(maxWidth: .infinity, alignment: .leading).padding(13)
            }
            .frame(height: 110)
            .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 9))
            Console(output: record.output, outcome: record.outcome, elapsed: record.seconds, started: nil,
                    hint: "The job produced no output.", fontSize: fontSize, onClear: nil)
            if !canRun {
                Text("Select the original runtime and load its image to run again.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            HStack {
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button("Use script") { dismiss(); restore(false) }.help("Replace the editor script and root setting")
                Button("Run again") { dismiss(); restore(true) }
                    .buttonStyle(.borderedProminent).disabled(!canRun)
                    .help("Replace the draft and repeat this job on its original runtime and image")
            }
        }
        .padding(22).frame(width: 625, height: 500)
    }
}

struct Preferences: View {
    @AppStorage("bolt.editorSize") private var editorSize = 14
    @AppStorage("bolt.keepHistory") private var keepHistory = true

    var body: some View {
        Form {
            Section("Workspace") {
                Stepper("Editor and output font size: \(editorSize) pt", value: $editorSize, in: 11...22)
                Toggle("Keep recent runs in memory", isOn: $keepHistory)
                Text("Bolt keeps up to 20 scripts and their output until you quit. Turning this off clears recent runs.")
                    .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            Button("Restore defaults") { editorSize = 14; keepHistory = true }
        }.formStyle(.grouped).frame(width: 410, height: 245)
    }
}

struct QuickStart: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 17) {
            Text("Run a Linux job").font(.title.bold())
            step("desktopcomputer", "Choose a runtime", "Built-in starts a clean Alpine VM on Apple Silicon. For your own images, connect to a running Lima instance with Bolt installed.")
            step("chevron.left.forwardslash.chevron.right", "Write a shell script", "Use the starter script or choose Examples. Read-only root blocks file changes. Disable it for temporary writes that disappear on exit.")
            step("play.fill", "Run with ⌘ Return", "Jobs have no external network and a 60-second limit. Output appears when the command finishes. Review or repeat a job from Recent runs.")
            Text("Use trusted scripts only. Keep secrets out of scripts and output, especially with Lima, which puts commands in process arguments.")
                .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Link("Open documentation", destination: guideURL)
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }.padding(25).frame(width: 490)
    }

    private func step(_ icon: String, _ title: String, _ detail: String) -> some View {
        HStack(alignment: .top, spacing: 13) {
            Image(systemName: icon).font(.body.weight(.medium)).foregroundStyle(Color.mintAction).frame(width: 24)
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(.headline)
                Text(detail).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}
