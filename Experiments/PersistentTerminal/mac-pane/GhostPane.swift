import AppKit

// A PTY read can predate the echo. Keep one immediate draw and, only
// for direct panes, one follow-up during a single flood interval (Frames::ready).
struct EchoDraws: Equatable {
    private(set) var awaitingEcho = false
    private(set) var followUpUntil: ContinuousClock.Instant?
    var pending: Bool { awaitingEcho || followUpUntil != nil }

    mutating func submitted(_ queued: Bool, direct: Bool, at now: ContinuousClock.Instant = .now) {
        awaitingEcho = queued
        followUpUntil = queued && direct ? now.advanced(by: .milliseconds(8)) : nil
    }

    mutating func take(at now: ContinuousClock.Instant = .now) -> Bool {
        if awaitingEcho {
            awaitingEcho = false
            return true
        }
        defer { followUpUntil = nil }
        return followUpUntil.map { now < $0 } ?? false
    }
}

/// AppKit owns interaction; only the execution owner interprets VT output.
final class GhostPane: NSView, NSTextInputClient {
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
    // Only the native probe supplies these monotonic timestamps. The first
    // draw of a frame, not a later exposure, ends an echo measurement.
    var traceReply: (returned: UInt64, decoded: UInt64, accepted: UInt64)?
    private(set) var traceDraw: [UInt64] = []
    var traceHeader: ((ScreenFrame, [UInt64]) -> Void)?
    private(set) var traceCount = 0
    private(set) var traceRect = NSRect.zero
    private(set) var shape = 8
    private(set) var mouseMode = 0
    private var sentSize: [Int] = []
    var atRequestedSize: Bool {
        guard let cut else { return false }
        return sentSize == [cut.screen.columns, cut.screen.rows]
    }
    private var focused = false
    private var font = InstrumentStyle.defaultFont()
    private var palette = CorePalette.fallback
    private var painter: Painter!
    private var painted: Screen?
    private var selected = NSRange(location: NSNotFound, length: 0)
    private var anchor: NSRange?
    private var reportLeft = false
    private var reportRight = false
    private(set) var echoDraws = EchoDraws()
    private var paintFailed = false
    private var marked = ""
    private var insertion = NSRange(location: 0, length: 0)
    private var tracking: NSTrackingArea?
    private var mapped: GridText?
    private var grid: GridText {
        if let mapped { return mapped }
        let value = GridText(cut?.screen ?? Screen())
        mapped = value
        return value
    }

    init(session: TerminalSession, attach: String?) {
        self.session = session
        self.attach = attach
        super.init(frame: NSRect(x: 0, y: 0, width: 560, height: 350))
        setAccessibilityElement(true)
        setAccessibilityRole(.textArea)
        setAccessibilityLabel(attach == nil ? "Terminal" : "Hosted terminal")
    }
    required init?(coder: NSCoder) { nil }
    deinit { worker.close() }
    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    func start(_ program: String, _ args: [String], _ directory: String, _ environment: [String:String]) {
        var config: [String:Any] = ["program":program, "args":args, "directory":directory, "environment":environment]
        if let attach { config["attach"] = attach }
        worker.start(config, view: self)
    }

    func finish(_ why: String?, exitCode: Int32? = nil, reaped: Bool = false) {
        worker.close()
        pid = 0
        shape = 8
        window?.invalidateCursorRects(for: self)
        session?.failure = why
        session?.ended(exitCode, observed: attach == nil && reaped)
        needsDisplay = true
    }

