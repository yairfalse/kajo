import AppKit

enum PaneFlood: String {
    case immediate = "--pane-flood-child"
    case lag = "--pane-lag-child"
    case backlog = "--pane-backlog-child"
    case late = "--pane-late-child"

    func minimumWait(after keys: Int) -> UInt64 {
        switch self {
        case .immediate: 0
        case .lag: 4_000_000
        case .backlog: 1_000_000
        // Alternate the two observed readable-to-read delays during scrolling.
        case .late: keys.isMultiple(of: 2) ? 1_968_000 : 4_568_000
        }
    }
}

// Disposable foreground program for --native-load=same. One writer owns
// the whole stream: scrolling output cannot split an echo escape sequence.
func runPaneFloodChild(_ child: PaneFlood) throws {
    let backlog = child == .backlog || child == .late
    let lag = child == .lag
    var mode = termios()
    guard tcgetattr(STDIN_FILENO, &mode) == 0, mode.c_lflag & tcflag_t(ICANON | ECHO) == 0,
          isatty(STDOUT_FILENO) == 1 else { throw KajoError("Expected the probe PTY") }
    let output = FileHandle.standardOutput
    try output.write(contentsOf: Data("\u{1b}[2J\u{1b}[Hready\u{1b}[2;r\u{1b}[2;1H".utf8))
    var line = 0, echo = ""
    var pending: UInt64?
    let end = ContinuousClock.now.advanced(by: .seconds(15))
    while ContinuousClock.now < end {
        var readable: UInt64?
        if backlog, let since = pending {
            // Keep scrolling while the key sits unread on the PTY.
            if DispatchTime.now().uptimeNanoseconds - since >= child.minimumWait(after: echo.utf8.count) {
                readable = since
                pending = nil
            }
        } else if lag || backlog {
            // Model a busy program finishing output before servicing a key.
            // Poll rather than read so the byte stays on the PTY throughout.
            var fd = pollfd(fd: STDIN_FILENO, events: Int16(POLLIN), revents: 0)
            let result = Darwin.poll(&fd, 1, 0)
            guard result >= 0 else { throw KajoError("Flood poll failed") }
            if result > 0 {
                guard fd.revents == POLLIN else { throw KajoError("Lost probe input") }
                if backlog {
                    pending = DispatchTime.now().uptimeNanoseconds
                } else {
                    readable = DispatchTime.now().uptimeNanoseconds
                    line += 1
                    try output.write(contentsOf: Data("\(line)\n".utf8))
                    Thread.sleep(forTimeInterval: 0.004)
                }
            }
        }
        var byte: UInt8 = 0
        let n = (lag || backlog) && readable == nil ? 0 : Darwin.read(STDIN_FILENO, &byte, 1)
        let received = DispatchTime.now().uptimeNanoseconds
        guard n >= 0, readable == nil || n == 1 else { throw KajoError("Flood read failed") }
        var batch = ""
        if n == 1 {
            guard byte == 120, echo.count < 40 else { throw KajoError("Unexpected probe input") }
            echo.append("x")
            // A read may end mid-timestamp. Erase the previous terminator
            // before the new prefix so only a complete header can match.
            let stamp = readable.map { "\($0):\(received)" } ?? String(received)
            batch = "\u{1b}7\u{1b}[H\u{1b}[2K\(echo) \(stamp);\u{1b}8"
        }
        for _ in 0..<128 {
            line += 1
            batch += "\(line)\n"
        }
        try output.write(contentsOf: Data(batch.utf8))
    }
}

func checkEchoDraws() throws {
    let start = ContinuousClock.now
    var draws = EchoDraws()
    for (delay, expected) in [(5, true), (8, false)] {
        draws.submitted(true, direct: true, at: start)
        let response = start.advanced(by: .milliseconds(delay))
        guard draws.take(at: start.advanced(by: .milliseconds(2))),
              draws.take(at: response) == expected, !draws.pending, !draws.take(at: response) else {
            throw KajoError("Incorrect fast draw for a reader delayed by \(delay) ms")
        }
    }
    for (delay, expected) in [(2, true), (8, false)] {
        draws.submitted(true, direct: true, at: start)
        guard draws.take(at: start),
              draws.take(at: start.advanced(by: .milliseconds(1)), reserve: .early),
              draws.take(at: start.advanced(by: .milliseconds(delay)), reserve: .early) == expected,
              !draws.pending else { throw KajoError("Flood recheck renewed the draw window") }
    }
    for (delay, expected) in [(6, true), (8, false)] {
        draws.submitted(true, direct: true, at: start)
        guard draws.take(at: start),
              draws.take(at: start.advanced(by: .milliseconds(1)), reserve: .early),
              draws.take(at: start.advanced(by: .milliseconds(2)), reserve: .late),
              draws.take(at: start.advanced(by: .milliseconds(delay)), reserve: .late) == expected,
              !draws.pending else { throw KajoError("Incorrect late flood draw or renewed window") }
    }
    // A previous write's late check can precede this write's early one.
    draws.submitted(true, direct: true, at: start)
    guard draws.take(at: start),
          draws.take(at: start.advanced(by: .microseconds(700)), reserve: .late),
          draws.take(at: start.advanced(by: .milliseconds(1)), reserve: .early),
          draws.take(at: start.advanced(by: .milliseconds(2)), reserve: .late),
          !draws.pending else { throw KajoError("Overlapping writes lost or renewed a draw") }
    draws.submitted(true, direct: false, at: start)
    guard draws.take(at: start), !draws.take(at: start) else { throw KajoError("Hosted follow-up") }
    draws.submitted(true, direct: true, at: start)
    draws.submitted(false, direct: true, at: start)
    guard !draws.pending else { throw KajoError("Rejected input left a fast draw") }
    print("PASS one direct follow-up at 5 ms, expired at 8 ms; no hosted follow-up")
}

extension KajoApp {
    func runNativeProbe(_ window: NSWindow) {
        NSApplication.shared.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        Task { @MainActor in
            var result: Int32 = 0
            do {
                if Probe.current == .reference {
                    try await verifyReference(window)
                } else if let load = Probe.nativeLoad {
                    try await verifyLoad(window, load)
                } else {
                    try await verifyNative(window)
                    try checkBurstDrawing()
                    try await verifyHosted(window)
                }
            } catch {
                fputs("FAIL native terminal: \(error); \(model.terminals.active?.failure ?? "")\n", stderr)
                result = 1
            }
            model.terminals.stopAll()
            let code = result
            PaneWorker.exits.notify(queue: .main) { exit(code) }
        }
    }

    private func wait(_ what: String, until ready: () throws -> Bool) async throws {
        let end = ContinuousClock.now.advanced(by: .seconds(8))
        while try !ready() {
            if ContinuousClock.now >= end { throw KajoError("Timed out: \(what)") }
            try await Task.sleep(for: .milliseconds(2))
        }
    }

    private func verifyReference(_ window: NSWindow) async throws {
        guard let session = model.terminals.active, let start = Self.mainStarted else {
            throw KajoError("No reference shell")
        }
        let terminal = session.terminal
        try await wait("SwiftTerm prompt") {
            session.hasOutput && terminal.isOnScreen && window.firstResponder === terminal
                && String(decoding: terminal.getBufferAsData(), as: UTF8.self).contains("%")
        }
        print("SwiftTerm main to visible prompt check \(Int(Date().timeIntervalSince(start) * 1000)) ms")
        terminal.send(txt: "PS1='K> '; unset RPROMPT; setopt COMBINING_CHARS; printf '\\033[2J\\033[H'\r")
        try await wait("SwiftTerm clean prompt") {
            let text = String(decoding: terminal.getBufferAsData(), as: UTF8.self)
            return text.contains("K>") && !text.contains("PS1=")
        }
        print("reference-us: sample first-output frame (cumulative)")
        let times = try await terminal.measureEcho(prompt: "K> ")
        print(String(format: "SwiftTerm echo n=20: median %.3f ms, p95 %.3f ms", times[10], times[18]))
        let before = DispatchTime.now().uptimeNanoseconds
        terminal.send(txt: "\u{15}seq 1 50000 && printf 'finished-%d\\n' 42\r")
        try await wait("SwiftTerm scroll") {
            let text = String(decoding: terminal.getBufferAsData(), as: UTF8.self)
            return text.contains("49999") && text.contains("50000") && text.contains("finished-42")
        }
        print("SwiftTerm 50000 lines through buffer read \(Double(DispatchTime.now().uptimeNanoseconds - before)/1e6) ms")
        try await idleCPU()
    }

