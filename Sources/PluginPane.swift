import AppKit
import SwiftUI

struct PluginPage {
    let provider: PluginManifest
    let command: PluginCommand
    let worktree: String?
    let input: PluginValue
    let reply: PluginReply
}

struct PluginPane: View {
    @ObservedObject var model: Workshop
    @FocusState private var rowsFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                if model.pluginPages.count > 1 {
                    Button("Back", systemImage: "chevron.left", action: model.backPlugin).labelStyle(.iconOnly)
                }
                Text(model.pluginPages.last?.reply.title ?? "Plugin").font(.headline)
                Spacer()
                if model.pluginPages.last != nil {
                    Button("Refresh", systemImage: "arrow.clockwise", action: model.refreshPlugin)
                        .labelStyle(.iconOnly).disabled(model.pluginTicket != nil)
                }
                Button("Back to Terminal", action: model.closePlugin).help("Close the workbench (Esc)")
            }
            if let error = model.pluginError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            if model.pluginTicket != nil { ProgressView("Working…").controlSize(.small) }
            if let page = model.pluginPages.last {
                let reply = page.reply
                ScrollView([.vertical, .horizontal]) {
                    Text(reply.text).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }.frame(maxHeight: reply.rows.isEmpty ? .infinity : 105)
                if !reply.rows.isEmpty {
                    let graphWidth = reply.rows.reduce(0) { width, row in
                        max(width, row.lanes?.map(\.utf8.count).max() ?? 0)
                    }
                    List(selection: $model.pluginSelection) {
                        ForEach(reply.rows.indices, id: \.self) { index in
                            let row = reply.rows[index]
                            HStack(alignment: .top, spacing: 8) {
                                if graphWidth > 0 {
                                    PluginGraphLane(lines: row.lanes ?? [], columns: graphWidth)
                                }
                                VStack(alignment: .leading, spacing: 2) {
                                    if graphWidth == 0, (index == 0 || reply.rows[index - 1].group != row.group), !row.group.isEmpty {
                                        Text(row.group).font(.caption.bold()).foregroundStyle(.secondary)
                                    }
                                    Text(row.label).font(.system(.body, design: .monospaced)).lineLimit(graphWidth > 0 ? 1 : nil).help(row.label)
                                    if !row.detail.isEmpty { Text(row.detail).font(.caption).foregroundStyle(.secondary).lineLimit(graphWidth > 0 ? 1 : nil).help(row.detail) }
                                }
                            }.tag(index).listRowInsets(graphWidth > 0 ? EdgeInsets(top: 0, leading: 8, bottom: 0, trailing: 8) : nil)
                        }
                    }.focused($rowsFocused).onKeyPress(.return) {
                        guard let row = selectedRow(reply), let action = row.actions.first, model.pluginTicket == nil else { return .ignored }
                        model.runPluginAction(action, row: row.label); return .handled
                    }.onKeyPress(.escape) {
                        model.closePlugin()
                        return .handled
                    }
                    if let row = selectedRow(reply) {
                        HStack {
                            ForEach(row.actions.indices, id: \.self) { index in
                                let action = row.actions[index]
                                Button(action.label) { model.runPluginAction(action, row: row.label) }
                            }
                        }.disabled(model.pluginTicket != nil)
                    }
                }
            }
        }.padding(12).frame(minWidth: 350, idealWidth: 510, maxHeight: .infinity, alignment: .topLeading)
            .onChange(of: model.pluginRevision, initial: true) { _, _ in
                let rows = model.pluginPages.last?.reply.rows ?? []
                model.pluginSelection = rows.isEmpty ? nil : 0
                rowsFocused = !rows.isEmpty
            }
            .onExitCommand(perform: model.closePlugin)
    }

    private func selectedRow(_ reply: PluginReply) -> PluginReply.Row? {
        guard let selected = model.pluginSelection, reply.rows.indices.contains(selected) else { return nil }
        return reply.rows[selected]
    }
}

private struct PluginGraphLane: View {
    let lines: [String]
    let columns: Int
    private let colors: [Color] = [.cyan, .orange, .mint, .purple, .pink, .blue]

