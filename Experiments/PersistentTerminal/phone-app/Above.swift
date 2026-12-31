// The rows above a shell's screen, as far as they were read from its host. Which to read
// next, whether they fit together and when they have moved is decided in
// client-core/src/earlier.rs: this keeps what it is told, and when to show it.
import Foundation

struct Above {
    /// The number of the first known row, counted from the oldest the host keeps.
    private(set) var start = 0
    private(set) var rows: [[Run]] = []
    var end: Int { start + rows.count }
    /// The last screen, the one to which the rows were last found to fit, and the one that was
    /// there when the person last went on: they have to fit to that.
    private(set) var seen = 0
    private var fits = -1, wanted = -1
    /// The last screen before the person began to read. Without it nobody reads.
    private var before: Int?

    /// How finely to paint rows of this size in points: as the screen below them, but with no
    /// more than 16 million pixels. A wide and low screen that is shown whole leaves room for
    /// hundreds of rows above it, which are far smaller on the display than that.
    static func scale(_ scale: CGFloat, for size: CGSize) -> CGFloat {
        var fine = scale
        while size.width * fine * size.height * fine > 16_000_000 { fine /= 2 }
        return fine
    }

    func row(_ number: Int) -> [Run]? {
        (start..<end).contains(number) ? rows[number - start] : nil
    }

    /// The person begins to read, or goes back to the screen. Nothing is kept from one time
    /// to the next: the host may have other rows by then, even if as many.
    mutating func reads(_ on: Bool) {
        let last = seen
        self = Above()
        (seen, before) = (last, on ? last : nil)
    }

    /// The person goes on reading: from here on the rows may be others.
    mutating func moved() { wanted = seen }

    /// Whether to ask the host, with this row the first in view: also a little ahead of it.
    /// Rows that are all there are looked at again when the person goes on, until they are
    /// known to fit, and not at each new screen: a program that only draws a spinner costs
    /// nothing.
    func asks(from first: Int, of total: Int) -> Bool {
        total > 0 && (fits < wanted || end != total || start > max(0, first - 16))
    }

    mutating func saw(sequence: Int) { seen = sequence }

    /// The rows an event brings. It can come after a screen that is newer than its rows, but
    /// one from before the reading or after it is of no use, nor one that goes on with rows
    /// that are not here.
    mutating func take(_ event: [String: Any], columns: Int) {
        guard let sequence = event["sequence"] as? Int, let at = event["start"] as? Int,
            let lines = event["lines"] as? [String], let wraps = event["wraps"] as? [Bool], lines.count == wraps.count
        else { return }
        let fresh = event["fresh"] as? Bool == true
        guard let before, sequence >= before, fresh || !rows.isEmpty else { return }
        let new = zip(lines, wraps).map { Self.runs($0, wraps: $1, columns: columns) }
        if fresh {
            (start, rows) = (at, new)
        } else if at + new.count == start {
            (start, rows) = (at, new + rows)
        } else if at == end {
            rows += new
        }
        if event["newest"] as? Bool == true { fits = sequence }
    }

    /// The screen with the rows above it, for reading as text, and where a pressed row is in
    /// that: below zero it is one of those above, counted from the screen it was pressed on.
    /// Where they are not known to fit to the screen, it is the one or the other alone.
    func over(_ screen: Screen, pressed row: Int?, of total: Int) -> (screen: Screen, row: Int?) {
        let joins = fits == screen.sequence && end == screen.above
        guard !rows.isEmpty, joins || row ?? 0 < 0 else { return (screen, row) }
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
