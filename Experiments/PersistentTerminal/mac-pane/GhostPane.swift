import AppKit

// A PTY read can predate the echo. A direct pane has one follow-up
// and can reserve one draw per distinct flood check, in either order.
struct EchoDraws: Equatable {
    enum Check: String { case none, early, late }
    private(set) var awaitingEcho = false
    private(set) var followUpUntil: ContinuousClock.Instant?
    private var earlyReserved = false
    private var lateReserved = false
    var pending: Bool { awaitingEcho || followUpUntil != nil }

    mutating func submitted(_ queued: Bool, direct: Bool, at now: ContinuousClock.Instant = .now) {
        awaitingEcho = queued
        earlyReserved = false
        lateReserved = false
        followUpUntil = queued && direct ? now.advanced(by: .milliseconds(8)) : nil
    }

    mutating func take(at now: ContinuousClock.Instant = .now, reserve: Check = .none) -> Bool {
        if awaitingEcho {
            awaitingEcho = false
            return true
        }
        let valid = followUpUntil.map { now < $0 } ?? false
        if valid && reserve == .early && !earlyReserved {
            earlyReserved = true
        } else if valid && reserve == .late && !lateReserved {
            lateReserved = true
        } else {
            followUpUntil = nil
        }
        return valid
    }
}

/// A read-only sheet owns its text and selection. No scroll or search
/// command here goes to the PTY; the live pane continues accepting frames.
@MainActor
final class HistoryReader: NSObject {
    weak var owner: GhostPane?
    let panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 580, height: 390),
                        styleMask: [.titled, .resizable], backing: .buffered, defer: false)
    let query = NSSearchField()
    let status = NSTextField(labelWithString: "")
    let text: NSTextView
    private let older = NSButton()
    private let newer = NSButton()
    private let refreshButton = NSButton()
    private var sequence: UInt64 = 0
    private(set) var start = 0
    private var end = 0
    private var after = 0
    private var total = 0
    private var needle = ""
    private var scanning = false
    private var busy = false
    private var valid = false
    private var suffix = ""
    private var boundaryUnchecked = false
    private var stopped = false

    init(_ owner: GhostPane, font: NSFont, palette: CorePalette) {
        self.owner = owner
        let scroll = NSTextView.scrollableTextView()
        text = scroll.documentView as! NSTextView
        super.init()
        panel.title = "Terminal History"
        panel.isReleasedWhenClosed = false
        panel.minSize = NSSize(width: 440, height: 240)
        text.isEditable = false
        text.isSelectable = true
        text.isRichText = false
        text.font = font
        text.backgroundColor = NSColor(rgb: palette.background)
        text.textColor = NSColor(rgb: palette.foreground)
        text.textContainerInset = NSSize(width: 10, height: 8)
        text.setAccessibilityLabel("Retained output")
        query.placeholderString = "Search retained output"
        query.setAccessibilityLabel("Search retained output")
        query.sendsSearchStringImmediately = false
        query.sendsWholeSearchString = true
        query.target = self
        query.action = #selector(search)
        status.lineBreakMode = .byTruncatingTail
        status.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        status.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let close = NSButton()
        for (button, title, action) in [(older,"Older",#selector(previous)), (newer,"Newer",#selector(next)),
                                         (refreshButton,"Refresh",#selector(reload)), (close,"Close",#selector(done))] {
            button.title = title
            button.bezelStyle = .rounded
            button.target = self
            button.action = action
        }
        close.keyEquivalent = "\u{1b}"
        let top = NSStackView(views: [query, older, newer, refreshButton])
        let bottom = NSStackView(views: [status, close])
        let stack = NSStackView(views: [top, scroll, bottom])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.translatesAutoresizingMaskIntoConstraints = false
        let content = panel.contentView!
        content.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 12),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -12),
            stack.topAnchor.constraint(equalTo: content.topAnchor, constant: 12),
            stack.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -12),
            top.widthAnchor.constraint(equalTo: stack.widthAnchor),
            bottom.widthAnchor.constraint(equalTo: stack.widthAnchor),
            scroll.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
        panel.initialFirstResponder = query
    }

    @objc func done() { panel.sheetParent?.endSheet(panel) }
    @objc private func search() { refresh(query.stringValue) }
    @objc private func reload() { refresh(query.stringValue) }
    @objc func previous() { browse(start) }
    @objc private func next() { browse(after) }

    private func browse(_ before: Int) {
        guard valid, !busy, before > 0 else { return }
        scanning = false
        suffix = ""
        request([sequence, UInt64(before)])
    }

    func refresh(_ value: String) {
        guard !busy && !stopped else { return }
        query.stringValue = value
        guard value.utf8.count <= 512 else { report("Search is limited to 512 UTF-8 bytes."); return }
        needle = value
        scanning = !needle.isEmpty
        suffix = ""
        boundaryUnchecked = false
        valid = false
        text.string = ""
        request(nil)
    }

    private func report(_ message: String) {
        status.stringValue = message
        status.toolTip = message
        older.isEnabled = !busy && valid && start > 0
        newer.isEnabled = !busy && valid && end < total
        refreshButton.isEnabled = !busy && !stopped
        query.isEnabled = !busy && !stopped
    }

    func ended() {
        stopped = true
        busy = false
        valid = false
        report("Terminal ended or disconnected. Showing earlier output.")
    }

    private func request(_ before: [UInt64]?) {
        guard !stopped else { return }
        busy = owner?.requestHistory(self, before: before) == true
        if !busy { valid = false }
        report(busy ? (scanning ? "Searching retained rows…" : "Reading history…") : "History unavailable.")
    }

    func receive(_ page: [String:Any]) {
        guard busy, !stopped else { return }
        busy = false
        valid = false
        guard page["status"] as? String == "ready",
              let cut = page["sequence"] as? NSNumber, let first = page["start"] as? Int,
              let count = page["total"] as? Int, let next = page["newer"] as? Int,
              let rows = page["lines"] as? [String],
              let wraps = page["wraps"] as? [Bool], rows.count == wraps.count else {
            switch page["status"] as? String {
            case "empty": report("No retained rows.")
            case "expired": report("History changed. Refresh to search the current rows.")
            default: report("History unavailable. Search incomplete.")
            }
            return
        }
        sequence = cut.uint64Value
        start = first
        end = first + rows.count
        after = next
        total = count
        valid = true
        var output = ""
        for (i, row) in rows.enumerated() {
            output += row
            if !wraps[i] && i + 1 < rows.count { output += "\n" }
        }
        // Only a known wrap can carry a match across two pages of this cut.
        if scanning && wraps.last == true && end == total {
            // A missing live frame cannot invalidate a retained hit. Keep
            // looking, but never turn an unchecked boundary into a miss.
            let prefix = owner?.livePrefix(at: sequence)
            boundaryUnchecked = prefix == nil
            suffix = prefix ?? ""
        }
        // Never allow a match starting wholly outside this page.
        let overlap = suffix.unicodeScalars.prefix(max(0, needle.unicodeScalars.count - 1))
        let searchable = scanning && wraps.last == true ? output + String(overlap) : output
        let match = (searchable as NSString).range(of: needle, options: [.literal,.backwards])
        let hit = !needle.isEmpty && match.location < output.utf16.count
        if scanning && !hit && start > 0 {
            suffix = String(searchable.unicodeScalars.prefix(512))
            request([sequence, UInt64(start)])
            return
        }
        let missed = scanning && !hit
        let incomplete = scanning && boundaryUnchecked
        scanning = false
        text.string = output
        // A hit can cross a page boundary. Only select/copy rows we actually
        // show; the rest of that match is on the newer page.
        let range = hit ? NSIntersectionRange(match, NSRange(location: 0, length: output.utf16.count))
                        : NSRange(location: end == total ? output.utf16.count : 0, length: 0)
        text.setSelectedRange(range)
        text.scrollRangeToVisible(range)
        let warning = incomplete ? "Search incomplete at the live screen · " : ""
        let position = "\(warning)Rows \(start + 1)–\(end) of \(total) retained"
        if missed && incomplete {
            report("Search incomplete at the live screen. Refresh to try again.")
        } else if hit && range.length < match.length {
            let whereNext = end == total ? "live screen" : "newer page"
            report("\(position) · match continues on \(whereNext)")
        } else {
            report(missed ? "No match in \(total) retained rows." : position)
        }
    }
}

