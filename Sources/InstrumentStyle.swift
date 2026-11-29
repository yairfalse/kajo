import AppKit
import SwiftUI
import SwiftTerm

enum InstrumentStyle {
    static let field = color(0x182330)
    static let rail = color(0x223140)
    static let paper = color(0xF0E7D4)
    static let detail = color(0xB5C2D1)
    static let cursor = color(0xC0D5F4)
    static let attention = color(0xEBC182)
    static let live = color(0x9DD4BC)
    static let divider = color(0x42536A)

    private static func color(_ rgb: UInt32) -> NSColor {
        NSColor(srgbRed: CGFloat((rgb >> 16) & 255) / 255,
                green: CGFloat((rgb >> 8) & 255) / 255,
                blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    @MainActor
    static func apply(to terminal: LocalProcessTerminalView) {
        terminal.font = NSFont(name: "Menlo-Regular", size: 14)
            ?? NSFont.monospacedSystemFont(ofSize: 14, weight: .regular)
        terminal.nativeBackgroundColor = field
        terminal.nativeForegroundColor = paper
        terminal.caretColor = cursor
        terminal.caretTextColor = field
    }
}
