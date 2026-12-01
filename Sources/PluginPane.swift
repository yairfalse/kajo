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
    @Environment(\.kajoChrome) private var chrome
    @ObservedObject var model: Workshop
    @FocusState private var rowsFocused: Bool

    var body: some View {
        let _ = chrome // redraw on theme change
        let page = model.pluginPages.last
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 12) {
                    if model.pluginPages.count > 1 {
                        Button("Back", systemImage: "chevron.left", action: model.backPlugin)
                            .labelStyle(.iconOnly).help("Back to the previous view")
                    }
                    Text(page?.reply.title ?? "Workbench").font(.title3.weight(.semibold))
                        .lineLimit(1).accessibilityAddTraits(.isHeader)
                    Spacer(minLength: 0)
                    if let page, page.provider.id == "kajo.git", page.command.id == "history" {
                        Button("Repositories", systemImage: "arrow.triangle.branch", action: model.switchGitGraphRepository)
                            .labelStyle(.iconOnly).help("Show another repository you are working in")
                    }
                    if let page, !page.command.confirm {
                        Button("Refresh", systemImage: "arrow.clockwise", action: model.refreshPlugin)
                            .labelStyle(.iconOnly).help("Refresh this view").disabled(model.pluginTicket != nil)
                    }
                    Button("Back to Terminal", systemImage: "xmark", action: model.closePlugin)
                        .labelStyle(.iconOnly).help("Back to Terminal (Esc)")
                }.buttonStyle(.borderless)
                if let page, page.hasGitSummary {
                    let lines = page.reply.text.split(separator: "\n", maxSplits: 1).map(String.init)
                    if let path = lines.first {
                        Text(displayPath(path)).font(.system(.caption, design: .monospaced))
                            .lineLimit(1).truncationMode(.middle).help(path)
                    }
                    if lines.count == 2 { Text(lines[1]).font(.caption).foregroundStyle(.secondary) }
                }
                if let error = model.pluginError {
                    Text(error).foregroundStyle(Color(nsColor: InstrumentStyle.attention)).textSelection(.enabled)
                }
                if model.pluginTicket != nil { ProgressView("Working…").controlSize(.small) }
            }.padding(.horizontal, 16).padding(.vertical, 12).textSelection(.enabled)
            Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1)
            if let page {
                let reply = page.reply
                if !page.hasGitSummary && !reply.text.isEmpty {
                    ScrollView([.vertical, .horizontal]) {
                        Text(reply.text).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
                    }.frame(maxHeight: reply.rows.isEmpty ? .infinity : 105)
                }
                if !reply.rows.isEmpty {
                    let columns = reply.rows.reduce(0) { max($0, $1.lanes?.map(\.utf8.count).max() ?? 0) }
                    rows(page, columns: columns)
                    if let row = selectedRow(reply), !row.actions.isEmpty {
                        Divider()
                        HStack(spacing: 8) {
                            ForEach(row.actions.indices, id: \.self) { index in
                                let action = row.actions[index]
                                if index == 0 {
                                    Button(action.label) { model.runPluginAction(action, row: row.label) }
                                        .buttonStyle(.borderedProminent)
                                } else {
                                    Button(action.label) { model.runPluginAction(action, row: row.label) }
                                }
                            }
                        }.padding(.horizontal, 16).padding(.vertical, 9).disabled(model.pluginTicket != nil)
                            .tint(Color(nsColor: InstrumentStyle.machine))
                    }
                }
            }
        }.frame(minWidth: 350, idealWidth: 510, maxHeight: .infinity, alignment: .topLeading)
            .background(Color(nsColor: InstrumentStyle.rail))
            .onChange(of: model.pluginRevision, initial: true) { _, _ in
                let rows = model.pluginPages.last?.reply.rows ?? []
                model.pluginSelection = rows.isEmpty ? nil : 0
                rowsFocused = !rows.isEmpty
            }
            .onExitCommand(perform: model.closePlugin)
    }

    private func rows(_ page: PluginPage, columns: Int) -> some View {
        let minimum = CGFloat(columns * 7 + 264)
        return GeometryReader { geometry in
            if columns > 0 && geometry.size.width < minimum {
                ScrollView(.horizontal) {
                    rowList(page, columns: columns).frame(width: minimum, height: geometry.size.height)
                }
            } else {
                rowList(page, columns: columns)
            }
        }
    }

    private func rowList(_ page: PluginPage, columns: Int) -> some View {
        let reply = page.reply
        return List(selection: $model.pluginSelection) {
            ForEach(reply.rows.indices, id: \.self) { index in
                let row = reply.rows[index]
                HStack(alignment: .top, spacing: 12) {
                    if columns > 0 {
                        PluginGraphLane(lines: row.lanes ?? [], columns: columns,
                                        previous: index > 0 ? reply.rows[index - 1].lanes?.last : nil,
                                        next: index + 1 < reply.rows.count ? reply.rows[index + 1].lanes?.first : nil)
                    }
                    VStack(alignment: .leading, spacing: 3) {
                        if columns == 0, (index == 0 || reply.rows[index - 1].group != row.group), !row.group.isEmpty {
                            Text(row.group).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                                .accessibilityAddTraits(.isHeader).padding(.bottom, 3)
                        }
                        Text(row.label).font(.system(.body, design: page.isGitHistory ? .default : .monospaced)
                            .weight(page.isGitHistory ? .medium : .regular))
                            .lineLimit(columns > 0 ? 1 : page.hasGitSummary ? 2 : nil).help(row.label)
                        if !row.detail.isEmpty {
                            Text(row.detail).font(.caption).foregroundStyle(.secondary)
                                .lineLimit(columns > 0 || page.hasGitSummary ? 1 : nil).help(row.detail)
                        }
                    }.frame(height: columns > 0 ? 44 : nil, alignment: .center)
                        .padding(.vertical, columns > 0 ? 0 : 7)
                    Spacer(minLength: 0)
                }
                .tag(index)
                .listRowInsets(EdgeInsets(top: 0, leading: 10, bottom: 0, trailing: 12))
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .focused($rowsFocused).onKeyPress(.return) {
            guard let row = selectedRow(reply), let action = row.actions.first, model.pluginTicket == nil else { return .ignored }
            model.runPluginAction(action, row: row.label)
            return .handled
        }.onKeyPress(.escape) {
            model.closePlugin()
            return .handled
        }
    }

    private func selectedRow(_ reply: PluginReply) -> PluginReply.Row? {
        guard let selected = model.pluginSelection, reply.rows.indices.contains(selected) else { return nil }
        return reply.rows[selected]
    }
}

private extension PluginPage {
    var isGitHistory: Bool { provider.id == "kajo.git" && command.id == "history" }
    var hasGitSummary: Bool { isGitHistory || (provider.id == "kajo.git" && command.id == "review") }
}

private struct PluginGraphLane: View {
    let lines: [String]
    let columns: Int
    let previous: String?
    let next: String?

    var body: some View {
        Canvas { context, _ in
            let width: CGFloat = 7
            for (row, line) in lines.enumerated() {
                let height: CGFloat = row == 0 ? 44 : 15
                let top: CGFloat = row == 0 ? 0 : 44 + CGFloat(row - 1) * 15
                let before = row == 0 ? previous : lines[row - 1]
                let after = row + 1 < lines.count ? lines[row + 1] : next
                let bytes = Array(line.utf8)
                for (column, glyph) in bytes.enumerated() where glyph != 32 {
                    let x = CGFloat(column) * width + 8
                    let middle = top + height / 2
                    var path = Path()
                    switch glyph {
                    case 42:
                        path.move(to: CGPoint(x: x, y: connects(before, column, previous: true) ? top : middle))
                        path.addLine(to: CGPoint(x: x, y: connects(after, column, previous: false) ? top + height : middle))
                        if column + 1 < bytes.count && bytes[column + 1] == 45 {
                            path.move(to: CGPoint(x: x, y: middle)); path.addLine(to: CGPoint(x: x + width / 2, y: middle))
                        }
                    case 124: path.move(to: CGPoint(x: x, y: top)); path.addLine(to: CGPoint(x: x, y: top + height))
                    case 47: path.move(to: CGPoint(x: x - width, y: top + height)); path.addLine(to: CGPoint(x: x + width, y: top))
                    case 92: path.move(to: CGPoint(x: x - width, y: top)); path.addLine(to: CGPoint(x: x + width, y: top + height))
                    case 45:
                        if connects(after, column, previous: false) {
                            path.move(to: CGPoint(x: x, y: middle))
                            path.addLine(to: CGPoint(x: x, y: top + height))
                        }
                        path.move(to: CGPoint(x: x - width / 2, y: middle))
                        path.addLine(to: CGPoint(x: x + width / 2, y: middle))
                    case 95: path.move(to: CGPoint(x: x - width, y: top + height)); path.addLine(to: CGPoint(x: x + width, y: top + height))
                    case 46:
                        path.move(to: CGPoint(x: x - width / 2, y: middle))
                        path.addLine(to: CGPoint(x: x, y: middle))
                        path.addLine(to: CGPoint(x: x, y: top + height))
                    default: continue
                    }
                    context.stroke(path, with: .color(.primary.opacity(0.50)), lineWidth: 1.5)
                    if glyph == 42 {
                        context.fill(Path(ellipseIn: CGRect(x: x - 4, y: middle - 4, width: 8, height: 8)), with: .color(.primary))
                    }
                }
            }
        }.frame(width: CGFloat(columns * 7 + 16), height: CGFloat(44 + max(0, lines.count - 1) * 15))
            .accessibilityHidden(true)
    }

    private func connects(_ line: String?, _ column: Int, previous: Bool) -> Bool {
        let bytes = Array((line ?? "").utf8)
        func at(_ index: Int) -> UInt8? { bytes.indices.contains(index) ? bytes[index] : nil }
        return at(column) == 42 || at(column) == 124
            || at(column - 1) == (previous ? 92 : 47) || at(column + 1) == (previous ? 47 : 92)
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

    /// Git Graph is the bundled Git plugin's history view.
    var gitGraphVisible: Bool {
        guard pluginVisible, let page = pluginPages.first else { return false }
        return page.provider.id == "kajo.git" && page.command.id == "history"
    }

    private var gitHistory: (PluginManifest, PluginCommand)? {
        guard let provider = pluginManifests.first(where: { $0.id == "kajo.git" }),
              let history = provider.commands.first(where: { $0.id == "history" && !$0.hidden }) else { return nil }
        return (provider, history)
    }

    func openGitGraph() {
        guard let (provider, history) = gitHistory else {
            status = "Git Graph requires the bundled Git plugin."
            return
        }
        openPlugin(provider, command: history)
    }

    /// Show Git Graph for another repository you are working in.
    func switchGitGraphRepository() {
        guard let (provider, history) = gitHistory else {
            status = "Git Graph requires the bundled Git plugin."
            return
        }
        let session = terminals.active
        chooseRepository(origin: session) { [weak self] path in
            self?.openPlugin(provider, command: history, at: path)
        }
    }

    /// Offer the repositories from live shells, workspaces and Workshop in the
    /// palette. A folder browser is the last entry, and the fallback when Kajo
    /// knows of no repository yet.
    func chooseRepository(origin: TerminalSession?, _ completion: @escaping (String) -> Void) {
        let others = terminals.sessions.filter { $0 !== origin }
        let live = ([origin].compactMap { $0 } + others).map { $0.childDirectory ?? $0.startingDirectory }
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let found = Result { try Repositories.gather(live: live) }
            DispatchQueue.main.async {
                guard let self, self.terminals.active === origin else { return }
                let repositories: [RepositoryEntry]
                switch found {
                case let .success(list): repositories = list
                case let .failure(error):
                    repositories = []
                    self.status = "Could not list repositories: \(error.localizedDescription)"
                }
                guard !repositories.isEmpty else { self.chooseWorktree(completion); return }
                let choices = repositories.map { repository in
                    KajoCommand(title: repository.name,
                                detail: [repository.branch ?? "No branch", repository.displayRoot,
                                         repository.source.label].joined(separator: "  ·  "),
                                identity: "repository:" + repository.root) { completion(repository.root) }
                } + [KajoCommand(title: "Choose Folder…", detail: "Browse for another Git worktree",
                                 identity: "repository:choose") { [weak self] in self?.chooseWorktree(completion) }]
                self.showChoices(.repositories, choices)
            }
        }
    }

    func openPlugin(_ provider: PluginManifest, command: PluginCommand, at explicitPath: String? = nil) {
        let session = terminals.active
        let history = provider.id == "kajo.git" && command.id == "history"
        let input: PluginValue
        if command.context.needsSelection {
            guard let text = session?.terminal.getSelection(), !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                status = "Select text in the active terminal first."; terminals.focus(); return
            }
            input = .string(text)
        } else { input = .null }
        let open: (String?) -> Void = { [weak self] path in
            guard let self else { return }
            guard !history || self.terminals.active === session else { return }
            if command.confirm && !self.confirmPlugin(command.label, row: nil, path: path) { self.terminals.focus(); return }
            self.pluginOrigin = session?.id
            self.pluginPages = []
            self.pluginVisible = true
            self.resultVisible = false
            self.visible = false
            self.invokePlugin(provider, command: command, path: path, input: input, mode: .replace)
        }
        if history, let explicitPath {
            open(explicitPath)
        } else if history {
            if let directory = session?.childDirectory {
                DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                    let root = Result { try Workspace.resolveWorktree(URL(fileURLWithPath: directory)) }
                    DispatchQueue.main.async {
                        guard let self, self.terminals.active === session else { return }
                        switch root {
                        case let .success(path): open(path)
                        case .failure: self.chooseRepository(origin: session) { open($0) }
                        }
                    }
                }
            } else if let worktree = session?.worktree { open(worktree) }
            else { chooseRepository(origin: session) { open($0) } }
        } else if !command.context.needsWorktree { open(nil) }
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
