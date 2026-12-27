import Foundation

/// Keep the two arrays intact for review. Never turn these values into
/// shell code. The Linux engine applies the image defaults on launch.
public struct ImageCommand: Equatable, Sendable {
    public let tag: String
    public let id: String
    public let entrypoint: [String]
    public let command: [String]
    public var configured: Bool { !entrypoint.isEmpty || !command.isEmpty }

    public init(inspecting text: String, tag: String, expectedID: String?) throws {
        struct Metadata: Decodable {
            struct ConfigValues: Decodable {
                let Entrypoint: [String]?
                let Cmd: [String]?
            }
            let Config: ConfigValues
            let RepoTags: [String]
            let Id: String
        }
        let metadata = try JSONDecoder().decode(Metadata.self, from: Data(text.utf8))
        guard let expectedID, metadata.RepoTags.contains(tag), metadata.Id == expectedID,
              expectedID.hasPrefix("sha256:"), expectedID.utf8.count == 71,
              expectedID.utf8.dropFirst(7).allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else {
            throw BridgeError.invalidImage
        }
        self.tag = tag
        id = metadata.Id
        entrypoint = metadata.Config.Entrypoint ?? []
        command = metadata.Config.Cmd ?? []
        guard (entrypoint.first ?? command.first) != "",
              !(entrypoint + command).contains(where: { $0.utf8.contains(0) }) else {
            throw BridgeError.invalidImage
        }
    }

    /// Inspect only tags that still appear in the installed-image listing.
    /// An external Lima CLI can remove a tag or replace it with a deferred pull.
    public static func installed(_ tag: String, id: String?, in listing: String) -> Bool {
        guard let id, ManagedGuest.validTag(tag) else { return false }
        let rows = listing.split(whereSeparator: \.isNewline).map { $0.split(whereSeparator: \.isWhitespace) }
        let found = rows.filter { $0.first == Substring(tag) }
        return found.count == 1 && found[0].count == 2 && found[0][1] == id
    }

    public var preview: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes]
        return [("Entrypoint", entrypoint), ("Cmd", command)].compactMap { label, values in
            guard !values.isEmpty, let bytes = try? encoder.encode(values) else { return nil }
            return label + "  " + String(decoding: bytes, as: UTF8.self)
        }.joined(separator: "\n")
    }
}

/// Settings for one background launch. A new request starts from a local
/// image, with no read access to the script editor unless explicitly supplied.
public struct ContainerLaunch: Equatable, Sendable {
    public enum Mode: String, CaseIterable, Sendable {
        case imageCommand = "Image command", keepRunning = "Keep running", custom = "Custom command"
    }
    public static let clock = """
    echo "Hello from Bolt!"
    while true; do date -u; sleep 5; done
    """
    public private(set) var image: String
    public var name: String
    public var mode: Mode
    public var command: String
    public var readOnly: Bool
    public var settings = LaunchSettings()
    public private(set) var defaults: ImageCommand?
    private var suggestion: String

    public init(image: String, draft: Draft? = nil) {
        let generated = Self.suggestedName(for: image)
        self.image = image
        name = generated
        suggestion = generated
        mode = draft == nil ? .keepRunning : .custom
        command = draft?.script ?? ""
        readOnly = draft?.readOnly ?? true
    }

    public var modes: [Mode] {
        defaults?.configured == true ? Mode.allCases : [.keepRunning, .custom]
    }
    public var validName: Bool { Lima.valid(name, extras: "._-", max: 128) }
    public var validCommand: Bool { (try? validateScript(command)) != nil }

    public static func suggestedName(for image: String) -> String {
        let base = String(image.prefix(while: { $0 != ":" }).prefix(40))
        let prefix = Lima.valid(base, extras: "._-", max: 40) ? base.lowercased() : "container"
        return prefix + "-" + UUID().uuidString.prefix(6).lowercased()
    }

    public mutating func generateName() {
        suggestion = Self.suggestedName(for: image)
        name = suggestion
    }

    public mutating func select(_ image: String) {
        guard self.image != image else { return }
        self.image = image
        defaults = nil
        if mode == .imageCommand { mode = .keepRunning }
        if name == suggestion { generateName() }
    }

    public mutating func accept(_ details: ImageCommand, for image: String) {
        guard image == self.image, details.tag == image else { return }
        defaults = details
        if mode != .custom { mode = details.configured ? .imageCommand : .keepRunning }
    }

    public func action(rechecking latest: ImageCommand) throws -> Action {
        guard let defaults, defaults == latest else { throw BridgeError.changedImage }
        return try action(available: [latest.tag])
    }

    public func action(available images: [String]) throws -> Action {
        guard defaults != nil, images.contains(image), ManagedGuest.validTag(image) else {
            throw BridgeError.invalidImage
        }
        guard validName else { throw BridgeError.invalidService }
        if settings != LaunchSettings() {
            _ = try settings.arguments(readOnly: readOnly, managed: false)
            let script = mode == .imageCommand ? nil : (mode == .custom ? command : Self.clock)
            if let script { try validateScript(script) }
            else if defaults?.configured != true { throw BridgeError.invalidCommand }
            return .configured(name: name, image: image, script: script, readOnly: readOnly, settings: settings)
        }
        if mode == .imageCommand {
            guard defaults?.configured == true else { throw BridgeError.invalidCommand }
            return .startImage(name: name, image: image, readOnly: readOnly)
        }
        let script = mode == .custom ? command : Self.clock
        try validateScript(script)
        return .start(name: name, image: image, script: script, readOnly: readOnly)
    }
}

public struct ContainerQuery: Equatable, Sendable {
    public enum Column: String, CaseIterable, Sendable {
        case name = "Name", image = "Image", status = "Status", started = "Started"
    }

    public var search = ""
    public var column = Column.name
    public var ascending = true
    public init() {}

    public mutating func sort(_ by: Column) {
        ascending = by == column ? !ascending : by != .started
        column = by
    }

    /// Use the supervisor ID for search without enabling name-only actions.
    public func matches(_ items: [Service]) -> [Service] {
        let q = search.trimmingCharacters(in: .whitespacesAndNewlines)
        let result = q.isEmpty ? items : items.filter { row in
            let fields: [String?] = [row.name, row.info?.id, row.info?.image, row.status, row.info?.health,
                                     row.pid.map(String.init), row.info?.ports.joined(separator: " ")]
            return fields.contains { $0?.localizedCaseInsensitiveContains(q) == true }
        }
        return result.sorted { a, b in
            let (left, right) = ascending ? (a, b) : (b, a)
            switch column {
            case .name: break
            case .image:
                let lhs = left.info?.image ?? "", rhs = right.info?.image ?? ""
                if lhs != rhs { return lhs < rhs }
            case .started:
                let lhs = left.info?.startedAt ?? 0, rhs = right.info?.startedAt ?? 0
                if lhs != rhs { return lhs < rhs }
            case .status:
                if left.status != right.status { return left.status < right.status }
            }
            return left.name < right.name
        }
    }
}

/// Keep focus on a new container until the person chooses a different one.
/// A short-lived command may have already disappeared on the first refresh.
public struct ContainerArrival: Equatable, Sendable {
    public let name: String
    public private(set) var id: String?

    public init(name: String) { self.name = name }

    public mutating func resolve(in items: [Service]) -> Service? {
        guard let row = items.first(where: { $0.name == name && (id == nil || id == $0.id) }),
              row.status != "exited" else { return nil }
        id = row.id
        return row
    }
}
