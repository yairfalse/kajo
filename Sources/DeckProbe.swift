import AppKit
import Metal
import os
import SwiftTerm

/// `kajo --deck-probe`: what the window does with the core's deck that the
/// other probes do not cover. Find closes and its match clears when a new
/// pane, a split or Next Attention moves focus; leaving a shell closes its
/// pane, and one that sets a title and is killed stays ended; a saved layout
/// leaves ended panes out and keeps a live split; Return names each pane's place in a split; the workspace picker
/// lists live workspaces most recent first; a hidden tab gives back its
/// drawing buffers; the Dock icon counts the tabs that wait; a large window
/// gives its shell the whole grid. Never activates Kajo: it posts the notifications AppKit sends when you leave and return.
extension KajoApp {
    @MainActor
    func runDeckProbe(_ window: NSWindow) {
        // SwiftTerm draws nothing in a covered window, and one check needs a frame.
        window.level = .floating
        window.orderFrontRegardless()
        Task { @MainActor in
            var result: Int32 = 0
            let fixture = URL(fileURLWithPath: "/private/tmp", isDirectory: true)
                .appendingPathComponent("kajo-deck-probe-\(UUID().uuidString)")
            do {
                let store = fixture.appendingPathComponent("store")
                try FileManager.default.createDirectory(at: store, withIntermediateDirectories: true,
                                                        attributes: [.posixPermissions: 0o700])
                guard setenv("KAJO_DATA_DIR", store.path, 1) == 0 else {
                    throw KajoError("Could not isolate the deck probe data directory.")
                }
                // Serve the socket in the isolated folder, so `kajo attention` reaches this app.
                model.start()
                try await verifyDeck(in: fixture, window: window)
            } catch {
                fputs("FAIL Kajo deck probe: \(error.localizedDescription)\n", stderr)
                result = 1
            }
            model.terminals.stopAll()
            try? FileManager.default.removeItem(at: fixture)
            exitDesktopProbe(result)
        }
    }

    @MainActor
    private func verifyDeck(in fixture: URL, window: NSWindow) async throws {
        let deck = model.terminals
        func waitFor(_ description: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            while !condition() {
                guard ContinuousClock.now < deadline else {
                    let visible = window.occlusionState.contains(.visible)
                    throw KajoError("Timed out waiting for \(description).\(visible ? "" : " The window is off screen.")")
                }
                try await Task.sleep(for: .milliseconds(5))
            }
        }
        func press(_ key: String, code: UInt16, _ modifiers: NSEvent.ModifierFlags = .command) throws {
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil,
                                               characters: key, charactersIgnoringModifiers: key,
                                               isARepeat: false, keyCode: code),
                  NSApp.mainMenu?.performKeyEquivalent(with: event) == true else {
                throw KajoError("The menu did not take the key \(key).")
            }
        }
        func folder(_ name: String) throws -> String {
            let url = fixture.appendingPathComponent(name, isDirectory: true)
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
            return url.path
        }
        func started(_ session: TerminalSession) async throws {
            try await waitFor("a shell to start") {
                session.hasOutput && session.shellPID > 0
            }
        }
        func output(_ session: TerminalSession) -> String {
            session.probeOutput
        }
        /// Open Find in `session` and select a line the shell printed.
        func selectMatch(in session: TerminalSession) async throws {
            let marker = "deckprobe\(Int.random(in: 1000...9999))"
            session.probeType("echo \(marker)\r")
            try await waitFor("the marker in the scrollback") {
                output(session).components(separatedBy: marker).count > 2
            }
            deck.activate(session)
            deck.showFind()
            deck.findQuery = marker
            deck.find(forward: true)
            // Ghostty's engine counts the matches, and answers later.
            try await waitFor("Find to select the marker") {
                deck.findVisible && session.probeSelectionActive && ["Match", "1 of 2"].contains(deck.findStatus)
            }
        }
        func openShell(_ directory: String, workspace: String, split: Bool = false) throws -> TerminalSession {
            try deck.openShell(directory: directory, probe: true, split: split, workspaceKey: workspace)
            guard let session = deck.active else { throw KajoError("The new shell did not become active.") }
            return session
        }
        /// A signal ends the shell, so its pane stays.
        func end(_ session: TerminalSession) async throws {
            session.probeType("kill -9 $$\r")
            try await waitFor("a shell to end") {
                deck.view.panes.first { $0.id == session.paneID }?.finished == true
            }
        }
        /// `exit` after a command that failed, so the shell passes on that command's code.
        func leave(_ session: TerminalSession) async throws {
            try await waitFor("the shell to be past its start") {
                session.processStartedAt.map { Date().timeIntervalSince($0) > 2.1 } == true
            }
            session.probeType("false\rexit\r")
            try await waitFor("the pane of a shell you left to close") {
                !deck.view.panes.contains { $0.id == session.paneID }
            }
        }

