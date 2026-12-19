// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "HiPhiDJ",
    platforms: [.iOS(.v17), .macOS(.v14)],
    products: [.library(name: "HiPhiDJ", targets: ["HiPhiDJ"])],
    targets: [
        .target(name: "HiPhiDJ"),
        .testTarget(name: "HiPhiDJTests", dependencies: ["HiPhiDJ"])
    ]
)
