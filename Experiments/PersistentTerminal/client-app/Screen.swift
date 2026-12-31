// The terminal screen as Kajo paints it: for the small Mac app now and the iPhone app
// next (docs/platform-boundary.md). Core Graphics and Core Text only, no AppKit or UIKit,
// so the same file builds for both. The colours are Kajo Ink (rust/theme.rs, KAJO).
//
// Each row becomes an image of its own, kept until the row changes: typing repaints one
// row, and on a phone each image can be a layer of its own. Box-drawing lines, block
// elements and the Powerline wedges are drawn as shapes, so lines join across cells and
// rows whatever the font; everything else comes from the font, or the system's fallback.
import CoreGraphics
import CoreText
import Foundation

/// An sRGB colour as the host sends it.
struct RGB: Hashable {
    var r: UInt8
    var g: UInt8
    var b: UInt8

    init(_ r: UInt8, _ g: UInt8, _ b: UInt8) {
        (self.r, self.g, self.b) = (r, g, b)
    }

    /// The compact binding uses -1 for the default; black is zero.
    init?(packed: Int) {
        guard (0...0xFFFFFF).contains(packed) else { return nil }
        self.init(UInt8(packed >> 16), UInt8(packed >> 8 & 255), UInt8(packed & 255))
    }

    var hex: String { String(format: "#%02x%02x%02x", r, g, b) }

    var cg: CGColor {
        CGColor(
            colorSpace: Painter.space,
            components: [CGFloat(r) / 255, CGFloat(g) / 255, CGFloat(b) / 255, 1])!
    }

    /// `share` of the way from this colour to `other`.
    func mixed(with other: RGB, _ share: Double) -> RGB {
        func m(_ a: UInt8, _ b: UInt8) -> UInt8 {
            UInt8((Double(a) + (Double(b) - Double(a)) * share).rounded())
        }
        return RGB(m(r, other.r), m(g, other.g), m(b, other.b))
    }
}

/// The cursor's shape, numbered as in the screen event (src/pane.rs).
enum CursorShape: Int { case block = 1, bar, underline }

/// Kajo Ink: Paper type on a warm Ink ground, and a Signal cursor block.
struct Theme {
    var ground = RGB(0x19, 0x18, 0x16)
    var text = RGB(0xF2, 0xE8, 0xD5)
    var cursor = RGB(0xE8, 0x3B, 0x18)
    /// The sixteen colours that a program names by number.
    var ansi = Theme.ink
    /// The cursor's shape while no program asks for one.
    var shape = CursorShape.block

    /// The sixteen that every engine sends, whatever the theme (KAJO_ANSI in src/lib.rs).
    static let ink: [RGB] = [
        0x2A2825, 0xEE5232, 0x9DB868, 0xF4C300, 0x6F95E0, 0xC68AB8, 0x6FB5B0, 0xD8CFBE,
        0x7A756B, 0xFF6E4A, 0xB5CF7F, 0xFFD83D, 0x93B1F0, 0xDDA6CF, 0x8FD0CA, 0xFFF8EA,
    ].compactMap { RGB(packed: $0) }
}

// JSON booleans bridge to NSNumber too; intValue would also truncate fractions.
private func integer(_ value: Any?) -> Int? {
    guard let n = value as? NSNumber, CFGetTypeID(n) != CFBooleanGetTypeID() else { return nil }
    return Int(exactly: n)
}

/// One run of a row, as the binding sends it (include/kajo_client.h).
struct Run: Hashable {
    var x: Int
    var text: String
    /// Columns of a single grapheme placed as a unit; nil for one cell per scalar.
    var span: Int?
    var flags: Int
    var fg: RGB?
    var bg: RGB?

    init(x: Int, text: String, span: Int? = nil, flags: Int = 0, fg: RGB? = nil, bg: RGB? = nil) {
        (self.x, self.text, self.span, self.flags, self.fg, self.bg) = (x, text, span, flags, fg, bg)
    }

    /// Read the Foundation array in place instead of bridging every run
    /// into a Swift dictionary. See kajo_client_next_compact in the C header.
    static func row(_ fields: NSArray, columns: Int) -> [Run] {
        checkedRow(fields, columns: columns) ?? []
    }

    static func checkedRow(_ fields: NSArray, columns: Int) -> [Run]? {
        guard fields.count > 0, let step = integer(fields[0]),
            step == 2 || step == 6, (fields.count - 1) % step == 0,
            (fields.count - 1) / step <= columns
        else { return nil }
        var runs = [Run]()
        runs.reserveCapacity((fields.count - 1) / step)
        var end = 0
        for i in stride(from: 1, to: fields.count, by: step) {
            guard let x = integer(fields[i]), x >= end, x < columns,
                let text = fields[i + 1] as? String, !text.isEmpty
            else { return nil }
            var run = Run(x: x, text: text)
            if step == 6 {
                guard let span = integer(fields[i + 2]), (0...2).contains(span),
                    let flags = integer(fields[i + 3]), (0...65535).contains(flags),
                    let fg = integer(fields[i + 4]), (-1...0xFFFFFF).contains(fg),
                    let bg = integer(fields[i + 5]), (-1...0xFFFFFF).contains(bg)
                else { return nil }
                run.span = span == 0 ? nil : span
                run.flags = flags
                run.fg = RGB(packed: fg)
                run.bg = RGB(packed: bg)
            }
            end = x + run.columns
            guard end <= columns else { return nil }
            runs.append(run)
        }
        return runs
    }

