// The rows above a shell's screen, as far as they were read from its host. Which to read
// next, whether they fit together and when they have moved is decided in
// client-core/src/earlier.rs: this keeps what it is told, and when to show it.
import Foundation

struct Above {
    /// The number of the first known row, counted from the oldest the host keeps.
    private(set) var start = 0
    private(set) var rows: [[Run]] = []
    var end: Int { start + rows.count }
    /// They were compared with the host's, and the terminal has not scrolled since.
    private(set) var sure = false
    /// They were compared since the person began to read, so they can be shown. More output
    /// does not take them away again: they are what is being read.
    private(set) var shown = false
    /// The last screen, and the last one before the person began to read.
    private var seen = 0, before = 0

    func row(_ number: Int) -> [Run]? {
        shown && (start..<end).contains(number) ? rows[number - start] : nil
    }

    mutating func saw(sequence: Int, sure: Bool, reading: Bool) {
        (seen, self.sure) = (sequence, sure)
        if !reading { (before, shown) = (sequence, sure) }
    }

    /// The rows an event brings. It can come after a screen that is newer than its rows.
    mutating func take(_ event: [String: Any], columns: Int) {
        guard let sequence = event["sequence"] as? Int, let at = event["start"] as? Int,
            let lines = event["lines"] as? [String], let wraps = event["wraps"] as? [Bool], lines.count == wraps.count
        else { return }
        let new = zip(lines, wraps).map { Self.runs($0, wraps: $1, columns: columns) }
        if event["fresh"] as? Bool == true {
            (start, rows) = (at, new)
        } else if at + new.count == start {
            (start, rows) = (at, new + rows)
        } else if at == end {
            rows += new
        }
        if sequence >= before { shown = true }
        if sequence >= seen { sure = true }
    }

    /// The screen with the rows above it, for reading as text, and where a pressed row is in
    /// that: below zero it is one of those above, counted from the screen it was pressed on.
    /// Where some rows before the screen are not known, it is the one or the other alone.
    func over(_ screen: Screen, pressed row: Int?, of total: Int) -> (screen: Screen, row: Int?) {
        let joins = end == screen.above
        guard shown, !rows.isEmpty, joins || row ?? 0 < 0 else { return (screen, row) }
        var all = screen
        all.lines = joins ? rows + screen.lines : rows
        all.rows = all.lines.count
        return (all, row.map { $0 < 0 ? total + $0 - start : rows.count + $0 })
    }

    /// The host sends these rows as text alone: no colours, and wide characters without
    /// the cell they cover beside their own.
    static func runs(_ line: String, wraps: Bool, columns: Int) -> [Run] {
        var runs: [Run] = []
        var x = 0
        for character in line {
            let width = wide(character) ? 2 : 1
            guard x + width <= columns else { break }
            let plain = width == 1 && character.unicodeScalars.count == 1
            if plain, let last = runs.last, last.span == nil {
                runs[runs.count - 1].text.append(character)
            } else {
                runs.append(Run(x: x, text: String(character), span: plain ? nil : width))
            }
            x += width
        }
        if wraps {
            if runs.isEmpty { runs.append(Run(x: 0, text: " ")) }
            runs[0].flags |= 1 << 15
        }
        return runs
    }

    /// Two cells: what East Asian text and emoji take in a terminal.
    private static func wide(_ character: Character) -> Bool {
        let scalars = character.unicodeScalars
        guard let first = scalars.first, first.value >= 0x1100 else { return false }
        if first.properties.isEmojiPresentation { return true }
        if first.properties.isEmoji, scalars.contains(where: { $0.value == 0xFE0F }) { return true }
        switch first.value {
        case 0x1100...0x115F, 0x2E80...0x303E, 0x3041...0x33FF, 0x3400...0x4DBF, 0x4E00...0xA4CF, 0xA960...0xA97F,
            0xAC00...0xD7A3, 0xF900...0xFAFF, 0xFE30...0xFE6F, 0xFF00...0xFF60, 0xFFE0...0xFFE6, 0x1F900...0x1F9FF,
            0x20000...0x3FFFD:
            return true
        default: return false
        }
    }
}