    var body: some View {
        Canvas { context, size in
            let width: CGFloat = 7
            let height = size.height / CGFloat(max(1, lines.count))
            for (row, line) in lines.enumerated() {
                let top = CGFloat(row) * height
                for (column, glyph) in line.utf8.enumerated() where glyph != 32 {
                    let x = CGFloat(column) * width + 5
                    let tint = colors[(column / 2) % colors.count]
                    let middle = top + height / 2
                    var path = Path()
                    switch glyph {
                    case 42, 124: path.move(to: CGPoint(x: x, y: top)); path.addLine(to: CGPoint(x: x, y: top + height))
                    case 47: path.move(to: CGPoint(x: x - width, y: top + height)); path.addLine(to: CGPoint(x: x + width, y: top))
                    case 92: path.move(to: CGPoint(x: x - width, y: top)); path.addLine(to: CGPoint(x: x + width, y: top + height))
                    case 45, 95, 46: path.move(to: CGPoint(x: x - width / 2, y: middle)); path.addLine(to: CGPoint(x: x + width / 2, y: middle))
                    default: continue
                    }
                    context.stroke(path, with: .color(tint), lineWidth: 1.4)
                    if glyph == 42 {
                        context.fill(Path(ellipseIn: CGRect(x: x - 3.5, y: middle - 3.5, width: 7, height: 7)), with: .color(tint))
                    }
                }
            }
        }.frame(width: CGFloat(columns * 7 + 10), height: CGFloat(max(36, lines.count * 17)))
            .accessibilityHidden(true)
    }
}

struct MenuShortcut {
    let item: NSMenuItem
    let key: String
    let modifiers: NSEvent.ModifierFlags
    var chord: String { Self.label(key, modifiers) }
    static func label(_ key: String, _ mods: NSEvent.ModifierFlags) -> String {
        (mods.contains(.control) ? "⌃" : "") + (mods.contains(.option) ? "⌥" : "")
        + (mods.contains(.shift) ? "⇧" : "") + (mods.contains(.command) ? "⌘" : "") + key.uppercased()
    }
    static func chord(_ event: NSEvent) -> String? {
        let flags = event.modifierFlags
        guard flags.contains(.command), let key = event.characters(byApplyingModifiers: [])?.lowercased(),
              key.utf8.count == 1, let byte = key.utf8.first,
              (97...122).contains(byte) || (48...57).contains(byte) else { return nil }
        return label(key, flags)
    }
    static func all(_ menu: NSMenu) -> [Self] {
        menu.items.flatMap { item in
            if let submenu = item.submenu { return all(submenu) }
            return item.keyEquivalent.isEmpty ? [] : [Self(item: item, key: item.keyEquivalent, modifiers: item.keyEquivalentModifierMask)]
        }
    }
}

extension Workshop {
    func loadPlugins() {
        pluginLoadQueue.async { [weak self] in
            let manifests = Result { try Plugins.load() }
            let keys = Result { try Plugins.bindings() }
            DispatchQueue.main.async {
                guard let self else { return }
                do { self.pluginManifests = try manifests.get() }
                catch { self.pluginManifests = []; self.status = "Plugins: \(error.localizedDescription)" }
                do { self.bindings = try keys.get(); self.applyShortcuts() }
                catch { self.applyShortcuts(); self.status = "Shortcuts: \(error.localizedDescription)" }
            }
        }
    }

    var pluginCommands: [KajoCommand] {
        pluginManifests.flatMap { provider in
            provider.commands.filter { !$0.hidden }.map { command in
                let id = "\(provider.id).\(command.id)"
                let detail = "\(provider.label) · \(command.context.title)" + (command.confirm ? " · Asks before running" : "")
                return KajoCommand(title: command.label, detail: detail, identity: id,
                                   shortcut: bindings[id].flatMap { $0.isEmpty ? nil : $0 }) {
                    self.openPlugin(provider, command: command)
                }
            }
        }
    }

    private func id(for title: String) -> String {
        let name = title == "Inspect Here" ? "Inspect Commit" : title
        return "builtin." + name.lowercased().split { !$0.isASCII || !$0.isLetter && !$0.isNumber }.joined(separator: "-")
    }

