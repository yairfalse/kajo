import AppKit

/// `kajo --shortcut-probe`: the menu bar and the window's key monitor follow
/// the core's registry. A rebound built-in moves its menu key and frees the
/// old one, a second default key stays as one hidden alias, and a key bound
/// to a plugin command runs it. Through the real dialogs, a command can be
/// described, given another command's key after a warning, and reset; Inspect
/// Commit takes the selected ID to its own worktree only. Never activates Kajo.
extension KajoApp {
    @MainActor
    func runShortcutProbe(_ window: NSWindow) {
        window.orderFrontRegardless()
        Task { @MainActor in
            var result: Int32 = 0
            let store = URL(fileURLWithPath: "/private/tmp", isDirectory: true)
                .appendingPathComponent("kajo-shortcut-probe-\(UUID().uuidString)")
            do {
                try FileManager.default.createDirectory(at: store, withIntermediateDirectories: true,
                                                        attributes: [.posixPermissions: 0o700])
                guard setenv("KAJO_DATA_DIR", store.path, 1) == 0 else {
                    throw KajoError("Could not isolate the shortcut probe data directory.")
                }
                try await verifyShortcuts(window)
                try await verifyCommandDialogs(window, in: store)
            } catch {
                fputs("FAIL Kajo shortcut probe: \(error.localizedDescription)\n", stderr)
                result = 1
            }
            model.terminals.stopAll()
            try? FileManager.default.removeItem(at: store)
            exitDesktopProbe(result)
        }
    }

    @MainActor
    private func verifyShortcuts(_ window: NSWindow) async throws {
        func waitFor(_ description: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            while !condition() {
                guard ContinuousClock.now < deadline else { throw KajoError("Timed out waiting for \(description).") }
                try await Task.sleep(for: .milliseconds(5))
            }
        }
        func items(_ id: String) -> [CommandMenuItem] {
            CommandMenuItem.all(in: NSApp.mainMenu).filter { $0.commandID == id }
        }
        // The key code matters: AppKit reads a chord's unmodified character from it.
        func key(_ characters: String, code: UInt16, _ modifiers: NSEvent.ModifierFlags) throws -> NSEvent {
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil,
                                               characters: characters, charactersIgnoringModifiers: characters,
                                               isARepeat: false, keyCode: code) else {
                throw KajoError("Could not create a key event.")
            }
            return event
        }

        // Defaults: titles and keys come from the registry, extra keys become one hidden alias.
        model.reloadCommands()
        model.reloadCommands()
        guard let newShell = items("builtin.new-shell").first, newShell.title == "New Shell",
              newShell.keyEquivalent == "t", newShell.keyEquivalentModifierMask == .command else {
            throw KajoError("New Shell did not take its title and ⌘T from the registry.")
        }
        guard let palette = NSMenuItem.everyItem(in: NSApp.mainMenu).first(where: { $0.identifier == .commandPalette }),
              palette.keyEquivalent == "k", palette.keyEquivalentModifierMask == .command else {
            throw KajoError("Commands did not take ⌘K from the registry.")
        }
        guard items("builtin.new-shell").map(\.keyEquivalentModifierMask) == [.command, [.command, .shift]] else {
            throw KajoError("New Shell lost ⇧⌘T as its hidden second key.")
        }
        let increase = items("builtin.increase-text-size")
        guard increase.map(\.keyEquivalent) == ["+", "="], increase.map(\.isHidden) == [false, true] else {
            throw KajoError("Increase Text Size did not keep exactly one hidden alias: \(increase.map(\.keyEquivalent)).")
        }
        guard items("builtin.terminal-settings").first?.title == "Terminal Settings…" else {
            throw KajoError("A command that opens a dialog lost its ellipsis.")
        }

