// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "DiskSpacer",
    platforms: [.macOS(.v14)],
    targets: [
        .executableTarget(
            name: "DiskSpacer",
            swiftSettings: [.swiftLanguageMode(.v5)]
        )
    ]
)