    // Swift String equality folds canonically equivalent spellings. A run
    // without an explicit span lays out individual scalars, not graphemes.
    static func == (lhs: Run, rhs: Run) -> Bool {
        lhs.x == rhs.x && lhs.span == rhs.span && lhs.flags == rhs.flags
            && lhs.fg == rhs.fg && lhs.bg == rhs.bg && lhs.text.utf8.elementsEqual(rhs.text.utf8)
    }

    /// Columns covered.
    var columns: Int { span ?? text.unicodeScalars.count }

    var json: [String: Any] {
        var o: [String: Any] = ["x": x, "text": text]
        if let span { o["span"] = span }
        if flags != 0 { o["flags"] = flags }
        if let fg { o["fg"] = fg.hex }
        if let bg { o["bg"] = bg.hex }
        return o
    }
}

/// What a screen event asks to paint.
struct Screen: Equatable {
    var columns = 0
    var rows = 0
    var lines: [[Run]] = []
    var cursorX = 0
    var cursorY = 0
    var cursorVisible = false
    /// The shape a program asked for.
    var cursorShape: CursorShape?
    var live = false
    /// The view is above the running screen.
    var scrolled = false
    /// The program scrolls by itself: what came earlier is the program's to show.
    var scrolls = false
    /// Rows the host keeps above the screen.
    var above = 0
    /// The host's number for this state of the terminal.
    var sequence = 0
    /// How much of the first row is above the top edge, from 0 to 1. `below` is the row
    /// that shows at the bottom then.
    var part: CGFloat = 0
    var below: [Run]?

    /// With the row that shows at the bottom between two rows.
    var visible: Screen {
        guard let below else { return self }
        var all = self
        all.lines.append(below)
        all.rows += 1
        return all
    }

    init() {}

    init(event: [String: Any]) {
        self.init(metadata: event)
        lines = (event["runs"] as? [NSArray] ?? []).map { Run.row($0, columns: columns) }
    }

    fileprivate init(metadata event: [String: Any]) {
        // The binding stays within gridLimit; anything past 4,096 is no screen.
        columns = min(max((event["columns"] as? NSNumber)?.intValue ?? 0, 0), 4096)
        rows = min(max((event["rows"] as? NSNumber)?.intValue ?? 0, 0), 4096)
        let cursor = event["cursor"] as? [NSNumber] ?? []
        cursorX = cursor.first?.intValue ?? 0
        cursorY = cursor.dropFirst().first?.intValue ?? 0
        cursorVisible = event["cursor_visible"] as? Bool ?? false
        cursorShape = CursorShape(rawValue: event["cursor_shape"] as? Int ?? 0)
        live = event["status"] as? String == "live"
        scrolled = event["scrolled"] as? Bool ?? false
        scrolls = event["scrolls"] as? Bool ?? false
        above = max(0, (event["above"] as? NSNumber)?.intValue ?? 0)
        sequence = (event["sequence"] as? NSNumber)?.intValue ?? 0
    }
}

/// The wire crate's HOSTED_LIMIT and LOCAL_LIMIT: how large a grid this app may ask for. It
/// draws the larger one for a hosted shell too, but does not hear whether its owner takes it.
func gridLimit(hosted: Bool) -> (columns: Int, rows: Int) { hosted ? (160, 60) : (512, 256) }

/// One accepted native cut. A patch is relative to the frame this session
/// supplied to the binding, never to the last paint or a host sequence.
struct ScreenFrame {
    let id: UInt64
    let screen: Screen
    let text: [String]

    init?(_ event: [String: Any], over previous: ScreenFrame?) {
        guard let number = event["frame"] as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID(),
            let id = UInt64(exactly: number), id > 0,
            let columns = integer(event["columns"]), (1...gridLimit(hosted: false).columns).contains(columns),
            let rows = integer(event["rows"]), (1...gridLimit(hosted: false).rows).contains(rows),
            let cursor = event["cursor"] as? [NSNumber], cursor.count == 2,
            let x = integer(cursor[0]), (0..<columns).contains(x),
            let y = integer(cursor[1]), (0..<rows + (event["below"] == nil ? 0 : 1)).contains(y),
            let fields = event["runs"] as? [NSArray], let strings = event["text"] as? [String],
            fields.count == strings.count
        else { return nil }

        var next = Screen(metadata: event)
        if let below = event["below"] {
            guard let fields = below as? NSArray, let row = Run.checkedRow(fields, columns: columns),
                let part = integer(event["part"]), (1..<256).contains(part) else { return nil }
            (next.below, next.part) = (row, CGFloat(part) / 256)
        }
        var text: [String]
        let indices: [Int]
        if let changes = event["changed"] {
            guard let previous, previous.screen.columns == columns, previous.screen.rows == rows,
                let list = changes as? [NSNumber], list.count <= rows
            else { return nil }
            indices = list.compactMap { integer($0) }
            guard indices.count == list.count else { return nil }
            next.lines = previous.screen.lines
            text = previous.text
        } else {
            indices = Array(0..<rows)
            next.lines = Array(repeating: [], count: rows)
            text = Array(repeating: "", count: rows)
        }
        guard fields.count == indices.count else { return nil }
        var last = -1
        for (i, row) in indices.enumerated() {
            guard row > last, row < rows,
                let runs = Run.checkedRow(fields[i], columns: columns) else { return nil }
            next.lines[row] = runs
            text[row] = strings[i]
            last = row
        }
        self.id = id
        self.screen = next
        self.text = text
    }
}

