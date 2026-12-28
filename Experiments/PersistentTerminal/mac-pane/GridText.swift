import AppKit

extension Theme {
    /// The colours a pane draws in, from the theme in the settings.
    init(_ palette: CorePalette, shape: CursorShape) {
        self.init(ground: RGB(packed: Int(palette.background))!, text: RGB(packed: Int(palette.foreground))!,
                  cursor: RGB(packed: Int(palette.cursor))!, ansi: palette.ansi.compactMap { RGB(packed: Int($0)) },
                  shape: shape)
    }
}

/// AppKit indexes UTF-16, a terminal indexes cells. Both halves of a wide
/// grapheme select the whole unit, including its combining scalars.
struct GridText {
    let text: String
    private let cells: [[NSRange]]

    init(_ screen: Screen) {
        var value = ""
        var offset = 0
        var rows: [[NSRange]] = []
        var wraps = false
        for (y, runs) in screen.lines.enumerated() {
            if !rows.isEmpty && !wraps { value += "\n"; offset += 1 }
            // An exact-width line can end either way. Only the owner knows.
            wraps = runs.first.map { $0.x == 0 && $0.flags & (1 << 15) != 0 } ?? false
            var row: [NSRange] = []
            func append(_ unit: String, _ width: Int) {
                let span = NSRange(location: offset, length: unit.utf16.count)
                row.append(contentsOf: repeatElement(span, count: width))
                value += unit
                offset += span.length
            }
            for run in runs {
                while row.count < run.x { append(" ", 1) }
                // The engine has a space for each concealed character too, however wide.
                let concealed = run.flags & 32 != 0
                if let span = run.span {
                    append(concealed ? String(repeating: " ", count: run.text.unicodeScalars.count) : run.text, span)
                } else {
                    for scalar in run.text.unicodeScalars { append(concealed ? " " : String(scalar), 1) }
                }
            }
            if wraps {
                // Blanks before a wrap separate words. The last one does not if it is there
                // because a wide character had no room.
                let next = y + 1 < screen.lines.count ? screen.lines[y + 1].first : nil
                let end = screen.columns - (next?.x == 0 && next?.span == 2 ? 1 : 0)
                while row.count < end { append(" ", 1) }
            }
            row.append(NSRange(location: offset, length: 0))
            rows.append(row)
        }
        cells = rows
        text = value
    }

    struct Place: Equatable { let row, column: Int }

    /// The text of a cell. Outside the grid, of the nearest one.
    func cell(_ at: Place) -> NSRange {
        guard !cells.isEmpty else { return NSRange(location: 0, length: 0) }
        let row = cells[max(0, min(cells.count - 1, at.row))]
        return row[max(0, min(row.count - 1, at.column))]
    }

    /// The text from one cell through another, whole cells.
    func text(_ ends: [Int]) -> String {
        let range = cell(.init(row: ends[0], column: ends[1])).union(cell(.init(row: ends[2], column: ends[3])))
        return (text as NSString).substring(with: range)
    }

    /// The first and the last cell of a unit of text, or the place itself where there is none.
    func ends(of unit: NSRange, at place: Place) -> [Int] {
        var found: [Int] = []
        for (y, row) in cells.enumerated() {
            let hit: (NSRange) -> Bool = { NSIntersectionRange(unit, $0).length > 0 }
            guard let start = row.firstIndex(where: hit), let end = row.lastIndex(where: hit) else { continue }
            found = Array(found.prefix(2)) + (found.isEmpty ? [y, start] : []) + [y, end]
        }
        return found.isEmpty ? [place.row, place.column, place.row, place.column] : found
    }

    /// The word around a cell, through soft wraps. A cell outside any word is alone.
    func word(_ hit: NSRange) -> NSRange {
        let text = text as NSString
        // The same characters as WORD in gtk-pane: a path or an address is one word.
        func inside(_ range: NSRange) -> Bool {
            guard let first = text.substring(with: range).unicodeScalars.first else { return false }
            let number: [Unicode.GeneralCategory] = [.decimalNumber, .letterNumber, .otherNumber]
            return first.properties.isAlphabetic || number.contains(first.properties.generalCategory)
                || "-#%&+,./=?@\\_~\u{b7}".unicodeScalars.contains(first)
        }
        guard hit.length > 0, inside(hit) else { return hit }
        var found = hit
        while found.location > 0 {
            let before = text.rangeOfComposedCharacterSequence(at: found.location - 1)
            guard inside(before) else { break }
            found.formUnion(before)
        }
        while found.upperBound < text.length {
            let after = text.rangeOfComposedCharacterSequence(at: found.upperBound)
            guard inside(after) else { break }
            found.formUnion(after)
        }
        return found
    }

    /// The whole line around a cell, through soft wraps, without its end.
    func line(_ hit: NSRange) -> NSRange {
        let text = text as NSString
        var (start, end) = (0, 0)
        text.getLineStart(&start, end: nil, contentsEnd: &end, for: NSRange(location: hit.location, length: 0))
        return NSRange(location: start, length: end - start)
    }

    // Keep Find in terminal coordinates. A change to an earlier line
    // can move its AppKit range without moving any of its cells.
    struct Match {
        let query: String
        let rows: ClosedRange<Int>
        let offset: Int
        let length: Int
        let rects: [NSRect]

        func survives(from prior: Screen?, to next: Screen) -> Bool {
            guard let prior, prior.columns == next.columns, prior.rows == next.rows else { return false }
            guard prior.lines[rows].elementsEqual(next.lines[rows]) else { return false }
            // A scroll within a margin need not grow scrollback. If a
            // run of identical rows moved, its interior can look unchanged.
            for (edge, step) in [(rows.lowerBound, -1), (rows.upperBound, 1)] {
                let line = prior.lines[edge]
                var i = edge + step
                while prior.lines.indices.contains(i) {
                    let duplicate = prior.lines[i] == line
                    if duplicate != (next.lines[i] == line) { return false }
                    if !duplicate { break }
                    i += step
                }
            }
            return true
        }
    }

    func match(_ query: String, _ range: NSRange) -> Match? {
        guard range.length > 0,
              let first = cells.lastIndex(where: { $0[0].location <= range.location }),
              let last = cells.lastIndex(where: { $0[0].location < range.upperBound }) else { return nil }
        return Match(query: query, rows: first...last, offset: range.location - cells[first][0].location,
                     length: range.length, rects: rects(range))
    }

    /// Nowhere if this grid is too small for it. The match can be from an earlier one.
    func range(of match: Match) -> NSRange {
        let none = NSRange(location: NSNotFound, length: 0)
        guard cells.indices.contains(match.rows.lowerBound), let end = cells.last?.last?.upperBound else { return none }
        let start = cells[match.rows.lowerBound][0].location + match.offset
        return start + match.length <= end ? NSRange(location: start, length: match.length) : none
    }

    /// Whether a match is this text in these cells. A new width can wrap the same text anew.
    func has(_ match: Match?, at text: NSRange) -> Bool {
        match.map { range(of: $0) == text && $0.rects == rects(text) } ?? (text.length == 0)
    }

    func rects(_ selected: NSRange) -> [NSRect] {
        cells.enumerated().compactMap { y, row in
            let hit: (NSRange) -> Bool = { NSIntersectionRange(selected, $0).length > 0 }
            guard let start = row.firstIndex(where: hit), let end = row.lastIndex(where: hit) else { return nil }
            return NSRect(x: start, y: y, width: end - start + 1, height: 1)
        }
    }
}