        // A corrupt shortcuts file: every default keeps working, the status line
        // names the file, and saving refuses rather than overwrite it.
        guard let directory = ProcessInfo.processInfo.environment["KAJO_DATA_DIR"] else {
            throw KajoError("The shortcut probe has no data directory.")
        }
        let file = URL(fileURLWithPath: directory).appendingPathComponent("shortcuts.json")
        let corrupt = Data(#"{"builtin.new-shell": "#.utf8)
        try corrupt.write(to: file)
        model.status = ""
        model.loadPlugins()
        try await waitFor("the corrupt shortcuts file to be reported") { model.status.hasPrefix("Shortcuts: ") }
        guard newShell.keyEquivalent == "t", newShell.keyEquivalentModifierMask == .command else {
            throw KajoError("New Shell lost ⌘T because the shortcuts file is corrupt.")
        }
        model.status = ""
        model.commitShortcut(id: "builtin.new-shell", title: "New Shell", .set("⇧⌘Y")) { _ in true }
        guard model.status.hasPrefix("Shortcuts: "), try Data(contentsOf: file) == corrupt,
              newShell.keyEquivalent == "t" else {
            throw KajoError("Set Shortcut saved over an unreadable shortcuts file (status: \(model.status)).")
        }
        try FileManager.default.removeItem(at: file)

        // Rebind New Shell and give a plugin command a key; the menu and the monitor follow.
        try Plugins.add(id: "probe-echo", name: "Probe Echo", executable: "/bin/echo", arguments: ["shortcut ran"],
                        context: .none, confirm: false)
        try Plugins.save(["builtin.new-shell": "primary+shift+y", "probe-echo.run": "primary+j"])
        model.loadPlugins()
        let pluginKey = CommandRegistry.Key(key_equivalent: "j", command: true, shift: false, option: false, control: false)
        try await waitFor("the plugin and its key to load") {
            model.monitoredKeys[pluginKey] == "probe-echo.run" && model.pluginActions["probe-echo.run"] != nil
        }
        guard newShell.keyEquivalent == "y", newShell.keyEquivalentModifierMask == [.command, .shift] else {
            throw KajoError("New Shell's menu item did not move to ⇧⌘Y.")
        }
        guard NSApp.mainMenu?.performKeyEquivalent(with: try key("t", code: 17, .command)) == false else {
            throw KajoError("⌘T still ran a menu command after New Shell moved.")
        }
        guard model.monitoredKeys.values.allSatisfy({ !$0.hasPrefix("builtin.new-shell") }) else {
            throw KajoError("A command with a menu item was also left to the key monitor.")
        }
        // The same key on a Hebrew keyboard, whichever one this Mac uses now.
        guard CommandRegistry.Key(HebrewKey()) == pluginKey, RecordedChord.label(HebrewKey()) == "⌘J" else {
            throw KajoError("A Hebrew keyboard's ⌘J is not ⌘J: \(String(describing: CommandRegistry.Key(HebrewKey()))).")
        }
        let tabs = model.terminals.tabs.count
        NSApp.postEvent(try key("j", code: 38, .command), atStart: false)
        do {
            try await waitFor("⌘J to run the plugin command") {
                model.pluginVisible && model.pluginPages.first?.provider.id == "probe-echo"
            }
        } catch {
            // Say which step stopped: the key monitor's conditions, then the plugin run.
            throw KajoError("""
                \(error.localizedDescription) Plugin pane open: \(model.pluginVisible), pages: \
                \(model.pluginPages.map(\.provider.id)), running: \(model.pluginTicket != nil), \
                plugin error: \(model.pluginError ?? "none"), status: "\(model.status)", key bound: \
                \(model.monitoredKeys[pluginKey] ?? "nothing"), palette open: \(model.paletteVisible), \
                recording a shortcut: \(model.recordingShortcut), sheet: \(window.attachedSheet != nil), \
                modal: \(NSApp.modalWindow != nil), active: \(NSApp.isActive), key window: \(window.isKeyWindow).
                """)
        }
        guard model.terminals.tabs.count == tabs else { throw KajoError("⌘J also opened a shell.") }
        model.backToTerminal()

        // Ctrl-C, bound to nothing, reaches the program: with a Latin letter and with a Hebrew one.
        guard let pane = model.terminals.active else { throw KajoError("No shell to press Ctrl-C in.") }
        for (letter, mark) in [("c", "LATIN"), ("ב", "HEBREW")] {
            // One process says it is ready and then waits, so the key cannot fall in between.
            pane.probeType("sh -c 'echo WAIT$((1+1))\(mark); exec sleep 30'\r")
            try await waitFor("a program to interrupt") { pane.probeOutput.contains("WAIT2\(mark)") }
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .control,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil, characters: "\u{3}",
                                               charactersIgnoringModifiers: letter, isARepeat: false, keyCode: 8) else {
                throw KajoError("Could not create Ctrl-C.")
            }
            pane.surface.keyDown(with: event)
            pane.probeType("echo STOPPED$((1+1))\(mark)\r")
            try await waitFor("Ctrl-C typed as \(letter) to stop the program") { pane.probeOutput.contains("STOPPED2\(mark)") }
        }
        // Kajo takes no plain Ctrl letter from a program that reads every key.
        pane.probeType("sh -c 'stty raw -echo; echo RAW$((1+1)); head -c 26 | od -An -v -tu1; stty sane'\r")
        try await waitFor("a program that reads every key") { pane.probeOutput.contains("RAW2") }
        let codes: [UInt16] = [0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6]
        for (index, code) in codes.enumerated() {
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .control,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil,
                                               characters: String(UnicodeScalar(UInt8(index + 1))),
                                               charactersIgnoringModifiers: String(UnicodeScalar(UInt8(index + 97))),
                                               isARepeat: false, keyCode: code) else {
                throw KajoError("Could not create a Ctrl key.")
            }
            NSApp.postEvent(event, atStart: false)
        }
        let everyLetter = (1...26).map(String.init).joined(separator: " ")
        do {
            try await waitFor("26 control characters") {
                pane.probeOutput.split(whereSeparator: \.isWhitespace).joined(separator: " ").contains(everyLetter)
            }
        } catch {
            throw KajoError("\(error.localizedDescription) The program shows: \(pane.probeOutput.suffix(300).debugDescription)")
        }
        print("PASS Kajo.app: menu titles and keys follow the registry; a corrupt shortcuts file keeps every default and is never overwritten; a rebound command frees its old key, and a key bound to a plugin runs it, also on a Hebrew keyboard; Ctrl-C reaches the program on both, and every Ctrl letter on a Latin one.")
    }

    @MainActor
    private func verifyCommandDialogs(_ window: NSWindow, in store: URL) async throws {
        func waitFor(_ description: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            while !condition() {
                guard ContinuousClock.now < deadline else {
                    throw KajoError("Timed out waiting for \(description). Status: \(model.status)")
                }
                try await Task.sleep(for: .milliseconds(5))
            }
        }
        func keys(_ id: String) -> [String] { model.registry.keys[id]?.map(\.label) ?? [] }
        func command(_ id: String) throws -> KajoCommand {
            guard let found = model.registryCommands.first(where: { $0.identity == id }) else {
                throw KajoError("\(id) is not in the palette.")
            }
            return found
        }

        // Describe names the command, its source and its key.
        let echo = try command("probe-echo.run"), shell = try command("builtin.new-shell")
        let help = try DialogAnswers.give([.press("Close")]) { model.describe(echo) }[0]
        guard help.contains("Probe Echo"), help.contains("From: the Probe Echo plugin (probe-echo), which runs /bin/echo"),
              help.contains("Shortcut: ⌘J") else {
            throw KajoError("Describe left out the command, its source or its key: \(help)")
        }

        // A key another command has: Kajo says whose it is, and Cancel changes nothing.
        let taken = DialogAnswers.Answer.record("y", code: 16, [.command, .shift])
        for answer in ["Cancel", "Replace"] {
            let said = try DialogAnswers.give([taken, .press(answer)]) { model.setShortcut(echo) }
            guard said[1].contains("Replace ⇧⌘Y?"), said[1].contains("will move from New Shell to Probe Echo") else {
                throw KajoError("The warning does not say which command loses ⇧⌘Y: \(said[1])")
            }
            let expected = answer == "Cancel" ? (["⌘J"], ["⇧⌘Y"]) : (["⇧⌘Y"], [])
            guard (keys("probe-echo.run"), keys("builtin.new-shell")) == expected else {
                throw KajoError("After \(answer), Probe Echo has \(keys("probe-echo.run")) and New Shell \(keys("builtin.new-shell")).")
            }
        }
        // Use Default brings back what the command came with, and takes a plugin's key away.
        _ = try DialogAnswers.give([.press("Use Default")]) { model.setShortcut(shell) }
        _ = try DialogAnswers.give([.press("Use Default")]) { model.setShortcut(echo) }
        guard keys("builtin.new-shell").first == "⌘T", keys("probe-echo.run").isEmpty else {
            throw KajoError("Use Default left New Shell with \(keys("builtin.new-shell")) and Probe Echo with \(keys("probe-echo.run")).")
        }
        print("PASS Kajo.app: Describe names a command's source and key; a key that is taken says whose it is, Cancel keeps both, Replace moves it, and Use Default brings the first ones back.")

        // Inspect Commit: the selected ID, in the pane's own worktree and no other.
        var roots: [String] = []
        for name in ["one", "two"] {
            let root = store.appendingPathComponent(name)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
            try Data(name.utf8).write(to: root.appendingPathComponent("file"))
            for arguments in [["init", "-q"], ["add", "file"], ["commit", "-q", "-m", "only in \(name)"]] {
                try Probe.gitFixture(in: root, arguments: arguments)
            }
            roots.append(root.path)
        }
        let deck = model.terminals
        for root in roots {
            try deck.openShell(worktree: root, probe: true)
            guard let pane = deck.active else { throw KajoError("No shell opened in \(root).") }
            try await waitFor("the shell to start") { pane.hasOutput }
            pane.probeType("clear; echo \"id:$(git --git-dir='\(roots[0])/.git' rev-parse HEAD):end\"\r")
            var hash = ""
            try await waitFor("the commit ID") {
                let text = pane.probeOutput.filter { !$0.isWhitespace && $0 != "\0" }
                hash = text.components(separatedBy: "id:").compactMap { $0.components(separatedBy: ":end").first }
                    .last { $0.count == 40 && $0.allSatisfy(\.isHexDigit) } ?? ""
                return !hash.isEmpty
            }
            deck.showFind()
            deck.findQuery = String(hash.prefix(12))
            deck.find(forward: true)
            try await waitFor("the commit ID to be selected") { pane.selection() == String(hash.prefix(12)) }
            model.status = ""
            let asked = try DialogAnswers.give([.press("Inspect")]) { model.run("builtin.inspect-commit") }[0]
            guard asked.contains("Inspect commit \(hash.prefix(12)) locally?"), asked.contains("Worktree: \(root)") else {
                throw KajoError("Inspect Commit did not name the ID and the worktree: \(asked)")
            }
            try await waitFor("Inspect Commit to answer") { !model.busy }
            if root == roots[0] {
                guard let view = model.inspector, view.text.contains("only in one") else {
                    throw KajoError("Inspect Commit did not show the selected commit: \(model.status)")
                }
            } else {
                guard model.inspector == nil, model.status.contains("No unique Git object matches this ID") else {
                    throw KajoError("Inspect Commit did not say the commit is missing here: \(model.inspector?.title ?? "nothing") opened, \(model.status)")
                }
            }
            // As after a click on the result: Esc or its close button brings you back.
            window.makeFirstResponder(nil)
            model.backToTerminal()
            try await waitFor("the starting pane to take the keyboard back") {
                deck.active === pane && window.firstResponder === pane.surface && model.inspector == nil
            }
        }
        print("PASS Kajo.app: Inspect Commit names the selected ID and its worktree, shows that commit, and does not look in another worktree.")
    }
}

