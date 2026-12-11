// swift-tools-version: 5.9
import PackageDescription

let packageDir = Context.packageDirectory

let package = Package(
    name: "MaNongIme",
    defaultLocalization: "zh-Hans",
    platforms: [
        .macOS(.v14),
    ],
    products: [
        .library(name: "MaNongImeShared", targets: ["MaNongImeShared"]),
        .library(name: "MaNongImeUI", targets: ["MaNongImeUI"]),
        .executable(name: "MaNongImeApp", targets: ["MaNongImeApp"]),
        .executable(name: "MaNongImeSettings", targets: ["MaNongImeSettings"]),
    ],
    targets: [
        .target(
            name: "CnimeMacosFfiC",
            path: "Sources/CnimeMacosFfiC",
            publicHeadersPath: "include"
        ),
        .target(
            name: "CnimeMacosFfi",
            dependencies: ["CnimeMacosFfiC"],
            path: "Sources/CnimeMacosFfi",
            linkerSettings: [
                .unsafeFlags(["-L\(packageDir)/build", "-lcnime_macos_ffi"]),
                .linkedFramework("Security"),
                .linkedFramework("IOKit"),
                .linkedFramework("CoreFoundation"),
                .linkedFramework("SystemConfiguration"),
                .linkedLibrary("c++"),
            ]
        ),
        .target(
            name: "MaNongImeShared",
            dependencies: ["CnimeMacosFfi"],
            path: "Sources/MaNongImeShared"
        ),
        .target(
            name: "MaNongImeUI",
            dependencies: ["MaNongImeShared", "CnimeMacosFfi"],
            path: "Sources/MaNongImeUI"
        ),
        .executableTarget(
            name: "MaNongImeApp",
            dependencies: ["MaNongImeUI", "MaNongImeShared", "CnimeMacosFfi"],
            path: "Sources/MaNongImeApp",
            linkerSettings: [
                .linkedFramework("InputMethodKit"),
                .linkedFramework("Carbon"),
                .linkedFramework("AppKit"),
            ]
        ),
        .executableTarget(
            name: "MaNongImeSettings",
            dependencies: ["MaNongImeUI", "MaNongImeShared", "CnimeMacosFfi"],
            path: "Sources/MaNongImeSettings"
        ),
        .testTarget(
            name: "MaNongImeUITests",
            dependencies: ["MaNongImeUI", "MaNongImeShared", "CnimeMacosFfi"],
            path: "Tests/MaNongImeUITests"
        ),
    ]
)