    func accept(_ next: ScreenFrame, event: [String: Any]) {
        let rows = event["changed"] as? [NSNumber]
        let changed = rows?.isEmpty != true
        let prior = cut?.screen
        cut = next
        if changed {
            mapped = nil
            anchor = nil
            clearSelection()
            NSAccessibility.post(element: self, notification: .valueChanged)
        }
        pid = (event["pid"] as? NSNumber)?.int32Value ?? 0
        mouseMode = event["mouse"] as? Int ?? 0
        if mouseMode == 0 { reportLeft = false; reportRight = false }
        let pointer = event["pointer"] as? Int ?? 8
        if pointer != shape {
            shape = pointer
            window?.invalidateCursorRects(for: self)
        }
        session?.receivedOutput()
        if attach == nil, let title = event["title"] as? String { session?.onTitle?(title) }
        // ScreenFrame validated the delta indices in increasing order.
        // Include both cursor rows, even on a cursor-only hosted frame.
        if let rows, let prior, !hasMarkedText() {
            let first = min(prior.cursorY, next.screen.cursorY, rows.first?.intValue ?? prior.cursorY)
            let last = max(prior.cursorY, next.screen.cursorY, rows.last?.intValue ?? prior.cursorY)
            let h = painter.cell.height
            setNeedsDisplay(NSRect(x: 0, y: CGFloat(first) * h, width: bounds.width, height: CGFloat(last - first + 1) * h))
        } else {
            needsDisplay = true
        }
        if !next.screen.live {
            finish(nil, exitCode: (event["exit"] as? NSNumber)?.int32Value, reaped: event["reaped"] as? Bool == true)
            return
        }
        // A queued key cannot have echoed yet. A frame due during the
        // write can also be older output. Apply both, but leave painting
        // to AppKit and save the two fast draws for subsequent reads.
        if changed && echoDraws.pending
            && (attach != nil || (!worker.hasQueuedText && event["coalesce"] as? Bool != true))
            && echoDraws.take() && window?.firstResponder === self && window?.occlusionState.contains(.visible) == true {
            displayIfNeeded()
        }
        resizeOwner()
    }

    func configure(_ preferences: TerminalPreferences, _ colors: CorePalette) {
        font = preferences.font(at: CGFloat(preferences.fontSize))
        palette = colors
        rebuild()
    }
    func zoom(_ step: Int?, _ preferences: TerminalPreferences) {
        let size = step.map { font.pointSize + CGFloat($0) } ?? CGFloat(preferences.fontSize)
        font = preferences.font(at: TerminalSession.clampedFontSize(size))
        rebuild()
    }
    var renderedScale: CGFloat? { painted == nil ? nil : painter.scale }
    var ground: RGB { painter.theme.ground }
    func rebuild(scale: CGFloat? = nil) {
        let theme = Theme(ground: RGB(packed: Int(palette.background))!, text: RGB(packed: Int(palette.foreground))!,
                          cursor: RGB(packed: Int(palette.cursor))!)
        painter = Painter(font: font as CTFont, scale: scale ?? window?.backingScaleFactor ?? 2, theme: theme)
        painted = nil
        needsDisplay = true
        resizeOwner()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        rebuild()
    }

