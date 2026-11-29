import AppKit
import SwiftTerm

enum InstrumentStyle {
    static let fontSize: CGFloat = 13
    static let field = color(0x282C34)
    static let rail = color(0x323845)
    static let paper = color(0xFFFFFF)
    static let detail = color(0xB8BFCC)
    static let cursor = paper
    static let selection = color(0x4A5D78)
    static let attention = color(0xF0C674)

    // Ghostty's stock ANSI colors; the engine fills the 256-color cube and ramp.
    private static let ansi: [UInt32] = [
        0x1D1F21, 0xCC6666, 0xB5BD68, 0xF0C674, 0x81A2BE, 0xB294BB, 0x8ABEB7, 0xC5C8C6,
        0x666666, 0xD54E53, 0xB9CA4A, 0xE7C547, 0x7AA6DA, 0xC397D8, 0x70C0B1, 0xEAEAEA
    ]

    private static func color(_ rgb: UInt32) -> NSColor {
        NSColor(srgbRed: CGFloat((rgb >> 16) & 255) / 255,
                green: CGFloat((rgb >> 8) & 255) / 255,
                blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    @MainActor
    static func apply(to terminal: LocalProcessTerminalView) {
        terminal.font = NSFont(name: "JetBrainsMono-Regular", size: fontSize)
            ?? NSFont(name: "Menlo-Regular", size: fontSize)
            ?? NSFont.monospacedSystemFont(ofSize: fontSize, weight: .regular)
        terminal.nativeBackgroundColor = field
        terminal.nativeForegroundColor = paper
        terminal.caretColor = cursor
        terminal.caretTextColor = field
        terminal.selectedTextBackgroundColor = selection
        terminal.selectedTextForegroundColor = paper
        terminal.setCursorStyle(.blinkBlock)
        terminal.installColors(ansi.map { rgb in
            SwiftTerm.Color(red: UInt16((rgb >> 16) & 255) * 257,
                            green: UInt16((rgb >> 8) & 255) * 257,
                            blue: UInt16(rgb & 255) * 257)
        })
    }
}
