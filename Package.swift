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
        // The fork's `kajo` branch: upstream b3066961 plus the curly underline fix
        // proposed as migueldeicaza/SwiftTerm#899. Go back to upstream once it is merged.
        // Never rewrite or delete the fork's `kajo` branch: it keeps this commit fetchable.
        .package(url: "https://github.com/yairfalse/SwiftTerm.git",
                 revision: "9d0d48f2f68808958b79e40d7e3a7d425d583719", traits: [])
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
