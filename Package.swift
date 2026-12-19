// swift-tools-version: 5.9
// The Swift package (iOS, macOS) for apps: `.package(url: "https://github.com/Kanahiro/ml2drender", from: "<version>")`.
// The XCFramework is the one attached to the release; .github/workflows/release.yml writes its URL and checksum
// in the release's tag (main keeps a placeholder). To develop and test with a local build, use
// crates/apple/Package.swift.
import PackageDescription

let package = Package(
    name: "Ml2drender",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [.library(name: "Ml2drender", targets: ["Ml2drender"])],
    targets: [
        .binaryTarget(
            name: "Ml2drenderFFI",
            url: "https://github.com/Kanahiro/ml2drender/releases/download/v0.0.0/Ml2drenderFFI.xcframework.zip",
            checksum: "0000000000000000000000000000000000000000000000000000000000000000"
        ),
        .target(name: "Ml2drender", dependencies: ["Ml2drenderFFI"], path: "crates/apple/Sources/Ml2drender"),
    ]
)