/// The cells around the cursor without it. Core Animation shows and hides them, so a cursor
/// that blinks wakes nothing here and draws no frame.
final class CursorCover: NSView {
    var paint: ((CGContext) -> Void)?
    var blinking: Bool { !isHidden && layer?.animation(forKey: "blink") != nil }
    override var isFlipped: Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override func draw(_ dirtyRect: NSRect) {
        if let context = NSGraphicsContext.current?.cgContext { paint?(context) }
    }
    func blink(over rect: NSRect) {
        frame = rect
        needsDisplay = true
        isHidden = false
        let turns = CAKeyframeAnimation(keyPath: "opacity")
        turns.values = [1, 0]
        turns.keyTimes = [0, 0.5, 1]
        turns.calculationMode = .discrete
        turns.duration = 1
        turns.repeatCount = .infinity
        layer?.add(turns, forKey: "blink")
    }
    func stop() {
        guard !isHidden else { return }
        layer?.removeAnimation(forKey: "blink")
        isHidden = true
    }
}

/// A scroll bar over the right edge of a pane.
final class ScrollBar: NSScroller {
    static let width = NSScroller.scrollerWidth(for: .regular, scrollerStyle: .overlay)
    /// The pointer has the knob.
    private(set) var held = false
    override class var isCompatibleWithOverlayScrollers: Bool { true }
    override var acceptsFirstResponder: Bool { false }
    /// Outside a scroll view, one that is laid over the content lets every click through.
    override func hitTest(_ point: NSPoint) -> NSView? { !isHidden && frame.contains(point) ? self : nil }
    override func trackKnob(with event: NSEvent) {
        held = true
        defer { held = false }
        super.trackKnob(with: event)
    }
    override func resetCursorRects() { addCursorRect(bounds, cursor: .arrow) }
}

/// AppKit owns interaction; only the execution owner interprets VT output.
final class GhostPane: NSView, NSTextInputClient, NSUserInterfaceValidations {
    static var attachment: String? = {
        let args = CommandLine.arguments
        return args.count == 3 && args[1] == "--attach" ? args[2] : nil
    }()
    static func takeAttachment() -> String? {
        defer { attachment = nil }
        return attachment
    }

    weak var session: TerminalSession?
    let worker = PaneWorker()
    let attach: String?
    var shouldFocus: (() -> Bool)?
    var clicked: (() -> Void)?
    private(set) var pid: pid_t = 0
    private(set) var cut: ScreenFrame?
    private(set) var drawn: UInt64 = 0
    private(set) var drawTime: UInt64 = 0
    private(set) var firstDraw: UInt64?
    private var probingLaunch: Bool
    private(set) var launchFirstFrame: Date?
    private(set) var launchOutputFrame: Date?
    /// For the switch probe: record the next draw that covers text, as at launch.
    func probeNextDraw() { (probingLaunch, launchOutputFrame) = (true, nil) }
    // Only the native probe supplies these monotonic timestamps. The first
    // draw of a frame, not a later exposure, ends an echo measurement.
    var traceReply: (returned: UInt64, decoded: UInt64, accepted: UInt64)?
    private(set) var traceDraw: [UInt64] = []
    var traceHeader: ((ScreenFrame, [UInt64]) -> Void)?
    private(set) var traceCount = 0
    private(set) var traceRect = NSRect.zero
    private(set) var shape = 8
    private(set) var mouseMode = 0
    /// The Kitty keyboard flags of the running program.
    private(set) var keyboard = 0
    /// The key now going down, while AppKit makes its text.
    private var pressing: NSEvent?
    /// What was sent for each key that is down, by code. A key that started a
    /// composition sent nothing, so its release does not either.
    private var held: [UInt16: [String: Any]] = [:]
    private(set) var scrollback = 0
    private(set) var historyAvailable = false
    private var revision: UInt64?
    func livePrefix(at sequence: UInt64) -> String? {
        guard revision == sequence, !alternate, cut?.screen.scrolled != true else { return nil }
        return String(grid.text.unicodeScalars.prefix(512))
    }
    private var alternate = false
    private(set) var history: HistoryReader?
    private weak var pageTarget: HistoryReader?
    private var pagePending = false

    func showHistory(_ query: String = "") {
        guard let window, window.attachedSheet == nil, history == nil else { return }
        let reader = HistoryReader(self, font: font, palette: palette)
        history = reader
        window.beginSheet(reader.panel) { [weak self] _ in
            guard let self else { return }
            self.history = nil
            if self.shouldFocus?() == true { self.window?.makeFirstResponder(self) }
        }
        reader.refresh(query)
    }

    func requestHistory(_ reader: HistoryReader, before: [UInt64]?) -> Bool {
        guard history === reader, !pagePending, cut?.screen.live == true else { return false }
        let value: Any = before.map { $0 as Any } ?? NSNull()
        guard send("history", value) else { return false }
        pageTarget = reader
        pagePending = true
        return true
    }

    func receiveHistory(_ page: [String:Any]) {
        let target = pageTarget
        pageTarget = nil
        pagePending = false
        if target === history { target?.receive(page) }
    }
    private var sentSize: [Int] = []
    var atRequestedSize: Bool {
        guard let cut else { return false }
        return sentSize == [cut.screen.columns, cut.screen.rows]
    }
    private var focused = false
    /// The cursor's shape in Terminal Settings.
    private var caret = CursorShape.block
    private var spacing: CGFloat = 1
    /// Rows of earlier output, passed on when the shell starts and when it changes.
    private var keep: UInt32?
    /// The colours that programs are told if they ask.
    private var told: [UInt32]?
    private var started = false
    /// Turns of the wheel that are not a whole step yet.
    private var turned: CGFloat = 0
    /// A key ends the momentum of a flick, which would scroll away again.
    private var ignoresMomentum = false
    /// How far the rows are drawn above their places, in whole pixels to keep the letters sharp.
    var shift: CGFloat {
        ((cut?.screen.part ?? 0) * painter.cell.height * painter.scale).rounded() / painter.scale
    }
    /// Points that the text was made larger here than in the settings.
    private var zoomed: CGFloat = 0
    private var font = InstrumentStyle.defaultFont()
    private(set) var palette = CorePalette.fallback
    private(set) var painter: Painter!
    private var painted: Screen?
    private var selectionRange = NSRange(location: NSNotFound, length: 0)
    /// The selection by its cells. Its query is empty if Find did not make it.
    private var findMatch: GridText.Match?
    /// The selection is the match that the engine's search stands on.
    private var followsFind = false
    /// There is a search, and it has no answer yet to the last press of Return.
    private var searching = false
    private var waiting = false
    /// The number of the last end of a search that had no answer yet, and whether a frame
    /// from before it was left out.
    private var ended = 0
    /// The program is gone, and the session knows.
    private var over = false
    private var skipped = false
    /// Every search and every end of one has a number, from 1.
    private(set) var searches = 0
    /// Hears where a search stands, such as "3 of 120".
    var onFound: ((String) -> Void)?
    /// The web address under the pointer while Command is held, as the engine told it.
    private(set) var link: PaneLink?
    /// The cell of the last question for one, in which view, and its number.
    private var looking: (view: Int, at: GridText.Place)?
    private var looks = 0
    private var pointed = NSPoint.zero
    /// The button went down on this address.
    private var opening: String?
    let hint = LinkHint()
    /// A click on an address.
    var onLink: ((String) -> Void)?
    private var selected: NSRange {
        if let match = findMatch { return grid.range(of: match) }
        return selectionRange
    }
    /// A direct shell's engine holds the selection, also what is above or below the view.
    private var marking = false
    /// Every change that this pane asked of it has a number, from 1.
    private var marks = 0
    /// Some of it is not in view. Then the engine says what the text is.
    private var beyond = false
    private var markedText: String?
    /// Copy was chosen before the engine told the text. The answer with that number goes
    /// there, whatever is selected by then.
    private var copying: (board: NSPasteboard, number: Int)?
    /// The number of the view on screen. The engine knows by it what a place in it means.
    private(set) var view = 0
    /// The button is down, and the engine knows where.
    private var pressed = false
    /// Where the pointer is if it moved since, and what scrolls while it is held above or
    /// below the pane.
    private var dragging: NSPoint?
    private var pulling: Timer?
    private var anchor: GridText.Place?
    let cover = CursorCover()
    /// The cursor is one that blinks, once it has been still for half a second.
    private var blinks = true
    private var stillSince = DispatchTime.now()
    private var settling = false
    /// Over the text, and only for a moment after the view moved or under the pointer.
    let bar = ScrollBar()
    /// How many rows the view is above the running screen, and how many it can be.
    private var place = (up: 0, most: 0)
    /// What the drag selects by: cells, words or lines.
    private var clicks = 1
    private var reportLeft = false
    /// The other buttons, 1 in the middle and 2 on the right, whose press a program got.
    private var reported: Set<Int> = []
    private(set) var echoDraws = EchoDraws()
    private var paintFailed = false
    private var marked = ""
    private var insertion = NSRange(location: 0, length: 0)
    private var tracking: NSTrackingArea?
    private var mapped: GridText?
    private var grid: GridText {
        if let mapped { return mapped }
        let value = GridText(cut?.screen.visible ?? Screen())
        mapped = value
        return value
    }