/// Answers the dialogs a command opens, as a person would: by pressing a
/// button by its title, or a key to record.
@MainActor
private final class DialogAnswers {
    enum Answer {
        case press(String)
        case record(String, code: UInt16, NSEvent.ModifierFlags)
    }

    private var left: [Answer]
    private var said: [String] = []
    private var problem: String?
    private var answered: NSWindow?
    private var answeredAt = ContinuousClock.now

    private init(_ answers: [Answer]) { left = answers }

    /// What each dialog said. Fails if there were more or fewer than answers.
    static func give(_ answers: [Answer], during command: () -> Void) throws -> [String] {
        let probe = DialogAnswers(answers)
        let timer = Timer(timeInterval: 0.02, repeats: true) { _ in MainActor.assumeIsolated { probe.answer() } }
        RunLoop.main.add(timer, forMode: .common)
        command()
        timer.invalidate()
        if let problem = probe.problem { throw KajoError(problem) }
        guard probe.left.isEmpty else {
            throw KajoError("Expected \(answers.count) dialogs and saw \(probe.said.count): \(probe.said)")
        }
        return probe.said
    }

    private func answer() {
        guard let panel = NSApp.modalWindow, panel.isVisible, let content = panel.contentView else { return }
        guard panel !== answered else {
            // Without this a dialog that ignores its answer would hang the probe.
            if ContinuousClock.now - answeredAt > .seconds(8) { stop("A dialog did not take its answer: \(said.last ?? "")") }
            return
        }
        (answered, answeredAt) = (panel, .now)
        let views = Self.all(in: content)
        said.append(views.compactMap { ($0 as? NSTextField)?.stringValue }.joined(separator: "\n"))
        guard !left.isEmpty else { return stop("An unexpected dialog opened: \(said.last ?? "")") }
        switch left.removeFirst() {
        case let .press(title):
            guard let button = views.compactMap({ $0 as? NSButton }).first(where: { $0.title == title }) else {
                return stop("No button \(title) in: \(said.last ?? "")")
            }
            button.performClick(nil)
        case let .record(characters, code, modifiers):
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: panel.windowNumber, context: nil,
                                               characters: characters, charactersIgnoringModifiers: characters,
                                               isARepeat: false, keyCode: code) else {
                return stop("Could not create a key event.")
            }
            NSApp.postEvent(event, atStart: false)
        }
    }

    private func stop(_ message: String) {
        problem = problem ?? message
        NSApp.abortModal()
    }

    private static func all(in view: NSView) -> [NSView] { [view] + view.subviews.flatMap { all(in: $0) } }
}

/// ⌘J on a Hebrew keyboard: the key types ח, and J only with Command.
private final class HebrewKey: NSEvent {
    override var modifierFlags: NSEvent.ModifierFlags { .command }
    override func characters(byApplyingModifiers modifiers: NSEvent.ModifierFlags) -> String? {
        modifiers.contains(.command) ? "j" : "ח"
    }
}