        func dockCount(_ expected: String?, _ when: String) throws {
            let shown = NSApp.dockTile.badgeLabel
            guard shown == expected else {
                throw KajoError("The Dock icon said \(shown ?? "nothing"), not \(expected ?? "nothing"), \(when).")
            }
        }

        guard let first = deck.active else { throw KajoError("The probe shell did not open.") }
        try await started(first)

        // A new shell and a split each close Find and clear the old pane's match.
        for (key, code, what) in [("t", UInt16(17), "a new shell"), ("d", UInt16(2), "a split")] {
            try await selectMatch(in: first)
            let before = deck.sessions.count
            try press(key, code: code)
            guard deck.sessions.count == before + 1, deck.active !== first else {
                throw KajoError("\(what) did not open and take focus.")
            }
            guard !deck.findVisible, !first.probeSelectionActive else {
                throw KajoError("Opening \(what) left Find open or the old match selected.")
            }
            if let opened = deck.active { try await started(opened) }
        }
        print("PASS Kajo.app: a new shell and a split close Find and clear the old pane's match.")

        // The other pane runs `kajo attention`, which reaches the app through its socket.
        // The request marks that pane and moves nothing; Next Attention then moves focus,
        // closes Find and clears the match.
        guard let asking = deck.active, asking !== first else { throw KajoError("No second pane to ask for attention.") }
        let cli = Bundle.main.bundleURL.deletingLastPathComponent().appendingPathComponent("kajo").path
        guard FileManager.default.isExecutableFile(atPath: cli), !cli.contains("'") else {
            throw KajoError("The kajo command is not beside Kajo.app at \(cli).")
        }
        let socket = try LocalTransport.directory().appendingPathComponent("socket").path
        try await waitFor("the publication socket") { FileManager.default.fileExists(atPath: socket) }
        try await selectMatch(in: first)
#if KAJO_NATIVE
        try await waitFor("the initial grid") { first.native?.atRequestedSize == true }
#endif
        let rows = first.probeRows
        asking.probeType("'\(cli)' attention 'Deck probe'\r")
        try dockCount(nil, "before anything asked")
        try await waitFor("the other pane's kajo attention to mark it") { asking.pending == "Deck probe" }
        try dockCount("1", "after a tool asked")
        // Lay the window out now, so anything the request adds has already moved the panes.
        window.contentView?.layoutSubtreeIfNeeded()
#if KAJO_NATIVE
        try await waitFor("the grid after attention") { first.native?.atRequestedSize == true }
#endif
        let rowsAfter = first.probeRows
        guard deck.active === first, deck.findVisible, first.probeSelectionActive, rowsAfter == rows else {
            throw KajoError("An attention request disturbed the focused pane before Next Attention (focus kept: \(deck.active === first), Find open: \(deck.findVisible), match selected: \(first.probeSelectionActive), rows: \(rows) to \(rowsAfter)).")
        }
        try press("n", code: 45, [.command, .shift])
        guard deck.active === asking, asking.pending == nil, !deck.findVisible,
              !first.probeSelectionActive else {
            throw KajoError("Next Attention did not focus the pane, close Find and clear the match.")
        }
        try dockCount(nil, "after Next Attention")
        print("PASS Kajo.app: Next Attention focuses the pane that asked, closes Find and clears the old match.")