    init(session: TerminalSession, attach: String?, probingLaunch: Bool = Probe.current == .launch || Probe.current == .switches) {
        self.probingLaunch = probingLaunch
        self.session = session
        self.attach = attach
        super.init(frame: NSRect(x: 0, y: 0, width: 560, height: 350))
        setAccessibilityElement(true)
        setAccessibilityRole(.textArea)
        setAccessibilityLabel(attach == nil ? "Terminal" : "Hosted terminal")
        cover.wantsLayer = true
        cover.alphaValue = 0
        cover.isHidden = true
        cover.paint = { [weak self] in self?.paintCover($0) }
        addSubview(cover)
        guard attach == nil else { return }
        addSubview(hint)
        bar.scrollerStyle = .overlay
        placeBar()
        bar.autoresizingMask = []
        bar.isEnabled = true
        bar.isHidden = true
        bar.target = self
        bar.action = #selector(barMoved)
        addSubview(bar)
    }
    required init?(coder: NSCoder) { nil }
    deinit { worker.close() }
    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    func start(_ program: String, _ args: [String], _ directory: String, _ environment: [String:String]) {
        var config: [String:Any] = ["program":program, "args":args, "directory":directory, "environment":environment]
        if let attach { config["attach"] = attach }
        config["keep"] = keep
        config["theme"] = told
        started = true
        worker.start(config, view: self)
    }

    func finish(_ why: String?, exitCode: Int32? = nil, reaped: Bool = false) {
        worker.close()
        end(why, exitCode: exitCode, reaped: reaped)
        // Nothing is left that could move the view.
        hideBar()
    }

    /// The program is gone. Of a program here, the engine and all its output stay.
    private func end(_ why: String?, exitCode: Int32?, reaped: Bool) {
        over = true
        history?.ended()
        cover.stop()
        pid = 0
        shape = 8
        window?.invalidateCursorRects(for: self)
        session?.failure = why
        session?.ended(exitCode, observed: attach == nil && reaped)
        needsDisplay = true
    }

    func accept(_ next: ScreenFrame, event: [String: Any]) {
        if attach == nil, let title = event["title"] as? String { session?.onTitle?(title) }
        if event["bell"] as? Bool == true { session?.onBell?() }
        if let copying, let told = event["marked_text"] as? [Any], told.first as? Int == copying.number {
            self.copying = nil
            if let text = told.last as? String { put(text, on: copying.board) }
        }
        // From before the end of a search that had no answer yet. The answer may have moved
        // the view, and the engine is about to move it back: draw neither.
        let search = event["search"] as? Int ?? 0
        if search < ended, next.screen.live || over {
            skipped = true
            return
        }
        var event = event
        if skipped {
            // Other rows may have changed in the frames that were not drawn.
            event.removeValue(forKey: "changed")
            skipped = false
        }
        let rows = event["changed"] as? [NSNumber]
        let changed = rows?.isEmpty != true
        let prior = cut?.screen.visible
        let shown = next.screen.visible
        cut = next
        let depth = event["scrollback"] as? Int ?? 0
        // New output does not move a view of earlier output.
        let held = prior?.scrolled == true && next.screen.scrolled
        let moved = scrollback != depth && !held || alternate != (event["alternate"] as? Bool ?? false)
        if changed || moved {
            mapped = nil
            // A drag goes on over output elsewhere, such as an agent's spinner.
            if let at = anchor?.row, let old = prior?.lines, moved || !old.indices.contains(at)
                || !shown.lines.indices.contains(at) || old[at] != shown.lines[at] { anchor = nil }
            // Rebase the text range lazily on copy, accessibility or Find
            // Next. Painting can reuse the same cells even during a flood.
            if !marking && (moved || findMatch?.survives(from: prior, to: shown) != true) {
                clearSelection()
            }
            NSAccessibility.post(element: self, notification: .valueChanged)
        }
        blinks = event["cursor_blinks"] as? Bool ?? true
        showCursor()
        let seen = view
        view = event["view"] as? Int ?? 0
        if marking, event["mark"] as? Int == marks { showMarked(event) }
        // Under a pointer that is held still there is other text now.
        if seen != view, dragging != nil { extend() }
        if let looking {
            if looking.view != view { showLink(nil) }
            else if let told = event["link"] as? [Any], told.first as? Int == looks { showLink(PaneLink(told)) }
            // A view that moves by less than a row keeps its number, and its rows are drawn anew.
            if changed || looking.view != view {
                self.looking = nil
                look(.command, at: pointed)
            }
        }
        let at = event["place"] as? [Int] ?? []
        let wasUp = place.up
        place = at.count == 2 ? (at[0], at[1]) : (0, 0)
        if searching, let answer = event["finds"] as? [Int], answer.count == 3 {
            // One answer is for every press of Return that the engine knew of.
            if search == searches { waiting = false }
            followsFind = true
            onFound?(answer[1] == 0 ? "No matches" : "\(answer[0]) of \(answer[1])" + (answer[2] == 0 ? "" : "+"))
        }
        // The match is the selection, until the user makes another.
        if followsFind {
            if let at = event["match"] as? [Int], at.count == 4 {
                let range = grid.cell(.init(row: at[0], column: at[1])).union(grid.cell(.init(row: at[2], column: at[3])))
                if !grid.has(findMatch, at: range) { select(range) }
            } else {
                clearSelection()
            }
        }
        pid = (event["pid"] as? NSNumber)?.int32Value ?? 0
        // A program that is gone wants no mouse and no pointer of its own, whatever it left.
        mouseMode = next.screen.live ? event["mouse"] as? Int ?? 0 : 0
        keyboard = event["keyboard"] as? Int ?? 0
        scrollback = depth
        historyAvailable = event["history_available"] as? Bool == true
        revision = (event["history_sequence"] as? NSNumber)?.uint64Value
        alternate = event["alternate"] as? Bool ?? false
        if mouseMode == 0 { reportLeft = false; reported = [] }
        // Not for output that a view at its end follows.
        if place.up + wasUp > 0, seen != view || prior?.part != next.screen.part {
            showBar()
        } else if !bar.isHidden {
            if hasBar { setBar() } else { hideBar() }
        }
        let pointer = next.screen.live ? event["pointer"] as? Int ?? 8 : 8
        if pointer != shape {
            shape = pointer
            window?.invalidateCursorRects(for: self)
        }
        // The worker can publish an empty initial grid before any PTY bytes.
        if !probingLaunch || next.text.contains(where: { !$0.allSatisfy(\.isWhitespace) }) {
            session?.receivedOutput()
        }
        // ScreenFrame validated the delta indices in increasing order.
        // Include both cursor rows, even on a cursor-only hosted frame.
        if let rows, let prior, !hasMarkedText(), prior.below == next.screen.below, prior.part == next.screen.part {
            let first = min(prior.cursorY, next.screen.cursorY, rows.first?.intValue ?? prior.cursorY)
            let last = max(prior.cursorY, next.screen.cursorY, rows.last?.intValue ?? prior.cursorY)
            let h = painter.cell.height
            setNeedsDisplay(NSRect(x: 0, y: CGFloat(first) * h, width: bounds.width, height: CGFloat(last - first + 1) * h))
        } else {
            needsDisplay = true
        }
        if !next.screen.live {
            let code = (event["exit"] as? NSNumber)?.int32Value
            if attach != nil {
                finish(nil, exitCode: code)
            } else if !over {
                end(nil, exitCode: code, reaped: event["reaped"] as? Bool == true)
            }
            resizeOwner()
            return
        }
        // A queued key cannot have echoed yet. A frame due during the
        // write can also be older output. Apply both, but leave painting
        // to AppKit and save the fast draws for subsequent reads.
        if changed && echoDraws.pending
            && (attach != nil || (!worker.hasQueuedText && event["coalesce"] as? Bool != true))
            && echoDraws.take(reserve: EchoDraws.Check(rawValue: event["reserve_draw"] as? String ?? "") ?? .none)
            && window?.firstResponder === self && window?.occlusionState.contains(.visible) == true {
            displayIfNeeded()
        }
        resizeOwner()
    }

