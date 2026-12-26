import AppKit

/// `kajo --shortcut-probe`: the menu bar and the window's key monitor follow
/// the core's registry. A rebound built-in moves its menu key and frees the
/// old one, a second default key stays as one hidden alias, and a key bound
/// to a plugin command runs it. Never activates Kajo.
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
        print("PASS Kajo.app: menu titles and keys follow the registry; a corrupt shortcuts file keeps every default and is never overwritten; a rebound command frees its old key, and a key bound to a plugin runs it.")
    }
}
