// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "ApplicationControl",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "application-control", targets: ["ApplicationControl"])],
    targets: [
        .executableTarget(name: "ApplicationControl"),
        .testTarget(name: "ApplicationControlTests", dependencies: ["ApplicationControl"])
    ]
)