        /// Ring a real bell. SwiftTerm drops one that comes within 100 ms of the terminal's last.
        func ring(_ session: TerminalSession, then command: String = ":") async throws {
            try await Task.sleep(for: .milliseconds(150))
            session.probeType("printf '\\a'; \(command)\r")
        }
        // A real bell marks a tab out of sight and moves nothing; going there clears it.
        guard let elsewhere = deck.sessions.first(where: { deck.tabID(for: $0) != deck.tabID(for: asking) }) else {
            throw KajoError("No second tab to ring from.")
        }
        /// Whether the tab strip draws an attention square, whatever the model says.
        func stripShowsMark() -> Bool {
            guard let content = window.contentView,
                  let image = content.bitmapImageRepForCachingDisplay(in: content.bounds),
                  let signal = InstrumentStyle.attention.usingColorSpace(.sRGB) else { return false }
            content.cacheDisplay(in: content.bounds, to: image)
            // The picture is in the display's colours, so compare loosely; the focus line is yellow.
            let scale = image.pixelsHigh / max(1, Int(content.bounds.height))
            var found = 0
            for y in 0..<(40 * scale) {
                for x in 0..<image.pixelsWide {
                    guard let color = image.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
                    if abs(color.redComponent - signal.redComponent) < 0.15,
                       abs(color.greenComponent - signal.greenComponent) < 0.15,
                       abs(color.blueComponent - signal.blueComponent) < 0.15 { found += 1 }
                }
            }
            return found >= 20 * scale * scale // most of a 6-point square
        }
        guard !stripShowsMark() else { throw KajoError("The tab strip drew a mark before anything rang.") }
        try await ring(elsewhere)
        try await waitFor("a bell to mark the tab out of sight") { elsewhere.pending != nil }
        try await waitFor("the tab strip to draw the mark") { stripShowsMark() }
        guard deck.active === asking, asking.pending == nil, elsewhere.attentionReceipt == nil,
              deck.attention(tabOf: elsewhere) == "Terminal bell", deck.attention(tabOf: asking) == nil else {
            throw KajoError("A bell moved focus, marked another tab or claimed a saved request.")
        }
        try press("n", code: 45, [.command, .shift])
        guard deck.active === elsewhere, elsewhere.pending == nil else {
            throw KajoError("Next Attention did not go to the tab that rang and clear its mark.")
        }
        try await waitFor("the tab strip to drop the mark") { !stripShowsMark() }
        // The tab on screen rings, then the second pane of a split out of sight: only
        // the split is marked, and its tab shows it.
        try await ring(elsewhere, then: "print -n RANG_$((40+2))")
        try await waitFor("the visible tab to ring") { elsewhere.probeOutput.contains("RANG_42") }
        try await ring(asking)
        try await waitFor("the next bell out of sight") { asking.pending != nil }
        guard elsewhere.pending == nil else { throw KajoError("A bell marked the tab on screen.") }
        guard deck.attention(tabOf: first) == "Terminal bell" else {
            throw KajoError("The tab does not say why its second pane needs attention.")
        }
        try await waitFor("the tab strip to draw a split pane's mark") { stripShowsMark() }
        deck.activate(first)
        guard asking.pending == nil else { throw KajoError("Going to a tab that rang left its mark.") }
        try await waitFor("the tab strip to drop the split pane's mark") { !stripShowsMark() }
        print("PASS Kajo.app: a bell marks only a tab that is not showing, either pane of it, and clears when you go there.")

        // With another app in front, the open tab waits for you too. The Dock icon counts
        // tabs, not panes or bells, and coming back clears only the tab you then see.
        try dockCount(nil, "before you left")
        // The probe is never in front, so this is a launch behind another app.
        readPresence()
        try await ring(first)
        try await waitFor("the open tab's bell while you are away") { first.pending != nil }
        try dockCount("1", "after the open tab rang")
        try await ring(asking)
        try await waitFor("the open tab's second pane to ring") { asking.pending != nil }
        try dockCount("1", "after both panes of one tab rang")
        try await ring(elsewhere)
        try await waitFor("a hidden tab's bell while you are away") { elsewhere.pending != nil }
        try dockCount("2", "after a second tab rang")
        guard deck.active === first else { throw KajoError("A bell moved focus while you were away.") }
        NotificationCenter.default.post(name: NSApplication.didBecomeActiveNotification, object: NSApp)
        guard first.pending == nil, asking.pending == nil, elsewhere.pending != nil else {
            throw KajoError("Coming back did not clear the open tab's bells alone.")
        }
        try dockCount("1", "after you came back")
        NotificationCenter.default.post(name: NSApplication.didResignActiveNotification, object: NSApp)
        try await ring(first)
        try await waitFor("the open tab's bell after you left again") { first.pending != nil }
        try dockCount("2", "after you left again")
        NotificationCenter.default.post(name: NSApplication.didBecomeActiveNotification, object: NSApp)
        try dockCount("1", "after you came back again")
        deck.activate(elsewhere)
        try dockCount(nil, "after you saw every tab")
        deck.activate(first)

