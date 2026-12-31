import AppKit
import os
import SwiftTerm

/// `kajo --terminal-probe`, `--typing-probe` and `--launch-probe`: real shells, splits,
/// tabs, find, zoom, the palette and the Toimija agent-session jump, driven through the
/// menu bar and the keyboard.
extension KajoApp {
    /// `--launch-probe`: times, from the kernel starting this process, the shell starting,
    /// the first terminal frame, the shell's first output, and
    /// the first frame completed after that output (the output frame). A frame already being
    /// drawn when the output came can complete after it without showing it, so the output
    /// can appear up to one frame later than the output frame. The launch takes the usual
    /// path in a new temporary data folder of its own, whatever KAJO_DATA_DIR says. The shell
    /// is the probes' `zsh -dfi`, so no startup file adds to it, or with
    /// KAJO_PROBE_OWN_SHELL=1 your own login shell, whose first output may come before its
    /// prompt. It fails if the launch did not bind the publication socket, or if the
    /// shell was not requested and created before AppKit finished launching.
    @MainActor
    func runLaunchProbe(began: Date, appKitFinished: Date) {
        let finished = Date()
        NSApplication.shared.activate(ignoringOtherApps: true)
        guard let session = model.terminals.active, let started = Self.processStart(),
              let main = Self.mainStarted else {
            fputs("FAIL: The launch probe has no shell or no start time.\n", stderr)
            finishLaunchProbe(1)
            return
        }
#if KAJO_NATIVE
        guard let pane = session.native, !session.hosted else {
            fputs("FAIL: Expected a direct Ghostty pane for the launch probe.\n", stderr)
            finishLaunchProbe(1)
            return
        }
        let renderer = "Ghostty"
        func outputFrame() -> Date? { pane.launchOutputFrame }
#else
        let renderer = "SwiftTerm"
        let frames = OSAllocatedUnfairLock(initialState: [Date]())
        TerminalView.onFramePresented = {
            let now = Date()
            frames.withLock { if $0.count < 256 { $0.append(now) } }
        }
        func outputFrame() -> Date? {
            guard let output = session.firstOutputAt else { return nil }
            return frames.withLock { $0.first { $0 > output } }
        }
#endif
        Task { @MainActor in
            let deadline = ContinuousClock.now.advanced(by: .seconds(4))
            while outputFrame() == nil && ContinuousClock.now < deadline {
                try? await Task.sleep(for: .milliseconds(10))
            }
#if KAJO_NATIVE
            let firstFrame = pane.launchFirstFrame
#else
            TerminalView.onFramePresented = nil
            let firstFrame = frames.withLock { $0.first }
#endif
            var status: Int32 = 1
            // The usual launch binds the publication socket before the shell starts.
            var socket = stat()
            let socketPath = (ProcessInfo.processInfo.environment["KAJO_DATA_DIR"] ?? "") + "/socket"
            let child = session.shellPID > 0 ? Self.processStart(session.shellPID) : nil
            if stat(socketPath, &socket) != 0 || socket.st_mode & S_IFMT != S_IFSOCK {
                fputs("FAIL: The launch did not bind the publication socket.\n", stderr)
            } else if let requested = session.processStartedAt, requested >= appKitFinished {
                fputs("FAIL: The first shell was requested after AppKit finished launching.\n", stderr)
            } else if let child, child >= appKitFinished {
                fputs("FAIL: The first shell started after AppKit finished launching.\n", stderr)
            } else if session.processStartedAt != nil, let firstFrame, let shell = child, let output = session.firstOutputAt,
                      let shown = outputFrame() {
                func ms(_ date: Date) -> Double { date.timeIntervalSince(started) * 1000 }
                print(String(format: "Launch: main %.1f ms, launch handling %.1f to %.1f ms, shell started %.1f ms, "
                             + "first frame %.1f ms, shell output %.1f ms, renderer \(renderer), output frame %.1f ms",
                             ms(main), ms(began), ms(finished), ms(shell), ms(firstFrame), ms(output), ms(shown)))
                status = 0
            } else {
                let missing = session.processStartedAt == nil ? "The shell did not start"
                    : firstFrame == nil ? "No terminal frame was drawn"
                    : session.firstOutputAt == nil ? "The shell printed nothing"
                    : outputFrame() == nil ? "No frame was drawn after the shell's output"
                    : "The shell has no live PID or kernel start time"
                let screen = session.surface.window?.occlusionState.contains(.visible) == true ? "" : " The window is off screen."
                fputs("FAIL: \(missing) within 4 seconds of launch.\(screen)\n", stderr)
            }
            finishLaunchProbe(status)
        }
    }