    func configure(_ preferences: TerminalPreferences, _ colors: CorePalette) {
        font = preferences.font(at: TerminalSession.clampedFontSize(CGFloat(preferences.fontSize) + zoomed))
        spacing = CGFloat(preferences.lineSpacing)
        let telling = started && attach == nil && !worker.closed
        // A full queue refuses it. Then the next change of a setting tries again.
        if keep != preferences.scrollbackLines, !telling || ask("keep", preferences.scrollbackLines) {
            keep = preferences.scrollbackLines
        }
        let shown = [colors.foreground, colors.background, colors.cursor]
        if told != shown, !telling || ask("theme", shown) { told = shown }
        palette = colors
        caret = switch preferences.cursor {
        case .system, .block: .block
        case .bar: .bar
        case .underline: .underline
        }
        rebuild()
    }
    func zoom(_ step: Int?, _ preferences: TerminalPreferences) {
        let size = step.map { font.pointSize + CGFloat($0) } ?? CGFloat(preferences.fontSize)
        font = preferences.font(at: TerminalSession.clampedFontSize(size))
        zoomed = font.pointSize - CGFloat(preferences.fontSize)
        rebuild()
    }
    var renderedScale: CGFloat? { painted == nil ? nil : painter.scale }
    var ground: RGB { painter.theme.ground }
    func rebuild(scale: CGFloat? = nil) {
        painter = Painter(font: font as CTFont, scale: scale ?? window?.backingScaleFactor ?? 2,
                          theme: Theme(palette, shape: caret), spacing: spacing)
        painted = nil
        needsDisplay = true
        showCursor()
        resizeOwner()
    }