    func customize(_ builtins: [KajoCommand]) -> [KajoCommand] {
        builtins.map { command in
            var command = command
            let key = id(for: command.title)
            command.identity = key
            let defaultKey = defaultShortcuts.first { shortcut in
                id(for: shortcut.item.title) == key && !shortcut.item.keyEquivalent.isEmpty
            }?.chord
            command.shortcut = bindings[key].map { $0.isEmpty ? nil : $0 } ?? defaultKey
            if let index = command.detail.range(of: " · ⌘") {
                command = KajoCommand(title: command.title, detail: String(command.detail[..<index.lowerBound]),
                                      identity: key, shortcut: command.shortcut, action: command.action)
            }
            return command
        }
    }

    private func applyShortcuts() {
        let livePluginIDs = Set(pluginCommands.compactMap(\.identity))
        let claimed = Set(bindings.filter { $0.key.hasPrefix("builtin.") || livePluginIDs.contains($0.key) }.values)
        for shortcut in defaultShortcuts {
            let key = id(for: shortcut.item.title)
            let ownerOverride = bindings[key]
            shortcut.item.keyEquivalent = ownerOverride != nil || claimed.contains(shortcut.chord) ? "" : shortcut.key
        }
    }

    func setShortcut(_ command: KajoCommand) {
        guard let key = command.identity else { return }
        let prompt = NSAlert()
        prompt.messageText = "Set shortcut for \(command.title)"
        prompt.informativeText = "Press Command and a letter or number. You can also hold Shift, Option or Control."
        prompt.addButton(withTitle: "Cancel")
        prompt.addButton(withTitle: "Clear Shortcut")
        prompt.addButton(withTitle: "Use Default")
        var captured: String?
        recordingShortcut = true
        let monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            guard let chord = MenuShortcut.chord(event) else { return event }
            captured = chord
            NSApplication.shared.stopModal(withCode: .OK)
            return nil
        }
        let response = prompt.runModal()
        if let monitor { NSEvent.removeMonitor(monitor) }
        recordingShortcut = false
        defer { terminals.focus() }
        var next = bindings
        if let captured {
            let commands = KajoView(model: self, deck: terminals).commands
            let custom = bindings.first(where: { $0.key != key && $0.value == captured })?.key
            let original = defaultShortcuts.first { $0.chord == captured && id(for: $0.item.title) != key && !$0.item.keyEquivalent.isEmpty }
            if let original, !commands.contains(where: { $0.identity == id(for: original.item.title) }) {
                status = "\(captured) is reserved for \(original.item.title). Choose another shortcut."
                return
            }
            let other = custom.flatMap { id in commands.first(where: { $0.identity == id })?.title ?? id } ?? original?.item.title
            if let other {
                let replace = NSAlert()
                replace.messageText = "Replace \(captured)?"
                replace.informativeText = "This shortcut belongs to \(other). Replace it with \(command.title)?"
                replace.addButton(withTitle: "Cancel")
                replace.addButton(withTitle: "Replace")
                guard replace.runModal() == .alertSecondButtonReturn else { return }
                if let custom { next[custom] = "" }
                else if let original { next[id(for: original.item.title)] = "" }
            }
            next[key] = captured
        } else if response == .alertSecondButtonReturn {
            next[key] = ""
        } else if response == .alertThirdButtonReturn {
            next.removeValue(forKey: key)
        } else { return }
        do { try Plugins.save(next); bindings = next; applyShortcuts() }
        catch { status = error.localizedDescription }
    }

    func openGitGraph() {
        guard let provider = pluginManifests.first(where: { $0.id == "kajo.git" }),
              let history = provider.commands.first(where: { $0.id == "history" && !$0.hidden }) else {
            status = "Git Graph requires the bundled Git plugin."
            return
        }
        openPlugin(provider, command: history)
    }

    func openPlugin(_ provider: PluginManifest, command: PluginCommand) {
        let session = terminals.active
        let input: PluginValue
        if command.context.needsSelection {
            guard let text = session?.terminal.getSelection(), !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                status = "Select text in the active terminal first."; terminals.focus(); return
            }
            input = .string(text)
        } else { input = .null }
        let open: (String?) -> Void = { [weak self] path in
            guard let self else { return }
            if command.confirm && !self.confirmPlugin(command.label, row: nil, path: path) { self.terminals.focus(); return }
            self.pluginOrigin = session?.id
            self.pluginPages = []
            self.pluginVisible = true
            self.resultVisible = false
            self.visible = false
            self.invokePlugin(provider, command: command, path: path, input: input, mode: .replace)
        }
        if !command.context.needsWorktree { open(nil) }
        else if let worktree = session?.worktree ?? (command.context.needsSelection ? nil : repository) { open(worktree) }
        else if command.context.needsSelection { status = "Open a terminal in the commit’s Git worktree first." }
        else { chooseWorktree { open($0) } }
    }

    func closePlugin() {
        let origin = terminals.sessions.first(where: { $0.id == pluginOrigin })
        discardPlugin()
        if let origin { terminals.activate(origin) }
        showDeferredPublication()
        terminals.focus()
    }

    func discardPlugin() {
        stopPlugin()
        pluginVisible = false
        pluginPages = []
        pluginError = nil
        pluginOrigin = nil
    }

    func backPlugin() {
        stopPlugin()
        if pluginPages.count > 1 { pluginPages.removeLast(); pluginRevision += 1 }
        pluginError = nil
    }

    func refreshPlugin() {
        guard let page = pluginPages.last, !page.command.confirm else { return }
        invokePlugin(page.provider, command: page.command, path: page.worktree, input: page.input, mode: .refresh)
    }

    func runPluginAction(_ action: PluginReply.Row.Action, row: String) {
        guard let page = pluginPages.last,
              let command = page.provider.commands.first(where: { $0.id == action.command }) else { return }
        if command.confirm && !confirmPlugin(action.label, row: row, path: page.worktree) { return }
        invokePlugin(page.provider, command: command, path: page.worktree, input: action.input,
                     mode: command.confirm ? .updated : .push)
    }

    private func confirmPlugin(_ label: String, row: String?, path: String?) -> Bool {
        let confirm = NSAlert()
        confirm.messageText = row.map { "\(label): \($0)?" } ?? "Run \(label)?"
        confirm.informativeText = path.map { "Worktree: \($0)" } ?? "This plugin action requires confirmation."
        confirm.addButton(withTitle: "Cancel")
        confirm.addButton(withTitle: label)
        return confirm.runModal() == .alertSecondButtonReturn
    }

    private enum PluginNavigation { case replace, push, refresh, updated }

    private func stopPlugin() {
        if let ticket = pluginTicket { Plugins.cancel(ticket); pluginTicket = nil }
    }

    private func invokePlugin(_ provider: PluginManifest, command: PluginCommand, path: String?, input: PluginValue, mode: PluginNavigation) {
        stopPlugin()
        let ticket = UUID().uuidString
        pluginTicket = ticket
        pluginError = nil
        let original = pluginPages.first
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result {
                let root = try path.map { try Workspace.resolveWorktree(URL(fileURLWithPath: $0)) }
                let reply = try Plugins.run(provider, command.id, path: root, input: input, confirmed: command.confirm, ticket: ticket)
                let restore = mode == .updated ? original : nil
                return PluginPage(provider: provider, command: restore?.command ?? command,
                                  worktree: root, input: restore?.input ?? input, reply: reply)
            }
            DispatchQueue.main.async {
                guard let self, self.pluginTicket == ticket else { return }
                self.pluginTicket = nil
                switch result {
                case let .failure(error): self.pluginError = error.localizedDescription
                case let .success(page):
                    switch mode {
                    case .replace, .updated: self.pluginPages = [page]
                    case .push:
                        if self.pluginPages.count == 20 { self.pluginPages.remove(at: 1) }
                        self.pluginPages.append(page)
                    case .refresh:
                        if !self.pluginPages.isEmpty { self.pluginPages.removeLast() }
                        self.pluginPages.append(page)
                    }
                    self.pluginRevision += 1
                }
            }
        }
    }
}