        // Nobody sees a minimized window, whichever app is in front.
        window.miniaturize(nil)
        try await waitFor("the window to minimize") { window.isMiniaturized }
        try await ring(first)
        try await waitFor("the open tab's bell in a minimized window") { first.pending != nil }
        NotificationCenter.default.post(name: NSApplication.didBecomeActiveNotification, object: NSApp)
        try dockCount("1", "after you came back to a minimized window")
        window.deminiaturize(nil)
        try await waitFor("the window's return to clear the bell") { !window.isMiniaturized && first.pending == nil }
        try dockCount(nil, "after the window came back")

        // Next Attention brings the window back: you asked to see the tab.
        window.miniaturize(nil)
        try await waitFor("the window to minimize again") { window.isMiniaturized }
        try await ring(elsewhere)
        try await waitFor("a hidden tab's bell in a minimized window") { elsewhere.pending != nil }
        try press("n", code: 45, [.command, .shift])
        try await waitFor("Next Attention to bring the window back") { !window.isMiniaturized }
        guard deck.active === elsewhere, elsewhere.pending == nil else {
            throw KajoError("Next Attention brought the window back without the tab that rang.")
        }
        deck.activate(first)
        window.orderFrontRegardless()
        print("PASS Kajo.app: the Dock icon counts the tabs that wait, the open one too while another app is in front or the window is minimized.")

        // Leaving a shell closes its pane. The keyboard moves only if that pane had it.
        let base = deck.sessions.count
        let stays = try openShell(try folder("leave/stays"), workspace: try folder("leave"))
        try await started(stays)
        let side = try openShell(try folder("leave/side"), workspace: stays.workspaceKey, split: true)
        try await started(side)
        try await waitFor("the split to have the keyboard") { window.firstResponder === side.surface }
        try await leave(side)
        guard deck.active === stays, deck.visiblePanes.count == 1 else {
            throw KajoError("Leaving the shell of a split did not give the tab to the other pane.")
        }
        try await waitFor("the other pane to take the keyboard") { window.firstResponder === stays.surface }
        // The other half keeps the keyboard when the first one goes.
        let firstHalf = try openShell(try folder("leave/first"), workspace: stays.workspaceKey)
        try await started(firstHalf)
        firstHalf.probeType("sleep 2; exit\r")
        let secondHalf = try openShell(try folder("leave/second"), workspace: stays.workspaceKey, split: true)
        try await started(secondHalf)
        try await waitFor("the first half to close") { !deck.sessions.contains { $0 === firstHalf } }
        try await Task.sleep(for: .milliseconds(300))
        guard deck.active === secondHalf, window.firstResponder === secondHalf.surface else {
            throw KajoError("The second half of a split lost the keyboard when the first one closed.")
        }
        try await leave(secondHalf)

