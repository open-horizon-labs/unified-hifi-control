// swift-tools-version: 6.1
// The swift-tools-version declares the minimum version of Swift required to build this package.

import PackageDescription

let package = Package(
    name: "AppleMusicIOSCompanionHostFeature",
    platforms: [.iOS(.v17)],
    products: [
        // Products define the executables and libraries a package produces, making them visible to other packages.
        .library(
            name: "AppleMusicIOSCompanionHostFeature",
            targets: ["AppleMusicIOSCompanionHostFeature"]
        ),
    ],
    dependencies: [
        .package(path: "../../"),
        // The shared UHC control client (#619). Discovery lives here now, so
        // the iOS companion and the watchOS controller browse for _uhc._tcp
        // through exactly one implementation.
        .package(path: "../../../uhckit"),
        .package(path: "../../../dj"),
        // Gemma runs through Google's official LiteRT-LM Swift package. HiPhiDJ stays
        // dependency-free so its tests also run on Linux.
        .package(url: "https://github.com/google-ai-edge/LiteRT-LM.git", exact: "0.21.0"),
    ],
    targets: [
        // Targets are the basic building blocks of a package, defining a module or a test suite.
        // Targets can depend on other targets in this package and products from dependencies.
        .target(
            name: "AppleMusicIOSCompanionHostFeature",
            dependencies: [
                .product(name: "AppleMusicIOSCompanion", package: "apple_music_ios"),
                .product(name: "UHCKit", package: "uhckit"),
                .product(name: "HiPhiDJ", package: "dj"),
                .product(name: "LiteRTLM", package: "LiteRT-LM"),
                "PhoneBridge",
            ]
        ),
        .systemLibrary(name: "PhoneBridge"),
        .testTarget(
            name: "AppleMusicIOSCompanionHostFeatureTests",
            dependencies: [
                "AppleMusicIOSCompanionHostFeature"
            ]
        ),
    ]
)
