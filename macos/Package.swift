// swift-tools-version: 5.9
import PackageDescription

var products: [Product] = [.library(name: "BoltBridge", targets: ["BoltBridge"])]
var targets: [Target] = [
    .target(name: "BoltBridge"),
    .testTarget(name: "BoltBridgeTests", dependencies: ["BoltBridge"])
]
#if os(macOS)
products.append(.executable(name: "BoltCompanion", targets: ["BoltCompanion"]))
targets.append(.executableTarget(name: "BoltCompanion", dependencies: ["BoltBridge"]))
#endif

let package = Package(name: "BoltMac", platforms: [.macOS(.v13)], products: products, targets: targets)