/// Who the view is: an observer sees an outlined cursor, the controller a solid one.
enum Role {
    case observer, controller
}

final class Painter {
    static let space = CGColorSpace(name: CGColorSpace.sRGB)!

    let theme: Theme
    /// Device pixels per point.
    let scale: CGFloat
    /// One cell, in points, whole device pixels wide and high.
    let cell: CGSize
    /// Rows rasterized by the last `paint`; the others came from the cache.
    private(set) var painted = 0
    /// Row images copied to the canvas. A strip counts as one copy.
    private(set) var placed = 0

    /// Regular, bold, italic, bold italic: indexed by flags bits 0 and 1.
    private let fonts: [CTFont]
    private let spacing: CGFloat
    private let baseline: CGFloat
    private let thin: CGFloat
    /// A light box-drawing line: an eighth of a cell, so lines weigh about what text does.
    private let stroke: CGFloat
    private let underline: CGFloat
    private let strike: CGFloat
    private var glyphs: [UInt64: (font: CTFont, glyph: CGGlyph, advance: CGFloat)?] = [:]
    private var units: [String: CTLine] = [:]
    // Painting is serial. Reuse the two buffers across font changes and rows.
    private var batchGlyphs: [CGGlyph] = []
    private var batchPositions: [CGPoint] = []
    private var cache: [Int: (runs: [Run], columns: Int, image: CGImage)] = [:]
    /// The theme's colour for each of the sixteen, empty when they are the same.
    private let themed: [RGB: RGB]

    /// `spacing` makes the rows that many times as high as the font's.
    init(font: CTFont, scale: CGFloat, theme: Theme = Theme(), spacing: CGFloat = 1) {
        self.theme = theme
        themed = theme.ansi == Theme.ink ? [:] : Dictionary(zip(Theme.ink, theme.ansi)) { first, _ in first }
        (self.scale, self.spacing) = (scale, spacing)
        func styled(_ traits: CTFontSymbolicTraits) -> CTFont {
            CTFontCreateCopyWithSymbolicTraits(font, 0, nil, traits, traits) ?? font
        }
        fonts = [font, styled(.traitBold), styled(.traitItalic), styled([.traitBold, .traitItalic])]
        var zero = UniChar(0x30)
        var glyph = CGGlyph(0)
        _ = CTFontGetGlyphsForCharacters(font, &zero, &glyph, 1)
        var advance = CGSize.zero
        CTFontGetAdvancesForGlyphs(font, .horizontal, &glyph, &advance, 1)
        let snap = { (v: CGFloat) in max(1, (v * scale).rounded()) / scale }
        let ascent = CTFontGetAscent(font)
        let descent = CTFontGetDescent(font)
        let height = snap((ascent + descent + CTFontGetLeading(font)) * spacing)
        cell = CGSize(width: snap(advance.width), height: height)
        baseline = ((height - ascent - descent) / 2 + descent).rounded(.down)
        thin = snap(max(CTFontGetUnderlineThickness(font), 1 / scale))
        stroke = snap(max(thin, advance.width / 8))
        underline = max(CTFontGetUnderlinePosition(font), -descent + thin)
        strike = CTFontGetXHeight(font) / 2
    }

    /// The one it was made with.
    var font: CTFont { fonts[0] }

    /// The size of a screen, in points.
    func size(of screen: Screen) -> CGSize {
        CGSize(width: CGFloat(screen.columns) * cell.width, height: CGFloat(screen.rows) * cell.height)
    }

    /// This painter, or for a screen of more than `most` pixels the finest one that makes no
    /// more of them, down to one for each point. `last` is used again if it is that one.
    func within(_ most: CGFloat, for screen: Screen, last: Painter) -> Painter {
        let size = size(of: screen)
        let pixels = size.width * size.height * scale * scale
        guard pixels > most else { return self }
        // In halves, so a window that is pulled larger does not change it at every step.
        let coarse = max(1, (scale * (most / pixels).squareRoot() * 2).rounded(.down) / 2)
        return last.scale == coarse ? last : Painter(font: fonts[0], scale: coarse, theme: theme, spacing: spacing)
    }