    /// Whole while anything happens to it or around it, and then it blinks.
    private func showCursor() {
        cover.stop()
        stillSince = .now()
        guard !settling, blinks, typing else { return }
        settling = true
        perform(#selector(blinkCursor), with: nil, afterDelay: 0.5, inModes: [.common])
    }
    @objc private func blinkCursor() {
        let still = Double(DispatchTime.now().uptimeNanoseconds - stillSince.uptimeNanoseconds) / 1e9
        if still < 0.49 {
            // Something happened since. One call at a time, however much output there is.
            perform(#selector(blinkCursor), with: nil, afterDelay: 0.5 - still, inModes: [.common])
            return
        }
        settling = false
        guard blinks, typing, marked.isEmpty, session?.finished == false, let screen = cut?.screen, screen.live, screen.cursorVisible,
              screen.below == nil, screen.cursorY < screen.rows,
              !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return }
        // A wide character has a cell more on either side.
        cover.blink(over: cursor.insetBy(dx: -painter.cell.width, dy: 0))
    }
    private func paintCover(_ ctx: CGContext) {
        guard var screen = cut?.screen else { return }
        screen.cursorVisible = false
        ctx.clip(to: cover.bounds)
        ctx.translateBy(x: -cover.frame.minX, y: -cover.frame.minY)
        ctx.setFillColor(painter.theme.ground.cg)
        ctx.fill(cover.frame)
        painter.paint(screen, role: .controller, in: ctx, over: painted, redrawing: cover.frame)
        paintSelection()
    }
    private func paintSelection() {
        guard selectionRange.length > 0 else { return }
        NSColor(rgb: palette.selection).withAlphaComponent(0.55).setFill()
        let scale = CGAffineTransform(a: painter.cell.width, b: 0, c: 0, d: painter.cell.height, tx: 0, ty: -shift)
        for rect in findMatch?.rects ?? grid.rects(selected) { rect.applying(scale).fill() }
    }

    private func paintLink() {
        guard let link, let columns = cut?.screen.columns else { return }
        NSColor(rgb: palette.foreground).setFill()
        let (width, height) = (painter.cell.width, painter.cell.height)
        for row in link.rects(columns) {
            NSRect(x: row.minX * width, y: row.maxY * height - shift - 1, width: row.width * width, height: 1).fill()
        }
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        rebuild()
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        updateFocus(false)
        (pressed, dragging) = (false, nil)
        lookAway()
        pull()
        NSObject.cancelPreviousPerformRequests(withTarget: self)
        bar.isHidden = true
        hiding = false
        settling = false
        cover.stop()
        NSWorkspace.shared.notificationCenter.removeObserver(self)
        NotificationCenter.default.removeObserver(self, name: NSWindow.didBecomeKeyNotification, object: window)
        NotificationCenter.default.removeObserver(self, name: NSWindow.didResignKeyNotification, object: window)
        super.viewWillMove(toWindow: newWindow)
    }

    /// Reduce Motion can have been turned on or off.
    @objc private func motionChanged() { showCursor() }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        drawn = 0
        needsDisplay = true
        guard let window else { return }
        if NSScroller.preferredScrollerStyle == .legacy, place.up > 0 { showBar() }
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(windowFocusChanged), name: name, object: window)
        }
        NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(motionChanged),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        DispatchQueue.main.async { [weak self] in
            guard let self, let window = self.window, !self.isHiddenOrHasHiddenAncestor else { return }
            if self.shouldFocus?() == true { window.makeFirstResponder(self) }
            self.session?.start()
            if self.painter.scale != window.backingScaleFactor { self.rebuild() }
            self.resizeOwner()
        }
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        placeBar()
        resizeOwner()
    }

    /// At the right edge. AppKit does not always move a hidden view along when the pane
    /// changes size, and then the pointer would look for the bar in vain.
    private func placeBar() {
        bar.frame = NSRect(x: bounds.width - ScrollBar.width, y: 0, width: ScrollBar.width, height: bounds.height)
    }

    func hostNotice(_ message: String) {
        session?.failure = message
        // A queued request is not an acknowledgement. Reconcile from the
        // next live viewport, not a tight retry loop on the refusal itself.
        sentSize = []
    }

    private func resizeOwner() {
        guard let cut, cut.screen.live || attach == nil, window != nil, bounds.width > 0, bounds.height > 0 else { return }
        let limit = gridLimit(hosted: attach != nil)
        let size = [min(limit.columns, max(10, Int(bounds.width / painter.cell.width))),
                    min(limit.rows, max(2, Int(bounds.height / painter.cell.height)))]
        if size != sentSize && worker.enqueue(["size": size]) { sentSize = size }
    }

    override func draw(_ dirtyRect: NSRect) {
        let begin = traceReply == nil ? 0 : DispatchTime.now().uptimeNanoseconds
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        ctx.setFillColor(painter.theme.ground.cg)
        ctx.fill(dirtyRect)
        guard let cut, !paintFailed else { return }
        var screen = cut.screen
        if session?.finished == true { screen.live = false }
        let filled = traceReply == nil ? 0 : DispatchTime.now().uptimeNanoseconds
        ctx.saveGState()
        if screen.below != nil {
            // Between two rows: one more shows, a part of it above and a part below.
            ctx.clip(to: CGRect(origin: .zero, size: painter.size(of: screen)))
            ctx.translateBy(x: 0, y: -shift)
            screen = screen.visible
        }
        let complete = painter.paint(screen, role: typing ? .controller : .observer, in: ctx, over: painted,
                                     redrawing: dirtyRect.offsetBy(dx: 0, dy: shift), streaming: attach == nil)
        ctx.restoreGState()
        guard complete else {
            paintFailed = true
            finish("Unable to draw the terminal.")
            return
        }
        painted = screen
        let prepared = traceReply == nil ? 0 : DispatchTime.now().uptimeNanoseconds
        paintSelection()
        paintLink()
        if !marked.isEmpty {
            (marked as NSString).draw(at: cursor.origin, withAttributes: [
                .font: font, .foregroundColor: NSColor(rgb: palette.foreground),
                .backgroundColor: NSColor(rgb: palette.background), .underlineStyle: NSUnderlineStyle.single.rawValue])
        }
        if traceReply != nil { traceCount += 1 }
        // A later exposure of the same cut can be the first draw that
        // actually covers text. Do not count an adjacent dirty rectangle.
        if probingLaunch {
            let now = Date()
            if launchFirstFrame == nil { launchFirstFrame = now }
            if screen.live, pid > 0, drawsText(screen, in: dirtyRect) {
                launchOutputFrame = now
                probingLaunch = false
            }
        }
        guard drawn != cut.id else { return }
        drawn = cut.id
        drawTime = DispatchTime.now().uptimeNanoseconds
        if let (reply, decoded, accepted) = traceReply {
            traceDraw = [reply, decoded, accepted, begin, filled, prepared, drawTime]
            traceRect = dirtyRect
            if dirtyRect.minY < painter.cell.height { traceHeader?(cut, traceDraw) }
        }
        if firstDraw == nil { firstDraw = drawTime }
    }

    private func drawsText(_ screen: Screen, in dirty: NSRect) -> Bool {
        let cell = painter.cell
        for (row, runs) in screen.lines.enumerated() {
            for run in runs where run.flags & 32 == 0 {
                for (offset, scalar) in run.text.unicodeScalars.enumerated() where !scalar.properties.isWhitespace {
                    let column = run.x + (run.span == nil ? offset : 0)
                    let rect = NSRect(x: CGFloat(column) * cell.width, y: CGFloat(row) * cell.height,
                                      width: CGFloat(run.span ?? 1) * cell.width, height: cell.height)
                    if dirty.intersects(rect) && needsToDraw(rect) { return true }
                }
            }
        }
        return false
    }

    @discardableResult
    func send(_ key: String, _ value: Any) -> Bool {
        guard session?.finished == false, attach == nil || cut?.screen.live == true,
              worker.enqueue([key: value]) else {
            NSSound.beep()
            return false
        }
        return true
    }

    /// Something for the engine here, not for the program. It works after the program's end.
    private func ask(_ key: String, _ value: Any) -> Bool {
        attach == nil && worker.enqueue([key: value])
    }

    /// Keys typed now reach this terminal. If not, its cursor is an outline.
    private var typing: Bool { window?.isKeyWindow == true && window?.firstResponder === self }

    @objc private func windowFocusChanged(_ note: Notification) {
        if window?.isKeyWindow != true { lookAway() }
        updateFocus(typing)
    }

    private func updateFocus(_ value: Bool) {
        // The whole row: a wide character's cursor covers two cells.
        setNeedsDisplay(NSRect(x: 0, y: cursor.minY, width: bounds.width, height: cursor.height))
        showCursor()
        guard attach == nil, focused != value, session?.finished == false else { return }
        if send("focus", value) { focused = value }
    }
    override func becomeFirstResponder() -> Bool {
        updateFocus(window?.isKeyWindow == true)
        return true
    }
    override func resignFirstResponder() -> Bool {
        held = [:]
        updateFocus(false)
        return true
    }

    private func type(_ text: String, paste: Bool = false) {
        guard !text.isEmpty else { return }
        // A shell here takes as long a paste as on Linux (LOCAL_PASTE), a host what one request
        // holds. The engine makes a space of what would act as a key.
        guard text.utf8.count <= (!paste ? 8192 : attach == nil ? 16 << 20 : 8186) else { NSSound.beep(); return }
        let queued = if !paste, let pressing {
            press(pressing, input: text)
        } else {
            send(paste ? "paste" : "input", text)
        }
        echoDraws.submitted(queued, direct: attach == nil)
    }

    /// A key for a program that asked for more than its bytes. `input` or `cursor` is
    /// what every other program gets. A shell's `page` scrolls the view instead.
    @discardableResult
    private func press(_ event: NSEvent, input: String = "", cursor: String? = nil, page: Int? = nil) -> Bool {
        let flags = event.modifierFlags
        let mods = modifiers(flags)
        let control = input.unicodeScalars.contains { $0.value < 32 || $0.value == 127 }
        let text = control ? "" : input
        // Without modifiers. Only Shift is in the characters that ignore them.
        let bare = flags.contains(.shift) ? event.characters(byApplyingModifiers: []) : event.charactersIgnoringModifiers
        var plain = bare?.unicodeScalars.first?.value ?? 0
        // Ctrl with a Hebrew or Russian letter: programs know it by the Latin one.
        if flags.contains(.control), plain > 127, let made = input.unicodeScalars.last?.value,
           (1...26).contains(made) { plain = made + 96 }
        if !flags.contains(.control), flags.contains(.option), plain > 127, input.utf8.count == 2, input.first == "\u{1b}",
           let made = input.lowercased().unicodeScalars.last?.value, made > 32, made < 127 { plain = made }
        var key: [String: Any] = ["code": event.keyCode, "mods": mods, "consumed": text.isEmpty ? 0 : mods & 5,
                                  "text": text, "plain": plain, "input": input,
                                  "action": event.isARepeat ? 2 : 1]
        key["cursor"] = cursor
        key["page"] = page
        guard send("press", key) else { return false }
        held[event.keyCode] = key
        return true
    }

    private func modifiers(_ flags: NSEvent.ModifierFlags) -> Int {
        (flags.contains(.shift) ? 1 : 0) | (flags.contains(.control) ? 2 : 0)
            | (flags.contains(.option) ? 4 : 0) | (flags.contains(.capsLock) ? 16 : 0)
    }

    override func keyUp(with event: NSEvent) {
        // Flag 2: the program wants to know when a key goes up.
        guard var key = held.removeValue(forKey: event.keyCode), keyboard & 2 != 0,
              session?.finished == false else { return }
        key.merge(["action": 0, "mods": modifiers(event.modifierFlags), "consumed": 0, "text": "", "input": ""]) { $1 }
        key["cursor"] = nil
        key["page"] = nil
        send("press", key)
    }

    override func keyDown(with event: NSEvent) {
        let flags = event.modifierFlags
        if hasMarkedText() { interpretKeyEvents([event]); return }
        if flags.contains(.command) { super.keyDown(with: event); return }
        if flags.intersection([.shift,.option,.control]) == .shift, let rows = cut?.screen.rows {
            // Page Up, Page Down, Home and End, as in VTE.
            let parts = [116: -rows * 256, 121: rows * 256, 115: Int(Int32.min), 119: Int(Int32.max)]
            if attach == nil, let by = parts[Int(event.keyCode)] { scroll(by); return }
            if attach != nil, historyAvailable, event.keyCode == 116 { showHistory(); return }
        }
        ignoresMomentum = true
        pressing = event
        defer { pressing = nil }
        let modifier = 1 + (flags.contains(.shift) ? 1 : 0) + (flags.contains(.option) ? 2 : 0)
            + (flags.contains(.control) ? 4 : 0)
        let option = flags.contains(.option) ? "\u{1b}" : ""
        if modifier == 3, let word = [123:"b",124:"f"][Int(event.keyCode)] {
            // Back and forward by a word, as the Mac's shells expect.
            type(option + word)
            return
        }
        if let key = [126:"A",125:"B",124:"C",123:"D",115:"H",119:"F"][Int(event.keyCode)] {
            if modifier == 1 || modifier == 3 && "AB".contains(key) { press(event, cursor: key) } else { type("\u{1b}[1;\(modifier)\(key)") }
            return
        }
        if modifier == 1, let (key, way) = [116:(5, -1),121:(6, 1)][Int(event.keyCode)], let rows = cut?.screen.rows {
            let by = way * rows * 256
            if over && attach == nil { scroll(by) } else { press(event, input: "\u{1b}[\(key)~", page: by) }
            return
        }
        if let key = [116:5,121:6,117:3,114:2][Int(event.keyCode)] {
            type("\u{1b}[\(key)" + (modifier == 1 ? "" : ";\(modifier)") + "~")
            return
        }
        // F1 to F12, as xterm sends them.
        if let key = [122:"P",120:"Q",99:"R",118:"S"][Int(event.keyCode)] {
            type(modifier == 1 ? "\u{1b}O\(key)" : "\u{1b}[1;\(modifier)\(key)")
            return
        }
        if let key = [96:15,97:17,98:18,100:19,101:20,109:21,103:23,111:24][Int(event.keyCode)] {
            type("\u{1b}[\(key)" + (modifier == 1 ? "" : ";\(modifier)") + "~")
            return
        }
        switch event.keyCode {
        case 36, 76: type(option + "\r")
        case 48: type(flags.contains(.shift) ? "\u{1b}[Z" : option + "\t")
        case 51: type(option + "\u{7f}")
        case 53: type(option + "\u{1b}")
        default:
            if flags.contains(.control), let char = event.charactersIgnoringModifiers?.uppercased().utf8.first,
               (64...95).contains(char) || char == 32 {
                type(option + String(UnicodeScalar(char & 31)))
            } else if flags.contains(.control), let made = event.characters, made.utf8.count == 1, made.utf8.first! < 32 {
                // A Hebrew or Russian key has no Latin letter; macOS says which control character it makes.
                type(option + made)
            } else if flags.contains(.option), let key = meta(event) {
                type(option + key)
            } else {
                interpretKeyEvents([event])
            }
        }
    }

    /// What Option with a character key sends after Escape. Nil if it is how this keyboard
    /// layout types an ASCII character, such as [ on a German one, or ~ with a space after it.
    private func meta(_ event: NSEvent) -> String? {
        func ascii(_ text: String?) -> String? {
            text.flatMap { $0.utf8.count == 1 && (32..<127).contains($0.utf8.first!) ? $0 : nil }
        }
        guard ascii(event.characters) == nil else { return nil }
        if event.characters?.isEmpty == true, let layout = KeyboardLayout.current,
           layout.needsOption(event.keyCode, shift: event.modifierFlags.contains(.shift)) { return nil }
        // A Hebrew or Russian key: the Latin letter it has with Command.
        return ascii(event.charactersIgnoringModifiers)
            ?? ascii(event.characters(byApplyingModifiers: event.modifierFlags.intersection(.shift).union(.command)))
    }

    private func plain(_ value: Any) -> String {
        (value as? NSAttributedString)?.string ?? value as? String ?? ""
    }
    // The IME owns the marked buffer, not the foreground program's line
    // editor. Never guess how to delete already committed PTY input.
    private func replacing(_ range: NSRange, with replacement: String) -> String? {
        if range.location == NSNotFound { return replacement }
        guard let r = Range(range, in: marked) else { NSSound.beep(); return nil }
        return marked.replacingCharacters(in: r, with: replacement)
    }
    func insertText(_ string: Any, replacementRange: NSRange) {
        guard let text = replacing(replacementRange, with: plain(string)) else { return }
        unmarkText()
        type(text)
    }
    func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        guard let text = replacing(replacementRange, with: plain(string)) else { return }
        marked = text
        insertion = selectedRange
        needsDisplay = true
        showCursor()
    }
    func hasMarkedText() -> Bool { !marked.isEmpty }
    func unmarkText() {
        // Every text commit calls this, even ordinary typing. Painting the
        // unchanged screen here can block the arriving PTY echo.
        guard hasMarkedText() else { return }
        marked = ""
        needsDisplay = true
        showCursor()
    }
    func markedRange() -> NSRange {
        NSRange(location: marked.isEmpty ? NSNotFound : 0, length: marked.utf16.count)
    }
    func selectedRange() -> NSRange { hasMarkedText() ? insertion : selected }
    func validAttributesForMarkedText() -> [NSAttributedString.Key] { [.underlineStyle] }
    func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
        guard let r = Range(range, in: marked) else { return nil }
        actualRange?.pointee = range
        return NSAttributedString(string: String(marked[r]))
    }
    var cursor: NSRect {
        let cell = painter.cell
        return NSRect(x: CGFloat(cut?.screen.cursorX ?? 0) * cell.width,
                      y: CGFloat(cut?.screen.cursorY ?? 0) * cell.height - shift, width: cell.width, height: cell.height)
    }
    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        actualRange?.pointee = range
        return window?.convertToScreen(convert(cursor, to: nil)) ?? .zero
    }
    func characterIndex(for point: NSPoint) -> Int {
        guard let window else { return NSNotFound }
        return grid.cell(place(convert(window.convertPoint(fromScreen: point), from: nil))).location
    }

    override func resetCursorRects() {
        let pointer: NSCursor = switch shape {
        case 0: .arrow
        case 3: .pointingHand
        case 6, 7: .crosshair
        case 11: .dragCopy
        case 13, 14: .operationNotAllowed
        case 15: .openHand
        case 16: .closedHand
        case 18, 28: .resizeLeftRight
        case 19, 29: .resizeUpDown
        default: .iBeam
        }
        addCursorRect(visibleRect, cursor: link == nil ? pointer : .pointingHand)
    }
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.activeInKeyWindow,.mouseMoved,.mouseEnteredAndExited,.inVisibleRect], owner: self)
        addTrackingArea(area)
        tracking = area
    }
    private func pointer(_ event: NSEvent, button: Int, up: Bool = false) -> Bool {
        // Over earlier output the mouse is the pane's.
        guard mouseMode > 0, let screen = cut?.screen, !screen.scrolled else { return false }
        let point = convert(event.locationInWindow, from: nil)
        let x = min(screen.columns, max(1, Int(point.x / painter.cell.width) + 1))
        let y = min(screen.rows, max(1, Int(point.y / painter.cell.height) + 1))
        let code = button + (event.modifierFlags.contains(.control) ? 16 : 0)
            + (event.modifierFlags.contains(.option) ? 8 : 0)
        return send("mouse", [code, up, x, y] as [Any])
    }
    /// With Command held, ask what the text under the pointer leads to.
    private func look(_ flags: NSEvent.ModifierFlags, at point: NSPoint) {
        guard flags.contains(.command), attach == nil, let screen = cut?.screen, bounds.contains(point),
              point.x < CGFloat(screen.columns) * painter.cell.width, bar.isHidden || !bar.frame.contains(point)
        else { return lookAway() }
        let at = place(point)
        pointed = point
        if let looking, looking == (view, at) { return }
        if link?.covers(at) != true { showLink(nil) }
        looking = (view, at)
        looks += 1
        _ = ask("link", [looks, view, at.row, at.column])
    }
    private func lookAway() {
        looking = nil
        showLink(nil)
    }
    private func showLink(_ next: PaneLink?) {
        guard next != link else { return }
        link = next
        if let next { hint.show(next, palette, in: bounds, awayFrom: pointed) } else { hint.isHidden = true }
        needsDisplay = true
        window?.invalidateCursorRects(for: self)
    }
    override func flagsChanged(with event: NSEvent) {
        if let window { look(event.modifierFlags, at: convert(window.mouseLocationOutsideOfEventStream, from: nil)) }
        super.flagsChanged(with: event)
    }
    override func mouseExited(with event: NSEvent) {
        lookAway()
        if !bar.isHidden { hideBarSoon() }
    }
    override func mouseMoved(with event: NSEvent) {
        look(event.modifierFlags, at: convert(event.locationInWindow, from: nil))
        if hasBar, bar.frame.contains(convert(event.locationInWindow, from: nil)) {
            if bar.isHidden { showBar() } else { hideBarSoon() }
        } else if !bar.isHidden, !hiding {
            // It rested on the bar until now. Later moves do not keep the bar up.
            hideBarSoon()
        }
        if mouseMode == 3 && !event.modifierFlags.contains(.shift) { _ = pointer(event, button: 35) }
    }
    override func scrollWheel(with event: NSEvent) {
        if event.phase == .began { turned = 0; ignoresMomentum = false }
        if ignoresMomentum && !event.momentumPhase.isEmpty { return }
        // With Shift, macOS turns a mouse's wheel sideways.
        let shifted = event.modifierFlags.contains(.shift)
        let delta = event.scrollingDeltaY == 0 && shifted ? event.scrollingDeltaX : event.scrollingDeltaY
        guard delta != 0, let screen = cut?.screen else { return }
        if attach != nil {
            // The host keeps the earlier output of its shells, and its view cannot move.
            if delta > 0, historyAvailable, scrollback > 0, !alternate, mouseMode == 0, event.momentumPhase.isEmpty {
                showHistory()
            } else if !shifted {
                _ = pointer(event, button: delta > 0 ? 64 : 65)
            }
            return
        }
        // Rows, up when positive: as far as the fingers moved, or three for a turn of the wheel.
        turned += event.hasPreciseScrollingDeltas ? delta / painter.cell.height : delta > 0 ? max(3, 3 * delta) : min(-3, 3 * delta)
        if screen.live && !shifted && !screen.scrolled && (mouseMode > 0 || alternate) {
            // For the program, in whole rows.
            let rows = Int(turned)
            turned -= CGFloat(rows)
            guard rows != 0 else { return }
            if mouseMode == 0 { send("wheel", -rows); return }
            for _ in 0..<min(abs(rows), 20) { _ = pointer(event, button: rows > 0 ? 64 : 65) }
        } else {
            let parts = Int(turned * 256)
            turned -= CGFloat(parts) / 256
            if parts != 0 { scroll(-parts) }
        }
    }
    /// Move the view by parts of a row, up when negative.
    /// Set the bar to where the view is. While it is dragged, it is where the pointer has it.
    private func setBar() {
        guard !bar.held, let screen = cut?.screen, place.most > 0 else { return }
        let up = CGFloat(place.up) - screen.part
        bar.doubleValue = Double(1 - up / CGFloat(place.most))
        bar.knobProportion = CGFloat(screen.rows) / CGFloat(screen.rows + place.most)
    }
    /// A full-screen program has no earlier output. Where a program has the mouse, the
    /// edge of its screen is the program's too.
    private var hasBar: Bool {
        attach == nil && !worker.closed && place.most > 0 && !alternate && (mouseMode == 0 || place.up > 0)
    }
    private func showBar() {
        guard hasBar else { return hideBar() }
        setBar()
        bar.knobStyle = NSColor(rgb: palette.background).brightnessComponent < 0.5 ? .light : .dark
        bar.isHidden = false
        hideBarSoon()
    }
    /// The bar is about to hide.
    private var hiding = false
    private func hideBarSoon() {
        hiding = true
        NSObject.cancelPreviousPerformRequests(withTarget: self, selector: #selector(hideBar), object: nil)
        perform(#selector(hideBar), with: nil, afterDelay: 1, inModes: [.common])
    }
    @objc private func hideBar() {
        if bar.held { return hideBarSoon() }
        hiding = false
        // The next move of the pointer asks again, and so does the view.
        if hasBar, let window, window.isKeyWindow,
           bar.frame.contains(convert(window.mouseLocationOutsideOfEventStream, from: nil)) { return }
        // With "Show scroll bars: Always" it stays until the view is back at the end.
        if hasBar, NSScroller.preferredScrollerStyle == .legacy, place.up > 0 { return }
        bar.isHidden = true
    }
    @objc private func barMoved() {
        guard let rows = cut?.screen.rows else { return }
        switch bar.hitPart {
        case .decrementPage: scroll(-max(1, rows - 1) * 256)
        case .incrementPage: scroll(max(1, rows - 1) * 256)
        default: _ = ask("place", Int(((1 - bar.doubleValue) * Double(place.most) * 256).rounded()))
        }
    }
    private func scroll(_ parts: Int) { _ = ask("scroll", min(max(parts, Int(Int32.min)), Int(Int32.max))) }
    override func mouseDown(with event: NSEvent) {
        clicked?()
        window?.makeFirstResponder(self)
        if event.modifierFlags.contains(.command), let link, link.covers(place(convert(event.locationInWindow, from: nil))) {
            // A double click opens it once.
            opening = event.clickCount == 1 ? link.target : nil
            return
        }
        // Shift chooses selection at mouse-down, never mid-gesture.
        reportLeft = !event.modifierFlags.contains(.shift) && pointer(event, button: 0)
        guard !reportLeft else { anchor = nil; return }
        let point = convert(event.locationInWindow, from: nil)
        let place = place(point)
        followsFind = false
        clearSelection()
        anchor = place
        clicks = event.clickCount
        let hit = unit(at: place)
        select(clicks > 1 ? hit : NSRange(location: grid.cell(place).location, length: 0))
        let ends = grid.ends(of: hit, at: place)
        let shown: Any = clicks > 1 ? grid.text(ends) : NSNull()
        guard mark(["from": [view, ends, shown] as [Any]]) else { return }
        marking = clicks > 1
        pressed = true
    }
    /// Ask the engine for a change to the selection. False if there is none here to ask.
    private func mark(_ change: Any) -> Bool {
        guard attach == nil, !worker.closed else { return false }
        marks += 1
        return ask("mark", [marks, change] as [Any])
    }
    /// Select from where the button went down to where the pointer is.
    private func extend() {
        guard let dragging else { return }
        var place = place(dragging)
        // Past an edge, everything up to it.
        if dragging.y < 0 { place = .init(row: 0, column: 0) }
        if dragging.y >= bounds.height { place = .init(row: place.row, column: (cut?.screen.columns ?? 1) - 1) }
        markedText = nil
        if mark(["to": [view, grid.ends(of: unit(at: place), at: place)] as [Any]]) { marking = true }
    }
    /// The engine's answer to the last change, or what a new view shows of the selection.
    private func showMarked(_ event: [String: Any]) {
        guard let at = event["marked"] as? [Int] else { marking = false; clearSelection(); return }
        beyond = event["beyond"] as? Bool == true
        if let told = event["marked_text"] as? [Any], told.first as? Int == marks { markedText = told.last as? String }
        var range = NSRange(location: NSNotFound, length: 0)
        if at.count == 4 {
            range = grid.cell(.init(row: at[0], column: at[1])).union(grid.cell(.init(row: at[2], column: at[3])))
        }
        if !grid.has(findMatch, at: range) { select(range) }
    }
    /// Scroll while the pointer is held above or below the pane, faster further away.
    private func pull() {
        guard let y = dragging?.y, y < 0 || y >= bounds.height else {
            pulling?.invalidate()
            pulling = nil
            return
        }
        guard pulling == nil else { return }
        let timer = Timer(timeInterval: 0.03, repeats: true) { [weak self] timer in
            MainActor.assumeIsolated {
                guard let self, let y = self.dragging?.y, !self.worker.closed else { return timer.invalidate() }
                let rows = min(20, 1 + Int((y < 0 ? -y : y - self.bounds.height) / self.painter.cell.height))
                self.scroll((y < 0 ? -rows : rows) * 256)
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        pulling = timer
    }
    private func place(_ point: NSPoint) -> GridText.Place {
        .init(row: min(max(0, Int((point.y + shift) / painter.cell.height)), (cut?.screen.visible.rows ?? 1) - 1),
              column: max(0, Int(point.x / painter.cell.width)))
    }
    /// Go to the next match of a text in all the output kept here, up or down. False if
    /// there is no engine here to ask: with a host, or after an error.
    func search(_ text: String, up: Bool) -> Bool {
        guard attach == nil, !worker.closed else { return false }
        if !text.isEmpty { clearSelection() }
        searches += 1
        let action = [text, up, searches, waiting] as [Any]
        searching = !text.isEmpty
        waiting = searching
        return ask("find", action)
    }
    /// End the search and drop its highlight. The view stays where an answer moved it, but
    /// goes back if that answer was never shown here.
    func endSearch() {
        if followsFind { clearSelection() }
        followsFind = false
        let unseen = waiting
        if searching, search("", up: true), unseen { ended = searches }
        searching = false
    }
    /// A cell, or its word after a double click, or its line after a third.
    private func unit(at place: GridText.Place) -> NSRange {
        let hit = grid.cell(place)
        return clicks == 1 ? hit : clicks == 2 ? grid.word(hit) : grid.line(hit)
    }
    override func mouseDragged(with event: NSEvent) {
        if reportLeft {
            if mouseMode >= 2 { _ = pointer(event, button: 32) }
            return
        }
        let point = convert(event.locationInWindow, from: nil)
        if let anchor { select(unit(at: anchor).union(unit(at: place(point)))) }
        guard pressed else { return }
        dragging = point
        extend()
        pull()
    }
    override func mouseUp(with event: NSEvent) {
        if let target = opening {
            opening = nil
            // Only what the hint told all along, and only if the pointer did not leave it.
            if let link, link.target == target, link.covers(place(convert(event.locationInWindow, from: nil))) { onLink?(target) }
            return
        }
        anchor = nil
        dragging = nil
        pull()
        if marking { _ = mark("text") } else if pressed { _ = mark("clear") }
        pressed = false
        if reportLeft { _ = pointer(event, button: 0, up: true) }
        reportLeft = false
    }
    override func rightMouseDown(with event: NSEvent) { down(event, 2) }
    override func rightMouseDragged(with event: NSEvent) { moved(event, 2) }
    override func rightMouseUp(with event: NSEvent) { up(event, 2) }
    override func otherMouseDown(with event: NSEvent) { if event.buttonNumber == 2 { down(event, 1) } }
    override func otherMouseDragged(with event: NSEvent) { if event.buttonNumber == 2 { moved(event, 1) } }
    override func otherMouseUp(with event: NSEvent) { if event.buttonNumber == 2 { up(event, 1) } }
    private func down(_ event: NSEvent, _ button: Int) {
        if !event.modifierFlags.contains(.shift), pointer(event, button: button) { reported.insert(button) }
    }
    private func moved(_ event: NSEvent, _ button: Int) {
        if mouseMode >= 2, reported.contains(button) { _ = pointer(event, button: 32 + button) }
    }
    private func up(_ event: NSEvent, _ button: Int) {
        if reported.remove(button) != nil { _ = pointer(event, button: button, up: true) }
    }

    private func select(_ range: NSRange, query: String? = nil) {
        findMatch = grid.match(query ?? "", range)
        selectionRange = range
        showCursor()
        needsDisplay = true
        NSAccessibility.post(element: self, notification: .selectedTextChanged)
    }
    func clearSelection() {
        if marking { marking = false; _ = mark("clear") }
        (beyond, markedText) = (false, nil)
        if selectionRange.location != NSNotFound { select(NSRange(location: NSNotFound, length: 0)) }
    }
    var selection: String? {
        if marking && beyond { return markedText }
        guard selected.length > 0, let r = Range(selected, in: grid.text) else { return nil }
        return String(grid.text[r])
    }
    func validateUserInterfaceItem(_ item: NSValidatedUserInterfaceItem) -> Bool {
        item.action != #selector(copy(_:)) || (marking && markedText == nil) || (markedText ?? selection)?.isEmpty == false
    }
    @objc func copy(_ sender: Any?) { copySelection(to: .general) }
    func copySelection(to board: NSPasteboard) {
        // The text can be longer than what is in view, and the engine has not told it yet.
        if marking, markedText == nil, mark("text") { copying = (board, marks); return }
        if let text = markedText ?? selection { put(text, on: board) }
    }
    /// Nothing to copy leaves what was copied before.
    private func put(_ text: String, on board: NSPasteboard) {
        guard !text.isEmpty else { return }
        board.clearContents()
        board.setString(text, forType: .string)
    }
    @objc func paste(_ sender: Any?) { pasteText(from: .general) }
    func pasteText(from board: NSPasteboard) {
        if let text = board.string(forType: .string) { type(text, paste: true) }
    }
    override func selectAll(_ sender: Any?) {
        followsFind = false
        clearSelection()
        select(NSRange(location: 0, length: grid.text.utf16.count))
        if mark("all"), mark("text") { marking = true }
    }
    func find(_ query: String, forward: Bool, wrap: Bool = true) -> Bool {
        let text = grid.text as NSString
        let all = NSRange(location: 0, length: text.length)
        let options: NSString.CompareOptions = forward ? [.literal] : [.literal, .backwards]
        var range = all
        // A pre-existing mouse selection is not a Find cursor. When a
        // history search follows, visit the entire grid before paging.
        if selected.location != NSNotFound && (wrap || findMatch?.query.utf8.elementsEqual(query.utf8) == true) {
            range = forward ? NSRange(location: selected.upperBound, length: text.length - selected.upperBound)
                            : NSRange(location: 0, length: selected.location)
        }
        var result = text.range(of: query, options: options, range: range)
        if wrap && result.location == NSNotFound { result = text.range(of: query, options: options, range: all) }
        clearSelection()
        guard result.location != NSNotFound else { return false }
        select(text.rangeOfComposedCharacterSequences(for: result), query: query)
        return true
    }

    override func accessibilityValue() -> Any? { grid.text }
    override func accessibilitySelectedText() -> String? { selection }
    override func accessibilitySelectedTextRange() -> NSRange { selected }
    override func accessibilityNumberOfCharacters() -> Int { grid.text.utf16.count }
    override func accessibilityVisibleCharacterRange() -> NSRange {
        NSRange(location: 0, length: accessibilityNumberOfCharacters())
    }
    override func accessibilityRange(for index: Int) -> NSRange {
        let text = grid.text as NSString
        guard index >= 0, index < text.length else { return NSRange(location: NSNotFound, length: 0) }
        return text.rangeOfComposedCharacterSequence(at: index)
    }
    private func accessible(_ range: NSRange) -> Bool {
        let n = accessibilityNumberOfCharacters()
        return range.location >= 0 && range.location <= n && range.length >= 0 && range.length <= n - range.location
    }
    override func accessibilityString(for range: NSRange) -> String? {
        guard accessible(range), let r = Range(range, in: grid.text) else { return nil }
        return String(grid.text[r])
    }
    override func accessibilityFrame(for range: NSRange) -> NSRect {
        guard let window, accessible(range), range.length > 0 else { return .zero }
        let cells = grid.rects(range).reduce(NSRect.null) { $0.union($1) }
        guard !cells.isNull else { return .zero }
        let scale = CGAffineTransform(a: painter.cell.width, b: 0, c: 0, d: painter.cell.height, tx: 0, ty: -shift)
        return window.convertToScreen(convert(cells.applying(scale), to: nil))
    }
}