        // Find closes with the pane it searches, and the next pane takes the keyboard.
        let searched = try openShell(try folder("leave/searched"), workspace: stays.workspaceKey)
        try await started(searched)
        try await waitFor("the searched tab to have the keyboard") { window.firstResponder === searched.surface }
        searched.probeType("sleep 2; exit\r")
        deck.showFind()
        try await waitFor("Find to have the keyboard over its tab") { window.firstResponder is NSTextView }
        try await waitFor("the searched tab to close") { !deck.sessions.contains { $0 === searched } }
        try await waitFor("the next tab to have the keyboard after Find") { window.firstResponder === stays.surface }
        guard !deck.findVisible, deck.active === stays else { throw KajoError("Find outlived the pane it searched.") }
        // Find goes on in the one half when the other goes.
        let other = try openShell(try folder("leave/other"), workspace: stays.workspaceKey, split: true)
        try await started(other)
        other.probeType("sleep 2; exit\r")
        deck.activate(stays)
        deck.focus()
        deck.showFind()
        try await waitFor("Find to have the keyboard") { window.firstResponder is NSTextView }
        try await waitFor("the other half to close") { !deck.sessions.contains { $0 === other } }
        try await Task.sleep(for: .milliseconds(300))
        guard deck.active === stays, deck.findVisible, window.firstResponder is NSTextView else {
            throw KajoError("The other half of a split took the keyboard from Find when it closed.")
        }
        deck.dismissFind()
        let hidden = try openShell(try folder("leave/hidden"), workspace: stays.workspaceKey)
        try await started(hidden)
        hidden.probeType("sleep 3; exit\r")
        deck.activate(stays)
        deck.focus()
        try await waitFor("a tab out of sight to close") { !deck.sessions.contains { $0 === hidden } }
        guard deck.active === stays, window.firstResponder === stays.surface, deck.sessions.count == base + 1 else {
            throw KajoError("A tab that closed out of sight moved the focus.")
        }
        // Someone typing in the palette goes on typing there when the tab behind it closes.
        let covered = try openShell(try folder("leave/covered"), workspace: stays.workspaceKey)
        try await started(covered)
        try await waitFor("the covered tab to have the keyboard") { window.firstResponder === covered.surface }
        covered.probeType("sleep 3; exit\r")
        // Also with Find open below it, which has the keyboard no longer.
        deck.showFind()
        try await waitFor("Find to have the keyboard under the palette") { deck.findHasKeyboard }
        try press("k", code: 40)
        try await waitFor("the palette to have the keyboard") {
            model.paletteVisible && !deck.findHasKeyboard && window.firstResponder is NSTextView
        }
        try await waitFor("the tab behind the palette to close") { !deck.sessions.contains { $0 === covered } }
        try await waitFor("the next tab to be in the window") { stays.surface.window === window }
        try await Task.sleep(for: .milliseconds(300))
        guard deck.active === stays, model.paletteVisible, window.firstResponder is NSTextView else {
            throw KajoError("A tab that closed behind the palette took the keyboard from it.")
        }
        model.paletteVisible = false
        try await waitFor("the shell to have the keyboard after the palette") { window.firstResponder === stays.surface }
        try await leave(stays)
        guard deck.sessions.count == base else { throw KajoError("Shells you left are still open.") }
        print("PASS Kajo.app: leaving a shell closes its tab or split, and takes the keyboard from nothing else.")

        // A pane whose shell a signal ends stays ended, whichever news arrives last.
        let ending = try openShell(try folder("ending"), workspace: try folder("ending"))
        try await started(ending)
        ending.probeType("printf '\\033]2;live title\\007'\r")
        try await waitFor("a program title on the live pane") { ending.displayTitle == "live title" }
        guard let running = deck.view.panes.first(where: { $0.id == ending.paneID }), !running.finished else {
            throw KajoError("The deck did not report the new pane as running.")
        }
        ending.probeType("printf '\\033]0;bye\\007'; kill -9 $$\r")
        try await waitFor("the titled shell to end") { ending.finished }
        // A view sent before the deck heard of the exit still says running.
        ending.update(from: running)
        guard ending.finished else { throw KajoError("A view sent before the exit marked the ended pane as running.") }
        // The title and the exit reach the deck in either order; the pane
        // must not read as running again while both arrive.
        let settle = ContinuousClock.now.advanced(by: .milliseconds(800))
        while ContinuousClock.now < settle {
            guard ending.finished else { throw KajoError("An ended pane showed as running again.") }
            try await Task.sleep(for: .milliseconds(5))
        }
        guard deck.view.panes.first(where: { $0.id == ending.paneID })?.finished == true else {
            throw KajoError("The deck did not record the ended pane.")
        }
        print("PASS Kajo.app: a pane that sets a title and is killed stays, as ended.")

        // A saved layout leaves ended panes out; a tab whose first pane ended keeps its live split.
        let root = try folder("workspace")
        let owner = try openShell(try folder("workspace/owner"), workspace: root)
        try await started(owner)
        let split = try openShell(try folder("workspace/split"), workspace: root, split: true)
        try await started(split)
        let gone = try openShell(try folder("workspace/gone"), workspace: root)
        // A pane opened starts its shell at once, before the window has drawn it.
        guard gone.probeStarted else {
            throw KajoError("A new pane's shell did not start when the pane was opened.")
        }
        try await started(gone)
        try await end(gone)
        try await end(owner)
        let layout = deck.workspaceLayout(root)
        guard layout.count == 1, layout[0].directory == split.startingDirectory, layout[0].splitDirectory == nil else {
            throw KajoError("The saved layout kept an ended pane: \(layout.map { ($0.directory, $0.splitDirectory) }).")
        }
        let previous = Set(deck.sessions.map(\.paneID))
        _ = try deck.restoreWorkspace(NavigationEntry(root: root, name: nil, tabs: layout), worktree: nil, probe: true)
        let restored = deck.sessions.filter { !previous.contains($0.paneID) }
        guard restored.count == 1, restored[0].startingDirectory == split.startingDirectory, !restored[0].finished,
              deck.active === restored[0], deck.visiblePanes.count == 1 else {
            throw KajoError("Restoring brought back \(restored.map(\.startingDirectory)), not the live split alone.")
        }
        print("PASS Kajo.app: a saved layout leaves ended panes out and restores a live split as its tab's only pane.")