    /// Paints `screen` with its top-left corner at the origin of a context whose y axis
    /// points down, as in a flipped NSView or a UIView.
    /// With a retained canvas, restore both cursor rows before the overlay.
    /// A view instead supplies the exposed rectangle: restore all rows in
    /// it, even unchanged rows, because those pixels may have been cleared.
    @discardableResult
    func paint(_ screen: Screen, role: Role, in ctx: CGContext, over previous: Screen? = nil,
               redrawing dirty: CGRect? = nil, streaming: Bool = false) -> Bool {
        painted = 0
        placed = 0
        var complete = true
        let width = CGFloat(screen.columns) * cell.width
        var damage: [Int] = []
        var replacements = 0
        let sameSize = previous?.columns == screen.columns && previous?.rows == screen.rows
        for y in 0..<screen.rows {
            if let dirty, CGFloat(y + 1) * cell.height <= dirty.minY || CGFloat(y) * cell.height >= dirty.maxY {
                continue
            }
            let runs = y < screen.lines.count ? screen.lines[y] : []
            if sameSize, let previous, y < previous.lines.count, previous.lines[y] == runs {
                let restore = previous.live && previous.cursorVisible && previous.cursorY == y
                let overlay = screen.live && screen.cursorVisible && screen.cursorY == y
                if dirty == nil && !restore && !overlay { continue }
            } else {
                replacements += 1
            }
            damage.append(y)
        }
        // A view's exposed rows are contiguous; retained canvas damage isn't.
        if streaming, dirty != nil, sameSize, replacements > screen.rows / 2, let previous,
           let first = damage.first, let last = damage.last,
           let image = strip(screen, first...last, over: previous) {
            let rect = CGRect(x: 0, y: CGFloat(first) * cell.height, width: width,
                              height: CGFloat(damage.count) * cell.height)
            let split = rect.divided(atDistance: CGFloat(image.width) / scale, from: .minXEdge)
            place(image, at: split.slice, in: ctx)
            ctx.saveGState()
            ctx.setFillColor(theme.ground.cg)
            ctx.fill(split.remainder)
            ctx.restoreGState()
            painted = damage.count
            placed = 1
            damage.removeAll()
            cache.removeAll(keepingCapacity: true)
        }
        // Index only the previous frame, before overwriting any positions.
        // Never move canvas pixels: the cursor overlay is not in these images.
        var moved: [[Run]: CGImage] = [:]
        // Cursor moves can damage two rows without replacing either.
        if sameSize && replacements > 1 && !cache.isEmpty {
            moved.reserveCapacity(cache.count)
            for kept in cache.values where kept.columns == screen.columns {
                moved[kept.runs] = kept.image
            }
        }
        for y in damage {
            let runs = y < screen.lines.count ? screen.lines[y] : []
            guard let image = row(y, runs, screen.columns, moved) else {
                complete = false
                continue
            }
            placed += 1
            place(image, at: CGRect(x: 0, y: CGFloat(y) * cell.height, width: width, height: cell.height), in: ctx)
        }
        if cache.count > screen.rows {
            cache = cache.filter { $0.key < screen.rows }
        }
        guard screen.live, screen.cursorVisible, screen.cursorY < screen.rows, screen.cursorX < screen.columns
        else { return complete }
        let runs = screen.cursorY < screen.lines.count ? screen.lines[screen.cursorY] : []
        let under = runs.first { $0.x <= screen.cursorX && screen.cursorX < $0.x + $0.columns }
        let span = under?.span ?? 1
        let x = under?.span != nil ? under!.x : screen.cursorX
        let rect = CGRect(
            x: CGFloat(x) * cell.width, y: CGFloat(screen.cursorY) * cell.height,
            width: CGFloat(span) * cell.width, height: cell.height)
        switch role {
        case .observer:
            // Watching, not typing: an outline where typing would go.
            ctx.setStrokeColor(theme.cursor.cg)
            ctx.setLineWidth(stroke)
            ctx.stroke(rect.insetBy(dx: stroke / 2, dy: stroke / 2))
        case .controller where (screen.cursorShape ?? theme.shape) != .block:
            // Thick enough to find, and thicker in a large font. The letter stays.
            let line = max(1, (cell.height * scale / 12).rounded()) / scale
            let bar = (screen.cursorShape ?? theme.shape) == .bar
            ctx.setFillColor(theme.cursor.cg)
            ctx.fill(rect.divided(atDistance: line, from: bar ? .minXEdge : .maxYEdge).slice)
        case .controller:
            // The block, with the cell's text in the ground colour on it.
            var block = Run(x: 0, text: " ", flags: 0, fg: theme.ground, bg: theme.cursor)
            if let under {
                let text: String
                if under.span != nil {
                    text = under.text
                } else {
                    let scalars = Array(under.text.unicodeScalars)
                    let scalar = scalars[screen.cursorX - under.x]
                    // A full block in the ground colour would cover the cursor; the block
                    // alone marks the cell. Partial blocks and shades show through.
                    text = scalar.value == 0x2588 ? " " : String(scalar)
                }
                block = Run(
                    // Bold, italic, invisible and the underline; its own colours.
                    x: 0, text: text, span: under.span, flags: under.flags & 0x0723,
                    fg: theme.ground, bg: theme.cursor)
            }
            guard let cursor = draw([block], columns: span) else { return false }
            place(cursor, at: rect, in: ctx)
        }
        return complete
    }

    /// The whole screen as one image, for checks and pictures.
    func image(_ screen: Screen, role: Role) -> CGImage? {
        let size = size(of: screen)
        guard let ctx = bitmap(size) else { return nil }
        ctx.translateBy(x: 0, y: size.height)
        ctx.scaleBy(x: 1, y: -1)
        guard paint(screen, role: role, in: ctx) else { return nil }
        return ctx.makeImage()
    }

    /// Forgets every cached row, so the next paint rasterizes them all.
    func forget() {
        cache.removeAll()
    }

    /// Loads what a first screen needs (each font style, a fallback font, a wide
    /// character) by painting a sample off screen. Costs a few milliseconds once: do it
    /// while connecting, so the first screen arrives to a warm painter.
    func warm() -> Bool {
        var sample = Screen()
        (sample.columns, sample.rows) = (12, 2)
        sample.lines = [
            (0..<4).map { Run(x: $0 * 2, text: "Aa", flags: $0) } + [Run(x: 8, text: "─✓…")],
            [Run(x: 0, text: "界", span: 2), Run(x: 2, text: "é")],
        ]
        defer { cache.removeAll() }
        return image(sample, role: .controller) != nil
    }

