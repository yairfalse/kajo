// Writes the two Apple icons from the approved artwork, assets/branding/kajo-master.png:
// kajo-square-1024.png, an opaque square that iOS rounds, and kajo.icns, the same square
// on Apple's Mac icon shape. macOS shrinks an icon with any other outline onto a grey plate.
// The art gets one uniform scale. Only the tile's bevelled edge falls outside.
// Run it with `make icons`, after a change to the artwork.
import AppKit

let folder = URL(fileURLWithPath: CommandLine.arguments[1])
let space = CGColorSpace(name: CGColorSpace.sRGB)!

func canvas(_ side: Int, opaque: Bool) -> CGContext {
    let alpha: CGImageAlphaInfo = opaque ? .noneSkipLast : .premultipliedLast
    let context = CGContext(
        data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0,
        space: space, bitmapInfo: alpha.rawValue)!
    context.interpolationQuality = .high
    return context
}

func write(_ image: CGImage, _ url: URL) throws {
    try NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])!.write(to: url)
}

let data = try Data(contentsOf: folder.appendingPathComponent("kajo-master.png"))
let master = NSBitmapImageRep(data: data)!.cgImage!
guard master.width == 1254, master.height == 1254 else {
    fatalError("the artwork's size changed: measure its paper tile again")
}

// The paper tile in the artwork, in pixels from the top left, less its bevelled edge.
let tile = CGRect(x: 128, y: 126, width: 983, height: 1009).insetBy(dx: 12, dy: 12)
let side = 1024.0
let scale = side / min(tile.width, tile.height)
let square = canvas(1024, opaque: true)
// The tile's own paper, behind its rounded corners.
square.setFillColor(CGColor(srgbRed: 0xF4 / 255, green: 0xE5 / 255, blue: 0xD4 / 255, alpha: 1))
square.fill(CGRect(x: 0, y: 0, width: side, height: side))
square.draw(master, in: CGRect(
    x: side / 2 - tile.midX * scale, y: side / 2 - (1254 - tile.midY) * scale,
    width: 1254 * scale, height: 1254 * scale))
let full = square.makeImage()!
try write(full, folder.appendingPathComponent("kajo-square-1024.png"))

// Apple's Mac grid: an 824 px tile in 1024 px, its corners 185.4 px.
let iconset = FileManager.default.temporaryDirectory
    .appendingPathComponent("kajo-\(ProcessInfo.processInfo.processIdentifier).iconset")
try FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: true)
defer { try? FileManager.default.removeItem(at: iconset) }
for points in [16, 32, 128, 256, 512] {
    for (pixels, suffix) in [(points, ""), (points * 2, "@2x")] {
        let icon = canvas(pixels, opaque: false)
        let unit = Double(pixels) / 1024
        let box = CGRect(x: 100 * unit, y: 100 * unit, width: 824 * unit, height: 824 * unit)
        icon.addPath(CGPath(
            roundedRect: box, cornerWidth: 185.4 * unit, cornerHeight: 185.4 * unit, transform: nil))
        icon.clip()
        icon.draw(full, in: box)
        try write(
            icon.makeImage()!, iconset.appendingPathComponent("icon_\(points)x\(points)\(suffix).png"))
    }
}
let pack = Process()
pack.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
pack.arguments = ["-c", "icns", "-o", folder.appendingPathComponent("kajo.icns").path, iconset.path]
try pack.run()
pack.waitUntilExit()
if pack.terminationStatus != 0 { fatalError("iconutil failed") }
