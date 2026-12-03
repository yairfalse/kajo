import AppKit

/// The macOS side of the command registry. The core decides which commands
/// exist, what they are called, which keys run them and how the palette
/// ranks them; this file only says what each built-in does here and where
/// the menu bar shows it.
extension Workshop {
    /// What each built-in command does in this app, by registry ID.
    var builtinActions: [String: () -> Void] {
        let deck = terminals
        return [
            "builtin.new-shell": { [self] in
                if probeShells { _ = try? deck.openShell(probe: true, inheritDirectory: true) } else { terminal() }
            },
            "builtin.close-pane": { [self] in
                if let active = deck.active { closeTerminal(active) } else { NSApp.keyWindow?.performClose(nil) }
            },
            "builtin.rename-tab": { [self] in if let active = deck.active { renameTab(active) } },
            "builtin.move-tab-left": { deck.moveTab(-1) },
            "builtin.move-tab-right": { deck.moveTab(1) },
            "builtin.next-tab": { deck.cycle(1) },
            "builtin.previous-tab": { deck.cycle(-1) },
            "builtin.split-terminal": { [self] in splitTerminal(probe: probeShells) },
            "builtin.split-terminal-below": { [self] in splitTerminal(probe: probeShells, stacked: true) },
            "builtin.focus-other-pane": deck.focusOtherPane,
            "builtin.widen-pane": { deck.resizePane(48) },
            "builtin.narrow-pane": { deck.resizePane(-48) },
            "builtin.back-to-terminal": { [self] in
                if returnTarget != nil { closeReturn() } else if pluginVisible { closePlugin() } else { hideResult() }
            },
            "builtin.return": toggleReturn,
            "builtin.workspaces": showWorkspaces,
            "builtin.save-workspace": saveCurrentWorkspace,
            "builtin.previous-workspace": previousWorkspace,
            "builtin.terminal-settings": { [self] in terminalSettingsVisible = true },
            "builtin.find-in-terminal": deck.showFind,
            "builtin.next-match": { deck.find(forward: true) },
            "builtin.previous-match": { deck.find(forward: false) },
            "builtin.increase-text-size": { deck.zoom(1) },
            "builtin.decrease-text-size": { deck.zoom(-1) },
            "builtin.reset-text-size": { deck.zoom(nil) },
            "builtin.open-worktree-shell": openWorktreeShell,
            "builtin.open-directory-shell": openDirectoryShell,
            "builtin.start-agent": startAgent,
            "builtin.next-attention": deck.nextAttention,
            "builtin.review-changes": review,
            "builtin.open-file": openFile,
            "builtin.open-file-reference": openReference,
            "builtin.inspect-commit": inspectSelection,
            "builtin.workshop": toggleWorkshop,
            "builtin.agent-sessions": openSessions,
        ]
    }

    /// The built-in IDs this app implements, for the registry.
    var builtinIDs: [String] { Array(builtinActions.keys) }

    /// Plugin commands by registry ID.
    var pluginActions: [String: () -> Void] {
        var actions: [String: () -> Void] = [:]
        for provider in pluginManifests {
            for command in provider.commands where !command.hidden {
                actions["\(provider.id).\(command.id)"] = { [weak self] in self?.openPlugin(provider, command: command) }
            }
        }
        return actions
    }

    /// Run a command by registry ID. Unknown IDs do nothing: the registry
    /// only lists commands this app implements or has a plugin for.
    func run(_ id: String) {
        (builtinActions[id] ?? pluginActions[id])?()
    }

    /// Palette rows for every command, in registry order.
    var registryCommands: [KajoCommand] {
        let actions = builtinActions.merging(pluginActions) { builtin, _ in builtin }
        return registry.entries.compactMap { row in
            actions[row.id].map {
                KajoCommand(title: row.title, detail: row.detail, identity: row.id,
                            shortcut: row.shortcut, bindable: row.bindable, action: $0)
            }
        }
    }

    var pluginCommands: [KajoCommand] {
        registryCommands.filter { !$0.id.hasPrefix("builtin.") }
    }