    // MARK: Rows

    // Keep blending in sRGB, but don't allocate the empty right side of
    // short lines. Only shorten rows whose glyphs fit a known font box.
    private lazy var rightMargins = fonts.map { font in
        // The glyph origin is centered by advance; allow another cell
        // for its offset and edge antialiasing. Invalid bounds opt out:
        // no screen is wider than this margin.
        let edge = CTFontGetBoundingBox(font).maxX / cell.width
        return edge > 0 && edge < 160 ? Int(ceil(edge)) + 1 : gridLimit(hosted: false).columns
    }

    private func strip(_ screen: Screen, _ rows: ClosedRange<Int>, over previous: Screen) -> CGImage? {
        // A scroll replaces positions but reuses lines. Reject it before
        // looking up glyphs, even if the previous burst bypassed the cache.
        let prior = Set(previous.lines)
        guard screen.lines.lazy.filter({ !prior.contains($0) }).count > screen.rows / 2 else { return nil }
        var columns = 1
        for y in rows where y < screen.lines.count {
            for run in screen.lines[y] {
                let style = run.flags & 3
                columns = max(columns, run.x + run.columns + rightMargins[style])
                guard columns < screen.columns, run.span == nil else { return nil }
                for scalar in run.text.unicodeScalars {
                    guard (32...126).contains(scalar.value), let g = glyph(scalar, style),
                          g.font === fonts[style], g.advance >= 0 else { return nil }
                }
            }
        }
        let size = CGSize(width: CGFloat(columns) * cell.width, height: cell.height)
        guard let ctx = bitmap(CGSize(width: size.width, height: CGFloat(rows.count) * cell.height)) else { return nil }
        for y in rows {
            ctx.saveGState()
            ctx.translateBy(x: 0, y: CGFloat(rows.upperBound - y) * cell.height)
            ctx.clip(to: CGRect(origin: .zero, size: size))
            drawRow(y < screen.lines.count ? screen.lines[y] : [], size: size, in: ctx)
            ctx.restoreGState()
        }
        return ctx.makeImage()
    }

    private func row(_ y: Int, _ runs: [Run], _ columns: Int, _ moved: [[Run]: CGImage]) -> CGImage? {
        if let kept = cache[y], kept.columns == columns, kept.runs == runs {
            return kept.image
        }
        if !moved.isEmpty, let image = moved[runs] {
            cache[y] = (runs, columns, image)
            return image
        }
        guard let image = draw(runs, columns: columns) else { return nil }
        cache[y] = (runs, columns, image)
        painted += 1
        return image
    }

    private func place(_ image: CGImage, at rect: CGRect, in ctx: CGContext) {
        ctx.saveGState()
        ctx.translateBy(x: rect.minX, y: rect.maxY)
        ctx.scaleBy(x: 1, y: -1)
        ctx.interpolationQuality = .none
        ctx.draw(image, in: CGRect(origin: .zero, size: rect.size))
        ctx.restoreGState()
    }