        // Return names each pane's place in a split; the picker lists live workspaces, most recent first.
        let left = try openShell(try folder("return/left"), workspace: try folder("return"))
        try await started(left)
        let right = try openShell(try folder("return/right"), workspace: left.workspaceKey, split: true)
        try await started(right)
        deck.setTabName("Review", for: left)
        guard deck.returnTitle(for: left) == "Review (first pane)",
              deck.returnTitle(for: right) == "Review (second pane)" else {
            throw KajoError("Return named the panes \(deck.returnTitle(for: left)) and \(deck.returnTitle(for: right)).")
        }
        deck.activate(restored[0])
        guard deck.liveWorkspaceRoots.prefix(2) == [root, left.workspaceKey] else {
            throw KajoError("The picker did not list the last workspace first: \(deck.liveWorkspaceRoots).")
        }
        deck.activate(left)
        guard deck.liveWorkspaceRoots.prefix(2) == [left.workspaceKey, root],
              !deck.liveWorkspaceRoots.contains(ending.workspaceKey) else {
            throw KajoError("The picker did not follow focus or listed an ended workspace: \(deck.liveWorkspaceRoots).")
        }
        print("PASS Kajo.app: Return names first and second panes, and the picker lists live workspaces by recent use.")

#if !KAJO_NATIVE
        // A tab out of sight keeps its renderer for a moment, then holds no window-sized
        // buffers. Its shell runs on, and shown again it draws with the same renderer.
        let behind = try openShell(try folder("behind"), workspace: try folder("behind"))
        try await started(behind)
        let fast = ProcessInfo.processInfo.environment["KAJO_RENDERER"] != "cpu" && MTLCreateSystemDefaultDevice() != nil
        try await waitFor("a new tab to draw") {
            behind.terminal.isUsingMetalRenderer == fast && behind.terminal.layer?.contents != nil
        }
        let usual = MountedTerminal.releaseDelay
        MountedTerminal.releaseDelay = 0.5
        defer { MountedTerminal.releaseDelay = usual }
        let front = try openShell(try folder("front"), workspace: try folder("front"))
        try await waitFor("the tab to be hidden") { behind.terminal.window == nil }
        // Look while it is still hidden: a renderer released and rebuilt looks the same later.
        try await Task.sleep(for: .milliseconds(150))
        guard behind.terminal.window == nil, behind.terminal.isUsingMetalRenderer == fast,
              behind.terminal.layer?.contents != nil else {
            throw KajoError("A tab gave back its renderer or bitmap as soon as it was hidden.")
        }
        deck.activate(behind)
        try await waitFor("the tab to be shown") { behind.terminal.window != nil }
        try await Task.sleep(for: .milliseconds(700))
        guard behind.terminal.isUsingMetalRenderer == fast, behind.terminal.layer?.contents != nil else {
            throw KajoError("A tab hidden only for a moment gave back its renderer or bitmap.")
        }
        deck.activate(front)
        try await waitFor("the hidden tab to give back its renderer and bitmap") {
            behind.terminal.window == nil && !behind.terminal.isUsingMetalRenderer && behind.terminal.layer?.contents == nil
        }
        behind.probeType("echo hidden$((40+2))\r")
        try await waitFor("output in the hidden tab") { output(behind).contains("hidden42") }
        deck.activate(behind)
        try await waitFor("the hidden tab's renderer to return") {
            behind.terminal.window != nil && behind.terminal.isUsingMetalRenderer == fast && behind.terminal.layer?.contents != nil
        }
        // Core Graphics draws on the main thread; SwiftTerm's Metal frames complete off it.
        // With a steady cursor and the return's own frames over, only new output draws one.
        behind.terminal.setCursorStyle(.steadyBlock)
        try await Task.sleep(for: .milliseconds(300))
        let drawn = OSAllocatedUnfairLock(initialState: false)
        TerminalView.onFramePresented = { if !(fast && Thread.isMainThread) { drawn.withLock { $0 = true } } }
        defer { TerminalView.onFramePresented = nil }
        behind.probeType("echo shown$((40+2))\r")
        try await waitFor("a frame of new output in the tab shown again") {
            output(behind).contains("shown42") && drawn.withLock { $0 }
        }
        print("PASS Kajo.app: a tab that stays hidden gives back its drawing buffers, keeps running, and draws again when shown.")
#else
        // An agent's pane runs in the same engine as every shell: its program draws,
        // reads a line and ends there.
        try deck.openAgent(context: AgentContext(worktree: root, branch: "probe"), tool: "claude",
                           command: ["sh", "-c", "echo agent$((40+2)); read -r line; echo got-$line; exit 3"])
        guard let agent = deck.active, agent.isAgent, let agentPane = agent.native else {
            throw KajoError("An agent pane did not open in the Ghostty engine.")
        }
        try await waitFor("an agent's output") { agentPane.content.contains("agent42") }
        agent.probeType("typed\r")
        try await waitFor("an agent to read a line and end") { agentPane.content.contains("got-typed") && agent.finished }
        deck.close(agent)
        print("PASS Kajo.app: an agent's pane runs in the Ghostty engine, takes input and ends with its program.")
#endif
        // The Dock starts Kajo without any of these; a choice of the person's own stays.
        let names = ["LC_ALL", "LC_CTYPE", "LANG"]
        let before = names.map { ProcessInfo.processInfo.environment[$0] }
        defer { for (name, value) in zip(names, before) { value.map { _ = setenv(name, $0, 1) } ?? { _ = unsetenv(name) }() } }
        for pane in [left, right] { deck.close(pane) } // the deck holds a limited number
        for chosen in [nil] + names {
            for name in names { unsetenv(name) }
            if let chosen { setenv(chosen, "C", 1) }
            let characters = chosen == nil ? "UTF-8" : "US-ASCII"
            let shell = try openShell(try folder("characters-\(chosen ?? "none")"), workspace: "characters")
            try await started(shell)
            shell.probeType("echo \"<$(locale charmap)>\"\r")
            try await waitFor("a shell that counts in \(characters) with \(chosen ?? "nothing") set") {
                output(shell).contains("<\(characters)>")
            }
            deck.close(shell)
        }
        print("PASS Kajo.app: a shell counts in UTF-8 when nothing says which characters, and keeps the person's choice.")
        // A small font in a large window: the shell gets every row and column the pane shows.
        // The command keeps running, because zsh clears the rows below a new prompt.
        try deck.openShell(worktree: try folder("large"), probe: true)
        guard let large = deck.active else { throw KajoError("The shell for the large grid did not open.") }
        try await started(large)
        window.setContentSize(NSSize(width: 1700, height: 1000))
        for _ in 0..<30 { model.run("builtin.decrease-text-size") }
        // Kajo resizes the pane in steps, and the shell is asked only once.
        var size = ""
        var since = ContinuousClock.now
        try await waitFor("a pane of more than 60 rows that keeps its size") {
            let shown = "\(large.probeRows) \(large.probeColumns)"
            if shown != size {
                size = shown
                since = ContinuousClock.now
            }
            return large.probeRows > 60 && since.duration(to: ContinuousClock.now) > Duration.milliseconds(400)
        }
        large.probeType("clear; printf '\\033[999;999H\\033[3D'; echo -n EDGE; printf '\\033[2;1Hsize '; stty size; sleep 9\r")
        let columns = large.probeColumns
        guard columns > 160 else { throw KajoError("A large window shows only \(columns) columns.") }
        // The size is on the second row and the marker ends in the last cell of the last one.
        try await waitFor("\(large.probeRows) rows and \(columns) columns, and text in the last cell") {
            let rows = output(large).split(separator: "\n", omittingEmptySubsequences: false)
            guard let size = rows.lastIndex(where: { $0.hasPrefix("size \(large.probeRows) \(columns)") }),
                  let edge = rows.lastIndex(where: { $0.hasSuffix("EDGE") }) else { return false }
            return edge - size == large.probeRows - 2 && rows[edge].count == columns
        }
        print("PASS Kajo.app: a large window gives its shell all \(columns) × \(large.probeRows) cells, down to the last one.")
    }
}