    /// Resolve loaded bindings and manifests, then update the native controls.
    func reloadCommands() {
        do {
            registry = try CommandRegistry.resolve(available: builtinIDs, manifests: pluginManifests,
                                                   bindings: shortcutBindings)
            applyShortcuts()
        } catch {
            status = "Shortcuts: \(error.localizedDescription)"
        }
    }

    /// Put each command's title and first key on its menu item, add hidden
    /// items for its other keys, and leave every other bound key to the
    /// window's key monitor.
    private func applyShortcuts() {
        NSMenuItem.everyItem(in: NSApp.mainMenu).first { $0.identifier == .commandPalette }?
            .show(registry.palette?.mac)
        var shown = Set<String>()
        for item in CommandMenuItem.all(in: NSApp.mainMenu) {
            if item.isAlias {
                item.menu?.removeItem(item)
                continue
            }
            shown.insert(item.commandID)
            if let row = registry.entries.first(where: { $0.id == item.commandID }) {
                item.title = row.title + (item.opensDialog ? "…" : "")
            }
            let keys = registry.keys[item.commandID]?.compactMap(\.mac) ?? []
            item.show(keys.first)
            guard let menu = item.menu else { continue }
            var position = menu.index(of: item)
            for key in keys.dropFirst() {
                let alias = CommandMenuItem(item.commandID, alias: true)
                alias.target = item.target
                alias.show(key)
                alias.isHidden = true
                alias.allowsKeyEquivalentWhenHidden = true
                position += 1
                menu.insertItem(alias, at: position)
            }
        }
        monitoredKeys = [:]
        for (id, chords) in registry.keys where !shown.contains(id) {
            for key in chords.compactMap(\.mac) { monitoredKeys[key] = id }
        }
    }

    /// The label of the first key that runs `id`, for hints and tooltips.
    func shortcutLabel(_ id: String) -> String? {
        registry.keys[id]?.first?.label
    }

    /// Show what `command` is, where it comes from, what it takes and its
    /// shortcuts, as the core words it, with Set Shortcut one button away.
    func describe(_ command: KajoCommand) {
        guard let id = command.identity, command.bindable else { return }
        let help: CommandRegistry.Help
        do {
            help = try CommandRegistry.describe(available: builtinIDs, manifests: pluginManifests,
                                                bindings: shortcutBindings, id: id)
        } catch {
            status = error.localizedDescription
            terminals.focus()
            return
        }
        let alert = NSAlert()
        alert.messageText = help.title
        alert.informativeText = help.text
        alert.addButton(withTitle: "Close")
        alert.addButton(withTitle: "Set Shortcut…")
        if alert.runModal() == .alertSecondButtonReturn { setShortcut(command) } else { terminals.focus() }
    }

    /// Record a chord for `command`, let the core refuse or explain it, and
    /// save what the core decides.
    func setShortcut(_ command: KajoCommand) {
        guard let id = command.identity, command.bindable else { return }
        let prompt = NSAlert()
        prompt.messageText = "Set shortcut for \(command.title)"
        prompt.informativeText = registry.hint
        prompt.addButton(withTitle: "Cancel")
        prompt.addButton(withTitle: "Clear Shortcut")
        prompt.addButton(withTitle: "Use Default")
        var captured: String?
        recordingShortcut = true
        let monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard let chord = RecordedChord.label(event) else { return event }
            captured = chord
            NSApplication.shared.stopModal(withCode: .OK)
            return nil
        }
        let response = prompt.runModal()
        if let monitor { NSEvent.removeMonitor(monitor) }
        recordingShortcut = false
        defer { terminals.focus() }
        let choice: CommandRegistry.Choice
        if let captured { choice = .set(captured) }
        else if response == .alertSecondButtonReturn { choice = .clear }
        else if response == .alertThirdButtonReturn { choice = .reset }
        else { return }
        commitShortcut(id: id, title: command.title, choice) { other in
            let replace = NSAlert()
            replace.messageText = "Replace \(captured ?? "shortcut")?"
            replace.informativeText = "This shortcut will move from \(other) to \(command.title)."
            replace.addButton(withTitle: "Cancel")
            replace.addButton(withTitle: "Replace")
            return replace.runModal() == .alertSecondButtonReturn
        }
    }

    /// Save the user's choice for a command as the core decides it, asking
    /// `confirm` before a chord moves from another command. The file is read
    /// first and saved only if it is unchanged, so an unreadable or newer
    /// shortcuts file is never overwritten.
    func commitShortcut(id: String, title: String, _ choice: CommandRegistry.Choice,
                        confirm: (_ owner: String) -> Bool) {
        let previous: [String: String]
        do { previous = try Plugins.bindings() }
        catch {
            status = "Shortcuts: \(error.localizedDescription)"
            return
        }
        do {
            let assignment = try CommandRegistry.assign(available: builtinIDs, manifests: pluginManifests,
                                                        bindings: previous, id: id, choice: choice)
            if let other = assignment.replaces, !confirm(other) { return }
            try Plugins.save(assignment.bindings, replacing: previous)
            shortcutBindings = assignment.bindings
            reloadCommands()
        } catch {
            status = error.localizedDescription
        }
    }
}