    func bitmap(_ size: CGSize) -> CGContext? {
        let ctx = CGContext(
            data: nil, width: max(1, Int((size.width * scale).rounded())),
            height: max(1, Int((size.height * scale).rounded())), bitsPerComponent: 8, bytesPerRow: 0,
            space: Painter.space,
            bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        ctx?.scaleBy(x: scale, y: scale)
        return ctx
    }

    /// Colours of a run after inverse and faint.
    private func colours(_ run: Run) -> (fg: RGB, bg: RGB?) {
        // Runs carry colours, not their numbers. A program that asks for exactly one of
        // the sixteen in true colour gets the theme's too.
        func shown(_ color: RGB) -> RGB { themed[color] ?? color }
        var fg = run.fg.map(shown) ?? theme.text
        var bg = run.bg.map(shown)
        if run.flags & 1 << 4 != 0 {
            (fg, bg) = (bg ?? theme.ground, fg)
        }
        if run.flags & 1 << 2 != 0 {
            fg = fg.mixed(with: bg ?? theme.ground, 0.45)
        }
        return (fg, bg)
    }

    /// One row, y axis up, as Core Graphics draws.
    private func draw(_ runs: [Run], columns: Int) -> CGImage? {
        let size = CGSize(width: CGFloat(columns) * cell.width, height: cell.height)
        guard let ctx = bitmap(size) else { return nil }
        drawRow(runs, size: size, in: ctx)
        return ctx.makeImage()
    }

    private func drawRow(_ runs: [Run], size: CGSize, in ctx: CGContext) {
        ctx.setFillColor(theme.ground.cg)
        ctx.fill(CGRect(origin: .zero, size: size))
        ctx.setShouldSmoothFonts(false)
        ctx.textMatrix = .identity
        // Backgrounds first, so a glyph wider than its cell is not cut by the next one.
        for run in runs {
            if let bg = colours(run).bg, bg != theme.ground {
                ctx.setFillColor(bg.cg)
                ctx.fill(snapped(CGRect(
                    x: CGFloat(run.x) * cell.width, y: 0,
                    width: CGFloat(run.columns) * cell.width, height: cell.height)))
            }
        }
        for run in runs where run.flags & 1 << 5 == 0 {
            let fg = colours(run).fg
            let style = run.flags & 3
            if let span = run.span {
                unit(run.text, style: style, fg: fg, x: CGFloat(run.x) * cell.width, columns: span, in: ctx)
            } else {
                text(run, style: style, fg: fg, in: ctx)
            }
            decorate(run, fg: fg, in: ctx)
        }
    }

    /// One cell per scalar: shapes where Kajo draws them, glyphs batched by font.
    private func text(_ run: Run, style: Int, fg: RGB, in ctx: CGContext) {
        // Shapes fill (lines, blocks) or stroke (rounded corners, outlined wedges).
        let colour = fg.cg
        ctx.setFillColor(colour)
        ctx.setStrokeColor(colour)
        var font: CTFont?
        func flush() {
            guard let font, !batchGlyphs.isEmpty else { return }
            // Glyph positions count from the text position, which drawing a unit moves.
            ctx.textPosition = .zero
            CTFontDrawGlyphs(font, batchGlyphs, batchPositions, batchGlyphs.count, ctx)
            batchGlyphs.removeAll(keepingCapacity: true)
            batchPositions.removeAll(keepingCapacity: true)
        }
        for (i, scalar) in run.text.unicodeScalars.enumerated() where scalar != " " {
            let left = CGFloat(run.x + i) * cell.width
            let box = CGRect(x: left, y: 0, width: cell.width, height: cell.height)
            if shape(scalar.value, in: box, ctx) {
                continue
            }
            guard let found = glyph(scalar, style) else {
                // No font has it: an outlined box, so it is not mistaken for a space.
                ctx.saveGState()
                ctx.setLineWidth(thin)
                ctx.stroke(box.insetBy(dx: cell.width * 0.2 + thin / 2, dy: cell.height * 0.2 + thin / 2))
                ctx.restoreGState()
                continue
            }
            if font !== found.font {
                flush()
                font = found.font
            }
            batchGlyphs.append(found.glyph)
            batchPositions.append(CGPoint(x: left + (cell.width - found.advance) / 2, y: baseline))
        }
        flush()
    }

    private func glyph(_ scalar: Unicode.Scalar, _ style: Int) -> (font: CTFont, glyph: CGGlyph, advance: CGFloat)? {
        let font = fonts[style]
        let key = UInt64(scalar.value) << 2 | UInt64(style)
        if let kept = glyphs[key] {
            return kept
        }
        let units = Array(String(scalar).utf16)
        // Unicode shows many symbols as text unless a program asks for the picture, but the
        // system's fallback takes the picture for them: a coloured key for Claude's ⏺.
        let known = scalar.properties
        let asked = String(scalar) + (known.isEmoji && !known.isEmojiPresentation ? "\u{FE0E}" : "")
        var found: (CTFont, CGGlyph, CGFloat)?
        for candidate in [font, CTFontCreateForString(font, asked as CFString, CFRange(location: 0, length: asked.utf16.count))] {
            var g = [CGGlyph](repeating: 0, count: units.count)
            if CTFontGetGlyphsForCharacters(candidate, units, &g, units.count), g[0] != 0 {
                var advance = CGSize.zero
                CTFontGetAdvancesForGlyphs(candidate, .horizontal, g, &advance, 1)
                found = (candidate, g[0], advance.width)
                break
            }
        }
        glyphs[key] = found.map { (font: $0.0, glyph: $0.1, advance: $0.2) }
        return glyphs[key]!
    }

    /// A grapheme placed as a unit (wide, combined, emoji), centred on its cells.
    private func unit(_ text: String, style: Int, fg: RGB, x: CGFloat, columns: Int, in ctx: CGContext) {
        let font = fonts[style]
        let key = "\(style)\(fg.hex)\(text)"
        let line: CTLine
        if let kept = units[key] {
            line = kept
        } else {
            let attributes: [NSAttributedString.Key: Any] = [
                NSAttributedString.Key(kCTFontAttributeName as String): font,
                NSAttributedString.Key(kCTForegroundColorAttributeName as String): fg.cg,
            ]
            line = CTLineCreateWithAttributedString(NSAttributedString(string: text, attributes: attributes))
            if units.count > 1024 { units.removeAll() }
            units[key] = line
        }
        let width = CGFloat(CTLineGetTypographicBounds(line, nil, nil, nil))
        // Allow one glyph's normal overhang, but keep a string passed off as a
        // single grapheme inside the cells the host assigned it.
        let clip = text.count > 1
        if clip {
            ctx.saveGState()
            ctx.clip(to: CGRect(x: x, y: 0, width: CGFloat(columns) * cell.width, height: cell.height))
        }
        ctx.textPosition = CGPoint(x: x + (CGFloat(columns) * cell.width - width) / 2, y: baseline)
        CTLineDraw(line, ctx)
        if clip { ctx.restoreGState() }
    }

    private func decorate(_ run: Run, fg: RGB, in ctx: CGContext) {
        let left = CGFloat(run.x) * cell.width
        let width = CGFloat(run.columns) * cell.width
        ctx.setFillColor(fg.cg)
        ctx.setStrokeColor(fg.cg)
        ctx.setLineWidth(thin)
        let line = { (y: CGFloat) in ctx.fill(self.snapped(CGRect(x: left, y: y, width: width, height: self.thin))) }
        let under = max(0, baseline + underline - thin / 2)
        switch run.flags >> 8 & 7 {
        case 1: line(under)
        case 2:
            let low = max(0, under - 2 * thin)
            line(low)
            line(low + 2 * thin)
        case 3:
            // Curly: a wave of one cell's length, its crests a thickness above and below.
            let path = CGMutablePath()
            let amplitude = max(thin, 1)
            path.move(to: CGPoint(x: left, y: under))
            var x = left
            while x < left + width {
                let half = cell.width / 2
                path.addQuadCurve(to: CGPoint(x: x + half, y: under), control: CGPoint(x: x + half / 2, y: under + amplitude * 2))
                path.addQuadCurve(to: CGPoint(x: x + 2 * half, y: under), control: CGPoint(x: x + 1.5 * half, y: under - amplitude * 2))
                x += 2 * half
            }
            ctx.saveGState()
            ctx.clip(to: CGRect(x: left, y: 0, width: width, height: cell.height))
            ctx.addPath(path)
            ctx.strokePath()
            ctx.restoreGState()
        case 4, 5:
            let dash: [CGFloat] = run.flags >> 8 & 7 == 4 ? [thin, thin * 2] : [cell.width / 2, cell.width / 4]
            ctx.saveGState()
            ctx.setLineDash(phase: 0, lengths: dash)
            ctx.move(to: CGPoint(x: left, y: under + thin / 2))
            ctx.addLine(to: CGPoint(x: left + width, y: under + thin / 2))
            ctx.strokePath()
            ctx.restoreGState()
        default: break
        }
        if run.flags & 1 << 6 != 0 { line(baseline + strike - thin / 2) }
        if run.flags & 1 << 7 != 0 { line(cell.height - thin) }
    }

    private func snapped(_ r: CGRect) -> CGRect {
        let s = scale
        let x0 = (r.minX * s).rounded() / s
        let y0 = (r.minY * s).rounded() / s
        let x1 = (r.maxX * s).rounded() / s
        let y1 = (r.maxY * s).rounded() / s
        return CGRect(x: x0, y: y0, width: max(x1 - x0, 1 / s), height: max(y1 - y0, 1 / s))
    }

    // MARK: Shapes

    /// Arms of U+2500–U+254B as up, right, down, left: 0 none, 1 light, 2 heavy; "d3",
    /// "d4", "d2" marks a dashed line, followed by its direction and weight.
    private static let lines: [String] = [
        "0101", "0202", "1010", "2020", "d3h1", "d3h2", "d3v1", "d3v2", "d4h1", "d4h2", "d4v1", "d4v2",
        "0110", "0210", "0120", "0220", "0011", "0012", "0021", "0022",
        "1100", "1200", "2100", "2200", "1001", "1002", "2001", "2002",
        "1110", "1210", "2110", "1120", "2120", "2210", "1220", "2220",
        "1011", "1012", "2011", "1021", "2021", "2012", "1022", "2022",
        "0111", "0112", "0211", "0212", "0121", "0122", "0221", "0222",
        "1101", "1102", "1201", "1202", "2101", "2102", "2201", "2202",
        "1111", "1112", "1211", "1212", "2111", "1121", "2121", "2112",
        "2211", "1122", "1221", "2212", "1222", "2122", "2221", "2222",
        "d2h1", "d2h2", "d2v1", "d2v2",
    ]
    /// U+2574–U+257F: half lines.
    private static let halves = ["0001", "1000", "0100", "0010", "0002", "2000", "0200", "0020", "0201", "1020", "0102", "2010"]

    /// Draws a box-drawing line, block element or Powerline wedge; false for anything else.
    private func shape(_ c: UInt32, in box: CGRect, _ ctx: CGContext) -> Bool {
        switch c {
        case 0x2500...0x254F:
            let code = Array(Painter.lines[Int(c - 0x2500)])
            if code[0] == "d" {
                dashes(Int(String(code[1]))!, vertical: code[2] == "v", heavy: code[3] == "2", box, ctx)
            } else {
                arms(code.map { Int(String($0))! }, box, ctx)
            }
        case 0x2574...0x257F:
            arms(Array(Painter.halves[Int(c - 0x2574)]).map { Int(String($0))! }, box, ctx)
        case 0x256D...0x2570:
            corner(c, box, ctx)
        case 0x2580...0x259F:
            block(c, box, ctx)
        case 0xE0B0...0xE0B3:
            wedge(c, box, ctx)
        default:
            return false
        }
        return true
    }

    private func weight(_ w: Int) -> CGFloat {
        w == 2 ? stroke * 2 : stroke
    }

    /// Lines from the cell's centre to its edges. An arm reaches past the centre by half
    /// the width of the line it meets, so corners and crossings are solid.
    private func arms(_ a: [Int], _ box: CGRect, _ ctx: CGContext) {
        let cx = (box.midX * scale).rounded() / scale
        let cy = (box.midY * scale).rounded() / scale
        // a: up, right, down, left; the y axis points up.
        let pastV = a[1] + a[3] > 0 ? weight(max(a[1], a[3])) / 2 : 0
        let pastH = a[0] + a[2] > 0 ? weight(max(a[0], a[2])) / 2 : 0
        let fill = { (x: CGFloat, y: CGFloat, w: CGFloat, h: CGFloat) in
            ctx.fill(self.snapped(CGRect(x: x, y: y, width: w, height: h)))
        }
        if a[0] > 0 {
            let t = weight(a[0])
            fill(cx - t / 2, cy - pastV, t, box.maxY - cy + pastV)
        }
        if a[2] > 0 {
            let t = weight(a[2])
            fill(cx - t / 2, box.minY, t, cy - box.minY + pastV)
        }
        if a[1] > 0 {
            let t = weight(a[1])
            fill(cx - pastH, cy - t / 2, box.maxX - cx + pastH, t)
        }
        if a[3] > 0 {
            let t = weight(a[3])
            fill(box.minX, cy - t / 2, cx - box.minX + pastH, t)
        }
    }

    private func dashes(_ n: Int, vertical: Bool, heavy: Bool, _ box: CGRect, _ ctx: CGContext) {
        let t = weight(heavy ? 2 : 1)
        let length = vertical ? box.height : box.width
        let step = length / CGFloat(n)
        for i in 0..<n {
            let start = CGFloat(i) * step + step * 0.15
            let piece = step * 0.7
            let r = vertical
                ? CGRect(x: box.midX - t / 2, y: box.minY + start, width: t, height: piece)
                : CGRect(x: box.minX + start, y: box.midY - t / 2, width: piece, height: t)
            ctx.fill(snapped(r))
        }
    }

    /// ╭ ╮ ╯ ╰: two light arms joined by a quarter curve.
    private func corner(_ c: UInt32, _ box: CGRect, _ ctx: CGContext) {
        let cx = (box.midX * scale).rounded() / scale
        let cy = (box.midY * scale).rounded() / scale
        let r = min(box.width, box.height) / 2
        // (vertical arm towards, horizontal arm towards): down is -1, up +1; left -1, right +1.
        let (v, h): (CGFloat, CGFloat) =
            switch c {
            case 0x256D: (-1, 1)
            case 0x256E: (-1, -1)
            case 0x256F: (1, -1)
            default: (1, 1)
            }
        let path = CGMutablePath()
        path.move(to: CGPoint(x: cx, y: v < 0 ? box.minY : box.maxY))
        path.addLine(to: CGPoint(x: cx, y: cy + v * r))
        path.addQuadCurve(to: CGPoint(x: cx + h * r, y: cy), control: CGPoint(x: cx, y: cy))
        path.addLine(to: CGPoint(x: h < 0 ? box.minX : box.maxX, y: cy))
        ctx.saveGState()
        ctx.setLineWidth(stroke)
        ctx.setLineCap(.butt)
        ctx.addPath(path)
        ctx.strokePath()
        ctx.restoreGState()
    }

    private func block(_ c: UInt32, _ box: CGRect, _ ctx: CGContext) {
        let w = box.width
        let h = box.height
        let fill = { (x: CGFloat, y: CGFloat, fw: CGFloat, fh: CGFloat) in
            ctx.fill(self.snapped(CGRect(x: box.minX + x, y: box.minY + y, width: fw, height: fh)))
        }
        switch c {
        case 0x2580: fill(0, h / 2, w, h / 2)
        case 0x2581...0x2588: fill(0, 0, w, h * CGFloat(c - 0x2580) / 8)
        case 0x2589...0x258F: fill(0, 0, w * CGFloat(0x2590 - c) / 8, h)
        case 0x2590: fill(w / 2, 0, w / 2, h)
        case 0x2591...0x2593:
            ctx.saveGState()
            ctx.setAlpha(CGFloat(c - 0x2590) / 4)
            fill(0, 0, w, h)
            ctx.restoreGState()
        case 0x2594: fill(0, h * 7 / 8, w, h / 8)
        case 0x2595: fill(w * 7 / 8, 0, w / 8, h)
        default:
            // Quadrants: upper left 1, upper right 2, lower left 4, lower right 8.
            let quads: [UInt32: Int] = [
                0x2596: 4, 0x2597: 8, 0x2598: 1, 0x2599: 13, 0x259A: 9, 0x259B: 7, 0x259C: 11,
                0x259D: 2, 0x259E: 6, 0x259F: 14,
            ]
            let q = quads[c] ?? 0
            if q & 1 != 0 { fill(0, h / 2, w / 2, h / 2) }
            if q & 2 != 0 { fill(w / 2, h / 2, w / 2, h / 2) }
            if q & 4 != 0 { fill(0, 0, w / 2, h / 2) }
            if q & 8 != 0 { fill(w / 2, 0, w / 2, h / 2) }
        }
    }

    /// The Powerline separators: solid and outlined wedges, pointing right or left.
    private func wedge(_ c: UInt32, _ box: CGRect, _ ctx: CGContext) {
        let right = c == 0xE0B0 || c == 0xE0B1
        let (tip, back) = right ? (box.maxX, box.minX) : (box.minX, box.maxX)
        let path = CGMutablePath()
        path.move(to: CGPoint(x: back, y: box.maxY))
        path.addLine(to: CGPoint(x: tip, y: box.midY))
        path.addLine(to: CGPoint(x: back, y: box.minY))
        if c == 0xE0B0 || c == 0xE0B2 {
            path.closeSubpath()
            ctx.addPath(path)
            ctx.fillPath()
        } else {
            ctx.saveGState()
            ctx.setLineWidth(stroke)
            ctx.addPath(path)
            ctx.strokePath()
            ctx.restoreGState()
        }
    }
}
