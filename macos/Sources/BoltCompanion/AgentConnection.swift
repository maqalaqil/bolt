import SwiftUI

/// Only the desktop can change client settings. The MCP tool surface has no registration API.
struct AgentConnection: View {
    @State private var client = "codex"
    @State private var message = ""
    @State private var busy = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("MCP Code Mode", systemImage: "chevron.left.forwardslash.chevron.right")
                .font(.headline)
            Text("Connect an agent to Bolt Linux with read-only access. Bolt updates the selected client’s settings.")
                .font(.callout).foregroundColor(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                Picker("Agent", selection: $client) {
                    Text("Codex").tag("codex")
                    Text("Cursor").tag("cursor")
                    Text("Claude Desktop").tag("claude")
                    Text("VS Code").tag("vscode")
                }.labelsHidden().onChange(of: client) { _ in message = "" }
                Button("Connect") { update(true) }
                Button("Disconnect") { update(false) }
            }.disabled(busy)
            if !message.isEmpty {
                Text(message).font(.callout).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func update(_ enable: Bool) {
        let executable = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/bolt-mcp")
        let args = [enable ? "--connect" : "--disconnect", client]
        busy = true
        message = "Updating client settings…"
        Task {
            message = await Task.detached {
                let task = Process()
                let pipe = Pipe()
                task.executableURL = executable
                task.arguments = args
                task.standardOutput = pipe
                task.standardError = pipe
                task.standardInput = FileHandle.nullDevice
                do {
                    try task.run()
                    let data = pipe.fileHandleForReading.readDataToEndOfFile()
                    task.waitUntilExit()
                    let result = String(decoding: data.prefix(400), as: UTF8.self)
                    return result.isEmpty ? "Could not update client settings." : result.trimmingCharacters(in: .whitespacesAndNewlines)
                } catch {
                    return "Could not start MCP Code Mode. Reinstall the complete Bolt app."
                }
            }.value
            busy = false
        }
    }
}