    override func viewWillMove(toWindow newWindow: NSWindow?) {
        updateFocus(false)
        NotificationCenter.default.removeObserver(self, name: NSWindow.didBecomeKeyNotification, object: window)
        NotificationCenter.default.removeObserver(self, name: NSWindow.didResignKeyNotification, object: window)
        super.viewWillMove(toWindow: newWindow)
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        drawn = 0
        needsDisplay = true
        guard let window else { return }
        for name in [NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification] {
            NotificationCenter.default.addObserver(self, selector: #selector(windowFocusChanged), name: name, object: window)
        }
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
        resizeOwner()
    }

    func hostNotice(_ message: String) {
        session?.failure = message
        // A queued request is not an acknowledgement. Reconcile from the
        // next live viewport, not a tight retry loop on the refusal itself.
        sentSize = []
    }

    private func resizeOwner() {
        guard cut?.screen.live == true, window != nil, bounds.width > 0, bounds.height > 0 else { return }
        let size = [min(160, max(10, Int(bounds.width / painter.cell.width))),
                    min(60, max(2, Int(bounds.height / painter.cell.height)))]
        if size != sentSize && send("size", size) { sentSize = size }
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
        guard painter.paint(screen, role: .controller, in: ctx, over: painted, redrawing: dirtyRect,
                            streaming: attach == nil) else {
            paintFailed = true
            finish("Unable to draw the terminal.")
            return
        }
        painted = screen
        let prepared = traceReply == nil ? 0 : DispatchTime.now().uptimeNanoseconds
        if selected.length > 0 {
            NSColor(rgb: palette.selection).withAlphaComponent(0.55).setFill()
            for rect in grid.rects(selected, painter.cell) { rect.fill() }
        }
        if !marked.isEmpty {
            (marked as NSString).draw(at: cursor.origin, withAttributes: [
                .font: font, .foregroundColor: NSColor(rgb: palette.foreground),
                .backgroundColor: NSColor(rgb: palette.background), .underlineStyle: NSUnderlineStyle.single.rawValue])
        }
        if traceReply != nil { traceCount += 1 }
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

    @discardableResult
    func send(_ key: String, _ value: Any) -> Bool {
        guard session?.finished == false, attach == nil || cut?.screen.live == true,
              worker.enqueue([key: value]) else {
            NSSound.beep()
            return false
        }
        return true
    }

    @objc private func windowFocusChanged(_ note: Notification) {
        updateFocus(window?.isKeyWindow == true && window?.firstResponder === self)
    }

    private func updateFocus(_ value: Bool) {
        guard attach == nil, focused != value, session?.finished == false else { return }
        if send("focus", value) { focused = value }
    }
    override func becomeFirstResponder() -> Bool {
        updateFocus(window?.isKeyWindow == true)
        return true
    }
    override func resignFirstResponder() -> Bool {
        updateFocus(false)
        return true
    }

    private func type(_ text: String, paste: Bool = false) {
        guard !text.isEmpty else { return }
        guard text.utf8.count <= (paste ? 8186 : 8192), !paste || text.unicodeScalars.allSatisfy({
            $0.properties.generalCategory != .control || "\n\r\t".unicodeScalars.contains($0)
        }) else { NSSound.beep(); return }
        let queued = send(paste ? "paste" : "input", text)
        echoDraws.submitted(queued, direct: attach == nil)
    }

    override func keyDown(with event: NSEvent) {
        let flags = event.modifierFlags
        if hasMarkedText() { interpretKeyEvents([event]); return }
        if flags.contains(.command) { super.keyDown(with: event); return }
        let modifier = 1 + (flags.contains(.shift) ? 1 : 0) + (flags.contains(.option) ? 2 : 0)
            + (flags.contains(.control) ? 4 : 0)
        if let key = [126:"A",125:"B",124:"C",123:"D",115:"H",119:"F"][Int(event.keyCode)] {
            if modifier == 1 { send("key", key) } else { type("\u{1b}[1;\(modifier)\(key)") }
            return
        }
        if let key = [116:5,121:6,117:3,114:2][Int(event.keyCode)] {
            type("\u{1b}[\(key)" + (modifier == 1 ? "" : ";\(modifier)") + "~")
            return
        }
        switch event.keyCode {
        case 36, 76: type("\r")
        case 48: type(flags.contains(.shift) ? "\u{1b}[Z" : "\t")
        case 51: type(flags.contains(.option) ? "\u{1b}\u{7f}" : "\u{7f}")
        case 53: type("\u{1b}")
        default:
            if flags.contains(.control), let char = event.charactersIgnoringModifiers?.uppercased().utf8.first,
               (64...95).contains(char) || char == 32 {
                type((flags.contains(.option) ? "\u{1b}" : "") + String(UnicodeScalar(char & 31)))
            } else {
                interpretKeyEvents([event])
            }
        }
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
    }
    func hasMarkedText() -> Bool { !marked.isEmpty }
    func unmarkText() {
        // Every text commit calls this, even ordinary typing. Painting the
        // unchanged screen here can block the arriving PTY echo.
        guard hasMarkedText() else { return }
        marked = ""
        needsDisplay = true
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
                      y: CGFloat(cut?.screen.cursorY ?? 0) * cell.height, width: cell.width, height: cell.height)
    }
    func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        actualRange?.pointee = range
        return window?.convertToScreen(convert(cursor, to: nil)) ?? .zero
    }
    func characterIndex(for point: NSPoint) -> Int {
        guard let window else { return NSNotFound }
        return grid.cell(convert(window.convertPoint(fromScreen: point), from: nil), painter.cell).location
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
        addCursorRect(visibleRect, cursor: pointer)
    }
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.activeInKeyWindow,.mouseMoved,.inVisibleRect], owner: self)
        addTrackingArea(area)
        tracking = area
    }
    private func pointer(_ event: NSEvent, button: Int, up: Bool = false) -> Bool {
        guard mouseMode > 0, let screen = cut?.screen else { return false }
        let point = convert(event.locationInWindow, from: nil)
        let x = min(screen.columns, max(1, Int(point.x / painter.cell.width) + 1))
        let y = min(screen.rows, max(1, Int(point.y / painter.cell.height) + 1))
        let code = button + (event.modifierFlags.contains(.control) ? 16 : 0)
            + (event.modifierFlags.contains(.option) ? 8 : 0)
        return send("mouse", [code, up, x, y] as [Any])
    }
    override func mouseMoved(with event: NSEvent) {
        if mouseMode == 3 && !event.modifierFlags.contains(.shift) { _ = pointer(event, button: 35) }
    }
    override func scrollWheel(with event: NSEvent) {
        if event.scrollingDeltaY != 0 && (event.modifierFlags.contains(.shift)
            || !pointer(event, button: event.scrollingDeltaY > 0 ? 64 : 65)) {
            super.scrollWheel(with: event)
        }
    }
    override func mouseDown(with event: NSEvent) {
        clicked?()
        window?.makeFirstResponder(self)
        // Shift chooses selection at mouse-down, never mid-gesture.
        reportLeft = !event.modifierFlags.contains(.shift) && pointer(event, button: 0)
        guard !reportLeft else { anchor = nil; return }
        let hit = grid.cell(convert(event.locationInWindow, from: nil), painter.cell)
        anchor = hit
        select(event.clickCount > 1 ? hit : NSRange(location: hit.location, length: 0))
    }
    override func mouseDragged(with event: NSEvent) {
        if reportLeft {
            if mouseMode >= 2 { _ = pointer(event, button: 32) }
            return
        }
        guard let anchor else { return }
        select(anchor.union(grid.cell(convert(event.locationInWindow, from: nil), painter.cell)))
    }
    override func mouseUp(with event: NSEvent) {
        anchor = nil
        if reportLeft { _ = pointer(event, button: 0, up: true) }
        reportLeft = false
    }
    override func rightMouseDown(with event: NSEvent) {
        reportRight = !event.modifierFlags.contains(.shift) && pointer(event, button: 2)
    }
    override func rightMouseUp(with event: NSEvent) {
        if reportRight { _ = pointer(event, button: 2, up: true) }
        reportRight = false
    }

    private func select(_ range: NSRange) {
        selected = range
        needsDisplay = true
        NSAccessibility.post(element: self, notification: .selectedTextChanged)
    }
    func clearSelection() {
        if selected.location != NSNotFound { select(NSRange(location: NSNotFound, length: 0)) }
    }
    var selection: String? {
        guard selected.length > 0, let r = Range(selected, in: grid.text) else { return nil }
        return String(grid.text[r])
    }
    @objc func copy(_ sender: Any?) { copySelection(to: .general) }
    func copySelection(to board: NSPasteboard) {
        guard let selection else { return }
        board.clearContents()
        board.setString(selection, forType: .string)
    }
    @objc func paste(_ sender: Any?) { pasteText(from: .general) }
    func pasteText(from board: NSPasteboard) {
        if let text = board.string(forType: .string) { type(text, paste: true) }
    }
    override func selectAll(_ sender: Any?) { select(NSRange(location: 0, length: grid.text.utf16.count)) }
    func find(_ query: String, forward: Bool) -> Bool {
        let text = grid.text as NSString
        let all = NSRange(location: 0, length: text.length)
        let options: NSString.CompareOptions = forward ? [.literal] : [.literal, .backwards]
        var range = all
        if selected.location != NSNotFound {
            range = forward ? NSRange(location: selected.upperBound, length: text.length - selected.upperBound)
                            : NSRange(location: 0, length: selected.location)
        }
        var result = text.range(of: query, options: options, range: range)
        if result.location == NSNotFound { result = text.range(of: query, options: options, range: all) }
        guard result.location != NSNotFound else { clearSelection(); return false }
        select(result)
        return true
    }

    override func accessibilityValue() -> Any? { grid.text }
    override func accessibilitySelectedText() -> String? { selection }
    override func accessibilitySelectedTextRange() -> NSRange { selected }
    override func accessibilityNumberOfCharacters() -> Int { grid.text.utf16.count }
}