    /// Earlier output moves under the fingers, holds still under new output, and a key
    /// goes back to the prompt.
    private func checkScrolling(_ pane: GhostPane, _ window: NSWindow) async throws {
        func wheel(_ rows: CGFloat, momentum: Int64 = 0) throws {
            let points = Int32((rows * pane.painter.cell.height).rounded())
            guard let turn = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: points, wheel2: 0, wheel3: 0)
            else { throw KajoError("No wheel event") }
            turn.setIntegerValueField(.scrollWheelEventMomentumPhase, value: momentum)
            guard let event = NSEvent(cgEvent: turn), event.hasPreciseScrollingDeltas else { throw KajoError("No touchpad event") }
            pane.scrollWheel(with: event)
        }
        func press(_ code: UInt16, _ flags: NSEvent.ModifierFlags = .shift) throws {
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags,
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                characters: "", charactersIgnoringModifiers: "", isARepeat: false, keyCode: code) else { throw KajoError("No key") }
            pane.keyDown(with: event)
        }
        func top() -> Int { Int(pane.cut?.text.first?.trimmingCharacters(in: .whitespaces) ?? "") ?? -1 }
        func picture() throws -> NSBitmapImageRep {
            // It lies over the text, and is somewhere else in each picture.
            pane.bar.isHidden = true
            guard let image = pane.bitmapImageRepForCachingDisplay(in: pane.bounds) else { throw KajoError("No picture") }
            pane.cacheDisplay(in: pane.bounds, to: image)
            return image
        }
        // Whole pixel rows of one picture against another, `down` pixels lower.
        func same(_ a: NSBitmapImageRep, _ b: NSBitmapImageRep, from: Int, count: Int, down: Int) -> Bool {
            guard let a8 = a.bitmapData, let b8 = b.bitmapData, a.bytesPerRow == b.bytesPerRow else { return false }
            return memcmp(a8 + from * a.bytesPerRow, b8 + (from + down) * b.bytesPerRow, count * a.bytesPerRow) == 0
        }
        guard let rows = pane.cut?.screen.rows else { throw KajoError("No grid") }
        // The last line holds the shell, so that no prompt adds a row. More comes later by itself.
        pane.text("seq 1 300; printf 'SCROLL%d' $((40+2)); sleep 2.5; printf '\\nnew%d' 1 2 3 4 5; read -r reply\r")
        try await wait("300 lines") { pane.content.contains("SCROLL42") }
        let first = top()
        try wheel(1)
        try await wait("one row up") { top() == first - 1 && pane.cut?.screen.scrolled == true && pane.cut?.screen.below == nil }
        let one = try picture()
        try wheel(1)
        try await wait("two rows up") { top() == first - 2 }
        let two = try picture()
        let cell = Int(pane.painter.cell.height * pane.painter.scale)
        let half = CGFloat(cell / 2) / CGFloat(cell)
        try wheel(-half)
        try await wait("between two rows") { pane.cut?.screen.below != nil }
        let between = try picture()
        let shift = Int((pane.cut!.screen.part * CGFloat(cell)).rounded())
        // The row that shows at the bottom can be clicked too.
        guard let click = NSEvent.mouseEvent(with: .leftMouseDown, location: pane.convert(NSPoint(x: 1,
                y: CGFloat(rows) * pane.painter.cell.height - 2), to: nil), modifierFlags: [], timestamp: 0,
                windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 2, pressure: 1)
        else { throw KajoError("No mouse event") }
        pane.mouseDown(with: click)
        guard let picked = pane.selection.flatMap({ Int($0) }), picked == first - 2 + rows else {
            throw KajoError("A click on the bottom row selected \(pane.selection ?? "nothing"), not \(first - 2 + rows)")
        }
        pane.mouseUp(with: click)
        pane.clearSelection()
        guard top() == first - 2, shift > 0, shift < cell,
              same(between, two, from: 0, count: rows * cell - shift, down: shift),
              same(between, one, from: cell - shift, count: rows * cell - (cell - shift), down: shift - cell) else {
            throw KajoError("The rows between \(first - 2) and \(first - 1) are not drawn \(shift) of \(cell) pixels up")
        }
        // New output leaves the view where it is.
        try wheel(half)
        try await wait("whole rows again") { pane.cut?.screen.below == nil && top() == first - 2 }
        // Turns that come faster than the engine takes them add up.
        for _ in 0..<40 { try wheel(1) }
        try await wait("forty rows up") { top() == first - 42 }
        for _ in 0..<40 { try wheel(-1) }
        try await wait("forty rows down") { top() == first - 2 }
        pane.mouseDown(with: click)
        pane.mouseUp(with: click)
        guard let picked = pane.selection, Int(picked) != nil else { throw KajoError("Nothing selected in earlier output") }
        let kept = pane.scrollback
        try await wait("output below the view") { pane.scrollback >= kept + 5 }
        guard top() == first - 2, pane.cut?.screen.scrolled == true else { throw KajoError("New output moved the view") }
        guard pane.selection == picked else { throw KajoError("New output below the view cleared the selection in it") }
        pane.text("\r")
        try await wait("back at the prompt after a key") { pane.cut?.screen.scrolled == false && pane.content.contains("new5") }
        try press(116)
        try await wait("a page up") { pane.cut?.screen.scrolled == true && pane.scrollback > kept }
        try press(115)
        try await wait("the oldest line") { pane.cut?.screen.scrolled == true && !pane.content.contains("300") }
        let oldest = pane.content
        try wheel(-2)
        try await wait("two rows down") { pane.content != oldest }
        try press(119)
        try await wait("the newest line") { pane.cut?.screen.scrolled == false && pane.content.contains("new5") }
        // Without Shift too, as long as a shell has the keyboard.
        try press(116, [])
        try await wait("Page Up in a shell") { pane.cut?.screen.scrolled == true }
        try press(121, [])
        try await wait("Page Down in a shell") { pane.cut?.screen.scrolled == false }
        // A key ends the momentum of a flick, until the fingers move again.
        guard let letter = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: window.windowNumber, context: nil, characters: "a", charactersIgnoringModifiers: "a",
            isARepeat: false, keyCode: 0) else { throw KajoError("No key") }
        pane.keyDown(with: letter)
        try wheel(5, momentum: 2)
        // Nothing answers a turn that is ignored. A key would go back to the prompt anyway.
        try await Task.sleep(for: .milliseconds(150))
        guard pane.cut?.screen.scrolled == false else { throw KajoError("Momentum scrolled away from what was typed") }
        try wheel(5)
        try await wait("the fingers again") { pane.cut?.screen.scrolled == true }
        pane.text("\u{15}")
        try await wait("the prompt again") { pane.cut?.screen.scrolled == false }
        // A full-screen program that does not follow the mouse gets arrow keys.
        pane.text("seq 1 300 | less -P 'KAJO-WHEEL'\r")
        try await wait("less") { pane.content.contains("KAJO-WHEEL") && top() == 1 }
        try wheel(-3)
        try await wait("three lines down in less") { top() == 4 }
        try press(121, [])
        try await wait("Page Down in less") { top() > rows && pane.cut?.screen.scrolled == false }
        pane.text("q")
        // Only the shell's screen shows the command.
        try await wait("less exit") { pane.content.contains("less -P 'KAJO-WHEEL'") }
        // It can also read keys without a screen of its own or a word about it.
        pane.text("clear; seq 1 300 | less -X --no-keypad\r")
        try await wait("less in the shell's screen") { top() == 1 && pane.content.contains("\n20\n") }
        try press(121, [])
        try await wait("Page Down in that less") { !pane.content.contains("\n20\n") && pane.cut?.screen.scrolled == false }
        pane.text("q")
        try await wait("the prompt after that less") { pane.content.contains("K>") }
        // A program that only prints does not take the keys.
        pane.text("printf 'BUILD%d' $((40+2)); sleep 1\r")
        try await wait("a program that runs") { pane.content.contains("BUILD42") }
        try press(116, [])
        try await wait("Page Up while it runs") { pane.cut?.screen.scrolled == true }
        pane.text("\r")
        try await wait("the prompt after it") { pane.cut?.screen.scrolled == false }
        // Another shell in front of this one reads single keys, but scrolls like it.
        // The quotes keep the prompt out of the command, which shows before that shell runs. No
        // clear: that takes the earlier output too, and nothing is left to scroll.
        pane.text("PS1='IN''NER> ' /bin/zsh -f\r")
        try await wait("the inner shell") { pane.content.contains("INNER>") }
        try press(116, [])
        try await wait("Page Up in the inner shell") { pane.cut?.screen.scrolled == true }
        pane.text("exit\r")
        // Its prompt is above too. This one is the last thing on the screen.
        try await wait("the outer shell") {
            pane.cut?.screen.scrolled == false
                && pane.content.trimmingCharacters(in: .whitespacesAndNewlines).hasSuffix("K>")
        }
        print("PASS earlier output scrolls in place by parts of a row, stays under new output, and a key returns to the prompt; less gets the wheel and the page keys")
    }

    /// As the pointer does it: AppKit takes the moves from the queue until the button is up.
    private func dragBar(_ pane: GhostPane, by points: CGFloat) throws {
        let bar = pane.bar
        let knob = bar.rect(for: .knob)
        func mouse(_ type: NSEvent.EventType, _ y: CGFloat) throws -> NSEvent {
            let at = bar.convert(NSPoint(x: knob.midX, y: y), to: nil)
            guard let event = NSEvent.mouseEvent(with: type, location: at, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: pane.window?.windowNumber ?? 0, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)
            else { throw KajoError("No mouse event") }
            return event
        }
        NSApp.postEvent(try mouse(.leftMouseDragged, knob.midY + points / 2), atStart: false)
        NSApp.postEvent(try mouse(.leftMouseDragged, knob.midY + points), atStart: false)
        NSApp.postEvent(try mouse(.leftMouseUp, knob.midY + points), atStart: false)
        bar.mouseDown(with: try mouse(.leftMouseDown, knob.midY))
        guard !bar.held else { throw KajoError("The knob is still held after the button is up") }
    }

    private func moveToEdge(_ pane: GhostPane) throws -> NSEvent {
        try move(pane, to: NSPoint(x: pane.bounds.maxX - 2, y: pane.bounds.midY))
    }

    private func move(_ pane: GhostPane, to point: NSPoint) throws -> NSEvent {
        guard let move = NSEvent.mouseEvent(with: .mouseMoved, location: pane.convert(point, to: nil),
            modifierFlags: [], timestamp: 0, windowNumber: pane.window?.windowNumber ?? 0, context: nil, eventNumber: 1, clickCount: 0, pressure: 0)
        else { throw KajoError("No mouse event") }
        return move
    }

    /// A scroll bar shows for a moment when the view moves, says where that is, and moves it.
    private func checkScrollBar(_ pane: GhostPane) async throws {
        func turn(_ rows: CGFloat) throws {
            let points = Int32((rows * pane.painter.cell.height).rounded())
            guard let made = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: points, wheel2: 0, wheel3: 0),
                  let event = NSEvent(cgEvent: made) else { throw KajoError("No wheel event") }
            pane.scrollWheel(with: event)
        }
        let edge = NSPoint(x: pane.frame.maxX - 2, y: pane.frame.midY)
        pane.text("seq 2001 2300; printf 'BAR%d' $((40+2)); read -r reply; printf '\\033[?1000hTAKES%d' $((40+2)); read -r reply; printf '\\033[?1000l'\r")
        try await wait("output for the scroll bar") { pane.content.contains("BAR42") }
        try await wait("no scroll bar for output that the view follows") { pane.bar.isHidden }
        guard pane.hitTest(edge) === pane else { throw KajoError("A hidden scroll bar takes the pointer") }
        // AppKit can leave a hidden view behind when the pane changes size. Wherever it was, it is at the edge then.
        let size = pane.frame.size
        pane.bar.frame = NSRect(x: 2000, y: 0, width: ScrollBar.width, height: 9)
        for size in [NSSize(width: size.width - 40, height: size.height - 40), size] {
            pane.setFrameSize(size)
            guard pane.bar.frame == NSRect(x: size.width - ScrollBar.width, y: 0, width: ScrollBar.width, height: size.height) else {
                throw KajoError("The scroll bar is at \(pane.bar.frame) in a pane of \(size)")
            }
        }
        try turn(5)
        try await wait("the scroll bar") { !pane.bar.isHidden && pane.cut?.screen.scrolled == true }
        guard pane.hitTest(edge) === pane.bar, pane.bar.doubleValue > 0.9, pane.bar.doubleValue < 1, pane.bar.knobProportion < 0.2 else {
            throw KajoError("The scroll bar is at \(pane.bar.doubleValue), \(pane.bar.knobProportion) high, over \(String(describing: pane.hitTest(edge)))")
        }
        let last = pane.content
        try dragBar(pane, by: -2 * pane.frame.height)
        try await wait("the oldest output") { pane.content != last && pane.bar.doubleValue == 0 }
        try turn(3)
        try await Task.sleep(for: .milliseconds(100))
        guard pane.bar.doubleValue == 0 else { throw KajoError("Something is above the oldest output") }
        // The real pointer can rest there, and then the bar stays.
        func under() -> Bool {
            guard let window = pane.window else { return false }
            return window.isKeyWindow && pane.bar.frame.contains(pane.convert(window.mouseLocationOutsideOfEventStream, from: nil))
        }
        if NSScroller.preferredScrollerStyle == .overlay {
            try await wait("no scroll bar when nothing moves") { pane.bar.isHidden || under() }
        } else {
            // "Show scroll bars: Always"
            try await Task.sleep(for: .milliseconds(1500))
            guard !pane.bar.isHidden else { throw KajoError("The scroll bar left, and it should always show") }
        }
        guard pane.cut?.screen.scrolled == true else { throw KajoError("The view left with the scroll bar") }
        try turn(-1)
        try await wait("the scroll bar again") { !pane.bar.isHidden }
        if NSScroller.preferredScrollerStyle == .overlay {
            // Moves elsewhere in the pane do not keep it over the text.
            let elsewhere = try move(pane, to: NSPoint(x: pane.bounds.midX, y: pane.bounds.midY))
            try await wait("no scroll bar while the pointer moves elsewhere") {
                pane.mouseMoved(with: elsewhere)
                return pane.bar.isHidden || under()
            }
        } else {
            // It is there in another window too, before anything moves.
            pane.viewWillMove(toWindow: pane.window)
            pane.viewDidMoveToWindow()
            guard !pane.bar.isHidden else { throw KajoError("The scroll bar stayed behind, and it should always show") }
        }
        try dragBar(pane, by: 2 * pane.frame.height)
        try await wait("the running screen") { pane.cut?.screen.scrolled == false && pane.content.contains("BAR42") }
        // The pointer at the edge asks for the bar, until a program takes the mouse.
        try await wait("no scroll bar on the running screen") { pane.bar.isHidden || under() }
        let move = try moveToEdge(pane)
        pane.mouseMoved(with: move)
        guard pane.hitTest(edge) === pane.bar else { throw KajoError("The pointer at the edge shows no scroll bar") }
        pane.text("\r")
        try await wait("a program that takes the mouse") {
            if !pane.content.contains("TAKES42") { pane.mouseMoved(with: move) }
            return pane.content.contains("TAKES42")
        }
        pane.mouseMoved(with: move)
        guard pane.mouseMode == 1, pane.hitTest(edge) === pane else { throw KajoError("The scroll bar is over a program's screen") }
        pane.text("\r")
        print("PASS a scroll bar shows where the view is when it moves, moves it, and leaves the edge to the text after that")
    }

    /// A program that follows the mouse gets the middle and the right button. Copy is
    /// offered only with a selection.
    private func checkButtons(_ pane: GhostPane) async throws {
        func mouse(_ type: CGEventType, _ button: CGMouseButton, _ column: Int) throws -> NSEvent {
            let at = pane.convert(NSPoint(x: (CGFloat(column) + 0.5) * pane.painter.cell.width, y: 2), to: nil)
            // An event made here has no window: what it calls its place in one is a place on the screen.
            let height = NSScreen.screens[0].frame.height
            guard let made = CGEvent(mouseEventSource: nil, mouseType: type,
                                     mouseCursorPosition: CGPoint(x: at.x, y: height - at.y), mouseButton: button)
            else { throw KajoError("No mouse event") }
            guard let event = NSEvent(cgEvent: made), event.window == nil else { throw KajoError("No event") }
            return event
        }
        let sent = "\u{1b}[<1;1;1M\u{1b}[<33;3;1M\u{1b}[<1;3;1m\u{1b}[<2;1;1M\u{1b}[<34;3;1M\u{1b}[<2;3;1m"
        pane.text("stty raw -echo; printf '\\033[?1002h\\033[?1006hMOUSE%d' $((40+2)); head -c \(sent.utf8.count) | od -An -v -tx1; printf '\\033[?1002l\\033[?1006l'; stty sane\r")
        try await wait("a program that follows the mouse") { pane.content.contains("MOUSE42") && pane.mouseMode == 2 }
        pane.otherMouseDown(with: try mouse(.otherMouseDown, .center, 0))
        pane.otherMouseDragged(with: try mouse(.otherMouseDragged, .center, 2))
        pane.otherMouseUp(with: try mouse(.otherMouseUp, .center, 2))
        pane.rightMouseDown(with: try mouse(.rightMouseDown, .right, 0))
        pane.rightMouseDragged(with: try mouse(.rightMouseDragged, .right, 2))
        pane.rightMouseUp(with: try mouse(.rightMouseUp, .right, 2))
        let expected = sent.utf8.map { String(format: "%02x", $0) }.joined(separator: " ")
        do {
            try await wait("the middle and the right button") {
                pane.content.split(whereSeparator: \.isWhitespace).joined(separator: " ").contains(expected)
            }
        } catch { throw KajoError("\(error.localizedDescription) Expected \(expected), the pane shows \(pane.content.suffix(400))") }
        try await wait("the mouse back") { pane.mouseMode == 0 }
        let copy = NSMenuItem(title: "Copy", action: #selector(GhostPane.copy(_:)), keyEquivalent: "")
        pane.clearSelection()
        guard !pane.validateUserInterfaceItem(copy) else { throw KajoError("Copy is offered without a selection") }
        pane.selectAll(nil)
        guard pane.validateUserInterfaceItem(copy) else { throw KajoError("Copy is not offered for a selection") }
        pane.clearSelection()
        print("PASS the middle and the right button reach a program that follows the mouse; Copy needs a selection")
    }

    /// Words and lines, and a selection that outlives output elsewhere on the screen.
    private func checkSelecting(_ pane: GhostPane, _ window: NSWindow) async throws {
        func click(_ type: NSEvent.EventType, _ column: Int, _ row: Int, _ clicks: Int) throws {
            let cell = pane.painter.cell
            let point = NSPoint(x: (CGFloat(column) + 0.5) * cell.width, y: (CGFloat(row) + 0.5) * cell.height)
            guard let event = NSEvent.mouseEvent(with: type, location: pane.convert(point, to: nil), modifierFlags: [],
                timestamp: 0, windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: clicks, pressure: 1)
            else { throw KajoError("No mouse event") }
            switch type {
            case .leftMouseDown: pane.mouseDown(with: event)
            case .leftMouseUp: pane.mouseUp(with: event)
            default: pane.mouseDragged(with: event)
            }
        }
        func expect(_ text: String?, _ what: String) throws {
            guard pane.selection == text else { throw KajoError("\(what) selected \(pane.selection ?? "nothing"), not \(text ?? "nothing")") }
        }
        pane.text("clear; printf '\\nopen (src/a-b_c.rs) now\\n界界 end\\n'; for i in 1 2 3 4 5 6 7 8 9; do printf '\\0337\\033[1;30HTICK%d\\0338' $i; sleep 0.05; done; printf 'TICKED%d' $((40+2)); read -r reply\r")
        try await wait("a line that changes") { pane.content.contains("TICK1") }
        try click(.leftMouseDown, 8, 1, 2)
        try expect("src/a-b_c.rs", "A double click")
        try click(.leftMouseUp, 8, 1, 2)
        try click(.leftMouseDown, 5, 1, 2)
        try expect("(", "A double click on a bracket")
        try click(.leftMouseDown, 1, 2, 2)
        try expect("界界", "A double click on half a wide character")
        try click(.leftMouseDown, 1, 2, 3)
        try expect("界界 end", "A triple click")
        try click(.leftMouseUp, 1, 2, 3)
        // Down, output elsewhere, and only then the drag.
        try click(.leftMouseDown, 0, 1, 1)
        let before = pane.cut?.text[0]
        try await wait("output during a drag") { pane.cut?.text[0] != before }
        try click(.leftMouseDragged, 3, 1, 1)
        try expect("open", "A drag over output elsewhere")
        try click(.leftMouseUp, 3, 1, 1)
        try await wait("the end of the output") { pane.content.contains("TICKED42") }
        try expect("open", "Output elsewhere")
        pane.text("\r")
        pane.text("printf '\\033[2;1HOPEN\\033[6;1H'\r")
        try await wait("a changed line") { pane.content.contains("OPEN (src") }
        try expect(nil, "Output over the selection")
        // A resize can take the row that a drag began on.
        guard let rows = pane.cut?.screen.rows, let height = Optional(pane.frame.height) else { throw KajoError("No grid") }
        try click(.leftMouseDown, 0, rows - 1, 1)
        var preferences = TerminalPreferences.defaults
        preferences.lineSpacing = 1.5
        pane.configure(preferences, CorePalette.resolve(preferences))
        try await wait("fewer rows during a drag") { pane.cut.map { $0.screen.rows < rows } == true && pane.frame.height == height }
        try click(.leftMouseDragged, 3, 0, 1)
        try click(.leftMouseUp, 3, 0, 1)
        pane.configure(.defaults, CorePalette.resolve(.defaults))
        try await wait("the rows back") { pane.cut?.screen.rows == rows }
        print("PASS double and triple clicks select words and lines, and a selection outlives output elsewhere")
    }

    /// A drag past the top edge scrolls and selects what comes into view. The selection
    /// stays with its text when the view moves away, and Copy takes all of it.
    private func checkLongSelection(_ pane: GhostPane, _ window: NSWindow) async throws {
        func mouse(_ type: NSEvent.EventType, _ column: Int, _ row: CGFloat, clicks: Int = 1) throws {
            let cell = pane.painter.cell
            let point = NSPoint(x: (CGFloat(column) + 0.5) * cell.width, y: (row + 0.5) * cell.height)
            guard let event = NSEvent.mouseEvent(with: type, location: pane.convert(point, to: nil), modifierFlags: [],
                timestamp: 0, windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: clicks, pressure: 1)
            else { throw KajoError("No mouse event") }
            switch type {
            case .leftMouseDown: pane.mouseDown(with: event)
            case .leftMouseUp: pane.mouseUp(with: event)
            default: pane.mouseDragged(with: event)
            }
        }
        func number(_ row: Int) -> Int {
            Int(pane.cut.flatMap { $0.text.indices.contains(row) ? $0.text[row].trimmingCharacters(in: .whitespaces) : nil } ?? "") ?? -1
        }
        let board = NSPasteboard(name: .init("com.falsesystems.kajo.long-selection-probe"))
        defer { board.releaseGlobally() }
        func copied(_ text: String, _ what: String) async throws {
            board.clearContents()
            pane.copySelection(to: board)
            try await wait(what) { board.string(forType: .string) != nil }
            let got = board.string(forType: .string) ?? ""
            guard got == text else { throw KajoError("\(what) copied \(got.count) characters, not \(text.count): \(got.prefix(60).debugDescription)") }
        }
        func lines(_ range: ClosedRange<Int>) -> String { range.map(String.init).joined(separator: "\n") }
        pane.text("clear; seq 1001 1300; printf 'LONG%d' $((40+2)); read -r reply; printf 'later%d\\n' 1 2 3; printf 'MORE%d' $((40+2)); read -r reply\r")
        try await wait("300 numbered lines") { pane.content.contains("LONG42") && number(3) > 1000 }
        let last = number(3)
        try mouse(.leftMouseDown, 3, 3)
        try mouse(.leftMouseDragged, 3, -3)
        // The pointer does not move again. The view goes on by itself.
        try await wait("scrolling under a held pointer") { number(1) > 1000 && number(1) < last - 100 }
        try mouse(.leftMouseDragged, 0, 1)
        try mouse(.leftMouseUp, 0, 1)
        // Copy comes before the engine can have answered.
        let from = number(1)
        let all = lines(from...last)
        try await copied(all, "Copy right after a long drag")
        let held = number(1)
        try await Task.sleep(for: .milliseconds(120))
        guard held == number(1), from == held else { throw KajoError("The view went on scrolling after the button was up") }
        guard pane.selection == all else { throw KajoError("The selection is \(pane.selection?.count ?? 0) characters, not \(all.count)") }
        guard let end = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .shift, timestamp: 0,
            windowNumber: window.windowNumber, context: nil, characters: "", charactersIgnoringModifiers: "",
            isARepeat: false, keyCode: 119) else { throw KajoError("No key") }
        pane.keyDown(with: end)
        try await wait("the running screen") { pane.cut?.screen.scrolled == false }
        guard pane.selection == all else { throw KajoError("Scrolling away lost the selection") }
        try await copied(all, "Copy after scrolling away")
        // Keys go back to the running screen and leave the selection alone, as output does.
        pane.text("\r")
        try await wait("output after the selection") { pane.content.contains("MORE42") }
        try await copied(all, "Copy after more output")
        pane.selectAll(nil)
        board.clearContents()
        pane.copySelection(to: board)
        try await wait("Copy after Select All") { board.string(forType: .string)?.contains(lines(1001...1300) + "\nLONG42") == true }
        // A click right after Copy, before the engine can have answered.
        board.clearContents()
        pane.selectAll(nil)
        pane.copySelection(to: board)
        try mouse(.leftMouseDown, 0, 0)
        try mouse(.leftMouseUp, 0, 0)
        guard pane.selection == nil else { throw KajoError("A click left \(pane.selection?.count ?? 0) characters selected") }
        try await wait("Copy before a click") { board.string(forType: .string)?.contains(lines(1001...1300) + "\nLONG42") == true }
        // There is nothing to copy where nothing was written.
        board.clearContents()
        board.setString("from before", forType: .string)
        try mouse(.leftMouseDown, 40, 1, clicks: 2)
        try mouse(.leftMouseUp, 40, 1, clicks: 2)
        pane.copySelection(to: board)
        let item = NSMenuItem(title: "Copy", action: #selector(GhostPane.copy(_:)), keyEquivalent: "")
        try await wait("Copy to be off for an empty cell") { !pane.validateUserInterfaceItem(item) }
        pane.copySelection(to: board)
        guard board.string(forType: .string) == "from before" else { throw KajoError("Copy of an empty cell replaced what was copied before") }
        // The rows that are selected are below the pane once it is smaller.
        let size = window.frame
        let rows = pane.cut?.screen.rows ?? 0
        try mouse(.leftMouseDown, 0, CGFloat(rows - 3))
        try mouse(.leftMouseDragged, 3, CGFloat(rows - 2))
        try mouse(.leftMouseUp, 3, CGFloat(rows - 2))
        guard let before = pane.selection else { throw KajoError("Nothing is selected at the bottom") }
        window.setFrame(NSRect(x: size.minX, y: size.minY, width: size.width * 0.7, height: size.height * 0.5), display: true)
        try await wait("a smaller pane") { (pane.cut?.screen.rows ?? rows) < rows }
        _ = (pane.selection, pane.selectedRange(), pane.accessibilitySelectedText())
        window.setFrame(size, display: true)
        try await wait("the old size") { pane.cut?.screen.rows == rows }
        try await wait("the selection after two new sizes") { pane.selection == before }
        try mouse(.leftMouseDown, 0, 0)
        try mouse(.leftMouseUp, 0, 0)
        // The engine selects a clicked line only if it has the text that the pane shows.
        let columns = pane.cut?.screen.columns ?? 0
        pane.text("\r")
        pane.text("clear; printf '\\tone  two\\nkey \\033[8msecret\\033[0m end\\n\\033[44mbar\\033[K\\033[0m\\n界 é end\\n%0*d\\nODD%d' \(columns + 5) 7 $((40+2)); read -r reply; seq 3001 3200; printf 'HELD%d' $((40+2)); read -r reply\r")
        try await wait("lines with more than text in them") { pane.content.contains("ODD42") }
        for (row, text) in ["        one  two", "key        end", "bar", "界 é end", String(repeating: "0", count: columns + 4) + "7"].enumerated() {
            try mouse(.leftMouseDown, 1, CGFloat(row), clicks: 3)
            try mouse(.leftMouseUp, 1, CGFloat(row), clicks: 3)
            try await copied(text, "Copy of clicked line \(row)")
        }
        // A press alone selects nothing, also while output moves the text under it.
        try mouse(.leftMouseDown, 0, 3)
        pane.text("\r")
        try await wait("output under a held button") { pane.content.contains("HELD42") }
        try await Task.sleep(for: .milliseconds(100))
        guard !pane.validateUserInterfaceItem(item) else { throw KajoError("Output selected text under a held button") }
        try mouse(.leftMouseUp, 0, 3)
        pane.text("\r")
        print("PASS a drag past the edge scrolls and selects, and Copy takes everything selected above and below the view")
    }

    /// Line spacing and the kept history follow the settings while the shell runs, and a
    /// text size chosen in the pane outlives a change of another setting.
    private func checkSettings(_ pane: GhostPane) async throws {
        var preferences = TerminalPreferences.defaults
        let palette = CorePalette.resolve(preferences)
        guard let rows = pane.cut?.screen.rows else { throw KajoError("No grid") }
        let height = pane.cursor.height
        preferences.lineSpacing = 1.5
        pane.configure(preferences, palette)
        guard abs(pane.cursor.height / height - 1.5) < 0.05 else {
            throw KajoError("Rows of \(height) became \(pane.cursor.height) at a line spacing of 1.5")
        }
        try await wait("fewer, higher rows") { pane.cut.map { $0.screen.rows < rows * 3 / 4 } == true }
        pane.zoom(2, preferences)
        let zoomed = pane.cursor.height
        preferences.lineSpacing = 1
        preferences.cursor = .bar
        pane.configure(preferences, palette)
        guard zoomed > height * 1.5, pane.cursor.height > height else { throw KajoError("A setting undid the text size") }
        pane.zoom(nil, preferences)
        pane.configure(.defaults, palette)
        guard pane.cursor.height == height else { throw KajoError("The defaults did not come back") }
        try await wait("the rows back") { pane.cut?.screen.rows == rows }
        for (index, lines) in [UInt32(5000), 0, 500].enumerated() {
            preferences = .defaults
            preferences.scrollbackLines = lines
            pane.configure(preferences, palette)
            pane.text("seq 1 9000; printf 'KEPT\(index)%d\\n' $((40+2))\r")
            try await wait("9000 lines") { pane.content.contains("KEPT\(index)42") }
            guard lines == 0 ? pane.scrollback == 0 : (Int(lines)...Int(lines) + 2000).contains(pane.scrollback) else {
                throw KajoError("\(pane.scrollback) lines kept, not \(lines)")
            }
        }
        print("PASS line spacing and kept history follow the settings, and a zoomed text size stays")
    }

    /// The cursor's shape, from a program or else from the settings, and its outline
    /// while keys go elsewhere. Read back from the pane's own drawing.
    private func checkCursor(_ pane: GhostPane, _ window: NSWindow) async throws {
        func drawn() throws -> String {
            let cell = pane.cursor
            guard let image = pane.bitmapImageRepForCachingDisplay(in: cell) else { throw KajoError("No cursor image") }
            pane.cacheDisplay(in: cell, to: image)
            func on(_ x: CGFloat, _ y: CGFloat) throws -> Bool {
                let last = (x: image.pixelsWide - 1, y: image.pixelsHigh - 1)
                guard let color = image.colorAt(x: Int((CGFloat(last.x) * x).rounded()), y: Int((CGFloat(last.y) * y).rounded()))?
                    .usingColorSpace(.sRGB) else { throw KajoError("No cursor pixel") }
                return color.redComponent > 0.6
            }
            // Left, top, right, bottom and the middle of an empty cell.
            let points = try [on(0, 0.5), on(0.5, 0), on(1, 0.5), on(0.5, 1), on(0.5, 0.5)]
            return switch points {
            case [true, true, true, true, true]: "block"
            case [true, true, true, true, false]: "outline"
            case [true, false, false, false, false]: "bar"
            case [false, false, false, true, false]: "underline"
            default: "\(points)"
            }
        }
        func expect(_ shape: String, _ what: String) throws {
            let found = try drawn()
            guard found == shape else { throw KajoError("The cursor \(what) is \(found), not \(shape)") }
        }
        var preferences = TerminalPreferences.defaults
        let palette = CorePalette.resolve(preferences)
        defer { pane.configure(.defaults, palette) }
        for (index, asked) in [(0, CursorShape?.none), (6, .bar), (4, .underline), (2, .block), (0, nil)].enumerated() {
            pane.text("printf '\\033[\(asked.0) qCURSOR\(index)%d\\n' $((40+2))\r")
            try await wait("cursor \(asked.0)") {
                pane.content.contains("CURSOR\(index)42") && pane.cut?.screen.cursorShape == asked.1
                    && pane.cut?.screen.cursorVisible == true
            }
            for (setting, own) in [(TerminalCursor.system, "block"), (.block, "block"), (.bar, "bar"), (.underline, "underline")] {
                preferences.cursor = setting
                pane.configure(preferences, palette)
                let wanted = asked.1.map { "\($0)" } ?? own
                try expect(wanted, "\(asked.0) with \(setting) in the settings")
            }
        }
        pane.displayIfNeeded()
        let draws = pane.traceCount
        window.makeFirstResponder(nil)
        pane.displayIfNeeded()
        guard pane.traceCount > draws else { throw KajoError("The pane kept its cursor when keys went elsewhere") }
        try expect("outline", "of a pane without the keyboard")
        window.makeFirstResponder(pane)
        try expect("underline", "of a pane with the keyboard back")
        try await checkBlinking(pane, window)
        print("PASS the cursor has the shape a program asks for, else the one in the settings, and is an outline while keys go elsewhere")
    }

    /// A cursor that is still blinks, unless a program or Reduce Motion wants it steady. That
    /// draws nothing: the cells without the cursor lie over it, and Core Animation shows them.
    private func checkBlinking(_ pane: GhostPane, _ window: NSWindow) async throws {
        let moves = !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        for (index, asked) in [(1, true), (2, false), (5, true), (6, false), (0, true)].enumerated() {
            pane.text("printf '\\033[\(asked.0) qBLINK\(index)%d\\n' $((40+2))\r")
            try await wait("cursor \(asked.0)") { pane.content.contains("BLINK\(index)42") }
            guard !pane.cover.blinking else { throw KajoError("The cursor blinks while output arrives") }
            try await Task.sleep(for: .milliseconds(800))
            guard pane.cover.blinking == (asked.1 && moves) else {
                throw KajoError("Cursor \(asked.0) \(pane.cover.blinking ? "blinks" : "is steady")")
            }
        }
        if moves {
            pane.displayIfNeeded()
            let (draws, cover) = (pane.traceCount, pane.cover)
            guard cover.frame.contains(pane.cursor), cover.hitTest(.zero) == nil,
                  let image = cover.bitmapImageRepForCachingDisplay(in: cover.bounds) else { throw KajoError("Nothing covers the cursor") }
            // Between its turns it is clear, and then the image would be empty.
            cover.alphaValue = 1
            cover.cacheDisplay(in: cover.bounds, to: image)
            cover.alphaValue = 0
            // Every row of it: the cursor can be a line at the bottom.
            for y in 0..<image.pixelsHigh {
                for x in 0..<image.pixelsWide {
                    guard let color = image.colorAt(x: x, y: y)?.usingColorSpace(.sRGB), color.alphaComponent > 0.99, color.redComponent < 0.6
                    else { throw KajoError("The picture that hides the cursor shows it, or lets it through") }
                }
            }
            // What is on the glass changes, though nothing is drawn.
            var seen: Set<Float> = []
            for _ in 0..<26 {
                if let now = cover.layer?.presentation()?.opacity { seen.insert(now) }
                try await Task.sleep(for: .milliseconds(50))
            }
            guard seen == [0, 1] else { throw KajoError("The cursor is covered by \(seen.sorted()) in turn, not by 0 and 1") }
            guard cover.blinking, pane.traceCount == draws else { throw KajoError("A blink drew the pane \(pane.traceCount - draws) times") }
            // Reduce Motion can be turned on at any time. AppKit paints everything anew then.
            let center = NSWorkspace.shared.notificationCenter
            center.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: NSWorkspace.shared)
            guard !cover.blinking else { throw KajoError("The cursor blinks on without asking about Reduce Motion") }
            try await wait("a blinking cursor after that") { cover.blinking }
            window.makeFirstResponder(nil)
            try await Task.sleep(for: .milliseconds(800))
            guard !cover.blinking else { throw KajoError("The cursor blinks while keys go elsewhere") }
            window.makeFirstResponder(pane)
            try await wait("a blinking cursor with the keyboard back") { cover.blinking }
        }
    }

    /// Keys for a program that asks for the Kitty keyboard protocol, as agents do, and
    /// the bytes every other program gets.
    private func checkProgramKeys(_ pane: GhostPane, _ window: NSWindow) async throws {
        func key(_ type: NSEvent.EventType, _ code: UInt16, _ characters: String, plain: String? = nil,
                 _ flags: NSEvent.ModifierFlags = []) throws -> NSEvent {
            guard let event = NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags,
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                characters: characters, charactersIgnoringModifiers: plain ?? characters, isARepeat: false,
                keyCode: code) else { throw KajoError("No key event") }
            return event
        }
        let shiftReturn = { try key(.keyDown, 36, "\r", .shift) }
        let up = "\u{F700}"
        let rounds: [(name: String, flags: Int, press: () throws -> [NSEvent], sent: String)] = [
            ("a plain program", 0, { [try shiftReturn(), try key(.keyDown, 96, "\u{F708}"),
                                      try key(.keyDown, 122, "\u{F704}", .shift)] },
             "\r\u{1b}[15~\u{1b}[1;2P"),
            // b, a dead key, a space, a Hebrew key, and [ as a German layout types it.
            ("a plain program that gets Option", 0, { [
                try key(.keyDown, 11, "∫", plain: "b", .option), try key(.keyDown, 14, "", plain: "e", .option),
                try key(.keyDown, 49, "\u{a0}", plain: " ", .option), try key(.keyDown, 8, "", plain: "ב", .option),
                try key(.keyDown, 23, "[", plain: "5", .option), try key(.keyDown, 36, "\r", .option),
                try key(.keyDown, 123, "\u{F702}", .option), try key(.keyDown, 124, "\u{F703}", .option),
                try key(.keyDown, 126, up, .option), try key(.keyDown, 124, "\u{F703}", [.option, .shift])] },
             "\u{1b}b\u{1b}e\u{1b} \u{1b}c[\u{1b}\r\u{1b}b\u{1b}f\u{1b}[A\u{1b}[1;4C"),
            ("Claude Code's mode with Option", 5, { [
                try key(.keyDown, 11, "∫", plain: "b", .option), try key(.keyDown, 8, "", plain: "ב", .option),
                try key(.keyDown, 23, "[", plain: "5", .option), try key(.keyDown, 36, "\r", .option),
                try key(.keyDown, 123, "\u{F702}", .option)] },
             "\u{1b}[98;3u\u{1b}[99;3u[\u{1b}[13;3u\u{1b}[1;3D"),
            // Ctrl-C from a Hebrew key is Ctrl-C to it too.
            ("Claude Code's mode", 5, { [try shiftReturn(), try key(.keyDown, 36, "\r"),
                                         try key(.keyDown, 8, "\u{3}", plain: "ב", .control)] },
             "\u{1b}[13;2u\r\u{1b}[99;5u"),
            // F13 sends nothing when pressed, like a dead key, so nothing when released.
            ("Codex's mode", 7, { [try key(.keyDown, 105, "\u{F710}"), try key(.keyUp, 105, "\u{F710}"),
                                   try key(.keyDown, 126, up), try key(.keyUp, 126, up),
                                   try key(.keyDown, 8, "\u{3}", plain: "ב", .control),
                                   try key(.keyUp, 8, "\u{3}", plain: "ב", .control)] },
             "\u{1b}[1;1:1A\u{1b}[1;1:3A\u{1b}[99;5u\u{1b}[99;5:3u"),
        ]
        for (index, round) in rounds.enumerated() {
            let ask = round.flags == 0 ? "" : "\\033[>\(round.flags)u"
            pane.text("stty raw -echo; printf '\(ask)KEYS\(index)%d' $((40+2)); head -c \(round.sent.utf8.count) | od -An -v -tx1; printf '\\033[<u'; stty sane\r")
            try await wait("\(round.name) to read keys") {
                pane.keyboard == round.flags && pane.content.contains("KEYS\(index)42")
            }
            for event in try round.press() { event.type == .keyUp ? pane.keyUp(with: event) : pane.keyDown(with: event) }
            let expected = round.sent.utf8.map { String(format: "%02x", $0) }.joined(separator: " ")
            do {
                try await wait("the keys of \(round.name)") {
                    pane.content.split(whereSeparator: \.isWhitespace).joined(separator: " ").contains(expected)
                }
            } catch { throw KajoError("\(error.localizedDescription) Expected \(expected), the pane shows \(pane.content.suffix(300))") }
            try await wait("\(round.name) to give the keyboard back") { pane.keyboard == 0 }
        }
        print("PASS a program that asks for them gets Shift+Return, Ctrl-C from a Hebrew key, Option as Meta and releases; any other gets the same bytes as before, and F1 to F12")
    }

    private func checkWraps(_ pane: GhostPane, _ board: NSPasteboard) async throws {
        guard let columns = pane.cut?.screen.columns else { throw KajoError("No grid") }
        let expected = String(repeating: "0", count: columns)
        pane.text("printf '\\r%0\(columns)djoin\\n%0\(columns)d\\nend-%d\\n' 0 0 42\r")
        try await wait("wrap sample") { pane.content.contains("end-42") }
        let sample = expected + "join\n" + expected + "\nend-42"
        guard pane.find(sample, forward: true) else { throw KajoError("Soft wrap or full-width hard break lost") }
        pane.copySelection(to: board)
        guard board.string(forType: .string) == sample else { throw KajoError("Copy changed line breaks") }
        print("PASS soft wrap and full-width hard break in find and copy")
    }

    // Reached from the visible SwiftUI result pane, not the inspector's
    // background completion. This is a view update, not display scanout.
    private static var observedInspector: UUID?
    private static var inspections = 0

    static func observeInspector(_ id: UUID) {
        guard observedInspector != id else { return }
        observedInspector = id
        inspections += 1
    }

    // Hold AppKit deliberately: the worker must still decode several
    // successive frames and the view must catch up when released.
    private func checkHandoff(_ pane: GhostPane) async throws {
        // Let startup, resize and any shell title hook finish first.
        pane.text("printf 'handoff-%d\\n' 42; read -r gate && seq 1 200000 && printf 'drained-%d\\n' 42\r")
        try await wait("handoff gate") { pane.atRequestedSize && pane.presented && pane.content.contains("handoff-42") }
        pane.worker.beginProbe()
        let previous = pane.cut?.id
        pane.text("go\r")
        let limit = ContinuousClock.now.advanced(by: .seconds(1))
        while pane.worker.probeStats.handoffs < 5 && ContinuousClock.now < limit {
            usleep(1000)
        }
        let after = pane.worker.probeStats
        let count = after.handoffs
        guard count >= 5, after.replaced >= 4, pane.cut?.id == previous else {
            throw KajoError("PTY stalled behind AppKit after \(count) completed handoffs")
        }
        try await wait("screen after blocked presentation") {
            pane.presented && pane.content.contains("199999\n200000\ndrained-42")
        }
        print("PASS PTY decoded \(count) frames while AppKit was held and displayed the final rows")
    }

    private func verifyFixedOutput(_ window: NSWindow) async throws {
        guard let pane = model.terminals.active?.native else { throw KajoError("No native pane") }
        try await wait("visible shell") {
            pane.presented && pane.content.contains("%") && window.occlusionState.contains(.visible)
        }
        guard let grid = pane.cut?.screen else { throw KajoError("Missing shell grid") }
        func usage() throws -> rusage {
            var value = rusage()
            guard getrusage(RUSAGE_SELF, &value) == 0 else { throw KajoError("No process CPU data") }
            return value
        }
        func micros(_ t: timeval) -> Int { t.tv_sec * 1_000_000 + Int(t.tv_usec) }
        let draws = pane.traceCount
        let before = try usage()
        let start = DispatchTime.now().uptimeNanoseconds
        pane.text("/usr/bin/seq -f '%.0f' 1 1000000 && printf 'finished-%d\\n' 42\r")
        try await wait("one million lines through draw") {
            pane.presented && pane.content.contains("999999\n1000000\nfinished-42")
        }
        let elapsed = DispatchTime.now().uptimeNanoseconds - start
        let after = try usage()
        guard window.occlusionState.contains(.visible), pane.traceCount > draws,
              pane.cut?.screen.columns == grid.columns, pane.cut?.screen.rows == grid.rows else {
            throw KajoError("Lost visible fixed grid")
        }
        print("fixed grid \(grid.columns)x\(grid.rows) lines 1000000 wall-us \(elapsed / 1000) "
              + "user-us \(micros(after.ru_utime) - micros(before.ru_utime)) "
              + "system-us \(micros(after.ru_stime) - micros(before.ru_stime)) draws \(pane.traceCount - draws)")
    }

    // Measure timer wake separately from dispatch to the main actor.
    private func inputSlot(_ due: UInt64) async -> UInt64 {
        let timer = DispatchSource.makeTimerSource(flags: .strict, queue: .global(qos: .userInitiated))
        defer { timer.cancel() }
        return await withCheckedContinuation { tick in
            timer.setEventHandler { tick.resume(returning: DispatchTime.now().uptimeNanoseconds) }
            timer.schedule(deadline: DispatchTime(uptimeNanoseconds: due), leeway: .nanoseconds(0))
            timer.activate()
        }
    }

    private func verifySamePane(_ window: NSWindow, load: String) async throws {
        guard let pane = model.terminals.active?.native, let executable = Bundle.main.executableURL else {
            throw KajoError("Missing probe pane or executable")
        }
        try await wait("sized shell") { pane.atRequestedSize && pane.presented && pane.content.contains("%") }
        let child: PaneFlood = switch load {
        case "late", "interrupt": .late
        case "backlog": .backlog
        case "lag": .lag
        default: .immediate
        }
        let lag = child != .immediate
        guard let grid = pane.cut?.screen, grid.columns >= (lag ? 84 : 64), grid.rows >= 5,
              !executable.path.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains)
        else { throw KajoError("Invalid probe grid or path") }
        enum SampleFailure: Error { case interrupted(String) }
        let interrupt = load == "interrupt"
        func sameGrid() -> Bool {
            pane.cut?.screen.columns == grid.columns && pane.cut?.screen.rows == grid.rows
        }
        func visible() -> Bool {
            window.isKeyWindow && window.occlusionState.contains(.visible) && window.firstResponder === pane
                && pane.window === window && !pane.isHiddenOrHasHiddenAncestor && sameGrid()
        }
        func requireForeground(_ phase: @autoclosure () -> String) throws {
            guard visible() else {
                throw SampleFailure.interrupted("\(phase()): key \(window.isKeyWindow), "
                    + "visible \(window.occlusionState.contains(.visible)), focused \(window.firstResponder === pane), "
                    + "mounted \(pane.window === window), hidden \(pane.isHiddenOrHasHiddenAncestor), "
                    + "same grid \(sameGrid())")
            }
        }
        try requireForeground("flood startup")
        let path = executable.path.replacingOccurrences(of: "'", with: "'\\''")
        pane.text("stty -icanon -echo min 0 time 0 && exec '\(path)' \(child.rawValue)\r")
        func line(_ frame: ScreenFrame) -> Int? {
            frame.text.dropFirst().dropLast().reversed().lazy.compactMap { Int($0) }.first
        }
        try await wait("scroll below echo") {
            try requireForeground("scroll below echo")
            guard let frame = pane.cut else { return false }
            return frame.text.first == "ready" && (line(frame) ?? 0) > 10000
        }
        try await Task.sleep(for: .milliseconds(300))
        try requireForeground("flood warmup")
        guard let initial = pane.cut, var previous = line(initial) else { throw KajoError("No line counter") }
        let deadline = load == "deadline"
        let drawStages = load != "same"
        if !interrupt {
            let schedule = deadline ? "slot_us=97000 phase_us=7450:50:7800" : "period_us=97000"
            print("same grid \(grid.columns)x\(grid.rows) start \(previous) n=40 \(schedule)")
            let columns = "sample wake-us dispatch-us child-us worker-us decode-us main-wait-us draw-us total-us line draws"
            print(columns + (drawStages ? " accept-to-draw-us fill-us paint-us overlays-us" : "")
                  + (lag ? " to-readable-us readable-to-read-us" : ""))
        }
        pane.worker.beginProbe()
        let start = DispatchTime.now().uptimeNanoseconds
        defer { pane.traceHeader = nil }
        for i in 1...40 {
            let end = start + UInt64(i) * 97_000_000
            var due = end
            if deadline {
                // Sweep the end of one flood interval. Return is observable;
                // the worker's internal projection deadline is not.
                let anchor = end - 20_000_000
                guard DispatchTime.now().uptimeNanoseconds < anchor else { throw KajoError("Missed anchor \(i)") }
                _ = await inputSlot(anchor)
                try await wait("flood frame in slot \(i)") {
                    try requireForeground("flood frame in slot \(i)")
                    return (pane.traceReply?.returned ?? 0) >= anchor
                }
                guard let frame = pane.traceReply else { throw KajoError("Missing frame time") }
                due = frame.returned + 7_450_000 + UInt64((i - 1) % 8) * 50_000
                guard due <= end else { throw KajoError("Late flood frame in slot \(i)") }
            }
            guard DispatchTime.now().uptimeNanoseconds < due else { throw KajoError("Missed slot \(i)") }
            let wake = await inputSlot(due)
            try requireForeground("sample \(i)")
            let prefix = String(repeating: "x", count: i) + " "
            let draws = pane.traceCount
            var sample: (UInt64, [UInt64], Int, Int, shown: Bool)?
            var readable: UInt64?
            // Capture the first actual draw, not the latest frame when
            // the main actor happens to resume the polling task.
            pane.traceHeader = { frame, times in
                guard sample == nil, let header = frame.text.first, header.hasPrefix(prefix),
                      header.hasSuffix(";") else { return }
                let stamp = header.dropFirst(prefix.count).dropLast()
                let read: UInt64
                if lag {
                    let parts = stamp.split(separator: ":", omittingEmptySubsequences: false)
                    guard parts.count == 2, let ready = UInt64(parts[0]), let time = UInt64(parts[1]) else { return }
                    readable = ready
                    read = time
                } else {
                    guard let time = UInt64(stamp) else { return }
                    read = time
                }
                sample = (read, times, line(frame) ?? -1, pane.traceCount - draws, visible())
            }
            let sent = DispatchTime.now().uptimeNanoseconds
            pane.text("x")
            if interrupt {
                pane.isHidden = true
                window.orderOut(nil)
            }
            do {
                try await wait("same-pane echo \(i)") {
                    if let sample {
                        guard sample.shown else { throw SampleFailure.interrupted("draw \(i)") }
                        return true
                    }
                    try requireForeground("same-pane echo \(i)")
                    return false
                }
                if interrupt { throw KajoError("Accepted a hidden echo") }
            } catch SampleFailure.interrupted where interrupt {
                // This is a separate regression, never a latency sample.
                // Require progress before restoring the view; don't resend.
                var hiddenLine: Int?
                try await wait("scroll after echo while hidden") {
                    guard let frame = pane.cut, let header = frame.text.first,
                          header.hasPrefix(prefix), header.hasSuffix(";"),
                          let number = line(frame) else { return false }
                    // Output before submission or in the echo's own frame
                    // is not evidence that the hidden worker kept draining.
                    if let hiddenLine { return number > hiddenLine }
                    hiddenLine = number
                    return false
                }
                sample = nil
                pane.isHidden = false
                window.makeKeyAndOrderFront(nil)
                window.makeFirstResponder(pane)
                try await wait("echo after restoring the pane") { sample != nil }
            } catch {
                // A received screen need not have drawn its header. Inspect
                // the last frame only on failure, without logging its text.
                let expected = pane.cut?.text.first.map { String($0.hasPrefix(prefix)) } ?? "unknown"
                let progress = pane.cut.flatMap(line).map { String($0 > previous) } ?? "unknown"
                print("echo \(i) key \(window.isKeyWindow) visible \(window.occlusionState.contains(.visible)) "
                      + "focused \(window.firstResponder === pane) draws \(pane.traceCount - draws) "
                      + "advanced \(progress) expected-prefix \(expected) "
                      + "presented \(pane.presented) handoffs \(pane.worker.probeStats.handoffs) "
                      + "queued \(pane.worker.hasQueuedText) finished \(pane.worker.finished)")
                throw error
            }
            pane.traceHeader = nil
            guard let (read, t, number, count, shown) = sample, shown, number > previous,
                  t.count == 7, t == t.sorted(), t[0] >= read, read >= sent, sent >= wake, wake >= due
            else { throw KajoError("Invalid echo or stalled flood at \(i)") }
            let us = [wake - due, sent - wake, read - sent, t[0] - read, t[1] - t[0], t[2] - t[1],
                      t[6] - t[2], t[6] - due].map { String($0 / 1000) }.joined(separator: " ")
            // Split the existing draw interval after the first matching
            // draw, without adding clocks or formatting to the callback.
            var row = "\(i) \(us) \(number) \(count)"
            if drawStages {
                for j in 3...6 { row += " \((t[j] - t[j - 1]) / 1000)" }
            }
            if lag {
                guard let readable, readable >= sent, read >= readable + child.minimumWait(after: i - 1) else {
                    throw KajoError("Invalid slow reader at \(i)")
                }
                row += " \((readable - sent) / 1000) \((read - readable) / 1000)"
            }
            if interrupt {
                print("PASS interrupted echo rejected; worker advanced while hidden and drew the echo on return")
                return
            }
            print(row)
            previous = number
        }
    }

    private func verifyLoad(_ window: NSWindow, _ load: String) async throws {
        if load == "handoff", let pane = model.terminals.active?.native {
            try await wait("visible shell") { pane.presented && pane.content.contains("%") }
            return try await checkHandoff(pane)
        }
        if ["same", "draw", "deadline", "lag", "backlog", "late", "interrupt"].contains(load) {
            try await verifySamePane(window, load: load)
            if let stats = model.terminals.active?.native?.worker.probeStats {
                print("worker handoffs \(stats.handoffs) total-us \(stats.total / 1000) longest-us \(stats.longest / 1000) replaced \(stats.replaced)")
            }
            return
        }
        if load == "fixed" { return try await verifyFixedOutput(window) }
        let deck = model.terminals
        guard ["quiet", "flood", "inspect", "both"].contains(load),
              let origin = deck.active, let pane = origin.native else { throw KajoError("Unknown pane workload") }
        let flood = load == "flood" || load == "both"
        let inspect = load == "inspect" || load == "both"
        try await wait("first shell") { pane.presented && pane.content.contains("%") }
        try deck.openShell(probe: true, split: true, stacked: true)
        guard let peer = deck.active?.native else { throw KajoError("No second shell") }
        try await wait("second shell") { peer.presented && peer.content.contains("%") }
        deck.focusOtherPane()
        model.kind = .json
        let inputs = [768, 769].map { n in
            "[" + (0..<n).map { "{\"id\":\($0),\"state\":\"running\"}" }.joined(separator: ",") + "]"
        }
        model.selection = inputs[0]
        model.inspect()
        try await wait("live JSON tree") {
            model.inspector?.tree?.children.count == 768 && Self.observedInspector == model.inspector?.tree?.id
                && pane.presented && peer.presented && window.firstResponder === pane
        }
        pane.text("PS1='K> '; unset RPROMPT; printf '\\033[2J\\033[H'\r")
        try await wait("clean load prompt") { pane.presented && pane.content.contains("K>") && !pane.content.contains("PS1=") }
        guard let screen = pane.cut?.screen, screen.columns >= 46 else { throw KajoError("Typing pane too narrow") }
        func line() -> Int? {
            // The final row may contain just a prefix of the next number.
            peer.cut?.text.dropLast().reversed().lazy.compactMap { Int($0) }.first
        }
        if flood {
            // macOS seq defaults to scientific notation after 999999.
            peer.text("exec /usr/bin/seq -f '%.0f' 1 50000000\r")
            try await wait("numbered output") { line().map { $0 > 500 } == true && peer.drawn > 0 }
        }
        let initialTree = Self.observedInspector
        var index = 0
        let refresh = Task { @MainActor in
            while inspect && !Task.isCancelled {
                if !model.busy, let tree = model.inspector?.tree, Self.observedInspector == tree.id {
                    index = 1 - index
                    model.selection = inputs[index]
                    model.inspect()
                }
                try await Task.sleep(for: .milliseconds(32))
            }
        }
        defer { refresh.cancel() }
        try await Task.sleep(for: .milliseconds(300))
        var oldTree = Self.observedInspector
        var oldDraw = peer.drawn
        var oldLine = line()
        let initialCount = peer.traceCount
        let first = oldLine.map(String.init) ?? "-"
        let initialUpdates = Self.inspections
        guard !inspect || oldTree != initialTree else { throw KajoError("Inspector did not start") }
        func checkView(_ i: Int) throws {
            guard window.occlusionState.contains(.visible), window.firstResponder === pane,
                  pane.window === window, peer.window === window,
                  !peer.visibleRect.isEmpty, !pane.visibleRect.isEmpty else {
                throw KajoError("Sample \(i): visible \(window.occlusionState.contains(.visible)), "
                    + "focused \(window.firstResponder === pane), mounted \(pane.window === window && peer.window === window)")
            }
            guard pane.cut?.screen.columns == screen.columns, pane.cut?.screen.rows == screen.rows else {
                throw KajoError("Grid changed at sample \(i)")
            }
        }
        let start = DispatchTime.now().uptimeNanoseconds
        var echoes = [UInt64](), elapsed = [UInt64]()
        print("load \(load) grid \(screen.columns)x\(screen.rows) n=40 period_us=97000")
        print("start line=\(first) frame=\(oldDraw)")
        print("sample wake-us dispatch-us worker-us decode-us main-wait-us draw-path-us echo-us total-us line frame draws inspections")
        for i in 1...40 {
            let due = start + UInt64(i) * 97_000_000
            guard DispatchTime.now().uptimeNanoseconds < due else { throw KajoError("Missed input slot \(i)") }
            let wake = await inputSlot(due)
            let marker = "K> " + String(repeating: "x", count: i)
            try checkView(i)
            let sent = DispatchTime.now().uptimeNanoseconds
            pane.text("x")
            do {
                try await wait("loaded echo \(i)") {
                    pane.presented && pane.drawTime >= sent && pane.cut?.text.contains(marker) == true
                }
            } catch {
                try checkView(i)
                throw KajoError("Echo \(i): received \(pane.cut?.text.contains(marker) == true), "
                    + "drawn \(pane.drawn)/\(pane.cut?.id ?? 0)")
            }
            try checkView(i)
            let t = pane.traceDraw
            let currentLine = line()
            let completed = Self.inspections - initialUpdates
            if flood {
                guard let oldLine, let currentLine, currentLine > oldLine, peer.drawn > oldDraw else {
                    throw KajoError("Flood stopped or lost its line counter at sample \(i)")
                }
            }
            guard t.count == 7, t == t.sorted(), t[0] >= sent, sent >= wake, wake >= due, t[6] == pane.drawTime
            else { throw KajoError("Invalid timestamps at sample \(i)") }
            guard model.resultVisible, let tree = Self.observedInspector, !inspect || tree != oldTree
            else { throw KajoError("Inspector stalled at sample \(i) after \(completed) updates") }
            let stages = [wake - due, sent - wake, t[0] - sent, t[1] - t[0], t[2] - t[1], t[6] - t[2], t[6] - sent, t[6] - due]
            print("\(i) " + stages.map { String($0 / 1000) }.joined(separator: " ")
                  + " \(currentLine.map(String.init) ?? "-") \(peer.drawn) \(peer.traceCount - initialCount) \(completed)")
            oldTree = tree
            oldDraw = peer.drawn
            oldLine = currentLine
            echoes.append(t[6] - sent)
            elapsed.append(t[6] - due)
        }
        for (name, sample) in [("echo", echoes), ("scheduled", elapsed)] {
            let s = sample.sorted()
            print("load \(load) \(name) us p50 \(s[19]/1000) p95 \(s[37]/1000) max \(s[39]/1000)")
        }
    }

    // Draw through AppKit, independently of the timed launch. The same cut
    // can be exposed twice, with only the second draw covering the prompt.
    private func checkLaunchFrames(_ session: TerminalSession) throws {
        let view = GhostPane(session: session, attach: nil, probingLaunch: true)
        view.session = nil
        view.rebuild()
        let backing = NSWindow(contentRect: view.frame, styleMask: .borderless, backing: .buffered, defer: false)
        backing.contentView = view
        defer { backing.contentView = nil }
        guard let bitmap = view.bitmapImageRepForCachingDisplay(in: view.bounds),
              let context = NSGraphicsContext(bitmapImageRep: bitmap) else {
            throw KajoError("No launch probe bitmap")
        }
        func accept(_ id: Int, _ run: [Any], _ text: String) throws {
            let event: [String: Any] = ["frame": id, "columns": 20, "rows": 1, "cursor": [0, 0],
                                        "pid": getpid(), "status": "live", "runs": [run], "text": [text]]
            guard let frame = ScreenFrame(event, over: nil) else { throw KajoError("Invalid launch fixture") }
            view.accept(frame, event: event)
        }
        try accept(1, [2], "")
        view.displayIgnoringOpacity(view.bounds, in: context)
        guard view.drawn == 1, view.launchFirstFrame != nil else { throw KajoError("No initial launch draw") }
        guard view.launchOutputFrame == nil else { throw KajoError("Blank grid counted as shell output") }
        try accept(2, [6, 8, "x", 0, 32, -1, -1], "        x")
        view.displayIgnoringOpacity(view.bounds, in: context)
        guard view.drawn == 2, view.launchOutputFrame == nil else { throw KajoError("Counted concealed text") }
        try accept(3, [2, 8, "$"], "        $")
        // AppKit may repaint the entire backing layer before copying a
        // requested region. Supply the exact clip to the drawing callback.
        let edge = NSRect(x: 0, y: 0, width: 3, height: view.bounds.height)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        context.cgContext.saveGState()
        context.cgContext.clip(to: edge)
        view.draw(edge)
        context.cgContext.restoreGState()
        NSGraphicsContext.restoreGraphicsState()
        guard view.drawn == 3 else { throw KajoError("Missing partial draw") }
        guard view.launchOutputFrame == nil else { throw KajoError("Counted unrelated damage") }
        view.displayIgnoringOpacity(view.bounds, in: context)
        guard view.launchOutputFrame != nil else { throw KajoError("Missed the prompt on re-exposure") }
        print("PASS launch timing waits for a draw covering visible shell text")
    }

    // Hold AppKit through initial publication. A direct shell must be able
    // to read and publish the next output without waiting for the first draw.
    private func checkStartupHandoff(_ session: TerminalSession) async throws {
        let view = GhostPane(session: session, attach: nil)
        view.session = nil
        view.rebuild()
        defer { view.worker.close() }
        view.start("/bin/sh", ["-c", "read x; echo ready-42; read y"], "/private/tmp", [:])
        let deadline = ContinuousClock.now.advanced(by: .seconds(3))
        while view.worker.probeStats.handoffs == 0 && ContinuousClock.now < deadline { usleep(1000) }
        guard view.worker.probeStats.handoffs > 0, view.worker.enqueue(["input": "go\r"]) else {
            throw KajoError("Initial direct frame blocked the PTY worker behind AppKit")
        }
        while view.worker.probeStats.replaced == 0 && ContinuousClock.now < deadline { usleep(1000) }
        guard view.worker.probeStats.replaced > 0, view.cut == nil else {
            throw KajoError("Startup output did not replace the waiting initial frame")
        }
        try await wait("initial shell output") { view.content.contains("ready-42") }
        print("PASS direct worker read startup output while AppKit was busy")
    }

    private func verifyNative(_ window: NSWindow) async throws {
        let deck = model.terminals
        guard let origin = deck.active, let pane = origin.native else { throw KajoError("No native pane") }
        try await wait("first visible frame") {
            pane.presented && pane.pid > 0 && pane.window === window && window.firstResponder === pane
                && window.occlusionState.contains(.visible) && pane.content.contains("%")
        }
        let pid = pane.pid
        guard origin.childDirectory == "/private/tmp", let start = Self.mainStarted else {
            throw KajoError("Wrong shell directory or no start time")
        }
        print("Main to visible prompt check \(Int(Date().timeIntervalSince(start) * 1000)) ms; scale \(window.backingScaleFactor)")
        pane.text("PS1='K> '; unset RPROMPT; setopt COMBINING_CHARS; printf '\\033[2J\\033[H'\r")
        try await wait("clean prompt") { pane.content.contains("K>") && !pane.content.contains("PS1=") }
        print("native-us: sample draws dirty-points [worker decode main-wait accept fill paint overlays] total")
        var times = [Double]()
        for count in 1...20 {
            try await Task.sleep(for: .milliseconds(240))
            let marker = "K> " + String(repeating: "x", count: count)
            guard window.occlusionState.contains(.visible) && window.firstResponder === pane else {
                throw KajoError("Echo \(count): visible \(window.occlusionState.contains(.visible)), focused \(window.firstResponder === pane), key \(window.isKeyWindow), mounted \(pane.window === window)")
            }
            let draws = pane.traceCount
            let at = DispatchTime.now().uptimeNanoseconds
            pane.text("x")
            do {
                try await wait("drawn echo") { pane.presented && pane.content.contains(marker) && pane.drawTime >= at }
            } catch {
                throw KajoError("Echo \(count): received \(pane.content.contains(marker)), drawn \(pane.drawn)/\(pane.cut?.id ?? 0), visible \(window.occlusionState.contains(.visible)), focused \(window.firstResponder === pane)")
            }
            let stamps = [at] + pane.traceDraw
            guard stamps.count == 8, stamps == stamps.sorted(), stamps.last == pane.drawTime,
                  window.occlusionState.contains(.visible), window.firstResponder === pane else {
                throw KajoError("Incomplete or obscured echo sample \(count)")
            }
            let intervals = zip(stamps, stamps.dropFirst()).map { ($1 - $0) / 1000 }
            print("native-us \(count) \(pane.traceCount - draws) \(pane.traceRect.size) \(intervals) \(Int((pane.drawTime - at)/1000))")
            times.append(Double(pane.drawTime - at) / 1e6)
        }
        times.sort()
        print(String(format: "Native zsh input to NSView draw, n=20: median %.3f ms, p95 %.3f ms, max %.3f ms",
                     times[10], times[18], times[19]))
        guard let erase = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .control,
              timestamp: 0, windowNumber: window.windowNumber, context: nil, characters: "\u{15}",
              charactersIgnoringModifiers: "u", isARepeat: false, keyCode: 32) else { throw KajoError("No Ctrl-U") }
        pane.keyDown(with: erase)
        try await wait("line erase") { !pane.content.contains("K> x") }
        let draft = "界e\u{301}🙂"
        let old = pane.cut?.id
        pane.setMarkedText("X" + draft.dropFirst(), selectedRange: NSRange(location: 1, length: 0),
                           replacementRange: NSRange(location: NSNotFound, length: 0))
        pane.setMarkedText("界", selectedRange: NSRange(location: draft.utf16.count, length: 0),
                           replacementRange: NSRange(location: 0, length: 1))
        try await Task.sleep(for: .milliseconds(120))
        guard pane.hasMarkedText(), pane.cut?.id == old, !pane.content.contains(draft),
              !pane.firstRect(forCharacterRange: pane.markedRange(), actualRange: nil).isEmpty else {
            throw KajoError("Marked text reached the PTY or lost its candidate rect")
        }
        pane.insertText(draft, replacementRange: pane.markedRange())
        try await wait("composed echo") { pane.presented && pane.content.contains(draft) }
        guard !pane.hasMarkedText(), pane.find(draft, forward: true), pane.selection == draft,
              pane.accessibilitySelectedText() == draft, pane.accessibilityRole() == .textArea,
              (pane.accessibilityValue() as? String)?.contains(draft) == true else {
            throw KajoError("Unicode find, selection or accessibility mismatch")
        }
        let ax = pane.accessibilitySelectedTextRange()
        let emoji = pane.accessibilityRange(for: ax.upperBound - 1)
        guard pane.accessibilityString(for: ax) == draft,
              pane.accessibilityString(for: emoji) == "🙂",
              pane.accessibilityRange(for: ax.location + 2).length == 2,
              !pane.accessibilityFrame(for: emoji).isEmpty,
              pane.accessibilityVisibleCharacterRange().length == pane.accessibilityNumberOfCharacters(),
              pane.accessibilityString(for: NSRange(location: NSNotFound, length: 1)) == nil else {
            throw KajoError("Accessibility lost a wide, combining or supplementary character")
        }
        print("PASS accessible UTF-16 ranges, grapheme boundaries and screen frames")
        for scale: CGFloat in [1, 2, window.backingScaleFactor] {
            pane.rebuild(scale: scale)
            try await wait("new backing canvas") { pane.renderedScale == scale && pane.presented }
        }
        guard pane.find(draft, forward: true) else { throw KajoError("Scale change lost Unicode") }
        print("PASS 1x and 2x painter reconfiguration (software)")
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        pane.copySelection(to: board)
        guard board.string(forType: .string) == draft else { throw KajoError("Copy changed Unicode") }
        guard let frame = pane.cut else { throw KajoError("Missing live frame") }
        try checkEchoDraws()
        try checkQueuedEcho(origin, frame, board)
        pane.keyDown(with: erase)
        try await wait("erase before paste") { !pane.content.contains(draft) }
        pane.pasteText(from: board)
        try await wait("paste echo") { pane.content.contains(draft) }
        try await checkLongPaste(pane, board)
        try await checkColorAnswers(pane)
        try await checkLinks(pane)
        pane.text("\u{15}printf '\\033]22;pointer\\007'\r")
        try await wait("OSC 22") { pane.shape == 3 }
        pane.text("printf '\\033]22;text\\007'\r")
        try await wait("restore pointer") { pane.shape == 8 }
        print("PASS direct context, OSC 22, marked text, CJK, combining mark, emoji, Ctrl-U, copy/paste and accessibility value")
        pane.text("stty -icanon -echo min 0 time 20; printf '\\033[?1000h\\033[?1006h'; dd bs=1 count=37 2>/dev/null | od -An -tx1; printf '\\033[?1000l\\033[?1006l'; stty sane\r")
        try await wait("mouse mode") { pane.mouseMode == 1 }
        func click(_ type: NSEvent.EventType, _ flags: NSEvent.ModifierFlags = []) throws -> NSEvent {
            guard let event = NSEvent.mouseEvent(with: type, location: pane.convert(NSPoint(x: 1, y: 1), to: nil),
                modifierFlags: flags, timestamp: 0, windowNumber: window.windowNumber, context: nil,
                eventNumber: 1, clickCount: 1, pressure: 1) else { throw KajoError("No mouse event") }
            return event
        }
        pane.mouseDown(with: try click(.leftMouseDown))
        pane.mouseUp(with: try click(.leftMouseUp, .shift))
        pane.rightMouseDown(with: try click(.rightMouseDown))
        pane.rightMouseUp(with: try click(.rightMouseUp, .shift))
        pane.mouseDown(with: try click(.leftMouseDown, .shift))
        pane.mouseUp(with: try click(.leftMouseUp))
        pane.rightMouseDown(with: try click(.rightMouseDown, .shift))
        pane.rightMouseUp(with: try click(.rightMouseUp))
        pane.text("q")
        try await wait("return from mouse mode") { pane.mouseMode == 0 }
        let hex = pane.cut?.text.map { $0.split(whereSeparator: \.isWhitespace).joined(separator: " ") } ?? []
        let expected = "\u{1b}[<0;1;1M\u{1b}[<0;1;1m\u{1b}[<2;1;1M\u{1b}[<2;1;1mq"
        let paired = hex.joined(separator: " ").contains(expected.utf8.map { String(format: "%02x", $0) }.joined(separator: " "))
        if !paired { print("FAIL mouse pairing: \(hex.filter { $0.hasPrefix("1b ") })") }
        try await checkWraps(pane, board)
        guard paired else { throw KajoError("Shift changed mouse gesture owner") }
        print("PASS SGR left and right buttons keep their owner across Shift changes")
        try await checkProgramKeys(pane, window)
        try await checkButtons(pane)
        try await checkCursor(pane, window)
        try await checkSettings(pane)
        try await checkScrolling(pane, window)
        try await checkScrollBar(pane)
        try await checkSelecting(pane, window)
        try await checkLongSelection(pane, window)

        let initialColumns = pane.cut?.screen.columns
        model.kind = .json
        model.selection = "{\"native\":true}"
        model.inspect()
        try await wait("live inspector and PTY resize") {
            pane.presented && pane.cut?.screen.columns != initialColumns && window.firstResponder === pane
        }
        guard let screen = pane.cut?.screen else { throw KajoError("No resized grid") }
        pane.text("stty size\r")
        try await wait("kernel PTY size") { pane.content.contains("\(screen.rows) \(screen.columns)") }
        model.backToTerminal()
        try await wait("inspector dismissed") { pane.cut?.screen.columns == initialColumns }
        try deck.openShell(probe: true, split: true)
        guard let split = deck.active, let peer = split.native else { throw KajoError("No split") }
        try await wait("mounted split") { peer.pid > 0 && peer.presented && pane.window === window }
        for _ in 0..<4 {
            deck.focusOtherPane()
            try await wait("split focus") { window.firstResponder === deck.active?.surface }
        }
        try deck.openShell(probe: true)
        guard let tab = deck.active, let third = tab.native else { throw KajoError("No tab") }
        try await wait("new tab") { third.presented && third.pid > 0 }
        for _ in 0..<6 {
            for target in [origin, tab] {
                deck.activate(target)
                try await wait("tab focus") { window.firstResponder === target.surface }
            }
        }
        deck.close(tab)
        deck.close(split)
        deck.activate(origin)
        try await wait("original pane") { pane.pid == pid && window.firstResponder === pane && pane.presented }
        try pane.checkInk()
        print("PASS live JSON inspector, stty resize, split and tab focus, original shell preserved")
        try await checkHistory(pane)

        pane.text("vim -Nu NONE -n -i NONE\r")
        try await wait("Vim") { pane.content.contains("VIM - Vi IMproved") }
        pane.text("iKAJO-VIM")
        try await wait("Vim insert") { pane.content.contains("KAJO-VIM") }
        pane.text("\u{1b}:q!\r")
        try await wait("Vim exit") { !pane.content.contains("KAJO-VIM") && pane.content.contains("K>") }
        pane.text("seq 1 200 | less -P 'KAJO-PAGER'\r")
        try await wait("less") { pane.content.contains("KAJO-PAGER") && pane.content.contains("\n10\n") }
        pane.text("q")
        try await wait("less exit") { !pane.content.contains("\n10\n") }
        pane.text("printf 'one\\ntwo\\n' | fzf --no-mouse --prompt='CHOOSE> ' --no-height\r")
        try await wait("fzf") { pane.content.contains("CHOOSE>") && pane.content.contains("2/2") }
        pane.text("two")
        try await wait("fzf filter") { pane.content.contains("1/2") }
        pane.text("\r")
        try await wait("fzf submit") { pane.content.contains("\ntwo\n") }
        let before = DispatchTime.now().uptimeNanoseconds
        pane.text("seq 1 50000 && printf 'finished-%d\\n' 42\r")
        try await wait("large scroll") { pane.presented && pane.content.contains("49999\n50000\nfinished-42") }
        print("PASS Vim, less, fzf; 50000 lines through draw \(Double(DispatchTime.now().uptimeNanoseconds - before)/1e6) ms")
        try await wait("shell prompt after large scroll") {
            pane.presented && pane.content.contains("finished-42\nK>")
        }
        let idle = pane.drawn
        try await idleCPU()
        guard pane.drawn == idle else { throw KajoError("Unexpected output at idle") }
        pane.displayIfNeeded()
        let draws = pane.traceCount
        pane.unmarkText()
        pane.displayIfNeeded()
        guard pane.traceCount == draws else { throw KajoError("No marked text, but unmark repainted the pane") }
        print("PASS clearing absent marked text did not trigger a draw")
        try checkRowRedraw()
        try checkLaunchFrames(origin)
        print("PASS no new frames during one idle second")
        try await checkHandoff(pane)
        try await checkStartupHandoff(origin)
        let room = pane.frame.height
        // Programs leave such modes on when they die.
        // A signal ends the shell, so the window keeps its pane.
        pane.text("printf '\\033[?1002h\\033]22;pointer\\007'; seq -f 'end-%.0f' 1 200; printf 'exit-%d\\n' 42; kill -9 $$\r")
        try await wait("last rows and direct child cleanup") {
            pane.worker.finished && origin.finished && pane.content.contains("exit-42")
        }
        guard origin.failure == nil, !pane.cut!.screen.live, origin.shellPID == 0 else {
            throw KajoError("Direct terminal lost its final state")
        }
        print("PASS final screen retained after direct exit")
        try await checkFinished(pane, room)
    }

    /// What a shell left can be scrolled, selected, searched and copied like that of a running one.
    private func checkFinished(_ pane: GhostPane, _ room: CGFloat) async throws {
        guard let window = pane.window else { throw KajoError("No window") }
        func press(_ code: UInt16) throws {
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                windowNumber: window.windowNumber, context: nil, characters: "", charactersIgnoringModifiers: "",
                isARepeat: false, keyCode: code) else { throw KajoError("No key") }
            pane.keyDown(with: event)
        }
        // The window says below the pane that the shell ended, and takes the room from it.
        try await wait("room for the notice") {
            pane.frame.height < room && pane.cut?.screen.rows == Int(pane.bounds.height / pane.painter.cell.height)
        }
        pane.mouseMoved(with: try moveToEdge(pane))
        guard !pane.bar.isHidden else { throw KajoError("No scroll bar after the end") }
        let last = pane.content
        try dragBar(pane, by: -2 * pane.frame.height)
        try await wait("the oldest output after the end") { pane.content != last && pane.bar.doubleValue == 0 }
        try dragBar(pane, by: 2 * pane.frame.height)
        try await wait("the end again") { pane.cut?.screen.scrolled == false && pane.content == last }
        try press(116)
        try await wait("Page Up after the end") { pane.cut?.screen.scrolled == true && !pane.content.contains("exit-42") }
        guard pane.shape == 8, pane.mouseMode == 0 else { throw KajoError("The program that is gone has the pointer") }
        let board = NSPasteboard(name: .init("com.falsesystems.kajo.finished-probe"))
        defer { board.releaseGlobally() }
        board.clearContents()
        pane.selectAll(nil)
        pane.copySelection(to: board)
        try await wait("all of it copied") {
            board.string(forType: .string).map { $0.contains("end-1\n") && $0.contains("end-200\nexit-42") } == true
        }
        guard pane.search("end-77", up: true) else { throw KajoError("No search after the end") }
        try await wait("a match after the end") { pane.selection == "end-77" }
        pane.endSearch()
        // Another size wraps it anew, also with the program gone.
        let frame = window.frame
        let columns = pane.cut?.screen.columns ?? 0
        window.setFrame(NSRect(x: frame.minX, y: frame.minY, width: frame.width - 120, height: frame.height), display: true)
        try await wait("fewer columns after the end") { pane.cut.map { $0.screen.columns < columns } == true }
        window.setFrame(frame, display: true)
        try await wait("the columns back") { pane.cut?.screen.columns == columns }
        let match = pane.content
        try press(121)
        try await wait("Page Down after the end") { pane.content != match }
        guard !pane.worker.closed, pane.cut?.screen.live == false else { throw KajoError("The finished pane changed") }
        print("PASS a finished shell scrolls, searches, copies and wraps anew")
        // Without its worker, nothing can move the view.
        pane.finish(nil)
        pane.mouseMoved(with: try moveToEdge(pane))
        guard pane.bar.isHidden else { throw KajoError("A scroll bar shows, and nothing can move the view") }
    }

    private func checkLiveFind(_ pane: GhostPane) async throws {
        // Keep the matches at fixed cells while unrelated rows change.
        // The extra characters in row one shift every later UTF-16 offset.
        let marker = "pin-97-界"
        pane.text("printf '\\033[2J\\033[Ha\\npin-%d-界\\npin-%d-界\\n' 97 97\r")
        try await wait("two pinned rows") { pane.content.hasPrefix("a\n\(marker)\n\(marker)\n") }
        guard pane.find(marker, forward: true, wrap: false) else { throw KajoError("No pinned match") }
        let location = pane.selectedRange().location
        // Hold the prompt until the bottom of the scrolling region is
        // observed: redrawing a prompt above it can erase the evidence.
        pane.text("printf '\\033[4;r\\033[4;1H'; seq 1 50000; printf 'elsewhere-%d\\n' 97; "
                  + "read -r reply; printf '\\033[rlonger\\033[6;1H'\r")
        try await wait("50000 lines below Find") {
            pane.presented && pane.content.contains("49999\n50000\nelsewhere-97")
        }
        guard pane.selection == marker, pane.selectedRange().location == location else {
            throw KajoError("Output below the Find match cleared it")
        }
        pane.text("\r")
        try await wait("output above Find") { pane.content.hasPrefix("longer\n") }
        guard pane.selectedRange().location == location + 5, pane.accessibilitySelectedText() == marker,
              pane.find(marker, forward: true, wrap: false),
              pane.selectedRange().location > location + 5 else {
            throw KajoError("Find or accessibility followed an obsolete UTF-16 offset")
        }
        pane.text("printf '\\0337\\033[3;1H\\033[2Kchanged\\0338'\r")
        try await wait("replace Find row") { pane.content.hasPrefix("longer\n\(marker)\nchanged\n") }
        guard pane.selection == nil, pane.selectedRange().location == NSNotFound else {
            throw KajoError("Find jumped to a duplicate after its row changed")
        }
        // Even with no new scrollback (a partial scrolling region), the
        // next duplicate must not inherit the previous occurrence's cursor.
        pane.text("printf '\\033[3;1H\\033[2Kpin-%d-界\\033[6;1H' 97\r")
        try await wait("restore duplicate") { pane.content.hasPrefix("longer\n\(marker)\n\(marker)\n") }
        guard pane.find(marker, forward: true, wrap: false) else { throw KajoError("No duplicate") }
        pane.text("printf '\\033[2;4r\\033[4;1H\\n\\033[r\\033[6;1H'\r")
        try await wait("scroll one duplicate out") {
            pane.content.hasPrefix("longer\n\(marker)\n") && pane.cut?.text[2] != marker
        }
        guard pane.selection == nil, pane.find(marker, forward: true, wrap: false) else {
            throw KajoError("Find skipped a duplicate that scrolled into the same cells")
        }
        print("PASS live Find: 50000 lines below, UTF-16 shift above, replacement and duplicate scroll")
    }

    /// Leaves the sheet open on the match above the screen.
    private func checkFindInPlace(_ pane: GhostPane, _ query: String) async throws {
        let deck = model.terminals
        // Else a match can look misplaced that is not.
        guard pane.cut?.screen.scrolled == false else { throw KajoError("The view was not at the end before Find") }
        // All the output kept here, from the newest match up. The third is above the screen.
        var places: [Int] = []
        for (step, status) in ["1 of 3", "2 of 3", "3 of 3"].enumerated() {
            deck.find(forward: false)
            try await wait("match \(status)") { deck.findStatus == status && pane.selection == query }
            places.append(pane.selectedRange().location)
            guard pane.cut?.screen.scrolled == (step == 2) else {
                throw KajoError("Match \(status) is not where it was printed, at \(pane.selectedRange().location) of \(pane.content.debugDescription)")
            }
        }
        guard places[0] > places[1], pane.history == nil else { throw KajoError("Find went down, or opened a sheet") }
        deck.find(forward: true)
        try await wait("down again") { deck.findStatus == "2 of 3" && pane.selection == query }
        deck.findQuery = query + "x"
        try await wait("no highlight for another text") { pane.selection == nil && deck.findStatus.isEmpty }
        deck.find(forward: false)
        try await wait("no match") { deck.findStatus == "No matches" && pane.selection == nil }
        // Another text before the answer is drawn: the late one is neither shown nor told, and
        // the view is at the prompt, where the next output shows. No key brings it there.
        pane.text("sleep 0.5; printf 'LATE%d\\n' $((40+2))\r")
        deck.findQuery = query
        for _ in 0..<3 { deck.find(forward: false) }
        let last = pane.searches
        guard let first = pane.cut else { throw KajoError("No grid") }
        // The answer to the first two presses alone: there is one more to wait for.
        let size = first.screen
        var late: [String: Any] = [
            "frame": first.id + 1, "columns": size.columns, "rows": size.rows, "cursor": [0, 0], "status": "live",
            "text": Array(repeating: "early", count: size.rows), "scrolled": true, "search": last - 1,
            "runs": Array(repeating: [2, 0, "early"] as NSArray, count: size.rows), "finds": [2, 3, 0],
            "match": [0, 0, 0, 4], "scrollback": pane.scrollback,
        ]
        guard let early = ScreenFrame(late, over: nil) else { throw KajoError("Bad early frame") }
        pane.accept(early, event: late)
        guard pane.selection == "early", deck.findStatus == "2 of 3" else { throw KajoError("An answer was not shown") }
        deck.findQuery = "none of this"
        // The answer can be on its way here already. Hand over such a frame, and then the
        // next one, which only knows what changed since the frame that was left out.
        guard let drawn = pane.cut, pane.searches == last + 1 else { throw KajoError("The search did not end") }
        let before = pane.content
        // This also maps the text of the screen, until rows change.
        pane.selectAll(nil)
        pane.clearSelection()
        for (key, value) in ["frame": drawn.id + 1, "search": last, "finds": [3, 3, 0], "match": [0, 0, 0, 3],
                             "text": Array(repeating: "late", count: size.rows),
                             "runs": Array(repeating: [2, 0, "late"] as NSArray, count: size.rows)] as [String: Any] {
            late[key] = value
        }
        guard let answer = ScreenFrame(late, over: nil) else { throw KajoError("Bad late frame") }
        pane.accept(answer, event: late)
        guard pane.cut?.id == drawn.id, pane.content == before, pane.selection == nil, deck.findStatus.isEmpty else {
            throw KajoError("The late answer to a dropped search was drawn")
        }
        for key in ["finds", "match"] { late.removeValue(forKey: key) }
        for (key, value) in ["frame": drawn.id + 2, "search": last + 1, "changed": [Int](), "text": [String](),
                             "runs": [NSArray]()] as [String: Any] { late[key] = value }
        guard let next = ScreenFrame(late, over: answer) else { throw KajoError("Bad next frame") }
        pane.accept(next, event: late)
        pane.selectAll(nil)
        guard pane.cut?.id == next.id, pane.selection?.hasPrefix("late\n") == true else {
            throw KajoError("Rows of a frame that was not drawn are missing: \(pane.selection?.prefix(20) ?? "nothing")")
        }
        pane.clearSelection()
        pane.needsDisplay = true
        try await wait("the prompt after a dropped search") {
            pane.content.contains("LATE42") && pane.cut?.screen.scrolled == false
        }
        guard pane.selection == nil, deck.findStatus.isEmpty else {
            throw KajoError("A late answer selected \(pane.selection ?? "nothing") or said \(deck.findStatus)")
        }
        deck.dismissFind()
        pane.text(" \u{7f}")
        try await wait("the prompt after Find") { pane.cut?.screen.scrolled == false }
        pane.showHistory(query)
    }

    private func checkHistory(_ pane: GhostPane) async throws {
        try await checkLiveFind(pane)
        let query = "build-error-界-97"
        pane.text("seq 1 48; printf 'build-error-界-%d\\n' 97; seq 1 112; printf 'tail-%d\\n' 97\r")
        try await wait("retained history") { pane.content.contains("tail-97") && pane.scrollback > 100 }
        guard let screen = pane.cut?.screen, !pane.content.contains(query) else {
            throw KajoError("History fixture is still live")
        }
        // A pre-existing selection must not skip the live match; the live
        // match must not hide an older one behind Find's wrap.
        pane.text("printf 'build-error-界-%d\\ncenter-%d\\nbuild-error-界-%d\\naccent-%d-e\u{301}\\n' 97 97 97 97\r")
        try await wait("live occurrences") { pane.content.contains("accent-97-e\u{301}") }
        guard pane.find("accent-97-e", forward: true, wrap: false),
              pane.selection == "accent-97-e\u{301}",
              !pane.find("accent-97-e", forward: true, wrap: false) else {
            throw KajoError("Partial grapheme made Find wrap or broke selection")
        }
        let deck = model.terminals
        deck.showFind()
        deck.findQuery = query
        if pane.attach == nil { try await checkFindInPlace(pane, query) } else {
            // The grid of a hosted shell, and then the sheet.
            guard pane.find("center-97", forward: true) else { throw KajoError("Missing prior selection") }
            deck.find(forward: true)
            guard pane.selection == query else { throw KajoError("Live Find missed the first match") }
            let first = pane.selectedRange()
            deck.find(forward: true)
            guard pane.selection == query, pane.selectedRange().location > first.location else {
                throw KajoError("Live Find skipped a match")
            }
            deck.find(forward: true)
        }
        guard let reader = pane.history else { throw KajoError("No history sheet") }
        try await wait("search older pages") { reader.text.selectedRange().length > 0 }
        let selected = reader.text.selectedRange()
        guard (reader.text.string as NSString).substring(with: selected) == query, reader.start > 0 else {
            throw KajoError("Wrong retained match")
        }
        pane.text("printf 'while-reading-%d\\n' 97\r")
        try await wait("live output behind history") { pane.content.contains("while-reading-97") }
        guard reader.text.selectedRange() == selected, screen.columns == pane.cut?.screen.columns,
              screen.rows == pane.cut?.screen.rows else { throw KajoError("Reading resized or lost selection") }
        reader.previous()
        try await wait("expired page") { reader.status.stringValue.contains("History changed") }
        guard reader.text.selectedRange() == selected else { throw KajoError("Spliced expired history") }
        reader.done()
        try await wait("history closed") { pane.history == nil && pane.window?.firstResponder === pane }
        // Scroll exactly the first half of a soft-wrapped line into history.
        pane.text("printf '\\r%0\(screen.columns)djoin-%d\\n' 0 97; seq 101 \(screen.rows+98)\r")
        try await wait("wrap at viewport boundary") { pane.content.hasPrefix("join-97\n") }
        pane.showHistory("000join-97")
        guard let seam = pane.history else { throw KajoError("No boundary search") }
        try await wait("history to grid match") { seam.status.stringValue.contains("continues on live screen") }
        guard seam.text.selectedRange().length == 3 && !seam.text.string.contains("join-97") else {
            throw KajoError("History included live text outside its rows")
        }
        // Simulate an unavailable same-revision live grid after requesting
        // the page. A retained hit must not require that continuation.
        seam.refresh("000")
        seam.owner = nil
        try await wait("retained match without a live continuation") {
            seam.text.selectedRange().length == 3 || seam.status.stringValue.contains("History changed")
        }
        seam.owner = pane
        guard seam.text.selectedRange().length == 3 else {
            throw KajoError("Lost a retained hit while the live frame advanced")
        }
        guard seam.status.stringValue.contains("incomplete") else {
            throw KajoError("Retained hit hid an unchecked live boundary")
        }
        seam.done()
        try await wait("boundary search closed") { pane.history == nil && pane.window?.firstResponder === pane }
        print("PASS history: retained Unicode, stable selection, same live grid and expired continuation")
    }

    private func disjointPatches() throws -> (Screen, PaneWorker.Delivery) {
        // Keep both cursors on the last row: normal cursor invalidation
        // must not accidentally cover the first patch.
        func delivery(_ id: Int, over prior: ScreenFrame?, rows: [Int], text: [String]) throws -> PaneWorker.Delivery {
            var event: [String: Any] = [
                "frame": id, "columns": 40, "rows": 5, "cursor": [0, 4], "status": "live",
                "text": text, "runs": text.map { [2, 0, $0] as NSArray },
            ]
            if prior != nil { event["changed"] = rows }
            guard let frame = ScreenFrame(event, over: prior) else { throw KajoError("Bad replacement fixture") }
            return PaneWorker.Delivery(frame: frame, event: event, returned: 0, decoded: 0)
        }
        let base = try delivery(1, over: nil, rows: [], text: ["old", "one", "two", "three", "old"])
        let first = try delivery(2, over: base.frame, rows: [0], text: ["top"])
        var last = try delivery(3, over: first.frame, rows: [4], text: ["bottom"])
        guard last.replace(first), last.frame.text == ["top", "one", "two", "three", "bottom"],
              last.frame.screen.lines[0] == [Run(x: 0, text: "top")],
              last.frame.screen.lines[4] == [Run(x: 0, text: "bottom")] else {
            throw KajoError("Disjoint patches not combined")
        }
        return (base.frame.screen, last)
    }

    /// A program that asks gets the theme's ground, and one that listens hears that it changed.
    private func checkColorAnswers(_ pane: GhostPane) async throws {
        var light = TerminalPreferences.defaults
        light.theme = .light
        let themes = [CorePalette.resolve(.defaults), CorePalette.resolve(light)]
        defer { pane.configure(.defaults, themes[0]) }
        // Escape cannot be read back from the screen, so only what follows it.
        let ask = "printf '\\033]11;?\\007'; head -c 24 | tail -c 20 | head -c 19"
        pane.text("\u{15}stty raw -echo; printf \"$TERM_PROGRAM,\"; \(ask); printf ',\\033[?2031h'; head -c 9 | tail -c 7; "
            + "printf ,; \(ask); printf ',\\033[?2031l'; stty sane; echo\r")
        func ground(_ theme: CorePalette) -> String {
            let parts = [16, 8, 0].map { String(format: "%02x", (theme.background >> $0) & 255) }
            return ";rgb:" + parts.map { $0 + $0 }.joined(separator: "/")
        }
        let first = "Kajo,\(ground(themes[0])),"
        try await wait("the first answer") { pane.content.contains(first) }
        pane.configure(light, themes[1])
        try await wait("news of the light theme") { pane.content.contains(first + "?997;2n,\(ground(themes[1])),") }
        print("PASS a program that asks gets the theme's colours and the name Kajo, and hears when a light theme comes")
    }

    /// With Command held, an address is underlined and told, and a click opens that one.
    private func checkLinks(_ pane: GhostPane) async throws {
        let prior = pane.onLink
        var opened: [String] = []
        pane.onLink = { opened.append($0) }
        defer { pane.onLink = prior }
        pane.text("\u{15}clear; printf 'see https://a.example/1. \\033]8;;https://b.example/2\\033\\\\https://a.example\\033]8;;\\033\\\\\\nready%d\\n' 42\r")
        try await wait("links") { pane.content.contains("ready42") }
        guard let row = pane.cut?.screen.lines.firstIndex(where: { $0.map(\.text).joined().hasPrefix("see https") }) else {
            throw KajoError("No row with links")
        }
        func at(_ column: Int) -> NSPoint {
            NSPoint(x: (CGFloat(column) + 0.5) * pane.painter.cell.width, y: (CGFloat(row) + 0.5) * pane.painter.cell.height)
        }
        func mouse(_ type: NSEvent.EventType, _ column: Int, _ flags: NSEvent.ModifierFlags) throws -> NSEvent {
            guard let event = NSEvent.mouseEvent(with: type, location: pane.convert(at(column), to: nil), modifierFlags: flags,
                timestamp: 0, windowNumber: pane.window?.windowNumber ?? 0, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)
            else { throw KajoError("No mouse event") }
            return event
        }
        func click(_ column: Int, _ flags: NSEvent.ModifierFlags) throws {
            pane.mouseDown(with: try mouse(.leftMouseDown, column, flags))
            pane.mouseUp(with: try mouse(.leftMouseUp, column, flags))
        }
        /// The row as it is drawn, without the hint.
        func picture() throws -> Data? {
            let height = pane.painter.cell.height
            let rect = NSRect(x: 0, y: CGFloat(row) * height, width: pane.bounds.width, height: height)
            guard let image = pane.bitmapImageRepForCachingDisplay(in: rect) else { throw KajoError("No picture") }
            pane.cacheDisplay(in: rect, to: image)
            return image.tiffRepresentation
        }
        pane.mouseMoved(with: try mouse(.mouseMoved, 6, []))
        try click(6, [])
        guard pane.link == nil, opened.isEmpty else { throw KajoError("A link without Command") }
        for (column, target, cells) in [(6, "https://a.example/1", 4...22), (30, "https://b.example/2", 25...41)] {
            pane.mouseMoved(with: try mouse(.mouseMoved, column, .command))
            try await wait("the link at \(column)") { pane.link?.target == target }
            guard let link = pane.link, link.from.column == cells.lowerBound, link.to.column == cells.upperBound,
                  !pane.hint.isHidden, pane.hint.told == " \(target) " else {
                throw KajoError("Wrong link: \(String(describing: pane.link)) \(pane.hint.told)")
            }
            let image = try picture()
            pane.mouseMoved(with: try mouse(.mouseMoved, column, []))
            guard pane.link == nil, pane.hint.isHidden, try picture() != image else {
                throw KajoError("The link stays without Command")
            }
            pane.mouseMoved(with: try mouse(.mouseMoved, column, .command))
            try await wait("the link again") { pane.link?.target == target }
            try click(column, .command)
        }
        guard opened == ["https://a.example/1", "https://b.example/2"] else { throw KajoError("Opened \(opened)") }
        // Of a site too long for the pane, the end is seen: that is whose it is.
        func hint(_ target: String, _ site: Int) throws -> Data? {
            guard let link = PaneLink([0, target, site, 0, 0, 0, 0]) else { throw KajoError("No link") }
            let hint = LinkHint()
            hint.show(link, pane.palette, in: NSRect(x: 0, y: 0, width: 300, height: 200), awayFrom: .zero)
            guard hint.frame.width <= 300, let image = hint.bitmapImageRepForCachingDisplay(in: hint.bounds) else { throw KajoError("No hint") }
            hint.cacheDisplay(in: hint.bounds, to: image)
            return image.tiffRepresentation
        }
        let long = "https://bank.example." + String(repeating: "a", count: 200)
        for path in ["", "/", "/" + String(repeating: "p", count: 200)] {
            guard try hint(long + ".b.example" + path, long.count + 10) != hint(long + ".c.example" + path, long.count + 10) else {
                throw KajoError("The hint does not show whose site it is")
            }
        }
        // Let go elsewhere, or after the text changed, and nothing opens.
        pane.mouseDown(with: try mouse(.leftMouseDown, 30, .command))
        pane.mouseUp(with: try mouse(.leftMouseUp, 1, .command))
        pane.mouseDown(with: try mouse(.leftMouseDown, 30, .command))
        pane.text("clear\r")
        try await wait("the link to go") { pane.link == nil }
        pane.mouseUp(with: try mouse(.leftMouseUp, 30, .command))
        guard opened.count == 2 else { throw KajoError("Opened \(opened)") }
        // The view moves under a pointer that is held still, also by less than a row.
        pane.text("clear; for i in $(seq 1101 1260); do echo https://a.example/$i; done; printf 'listed%d\\n' 42\r")
        try await wait("a list of links") { pane.content.contains("listed42") }
        pane.mouseMoved(with: try mouse(.mouseMoved, 6, .command))
        var seen: [String] = []
        /// Each begins anew, without what is left of a turn before it.
        func wheel(_ rows: CGFloat) throws {
            let points = Int32((rows * pane.painter.cell.height).rounded())
            guard let made = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: points, wheel2: 0, wheel3: 0)
            else { throw KajoError("No wheel event") }
            made.setIntegerValueField(.scrollWheelEventScrollPhase, value: 1)
            guard let event = NSEvent(cgEvent: made), event.phase == .began else { throw KajoError("No wheel event that begins") }
            pane.scrollWheel(with: event)
        }
        for rows in [20.2, 0.5] {
            let before = pane.shift, prior = pane.view
            try wheel(rows)
            try await wait("the link of another row") {
                let lines = pane.cut?.screen.lines ?? [], under = Int((at(6).y + pane.shift) / pane.painter.cell.height)
                guard pane.shift != before, lines.indices.contains(under), let target = pane.link?.target else { return false }
                return lines[under].map(\.text).joined().trimmingCharacters(in: .whitespaces) == target && pane.hint.told == " \(target) "
            }
            if !seen.isEmpty, pane.view != prior { throw KajoError("This was more than a part of a row") }
            seen.append(pane.link?.target ?? "")
        }
        try wheel(0)
        guard seen[0] != seen[1] else { throw KajoError("Half a row further there is still \(seen)") }
        pane.mouseMoved(with: try mouse(.mouseMoved, 1, []))
        pane.text("clear\r")
        print("PASS with Command an address is underlined and told, and a click opens what was told")
    }

    /// More than fits in one request to a host, with an escape sequence in it.
    private func checkLongPaste(_ pane: GhostPane, _ board: NSPasteboard) async throws {
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("kajo-paste-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: file) }
        let lines = String(repeating: "a line of a long log\n", count: 20_000)
        let wanted = "\u{1b}[200~" + lines + " [201~end\u{1b}[201~"
        pane.text("\u{15}stty raw -echo; printf '\\033[?2004hPASTE%d' $((40+2)); head -c \(wanted.utf8.count) > '\(file.path)'; "
            + "printf '\\033[?2004l'; stty sane; printf 'PASTED%d\\n' $((40+2))\r")
        try await wait("a program that reads a paste") { pane.content.contains("PASTE42") }
        board.setString(lines + "\u{1b}[201~end", forType: .string)
        pane.pasteText(from: board)
        try await wait("a long paste") { pane.content.contains("PASTED42") }
        guard try String(contentsOf: file, encoding: .utf8) == wanted else { throw KajoError("A long paste changed on its way") }
        print("PASS a paste of \(lines.utf8.count) bytes arrives whole, and an escape sequence in it is text")
    }

    private func checkQueuedEcho(_ session: TerminalSession, _ frame: ScreenFrame, _ board: NSPasteboard) throws {
        // Leave the worker unstarted so the action cannot race out of
        // the queue. Deliver a real earlier screen during that handoff.
        for paste in [false, true] {
            let view = GhostPane(session: session, attach: nil)
            view.rebuild()
            // AppKit ignores invalidation on a detached view. A backing
            // window is enough; don't order it front or run the event loop.
            let backing = NSWindow(contentRect: view.frame, styleMask: .borderless, backing: .buffered, defer: false)
            backing.contentView = view
            defer { backing.contentView = nil }
            view.displayIfNeeded()
            guard !view.needsDisplay else { throw KajoError("Probe canvas was not clean") }
            if paste { view.pasteText(from: board) } else { view.text("x") }
            let queued = view.echoDraws
            guard queued.awaitingEcho, queued.followUpUntil != nil else { throw KajoError("Input not queued") }
            view.accept(frame, event: [:])
            guard view.cut?.id == frame.id, view.needsDisplay else { throw KajoError("Earlier output lost damage") }
            guard view.echoDraws == queued else {
                throw KajoError("Earlier output consumed a fast draw (paste: \(paste))")
            }
            // Empty the unstarted worker's queue. Now only the frame
            // hint can protect the fast draws, not a pending action.
            view.worker.close()
            view.displayIfNeeded()
            guard !view.worker.hasQueuedText, !view.needsDisplay else { throw KajoError("Probe did not drain") }
            view.accept(frame, event: ["coalesce": true])
            guard view.needsDisplay, view.echoDraws == queued else {
                throw KajoError("A frame due during the write consumed a fast draw or lost damage")
            }
            var pointer = PaneWorker.Delivery(frame: frame, event: ["changed": [Int](), "pointer": 3],
                                              returned: 0, decoded: 0)
            let first = pointer
            guard pointer.replace(first) else { throw KajoError("Could not combine pointer frames") }
            view.accept(frame, event: pointer.event)
            guard view.shape == 3, view.echoDraws == queued else {
                throw KajoError("Combined pointer frames spent an echo draw")
            }
            var dirty = first
            dirty.event["changed"] = [0]
            dirty.event["coalesce"] = true
            guard pointer.replace(dirty), pointer.event["changed"] == nil else {
                throw KajoError("Combined frames forgot earlier damage")
            }
            view.accept(frame, event: pointer.event)
            guard view.echoDraws == queued else { throw KajoError("A pointer spent a newer key's echo draw") }
            var fresh = first
            fresh.event["changed"] = [1]
            guard fresh.replace(pointer), fresh.event["changed"] == nil else {
                throw KajoError("Fresh output forgot pending damage")
            }
            view.accept(frame, event: fresh.event)
            guard !view.echoDraws.awaitingEcho, view.echoDraws.followUpUntil == queued.followUpUntil else {
                throw KajoError("An ordinary read did not resume fast drawing")
            }
            view.accept(frame, event: [:])
            guard !view.echoDraws.pending else { throw KajoError("Fast follow-up was renewed") }
        }
        print("PASS a frame due during the write preserves the next fast draw")
        print("PASS queued text and paste preserve both fast draws without losing earlier damage")
    }

    private func checkBurstDrawing() throws {
        let font = InstrumentStyle.defaultFont() as CTFont
        guard let p3 = CGColorSpace(name: CGColorSpace.displayP3) else { throw KajoError("No Display P3") }
        for (space, scale) in [(Painter.space, CGFloat(1)), (Painter.space, 2), (p3, 1), (p3, 2)] {
            let painter = Painter(font: font, scale: scale)
            var screen = Screen()
            screen.columns = 40
            screen.rows = 5
            screen.lines = (0..<5).map { [Run(x: 0, text: "old \($0)")] }
            screen.cursorVisible = true
            screen.live = true
            let rect = CGRect(origin: .zero, size: painter.size(of: screen))
            func canvas() throws -> CGContext {
                guard let ctx = CGContext(data: nil, width: Int(rect.width * scale), height: Int(rect.height * scale),
                        bitsPerComponent: 8, bytesPerRow: 0, space: space,
                        bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
                else { throw KajoError("No burst canvas") }
                ctx.scaleBy(x: scale, y: scale)
                ctx.translateBy(x: 0, y: rect.height)
                ctx.scaleBy(x: 1, y: -1)
                return ctx
            }
            let ctx = try canvas()
            func redraw(over old: Screen?, from row: Int = 0) throws {
                let top = CGFloat(row) * painter.cell.height
                let dirty = CGRect(x: 0, y: top, width: rect.width, height: rect.height - top)
                ctx.clear(dirty)
                let reference = try canvas()
                guard Painter(font: font, scale: scale).paint(screen, role: .controller, in: reference),
                      painter.paint(screen, role: .controller, in: ctx, over: old, redrawing: dirty, streaming: true),
                      let actual = ctx.makeImage()?.dataProvider?.data,
                      let full = reference.makeImage()?.dataProvider?.data,
                      CFEqual(actual, full) else { throw KajoError("Burst differs from full paint at \(scale)x") }
            }
            try redraw(over: nil)
            let old = screen
            screen.cursorY = 3
            screen.lines = [
                [Run(x: 0, text: "new", flags: 3, bg: RGB(80, 90, 100))],
                [Run(x: 0, text: "─▉░▒▓"), Run(x: 6, text: "e\u{301}", span: 1)],
                [Run(x: 0, text: "🙂", span: 2), Run(x: 3, text: "style", flags: 0x110)],
                [Run(x: 0, text: "界", span: 2)], [],
            ]
            let matrix = CGAffineTransform(translationX: 2, y: 3)
            ctx.textMatrix = matrix
            try redraw(over: old)
            guard ctx.textMatrix == matrix else { throw KajoError("Burst changed overlay text coordinates") }
            guard painter.placed == 5 else { throw KajoError("Truncated complex text") }
            let mixed = screen
            screen.cursorX = 39
            screen.lines = (0..<5).map { [Run(x: $0, text: "short f", flags: $0, bg: RGB(80, 90, 100))] }
            try redraw(over: mixed)
            guard painter.placed == 1 else { throw KajoError("Copied throwaway row images") }
            let header = screen
            for y in 1..<screen.rows { screen.lines[y] = [Run(x: 0, text: "line \(y)")] }
            try redraw(over: header, from: 1)
            guard painter.placed == 1, painter.painted == 4 else { throw KajoError("Burst repainted its header") }
            let burst = screen
            screen.lines.removeFirst()
            screen.lines.append([Run(x: 0, text: "next")])
            try redraw(over: burst)
            try redraw(over: screen)
            guard painter.painted == 0, painter.placed == 5 else { throw KajoError("Scroll lost row cache") }
            let (base, replacement) = try disjointPatches()
            screen = base
            try redraw(over: nil)
            screen = replacement.frame.screen
            let changed = replacement.event["changed"] as? [NSNumber]
            try redraw(over: base, from: changed?.first?.intValue ?? 0)
        }
        print("PASS disjoint terminal patches in one draw match full paint")
        print("PASS 1x and 2x sRGB and Display P3 burst, scroll and exposure match full paint")
    }

    private func checkRowRedraw() throws {
        let painter = Painter(font: InstrumentStyle.defaultFont() as CTFont, scale: 2)
        var screen = Screen()
        screen.columns = 12
        screen.rows = 4
        screen.lines = ["exposed", "old", "new", "outside"].map { [Run(x: 0, text: $0)] }
        screen.live = true
        screen.cursorVisible = true
        screen.cursorY = 1
        let size = painter.size(of: screen)
        guard let ctx = painter.bitmap(size) else { throw KajoError("No redraw bitmap") }
        ctx.translateBy(x: 0, y: size.height)
        ctx.scaleBy(x: 1, y: -1)
        guard painter.paint(screen, role: .controller, in: ctx) else { throw KajoError("Missing initial rows") }
        let old = screen
        screen.cursorY = 2
        screen.lines[2] = [Run(x: 0, text: "new!")]
        // A single invalidation may include unchanged, newly exposed content.
        let dirty = CGRect(x: 0, y: 0, width: size.width, height: 3 * painter.cell.height)
        ctx.clip(to: dirty)
        ctx.clear(dirty)
        guard painter.paint(screen, role: .controller, in: ctx, over: old, redrawing: dirty),
              painter.placed == 3, painter.painted == 1,
              let partial = ctx.makeImage()?.dataProvider?.data,
              let full = Painter(font: InstrumentStyle.defaultFont() as CTFont, scale: 2)
                  .image(screen, role: .controller)?.dataProvider?.data,
              CFEqual(partial, full) else { throw KajoError("Partial redraw differs from full paint") }
        print("PASS exposed row, cursor move and edited row match a full paint")
    }

    private func idleCPU() async throws {
        let start = clock()
        try await Task.sleep(for: .seconds(1))
        print("Idle process CPU in 1 s: \(Double(clock() - start) * 1000 / Double(CLOCKS_PER_SEC)) ms")
    }

    private func verifyHosted(_ window: NSWindow) async throws {
        let deck = model.terminals
        let dir = URL(fileURLWithPath: "/private/tmp/kp-\(UUID().uuidString.prefix(12))")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false,
                                                 attributes: [.posixPermissions: 0o700])
        let store = dir.appendingPathComponent("store").path
        let profile = dir.appendingPathComponent("profile")
        try FileManager.default.createDirectory(at: profile, withIntermediateDirectories: false,
                                                 attributes: [.posixPermissions: 0o700])
        try Probe.gitFixture(in: dir, arguments: ["init", "-q"])
        guard setenv("KAJO_HOST_HOME", store, 1) == 0 else { throw KajoError("Cannot isolate host") }
        let host = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent().appendingPathComponent("kajo-host")
        func cli(_ args: [String]) throws -> String {
            let process = Process()
            process.executableURL = host
            process.arguments = args
            process.environment = ["PATH": "/usr/bin:/bin", "SHELL": "/bin/sh", "KAJO_HOST_HOME": store,
                                   "KAJO_DATA_DIR": profile.path,
                                   "HOME": NSHomeDirectory(), "LANG": "C.UTF-8"]
            let pipe = Pipe()
            process.standardOutput = pipe
            try process.run()
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            guard process.terminationStatus == 0 else { throw KajoError("Host operation failed: \(args[0])") }
            return String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        let id = try cli(["create","pane",dir.path])
        var stopped = false
        defer {
            if !stopped {
                do {
                    _ = try cli(["stop", id])
                    try FileManager.default.removeItem(at: dir)
                } catch { fputs("FAIL hosted cleanup \(dir.path): \(error)\n", stderr) }
            }
        }
        @MainActor
        func open() async throws -> (TerminalSession, GhostPane) {
            GhostPane.attachment = id
            // A coincident local checkout is not an implicit plugin target.
            try deck.openShell(worktree: dir.path, probe: true)
            guard let tab = deck.active, let pane = tab.native else { throw KajoError("No hosted pane") }
            try await wait("hosted control") { pane.presented && pane.window === window }
            guard tab.childDirectory == nil, pane.pid == 0 else { throw KajoError("Hosted pane claimed a local shell") }
            guard tab.worktree == nil else { throw KajoError("Hosted pane inherited a local checkout") }
            return (tab, pane)
        }
        // The helper must invoke the CLI, not a second GUI. A failed
        // context lookup is optional to the host but not in this fixture.
        let detail = try JSONSerialization.jsonObject(with: Data(cli(["inspect", id]).utf8)) as? [String: Any]
        guard let context = detail?["kajo_context_at_creation"] as? [String: Any],
              context["worktree"] as? String == dir.path else { throw KajoError("Missing hosted worktree context") }
        print("PASS host resolved the worktree through the matching CLI")
        let (first, original) = try await open()
        original.text("secret=survived; printf 'shell:%d\\n' $$\r")
        try await wait("hosted shell") { original.content.contains("\nshell:") }
        guard let line = original.cut?.text.first(where: { $0.hasPrefix("shell:") }),
              let pid = Int(line.dropFirst(6)) else { throw KajoError("Missing hosted PID") }
        guard original.find("shell:", forward: true), original.selection == "shell:", first.selection() == nil else {
            throw KajoError("Hosted selection leaked into local command context or lost copy")
        }
        print("PASS hosted text stays copyable without local selection or worktree context")
        GhostPane.attachment = id
        try deck.openShell(probe: true)
        guard let contender = deck.active else { throw KajoError("No second attachment") }
        try await wait("busy controller refusal") { contender.finished }
        guard contender.failure?.contains("controller busy") == true else {
            throw KajoError("Busy controller was not identified: \(contender.failure ?? "no refusal")")
        }
        deck.close(contender)
        deck.close(first)
        try await wait("hosted detach") { original.worker.finished }
        let (second, replacement) = try await open()
        replacement.text("printf 'original:%d:%s\\n' $$ \"$secret\"\r")
        try await wait("preserved shell") { replacement.content.contains("original:\(pid):survived") }
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        try await checkWraps(replacement, board)
        try await checkHistory(replacement)
        // Move only the cursor. Neither row's text will force AppKit to
        // restore it, so both the old and new cursor must be invalidated.
        let pause = "dd bs=1 count=1 of=/dev/null 2>/dev/null"
        replacement.text("stty raw -echo; printf '\\033[2J\\033[Hmove-%d' 42; \(pause); "
            + "printf '\\033[6;1H'; \(pause); stty sane; printf 'moved-%d\\n' 42\r")
        try await wait("hosted cursor at start") {
            replacement.presented && replacement.cut?.text.first == "move-42" && replacement.cut?.screen.cursorY == 0
        }
        let prior = replacement.cursor
        let lines = replacement.cut?.screen.lines
        replacement.text("x")
        try await wait("hosted cursor-only draw") {
            replacement.presented && replacement.cut?.screen.cursorY == 5
        }
        guard replacement.cut?.screen.lines == lines, replacement.traceRect.contains(prior),
              replacement.traceRect.contains(replacement.cursor) else {
            throw KajoError("Cursor-only damage missed a row: \(replacement.traceRect)")
        }
        replacement.text("y")
        try await wait("hosted cursor test done") { replacement.content.contains("moved-42") }
        print("PASS hosted cursor-only draw covers both positions")
        // Check the actual delimiters and the ZWJ bytes, not just echo.
        let payload = "👩‍💻\nb"
        let bytes = Array(("\u{1b}[200~" + payload + "\u{1b}[201~").utf8)
        replacement.text("stty raw -echo; printf '\\033[?2004hready-%d\\r\\n' 42; dd bs=1 count=\(bytes.count) 2>/dev/null | od -An -tx1; stty sane\r")
        try await wait("hosted paste mode") { replacement.content.contains("ready-42") }
        board.setString(payload, forType: .string)
        replacement.pasteText(from: board)
        let expected = bytes.map { String(format: "%02x", $0) }.joined(separator: " ")
        try await wait("bracketed hosted ZWJ paste") {
            replacement.content.split(whereSeparator: \.isWhitespace).joined(separator: " ").contains(expected)
        }
        replacement.text("printf 'host-end-%d\\n' 42; exit\r")
        try await wait("ordered final hosted screen") {
            second.finished && replacement.content.contains("host-end-42") && replacement.cut?.screen.live == false
        }
        deck.close(second)
        try await wait("release") { replacement.worker.finished }
        _ = try cli(["stop", id])
        stopped = true
        try FileManager.default.removeItem(at: dir)
        print("PASS detach and reattach preserved hosted PID and private shell state; bracketed hosted ZWJ paste")
    }
}

extension GhostPane {
    fileprivate func checkInk() throws {
        guard let rep = bitmapImageRepForCachingDisplay(in: bounds) else { throw KajoError("No restored bitmap") }
        cacheDisplay(in: bounds, to: rep)
        // Check the actual view, not just decoded model text or one cursor.
        guard let ground = rep.colorAt(x: 0, y: 0)?.usingColorSpace(.sRGB) else {
            throw KajoError("Missing background")
        }
        var ink = 0
        for y in stride(from: 0, to: rep.pixelsHigh, by: 3) {
            for x in stride(from: 0, to: rep.pixelsWide, by: 3) {
                if let p = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB),
                   abs(p.greenComponent - ground.greenComponent) > 0.25 { ink += 1 }
                if ink > 100 { return }
            }
        }
        throw KajoError("Restored terminal is blank")
    }

    var content: String { cut?.text.joined(separator: "\n") ?? "" }
    var presented: Bool { drawn > 0 && drawn == cut?.id }
    func text(_ text: String) {
        insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
    }
}
