import Foundation

/// Tab-separated rows from the CLI. Unknown output cannot become an argv item.
public struct Service: Identifiable, Equatable, Sendable {
    public var id: String { name }
    public let name: String
    public let pid: Int?
    public let status: String

    public static func parse(_ text: String) throws -> [Service] {
        let rows = text.split(whereSeparator: \.isNewline)
        guard let start = rows.firstIndex(of: "NAME\tPID\tSTATUS") else { throw BridgeError.invalidService }
        var seen = Set<String>()
        return try rows.dropFirst(start + 1).map { row in
            let fields = row.split(separator: "\t", omittingEmptySubsequences: false)
            guard fields.count == 3,
                  Lima.valid(String(fields[0]), extras: "._-", max: 128),
                  seen.insert(String(fields[0])).inserted,
                  fields[1] == "-" || (Int(fields[1]) ?? 0) > 0,
                  !fields[2].isEmpty else { throw BridgeError.invalidService }
            return Service(name: String(fields[0]), pid: Int(fields[1]), status: String(fields[2]))
        }
    }
}
