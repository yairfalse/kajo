// What a terminal shows, as text to read, select and copy on the phone.
import Foundation

struct Reading {
    /// The screen's text: a line that runs on in the next row is one line, and the empty
    /// rows at the end are left out.
    let text: String
    /// The word at the place that was pressed; a path or a web address is one word, without
    /// the comma or full stop of the sentence it stands in.
    let word: NSRange?
    /// The web addresses that are written out.
    let links: [(range: NSRange, address: URL)]

    init(_ screen: Screen, at place: GridText.Place? = nil) {
        let grid = GridText(screen)
        let whole = grid.text as NSString
        let last = whole.rangeOfCharacter(from: .whitespacesAndNewlines.inverted, options: .backwards)
        let end = last.location == NSNotFound ? 0 : last.upperBound
        let (text, links) = (whole.substring(to: end), Self.links(in: whole.substring(to: end)))
        (self.text, self.links) = (text, links)
        word = place.flatMap { place in
            // A place beside the text would find the nearest of it, which nobody pressed.
            guard (0..<screen.rows).contains(place.row), (0..<screen.columns).contains(place.column) else { return nil }
            let cell = grid.cell(place)
            if let link = links.first(where: { NSIntersectionRange($0.range, cell).length > 0 }) { return link.range }
            var found = grid.word(cell)
            guard found.upperBound <= end else { return nil }
            while found.length > 1, ",.?".contains(whole.substring(with: found).last!) { found.length -= 1 }
            return whole.substring(with: found).allSatisfy(\.isWhitespace) ? nil : found
        }
    }

    /// All of it for the clipboard, or a part: without the blanks a program painted at the
    /// ends of lines. A blank before more words of its line was chosen, and stays.
    func copied(_ part: NSRange? = nil) -> String {
        let whole = text as NSString
        let part = part ?? NSRange(location: 0, length: whole.length)
        let after = whole.substring(from: part.upperBound).prefix { $0 != "\n" }
        var lines = whole.substring(with: part).components(separatedBy: "\n")
        let ends = after.allSatisfy { $0 == " " } ? lines.count : lines.count - 1
        for at in 0..<ends {
            while lines[at].last == " " { lines[at].removeLast() }
        }
        return lines.joined(separator: "\n")
    }

    /// What stands over the text wherever it is scrolled to: a time alone is that of a
    /// screen that was live then.
    static func when(ended: Bool, old: Bool, time: String?) -> String {
        if ended { return "final screen" }
        guard let time else { return "not live" }
        return old ? "not live since \(time)" : time
    }

    /// Nothing is guessed: README.md and main.rs look like a web address to the system, as
    /// .md and .rs are countries.
    private static func links(in text: String) -> [(range: NSRange, address: URL)] {
        guard let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue) else { return [] }
        let whole = text as NSString
        return detector.matches(in: text, range: NSRange(location: 0, length: whole.length)).compactMap { found in
            let written = whole.substring(with: found.range).lowercased()
            guard let address = found.url, written.hasPrefix("https://") || written.hasPrefix("http://") else { return nil }
            return (found.range, address)
        }
    }
}
