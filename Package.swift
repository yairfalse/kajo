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
        // The fork's `kajo-2` branch: upstream 00ff034 plus the curly underline fix
        // proposed as migueldeicaza/SwiftTerm#899. Go back to upstream once it is merged.
        // Never rewrite or delete the fork's `kajo` or `kajo-2` branches: they keep this
        // commit and the one Kajo pinned before fetchable.
        .package(url: "https://github.com/yairfalse/SwiftTerm.git",
                 revision: "e856a31311296e718320d43d38bb61c9f0608251", traits: [])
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