/// A menu item that runs a registry command. Its title and key come from
/// the registry; the menu layout only places it.
final class CommandMenuItem: NSMenuItem {
    let commandID: String
    /// A hidden item for a command's second or later key.
    let isAlias: Bool
    /// Whether the title takes an ellipsis because the command asks for more first.
    let opensDialog: Bool

    init(_ commandID: String, alias: Bool = false, dialog: Bool = false) {
        self.commandID = commandID
        isAlias = alias
        opensDialog = dialog
        super.init(title: commandID, action: #selector(KajoApp.runCommand(_:)), keyEquivalent: "")
    }

    @available(*, unavailable)
    required init(coder: NSCoder) { fatalError("Menu items are built in code.") }

    static func all(in menu: NSMenu?) -> [CommandMenuItem] {
        (menu?.items ?? []).flatMap { item -> [CommandMenuItem] in
            if let submenu = item.submenu { return all(in: submenu) }
            return (item as? CommandMenuItem).map { [$0] } ?? []
        }
    }
}

extension NSUserInterfaceItemIdentifier {
    /// The menu item that opens the palette; its key comes from the registry.
    static let commandPalette = NSUserInterfaceItemIdentifier("kajo.command-palette")
}

extension NSMenuItem {
    func show(_ key: CommandRegistry.Key?) {
        keyEquivalent = key?.key_equivalent ?? ""
        var modifiers: NSEvent.ModifierFlags = []
        if key?.command == true { modifiers.insert(.command) }
        if key?.shift == true { modifiers.insert(.shift) }
        if key?.option == true { modifiers.insert(.option) }
        if key?.control == true { modifiers.insert(.control) }
        keyEquivalentModifierMask = modifiers
    }

    /// Every item in `menu` and its submenus.
    static func everyItem(in menu: NSMenu?) -> [NSMenuItem] {
        (menu?.items ?? []).flatMap { item in [item] + everyItem(in: item.submenu) }
    }
}

extension CommandRegistry.Key {
    /// The key a Command chord presses, as the registry spells it.
    init?(_ event: NSEvent) {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        guard flags.contains(.command), let key = event.characters(byApplyingModifiers: [])?.lowercased(),
              key.count == 1 else { return nil }
        self.init(key_equivalent: key, command: true, shift: flags.contains(.shift),
                  option: flags.contains(.option), control: flags.contains(.control))
    }
}

/// A recorded chord as a macOS label such as `⌥⇧⌘K`, which the core reads.
/// Letters and digits only, as the core allows for recording.
enum RecordedChord {
    static func label(_ event: NSEvent) -> String? {
        let flags = event.modifierFlags
        guard flags.contains(.command), let key = event.characters(byApplyingModifiers: [])?.lowercased(),
              key.utf8.count == 1, let byte = key.utf8.first,
              (97...122).contains(byte) || (48...57).contains(byte) else { return nil }
        return (flags.contains(.control) ? "⌃" : "") + (flags.contains(.option) ? "⌥" : "")
            + (flags.contains(.shift) ? "⇧" : "") + "⌘" + key.uppercased()
    }
}
