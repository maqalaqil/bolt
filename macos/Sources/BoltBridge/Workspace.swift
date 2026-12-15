import Foundation

/// A short, read-only demonstration that never replaces the editor draft.
public enum LiveDemo {
    public static let script = """
    echo "Hello from Bolt!"
    step=1
    while test "$step" -le 15; do
        printf 'Step %02d/15    %s UTC\\n' "$step" "$(date -u +%H:%M:%S)"
        sleep 1
        step=$((step + 1))
    done
    echo "Demo finished"
    """
}

public enum Example: String, CaseIterable, Identifiable {
    case environment = "Environment"
    case temporary = "Temporary file"
    case isolation = "Clean filesystem"
    case status = "Exit codes"
    public var id: Self { self }
    public var filename: String { rawValue.lowercased().replacingOccurrences(of: " ", with: "-") + ".sh" }
    public var readOnly: Bool { self != .temporary }
    public var script: String {
        switch self {
        case .environment:
            return """
            # Inspect the Linux container
            echo "Hello from Bolt!"
            uname -sm
            id
            if test -r /etc/alpine-release; then
                echo "Alpine $(cat /etc/alpine-release)"
            fi
            """
        case .temporary:
            return """
            # This write only lasts for one job
            echo "Temporary data" > /tmp/bolt-example
            cat /tmp/bolt-example
            """
        case .isolation:
            return """
            # Try this after the temporary file example
            test ! -e /tmp/bolt-example
            echo "Clean filesystem confirmed"
            """
        case .status:
            return """
            # A nonzero exit code marks a failed job
            echo "Example error" >&2
            exit 37
            """
        }
    }
}

/// A script is always an in-memory copy. Opening a file never executes it.
public struct Draft: Equatable {
    public private(set) var name: String
    public var script: String
    public var readOnly: Bool
    private var original: String
    public var edited: Bool { script != original }

    public init(name: String = "untitled.sh", script: String = "", readOnly: Bool = true) {
        self.name = name
        self.script = script
        self.original = script
        self.readOnly = readOnly
    }

    public init(_ example: Example) {
        self.init(name: example.filename, script: example.script, readOnly: example.readOnly)
    }

    public enum FileError: LocalizedError {
        case invalid
        public var errorDescription: String? {
            "Choose a UTF-8 text file up to 16 KiB without null characters."
        }
    }

    public init(contentsOf url: URL) throws {
        guard try url.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile == true else { throw FileError.invalid }
        let stream = try FileHandle(forReadingFrom: url)
        defer { try? stream.close() }
        let data = try stream.read(upToCount: 16_385) ?? Data()
        guard data.count <= 16_384, !data.contains(0), let source = String(data: data, encoding: .utf8)
        else { throw FileError.invalid }
        self.init(name: url.lastPathComponent, script: source)
    }

    public mutating func saveCopy(to url: URL) throws {
        guard script.utf8.count <= 16_384, !script.utf8.contains(0) else { throw FileError.invalid }
        try Data(script.utf8).write(to: url, options: .atomic)
        name = url.lastPathComponent
        original = script
    }
}

public extension RunRecord {
    var label: String {
        if job.script == LiveDemo.script { return "Live logs demo" }
        if let example = Example.allCases.first(where: { $0.script == job.script }) {
            return example.filename
        }
        let lines = job.script.split(whereSeparator: \.isNewline)
        let code = lines.first { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("#") }
        return String((code ?? lines.first ?? "Shell job").prefix(100))
    }

    func matches(_ search: String) -> Bool {
        let query = search.trimmingCharacters(in: .whitespacesAndNewlines)
        return query.isEmpty || [label, job.image, job.instance ?? "Built-in", job.script, output, outcome.title]
            .contains { $0.localizedCaseInsensitiveContains(query) }
    }
}
