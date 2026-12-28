// swift-tools-version: 5.9
// Build the XCFramework first: `pnpm build:apple`.
import PackageDescription

let package = Package(
    name: "Ml2drender",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [.library(name: "Ml2drender", targets: ["Ml2drender"])],
    targets: [
        .binaryTarget(name: "Ml2drenderFFI", path: "Ml2drenderFFI.xcframework"),
        .target(name: "Ml2drender", dependencies: ["Ml2drenderFFI"]),
        .testTarget(name: "Ml2drenderTests", dependencies: ["Ml2drender", "Ml2drenderFFI"]),
    ]
)
