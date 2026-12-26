import AppKit

/// The window chrome currently in use. It follows the terminal theme, so the
/// title bar, tabs and status line always match the field they frame.
@MainActor
enum InstrumentStyle {
    nonisolated static let fontSize: CGFloat = 13
    static var chrome = CorePalette.resolve(.defaults).chrome

    /// Title bar, tab strip and status line.
    static var field: NSColor { NSColor(rgb: chrome.ground) }
    /// The active tab and quiet rails.
    static var rail: NSColor { NSColor(rgb: chrome.raised) }
    static var rule: NSColor { NSColor(rgb: chrome.rule) }
    static var paper: NSColor { NSColor(rgb: chrome.text) }
    static var detail: NSColor { NSColor(rgb: chrome.detail) }
    /// The active tab and active pane mark (Sun on dark grounds).
    static var focus: NSColor { NSColor(rgb: chrome.focus) }
    /// A tool asked for attention or a terminal rang (Signal). Always paired with words.
    static var attention: NSColor { NSColor(rgb: chrome.attention) }
    /// Machine blue: selection in instruments and their primary action (a data path).
    static let machine = NSColor(rgb: 0x17469E)

    /// A graph lane's colour by its tone, from the core's palette.
    static func lane(_ tone: Int) -> NSColor {
        let lanes = chrome.lanes
        return lanes.isEmpty ? detail : NSColor(rgb: lanes[tone % lanes.count])
    }

    /// A mark's colour by its tone. Marks are always words, so the colour
    /// never carries the meaning alone.
    static func mark(_ tone: PluginReply.Row.Mark.Tone) -> NSColor {
        switch tone {
        case .plain: paper
        case .quiet: detail
        case .good: NSColor(rgb: chrome.good)
        case .warn: NSColor(rgb: chrome.warn)
        case .bad: attention
        case .accent: NSColor(rgb: chrome.accent)
        }
    }

    static func defaultFont(size: CGFloat = fontSize) -> NSFont {
        NSFont(name: "JetBrainsMono-Regular", size: size)
            ?? NSFont(name: "Menlo-Regular", size: size)
            ?? NSFont.monospacedSystemFont(ofSize: size, weight: .regular)
    }
}