    @MainActor
    private func finishLaunchProbe(_ status: Int32) {
        model.terminals.stopAll()
        let users = Self.launchProbeUsers
#if KAJO_NATIVE
        users.enter()
        PaneWorker.exits.notify(queue: .main) { users.leave() }
#endif
        users.notify(queue: .main) {
            if let data = Self.launchProbeData {
                do { try FileManager.default.removeItem(at: data) }
                catch {
                    fputs("FAIL: Could not remove launch profile: \(error)\n", stderr)
                    exit(1)
                }
            }
            exit(status)
        }
    }

    /// Gives the launch probe a new temporary data folder before settings load. It never
    /// takes KAJO_DATA_DIR's: a running Kajo there would answer for the socket it checks.
    @MainActor
    static func useLaunchProbeData() {
        // A short name: the socket inside must fit macOS's 104-byte socket path.
        var template = Array((NSTemporaryDirectory() + "kajo-launch.XXXXXX").utf8CString)
        let made = template.withUnsafeMutableBufferPointer { mkdtemp($0.baseAddress!) != nil }
        let path = template.withUnsafeBufferPointer { String(cString: $0.baseAddress!) }
        guard made, setenv("KAJO_DATA_DIR", path, 1) == 0 else {
            if made { try? FileManager.default.removeItem(atPath: path) }
            fputs("FAIL: The launch probe could not make or use its data folder.\n", stderr)
            exit(1)
        }
        launchProbeData = URL(fileURLWithPath: path, isDirectory: true)
    }

