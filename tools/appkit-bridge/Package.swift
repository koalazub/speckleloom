// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "PropheseeAppKitBridge",
    platforms: [.macOS("27.3")],
    products: [
        .library(name: "PropheseeAppKitBridge", type: .dynamic, targets: ["PropheseeAppKitBridge"])
    ],
    targets: [
        .target(name: "PropheseeAppKitContract"),
        .target(
            name: "PropheseeAppKitBridge",
            dependencies: ["PropheseeAppKitContract"],
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("IOKit")
            ]
        ),
        .testTarget(
            name: "PropheseeAppKitBridgeTests",
            dependencies: ["PropheseeAppKitBridge", "PropheseeAppKitContract"]
        )
    ],
    swiftLanguageModes: [.v6]
)
