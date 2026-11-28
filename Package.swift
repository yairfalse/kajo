// swift-tools-version: 6.2
import Foundation
import PackageDescription

let core = ProcessInfo.processInfo.environment["KAJO_RUST_CORE"]
    ?? "\(Context.packageDirectory)/.build/cargo/release/libkajo.a"

let package = Package(
    name: "Kajo",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "kajo-macos", targets: ["KajoApp"])],
    dependencies: [
        .package(url: "https://github.com/migueldeicaza/SwiftTerm.git",
                 revision: "b30669619244453a66b14a6b10ec859e3016d6fd", traits: [])
    ],
    targets: [
        .systemLibrary(name: "KajoCore", path: "include"),
        .executableTarget(
            name: "KajoApp",
            dependencies: ["KajoCore", .product(name: "SwiftTerm", package: "SwiftTerm")],
            path: "Sources",
            linkerSettings: [.unsafeFlags([core])]
        )
    ],
    swiftLanguageModes: [.v5]
)