    /// When the kernel started this process, from `sysctl`.
    nonisolated static func processStart(_ pid: pid_t = getpid()) -> Date? {
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var name: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, pid]
        guard sysctl(&name, u_int(name.count), &info, &size, nil, 0) == 0,
              size == MemoryLayout<kinfo_proc>.stride, info.kp_proc.p_pid == pid else { return nil }
        let start = info.kp_proc.p_un.__p_starttime
        return Date(timeIntervalSince1970: TimeInterval(start.tv_sec) + TimeInterval(start.tv_usec) / 1_000_000)
    }

    @MainActor
    func runTypingProbe() {
        NSApplication.shared.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
        Task { @MainActor in
            guard let session = model.terminals.active else { exit(1) }
            // A frame is drawn only for a window on screen: give it the same time to appear.
            let deadline = ContinuousClock.now.advanced(by: .seconds(4))
            while !(session.hasOutput && session.terminal.isOnScreen) && ContinuousClock.now < deadline {
                try? await Task.sleep(for: .milliseconds(20))
            }
            var status: Int32 = 0
            do {
                guard session.hasOutput else { throw KajoError("The probe shell did not start.") }
                let times = try await session.terminal.measureEcho()
                print(String(format: "PTY input to rendered echo (%@): %d samples, median %.2f ms, max %.2f ms",
                             session.terminal.isUsingMetalRenderer ? "Metal" : "Core Graphics", times.count,
                             times[times.count / 2], times.last ?? 0))
            } catch { fputs("FAIL: \(error.localizedDescription)\n", stderr); status = 1 }
            model.terminals.stopAll()
            exit(status)
        }
    }

    @MainActor
    func runProbe(_ window: NSWindow) {
        Task { @MainActor in
            guard let session = model.terminals.active else { exit(1) }
            let view = session.terminal
            @MainActor func pressCommand(_ key: String, code: UInt16,
                                         modifiers: NSEvent.ModifierFlags = .command) -> Bool {
                guard let command = NSEvent.keyEvent(with: .keyDown, location: .zero,
                                                modifierFlags: modifiers, timestamp: 0,
                                                windowNumber: window.windowNumber, context: nil,
                                                characters: key, charactersIgnoringModifiers: key,
                                                isARepeat: false, keyCode: code) else { return false }
                return NSApp.mainMenu?.performKeyEquivalent(with: command) == true
            }
            guard pressCommand("k", code: 40), model.paletteVisible else {
                fputs("FAIL: ⌘K did not reach the command palette.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let commands = KajoView(model: model, deck: model.terminals).commands
            func ranked(_ query: String) -> [KajoCommand] { (try? KajoCommand.ranked(query, in: commands)) ?? [] }
            guard ranked("return").first?.title == "Return",
                  ranked("directory shell").first?.title == "Open Directory Shell",
                  ranked("odsh").contains(where: { $0.title == "Open Directory Shell" }),
                  !ranked("").isEmpty, ranked("no matching operation here").isEmpty else {
                fputs("FAIL: Palette search did not prefer command titles over help text.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            model.paletteVisible = false
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            @MainActor
            func waitFor(_ predicate: () -> Bool) async -> Bool {
                while ContinuousClock.now < deadline {
                    if predicate() { return true }
                    try? await Task.sleep(for: .milliseconds(25))
                }
                return false
            }
            func buffer() -> String { String(decoding: view.getBufferAsData(), as: UTF8.self) }
            try? await Task.sleep(for: .milliseconds(400))
            view.send(txt: "[[ -t 0 && -t 1 && $PWD == /private/tmp ]] && print -r -- KAJO_${ZSH_NAME}_PTY_OK\r")
            guard await waitFor({ session.hasOutput && buffer().contains("KAJO_zsh_PTY_OK") }) else {
                fputs("FAIL: Kajo did not report and render interactive zsh output.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: #"/bin/bash --noprofile --norc -ic '[[ -t 0 && -t 1 ]] && printf "KAJO_%s_PTY_OK\n" bash'"# + "\r")
            guard await waitFor({ buffer().contains("KAJO_bash_PTY_OK") }) else {
                fputs("FAIL: Interactive bash did not write through the terminal.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: both zsh and bash ran interactively on the live PTY.")
            // A program may set the pointer over its terminal (OSC 22), as in Ghostty, and put
            // it back, but not hide it. SwiftTerm records the shape as it reads the sequence;
            // the pointer on screen follows on its event queue. These checks read the record.
            view.send(txt: #"printf '\033]22;pointer\033\\%s_%s\n' KAJO OSC22_SET"# + "\r")
            guard await waitFor({ buffer().contains("KAJO_OSC22_SET") && view.currentMousePointerShape == .pointer }) else {
                fputs("FAIL: A program could not set the pointer (OSC 22).\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: #"printf '\033]22;\033\\%s_%s\n' KAJO OSC22_RESET"# + "\r")
            guard await waitFor({ buffer().contains("KAJO_OSC22_RESET") && view.currentMousePointerShape == nil }) else {
                fputs("FAIL: A program could not put the pointer back (OSC 22).\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: #"printf '\033]22;none\033\\%s_%s\n' KAJO OSC22_HIDE"# + "\r")
            guard await waitFor({ buffer().contains("KAJO_OSC22_HIDE") }), view.currentMousePointerShape == nil else {
                fputs("FAIL: A program could hide the pointer (OSC 22).\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: a program can set the pointer and put it back, but not hide it (OSC 22).")
            guard view.layer?.backgroundColor == InstrumentStyle.field.cgColor else {
                fputs("FAIL: Kajo did not apply the terminal background.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let frame = view.convert(view.bounds, to: nil)
            let topInset = window.frame.height - frame.maxY
            guard (39...41).contains(topInset),
                  window.standardWindowButton(.closeButton)?.isHidden == false else {
                fputs("FAIL: Terminal does not sit below the native controls (top inset: \(topInset)).\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "print -n -- $'\\e]2;Kajo live title\\a'\r")
            guard await waitFor({ session.displayTitle == "Kajo live title" }) else {
                fputs("FAIL: The shell's title did not reach the tab.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let normalGrid = view.terminalStateSnapshot().dimensions
            let normalFont = view.font.pointSize
            guard pressCommand("=", code: 24), await waitFor({
                let grid = view.terminalStateSnapshot().dimensions
                return view.font.pointSize == normalFont + 1 && grid.rows < normalGrid.rows && grid.cols <= normalGrid.cols
            }) else {
                fputs("FAIL: Terminal zoom did not enlarge the font and reduce the grid.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let zoomedGrid = view.terminalStateSnapshot().dimensions
            view.send(txt: "print -r -- ZOOM_$(stty size)_OK\r")
            guard await waitFor({ buffer().contains("ZOOM_\(zoomedGrid.rows) \(zoomedGrid.cols)_OK") }),
                  pressCommand("0", code: 29), await waitFor({
                      let grid = view.terminalStateSnapshot().dimensions
                      return view.font.pointSize == normalFont && grid.rows == normalGrid.rows && grid.cols == normalGrid.cols
                  }) else {
                fputs("FAIL: The PTY did not follow zoom or reset did not restore the original grid.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "print -r -- RESET_$(stty size)_OK\r")
            guard await waitFor({ buffer().contains("RESET_\(normalGrid.rows) \(normalGrid.cols)_OK") }) else {
                fputs("FAIL: The PTY did not restore the original grid after zoom reset.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let pid = view.process.shellPid
            var settings = TerminalPreferences.defaults
            // The first line that is kept, out of more than there is room for.
            view.send(txt: "seq -f 'kept-%.0f' 12000\r")
            let oldest = { () -> Int in
                guard let first = buffer().firstRange(of: "kept-") else { return 0 }
                return Int(buffer()[first.upperBound...].prefix { $0.isNumber }) ?? 0
            }
            let expected = 12000 - Int(settings.scrollbackLines)
            // A row more or less than the screen: the shell's prompt can take more than one.
            guard await waitFor({ buffer().contains("kept-12000") && abs(oldest() - expected) <= normalGrid.rows }) else {
                fputs("FAIL: A new terminal keeps lines from \(oldest()) on, not from \(expected).\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            settings.fontSize = 22
            settings.theme = .light
            settings.cursor = .bar
            let barStyle: CursorStyle = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion ? .steadyBar : .blinkBar
            settings.lineSpacing = 1.2
            settings.colors = TerminalColors(foreground: nil, background: "#E8DCC7", selection: nil, ansi: nil)
            settings.scrollbackLines = 200
            model.terminals.applyPreferences(settings)
            guard await waitFor({
                view.font.pointSize == 22 && view.nativeBackgroundColor == settings.background
                    && view.lineSpacing == 1.2 && view.terminalStateSnapshot().cursorStyle == barStyle
                    && view.process.shellPid == pid && view.terminalStateSnapshot().dimensions.rows < normalGrid.rows
            }), pressCommand("=", code: 24), pressCommand("0", code: 29), view.font.pointSize == 22 else {
                fputs("FAIL: Applying appearance did not update the live terminal or set its zoom baseline.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            model.terminals.applyPreferences(.defaults)
            guard await waitFor({
                view.font.pointSize == normalFont && view.nativeBackgroundColor == InstrumentStyle.field
                    && view.lineSpacing == 1
                    && view.terminalStateSnapshot().dimensions.rows == normalGrid.rows
            }) else {
                fputs("FAIL: Reapplying default appearance did not restore the live terminal.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: custom color, cursor and line spacing update the existing PTY and its zoom baseline.")
            let before = view.terminalStateSnapshot().dimensions.cols
            let size = window.contentView?.bounds.size ?? .zero
            window.setContentSize(NSSize(width: size.width + 180, height: size.height))
            guard await waitFor({ view.terminalStateSnapshot().dimensions.cols > before }) else {
                fputs("FAIL: Kajo did not resize the terminal grid.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let grid = view.terminalStateSnapshot().dimensions
            view.send(txt: "print -r -- GRID_$(stty size)_OK\r")
            guard await waitFor({ buffer().contains("GRID_\(grid.rows) \(grid.cols)_OK") }) else {
                fputs("FAIL: app grid resized but the shell did not see it.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "print -r -- '[''a+b'']'; repeat 90 print -r -- filler; print -r -- KAJO_SEARCH_$((1+2))\r")
            let deck = model.terminals
            guard await waitFor({ buffer().contains("KAJO_SEARCH_3") }),
                  pressCommand("f", code: 3), deck.findVisible,
                  await waitFor({ window.firstResponder is NSTextView }) else {
                fputs("FAIL: Terminal Find did not open with keyboard focus.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            deck.findQuery = "[A+B]"
            guard pressCommand("g", code: 5), view.getSelection() == "[a+b]" else {
                fputs("FAIL: Terminal Find did not select the literal scrollback match.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "cd /private/var/tmp\r")
            guard await waitFor({ session.childDirectory == "/private/var/tmp" }) else {
                fputs("FAIL: Could not change the original shell’s local directory.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            guard pressCommand("t", code: 17), let second = model.terminals.active, second !== session,
                  !deck.findVisible, deck.findQuery.isEmpty,
                  await waitFor({ second.hasOutput && window.firstResponder === second.terminal }),
                  pressCommand("1", code: 18), await waitFor({ window.firstResponder === view }),
                  model.terminals.active === session,
                  pressCommand("9", code: 25), await waitFor({ window.firstResponder === second.terminal }),
                  model.terminals.active === second else {
                fputs("FAIL: tab shortcuts did not open, select, and focus the expected shells.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            guard second.childDirectory == "/private/var/tmp", second.workspaceKey == session.workspaceKey else {
                fputs("FAIL: New tab did not inherit the focused shell’s local directory and Return workspace.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            second.terminal.send(txt: "exit\r")
            guard await waitFor({ second.finished }), pressCommand("w", code: 13),
                  model.terminals.sessions.count == 1, model.terminals.active === session,
                  await waitFor({ window.firstResponder === view }) else {
                fputs("FAIL: ⌘W did not close the ended tab and refocus the original terminal.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            guard pressCommand("d", code: 2), let peer = deck.active, peer !== session,
                  await waitFor({
                      deck.tabs.count == 1 && deck.visiblePanes.count == 2 && peer.hasOutput
                          && window.firstResponder === peer.terminal && view.window === window
                  }) else {
                fputs("FAIL: Split Terminal did not open a second live pane in the same tab.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let originalPID = view.process.shellPid
            let peerColumns = peer.terminal.terminalStateSnapshot().dimensions.cols
            guard peer.childDirectory == "/private/var/tmp", peer.workspaceKey == session.workspaceKey else {
                fputs("FAIL: Split did not inherit the focused shell’s local directory and Return workspace.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: new tabs and splits inherit the focused shell's local directory and Return workspace.")
            guard originalPID > 0, peer.terminal.process.shellPid > 0,
                  peer.terminal.process.shellPid != originalPID else {
                fputs("FAIL: The panes did not have distinct PTYs.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let widened = pressCommand("=", code: 24, modifiers: [.command, .option])
            guard widened, await waitFor({ peer.terminal.terminalStateSnapshot().dimensions.cols > peerColumns }) else {
                let columns = peer.terminal.terminalStateSnapshot().dimensions.cols
                fputs("FAIL: Widen Pane did not resize the PTY (menu: \(widened), columns: \(peerColumns) → \(columns)).\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let wasPeer = deck.active === peer
            let switched = pressCommand("o", code: 31, modifiers: [.command, .option])
            guard switched,
                  await waitFor({ window.firstResponder === view && deck.active === session }) else {
                fputs("FAIL: Focus Other Pane did not select the original terminal (menu: \(switched), started in peer: \(wasPeer)).\n", stderr)
                deck.stopAll()
                exit(1)
            }
            @MainActor func control<T: NSView>(in view: NSView, matching: (T) -> Bool) -> T? {
                if let match = view as? T, matching(match) { return match }
                for child in view.subviews {
                    if let match = control(in: child, matching: matching) { return match }
                }
                return nil
            }
            @MainActor func closeThroughSheet(_ buttonTitle: String) async -> Bool {
                guard pressCommand("w", code: 13), await waitFor({ window.attachedSheet != nil }),
                      let content = window.attachedSheet?.contentView,
                      let button = control(in: content, matching: { (button: NSButton) in button.title == buttonTitle }) else {
                    fputs("FAIL: Close Pane did not show a confirmation with \(buttonTitle).\n", stderr)
                    return false
                }
                button.performClick(nil)
                return await waitFor({ window.attachedSheet == nil && window.firstResponder === deck.active?.terminal })
            }
            deck.focusOtherPane()
            guard deck.active === peer, !peer.finished, await closeThroughSheet("Cancel"),
                  deck.active === peer, deck.visiblePanes.count == 2, !peer.finished,
                  await closeThroughSheet("Close Terminal"),
                  deck.tabs.count == 1, deck.active === session, deck.visiblePanes.count == 1,
                  view.process.shellPid == originalPID else {
                fputs("FAIL: Closing the split did not preserve and refocus the original PTY.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            view.send(txt: "printf 'KAJO_%s\\n' SURVIVING_PANE_OK\r")
            guard await waitFor({ buffer().contains("KAJO_SURVIVING_PANE_OK") }) else {
                fputs("FAIL: The original shell no longer responds after closing its split.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: cancelling Close Pane keeps both panes; confirming preserves the original PTY.")
            @MainActor func renameThroughSheet(_ name: String) async -> Bool {
                model.run("builtin.rename-tab")
                guard await waitFor({ window.attachedSheet != nil }),
                      let content = window.attachedSheet?.contentView,
                      let field = control(in: content, matching: { (field: NSTextField) in field.isEditable }),
                      let save = control(in: content, matching: { (button: NSButton) in button.title == "Save" }) else {
                    return false
                }
                field.stringValue = name
                // End text editing before clicking so the field editor cannot restore its old value.
                field.currentEditor()?.string = name
                save.performClick(nil)
                return await waitFor({ window.attachedSheet == nil && window.firstResponder === deck.active?.terminal })
            }
            guard await renameThroughSheet("Release notes"),
                  deck.customTabName(for: session) == "Release notes" else {
                fputs("FAIL: Rename Tab did not save the custom tab name.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            try? deck.openShell(probe: true)
            guard let last = deck.active, last !== session,
                  deck.customTabName(for: last) == nil,
                  await waitFor({ last.hasOutput }), pressCommand("1", code: 18),
                  pressCommand("d", code: 2), let surviving = deck.active, surviving !== session,
                  deck.customTabName(for: surviving) == "Release notes",
                  await waitFor({ surviving.hasOutput }) else {
                fputs("FAIL: Could not prepare the first-pane close probe.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let survivingPID = surviving.terminal.process.shellPid
            deck.focusOtherPane()
            view.send(txt: "exit\r")
            guard await waitFor({ session.finished }), pressCommand("w", code: 13),
                  await waitFor({ window.firstResponder === surviving.terminal }),
                  deck.tabs.first === surviving, deck.tabs.last === last,
                  deck.customTabName(for: surviving) == "Release notes",
                  survivingPID > 0, surviving.terminal.process.shellPid == survivingPID else {
                fputs("FAIL: Closing the first pane did not preserve the sibling's tab order and live PTY.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: closing the first pane keeps its sibling in the original tab position.")
            surviving.terminal.send(txt: "printf '\\033]2;Shell task running\\007'\r")
            guard await waitFor({ surviving.displayTitle == "Shell task running" }),
                  deck.customTabName(for: surviving) == "Release notes",
                  await renameThroughSheet(""),
                  deck.customTabName(for: surviving) == nil else {
                fputs("FAIL: The custom name did not override and restore the current shell title.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: tab naming survives split and owner-pane close; clearing restores the shell title.")
            do {
                try deck.openShell(directory: "/private/var/tmp", probe: true)
                guard let folder = deck.active, folder.worktree == nil, folder.workspaceKey != session.workspaceKey,
                      await waitFor({ folder.hasOutput && folder.childDirectory == "/private/var/tmp" }) else {
                    throw KajoError("Opening a plain folder did not create a shell with its own Return workspace.")
                }
                print("PASS Kajo.app: Command Palette ranks titles first; a plain local folder opens its own workspace.")
            } catch {
                fputs("FAIL: \(error.localizedDescription)\n", stderr)
                deck.stopAll()
                exit(1)
            }
            if let root = ProcessInfo.processInfo.environment["KAJO_SESSION_PROBE_ROOT"] {
                do { try await verifyAgentSessionJump(root, window: window) }
                catch {
                    fputs("FAIL: \(error.localizedDescription)\n", stderr)
                    model.terminals.stopAll()
                    exit(1)
                }
            }
            print("PASS Kajo.app: literal scrollback find with keyboard focus and tab isolation; title, zoom, native controls and tab shortcuts; zsh PTY resized from \(before) to \(grid.cols) columns.")
            model.terminals.stopAll()
            exit(0)
        }
    }

    private func verifyAgentSessionJump(_ root: String, window: NSWindow) async throws {
        let deck = model.terminals
        let context = try AgentContext.load(root)
        guard let executable = TerminalEnvironment.executable("toimija") else {
            throw KajoError("The agent session probe needs Toimija on PATH.")
        }
        func launch(_ intent: String) throws -> TerminalSession {
            try deck.openAgent(context: context, tool: "codex",
                               command: ["toimija", "run", "--intent=\(intent)", "--", "/bin/sleep", "15"])
            guard let tab = deck.active else { throw KajoError("The agent probe tab did not open.") }
            return tab
        }
        let first = try launch("Probe first tab")
        let deadline = ContinuousClock.now.advanced(by: .seconds(8))
        while first.terminal.process.shellPid == 0 && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        guard first.terminal.process.shellPid > 0 else { throw KajoError("First wrapper did not start.") }
        let second = try launch("Probe second tab")
        while ContinuousClock.now < deadline {
            let report = try Inspector.workSessions(executable, worktrees: [context.worktree, context.worktree])
            if let a = report.sessions.first(where: { $0.intent == "Probe first tab" }),
               let b = report.sessions.first(where: { $0.intent == "Probe second tab" }) {
                guard !report.partial, a.id != b.id, deck.tab(for: a) === first, deck.tab(for: b) === second,
                      deck.jump(to: a) else {
                    throw KajoError("The real Toimija report did not map both wrappers to the right tabs.")
                }
                while window.firstResponder !== first.terminal && ContinuousClock.now < deadline {
                    try await Task.sleep(for: .milliseconds(25))
                }
                guard window.firstResponder === first.terminal else { throw KajoError("The jump did not focus the first agent tab.") }
                print("PASS Kajo.app: two real Toimija wrappers in one worktree resolve to separate tabs; jump focuses the intended terminal.")
                return
            }
            try await Task.sleep(for: .milliseconds(60))
        }
        throw KajoError("Toimija did not report both probe sessions.")
    }
}
