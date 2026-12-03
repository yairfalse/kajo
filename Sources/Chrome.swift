import AppKit
import SwiftTerm
import SwiftUI

extension CorePalette {
    /// Used only if the core cannot be reached; it matches the default Kajo theme.
    static let fallback = CorePalette(
        foreground: 0xF2E8D5, background: 0x191816, selection: 0x17469E, cursor: 0xE83B18, cursorText: 0x191816,
        ansi: [0x2A2825, 0xEE5232, 0x9DB868, 0xF4C300, 0x6F95E0, 0xC68AB8, 0x6FB5B0, 0xD8CFBE,
               0x7A756B, 0xFF6E4A, 0xB5CF7F, 0xFFD83D, 0x93B1F0, 0xDDA6CF, 0x8FD0CA, 0xFFF8EA],
        chrome: CoreChrome(dark: true, ground: 0x191816, raised: 0x282723, rule: 0x3C3935, text: 0xF2E8D5,
                           detail: 0xA49D90, focus: 0xF4C300, attention: 0xF0502A,
                           lanes: [0x6F95E0, 0x9DB868, 0xC68AB8, 0x6FB5B0, 0xF4C300, 0xEE5232],
                           good: 0x9DB868, warn: 0xF4C300, accent: 0x6F95E0))

    static func resolve(_ preferences: TerminalPreferences) -> CorePalette {
        (try? preferences.palette()) ?? .fallback
    }

    @MainActor
    func apply(to terminal: LocalProcessTerminalView) {
        terminal.nativeBackgroundColor = NSColor(rgb: background)
        terminal.nativeForegroundColor = NSColor(rgb: foreground)
        terminal.caretColor = NSColor(rgb: cursor)
        terminal.caretTextColor = NSColor(rgb: cursorText)
        terminal.selectedTextBackgroundColor = NSColor(rgb: selection)
        terminal.selectedTextForegroundColor = NSColor(rgb: foreground)
        guard ansi.count == 16 else { return }
        terminal.installColors(ansi.map {
            SwiftTerm.Color(red: UInt16(($0 >> 16) & 255) * 257,
                            green: UInt16(($0 >> 8) & 255) * 257,
                            blue: UInt16($0 & 255) * 257)
        })
    }
}

extension NSColor {
    convenience init(rgb: UInt32) {
        self.init(srgbRed: CGFloat((rgb >> 16) & 255) / 255,
                  green: CGFloat((rgb >> 8) & 255) / 255,
                  blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }
}

extension SwiftUI.Color {
    init(rgb: UInt32) { self.init(nsColor: NSColor(rgb: rgb)) }
}

/// The chrome in use, published through the environment so every view that
/// draws with InstrumentStyle is redrawn when the theme changes. (Views whose
/// inputs look unchanged, such as a button given a method reference, would
/// otherwise keep the previous theme's colours.)
private struct ChromeKey: EnvironmentKey {
    static let defaultValue = CorePalette.fallback.chrome
}

extension EnvironmentValues {
    var kajoChrome: CoreChrome {
        get { self[ChromeKey.self] }
        set { self[ChromeKey.self] = newValue }
    }
}
