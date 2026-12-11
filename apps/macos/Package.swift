// swift-tools-version: 5.10
import PackageDescription
import Foundation

let voiceSettings: [SwiftSetting] = ProcessInfo.processInfo.environment["BRAZIER_ENABLE_VOICE"] == "1"
    ? [.define("BRAZIER_VOICE")] : []

let package = Package(
    name: "BrazierMac",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "BrazierKit", targets: ["BrazierKit"]),
        .executable(name: "BrazierMac", targets: ["BrazierMac"])
    ],
    dependencies: [
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.9.6")
    ],
    targets: [
        .target(name: "BrazierKit"),
        .executableTarget(name: "BrazierMac", dependencies: ["BrazierKit", "Sparkle"], swiftSettings: voiceSettings),
        .testTarget(name: "BrazierKitTests", dependencies: ["BrazierKit", "BrazierMac"])
    ]
)
