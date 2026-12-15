// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "ZenForgeApple",
    platforms: [
        .macOS(.v14),
        .iOS(.v17),
    ],
    products: [
        .library(name: "ZenForgeKit", targets: ["ZenForgeKit"]),
        .library(name: "ZenForgeKitUI", targets: ["ZenForgeKitUI"]),
        .executable(name: "ZenForgeMac", targets: ["ZenForgeMac"]),
    ],
    targets: [
        .target(
            name: "ZenForgeKit",
            path: "Sources/ZenForgeKit"
        ),
        .target(
            name: "ZenForgeKitUI",
            dependencies: ["ZenForgeKit"],
            path: "Sources/ZenForgeKitUI"
        ),
        .executableTarget(
            name: "ZenForgeMac",
            dependencies: ["ZenForgeKit", "ZenForgeKitUI"],
            path: "Sources/ZenForgeMac"
        ),
        .testTarget(
            name: "ZenForgeKitTests",
            dependencies: ["ZenForgeKit"],
            path: "Tests/ZenForgeKitTests"
        ),
    ]
)
