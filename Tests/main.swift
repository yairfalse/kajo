import Carbon
import CoreText
import Darwin
import Foundation

func require(_ condition: @autoclosure () -> Bool, _ message: String) throws {
    if !condition() { throw KajoError(message) }
}

func rejects(_ message: String, _ body: () throws -> Void) throws {
    do { try body() } catch { return }
    throw KajoError(message)
}

func withTestDirectory(_ body: (URL) throws -> Void) throws {
    let dir = URL(fileURLWithPath: "/tmp/kajo-test-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false,
                                            attributes: [.posixPermissions: 0o700])
    defer { try? FileManager.default.removeItem(at: dir) }
    try body(dir)
}

func gitFixture(in dir: URL, _ arguments: [String]) throws -> String {
    let task = Process()
    let pipe = Pipe()
    task.executableURL = URL(fileURLWithPath: "/usr/bin/git")
    task.arguments = ["-c", "core.hooksPath=/dev/null", "-C", dir.path] + arguments
    task.environment = ProcessInfo.processInfo.environment.filter { !$0.key.hasPrefix("GIT_") }
    task.standardOutput = pipe
    task.standardError = pipe
    try task.run()
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    task.waitUntilExit()
    let text = String(decoding: data, as: UTF8.self)
    try require(task.terminationStatus == 0, "Could not prepare Git fixture: \(text)")
    return text
}

func makeRepository(in dir: URL) throws -> String {
    _ = try gitFixture(in: dir, ["init", "-q"])
    let source = dir.appendingPathComponent("hello.txt")
    try Data("Hello from a real worktree.\n".utf8).write(to: source)
    _ = try gitFixture(in: dir, ["add", "--", source.lastPathComponent])
    _ = try gitFixture(in: dir, ["-c", "user.name=Workshop", "-c", "user.email=workshop@example.invalid",
                                    "-c", "commit.gpgsign=false", "commit", "-m", "Test the instrument"])
    return try gitFixture(in: dir, ["rev-parse", "HEAD"]).trimmingCharacters(in: .newlines)
}

func verifyPluginBridge(in dir: URL, commit: String) throws {
    let previous = ProcessInfo.processInfo.environment["KAJO_DATA_DIR"]
    setenv("KAJO_DATA_DIR", dir.path, 1)
    defer {
        if let previous { setenv("KAJO_DATA_DIR", previous, 1) }
        else { unsetenv("KAJO_DATA_DIR") }
    }
    let providers = try Plugins.load().plugins
    guard let git = providers.first(where: { $0.id == "kajo.git" }) else {
        throw KajoError("Could not load the bundled Git provider")
    }
    let history = try Plugins.run(git, "history", path: dir.path, input: .null, confirmed: false, ticket: "mac-history")
    let first = history.rows.first
    try require(first?.graph?.node?.col == 0 && first?.graph?.node?.tone == 0 && first?.lanes == nil,
                "Git history lost its laid-out graph across the Swift bridge")
    try require(first?.marks?.first.map { $0.text == "HEAD" && $0.tone == .accent } == true,
                "Git history lost its HEAD mark across the Swift bridge")
    guard let action = history.rows.first?.actions.first else { throw KajoError("Git history did not produce a commit action") }
    let view = try Plugins.run(git, action.command, path: dir.path, input: action.input, confirmed: false, ticket: "mac-commit")
    try require(view.title.contains(commit) && view.text.contains("+Hello from a real worktree."), "Git plugin bridge lost the commit or patch")
    try Plugins.save(["kajo.git.history": "⌘J"])
    let restored = try Plugins.bindings()
    try require(restored["kajo.git.history"] == "⌘J", "The Git shortcut was not restored")
    let available = ["builtin.new-shell", "builtin.find-in-terminal"]
    let commands = try CommandRegistry.resolve(available: available, manifests: providers, bindings: restored)
    let shellKeys = commands.keys["builtin.new-shell"]?.compactMap(\.mac) ?? []
    try require(shellKeys.map(\.key_equivalent) == ["t", "t"] && shellKeys.map(\.shift) == [false, true],
                "The command bridge lost one of the New Shell key equivalents")
    try require(commands.keys["kajo.git.history"]?.first?.label == "⌘J", "The registry lost a legacy macOS plugin binding")
    try require(commands.palette?.label == "⌘K" && commands.palette?.mac
                == CommandRegistry.Key(key_equivalent: "k", command: true, shift: false, option: false, control: false),
                "The registry did not name ⌘K as the palette key")
    let ranked = try CommandRegistry.rank([
        ("Next Match", "Find the next match"),
        ("Find in Terminal", "Search scrollback"),
    ], query: "find")
    try require(ranked == [1, 0], "The command bridge ranked a detail match before a title prefix")
    let assignment = try CommandRegistry.assign(available: available, manifests: providers, bindings: restored,
                                                id: "builtin.new-shell", choice: .set("⌘J"))
    let historyTitle = commands.entries.first { $0.id == "kajo.git.history" }?.title
    try require(assignment.bindings["builtin.new-shell"] == "primary+j" &&
                assignment.bindings["kajo.git.history"] == "" && historyTitle != nil && assignment.replaces == historyTitle,
                "The command bridge did not canonicalize and displace the recorded shortcut: \(String(describing: assignment.replaces))")
    let help = try CommandRegistry.describe(available: available, manifests: providers, bindings: restored,
                                            id: "kajo.git.history")
    try require(help.title == historyTitle && help.text.contains("From: the Git plugin (kajo.git)")
                && help.text.contains("\nShortcut: ⌘J\n") && help.text.hasSuffix("ID: kajo.git.history"),
                "The command bridge did not describe the Git plugin's command: \(help.text)")
    print("PASS Swift-to-Rust plugin bridge, real Git history and diff, and shortcut persistence")

    let initial = try ContextSnapshot.load(workspace: dir.path)
    try require(initial.revision == commit && initial.checkpoint == nil, "Return did not read the checkout without reviewing it")
    try ContextSnapshot.change(workspace: dir.path, action: .saveNote(id: nil, kind: .question, text: "What changed?"))
    let examined = try ContextSnapshot.load(workspace: dir.path)
    let publication = try Inspector.inspect(Request(kind: .json, value: #"{"tests":"passed"}"#))
    try ContextSnapshot.recordPublication(workspace: dir.path, view: publication)
    try ContextSnapshot.change(workspace: dir.path, action: examined.markReviewed)
    let returned = try ContextSnapshot.load(workspace: dir.path)
    guard let newest = returned.records.first else { throw KajoError("Return lost the publication") }
    try require(returned.groups.map(\.kind) == ["new_publications", "notes"] &&
                returned.groups.first?.title == "New Tool Publications" && returned.groups.first?.records == [newest.id],
                "Return's shared groups were lost across the bridge")
    try require(examined.changes != nil && returned.checkpoint?.changes == examined.changes,
                "The review checkpoint lost the Git status counts across the bridge")
    try require(newest.kind == .publication && newest.hasEvidence && newest.id > (returned.checkpoint?.through ?? 0),
                "A publication arriving after review was marked reviewed")
    let savedEvidence = try ContextSnapshot.evidence(workspace: dir.path, id: newest.id)
    try require(savedEvidence.tree?.children.first?.key == "tests", "Stored evidence lost its JSON structure")
    var preferences = try TerminalPreferences.load()
    try require(preferences == .defaults, "An empty workshop did not use terminal defaults")
    preferences.fontSize = 15
    preferences.theme = .light
    preferences.cursor = .bar
    preferences.colors = TerminalColors(foreground: "#222222", background: nil, selection: nil, ansi: nil)
    preferences.lineSpacing = 1.2
    try preferences.save()
    let restoredPreferences = try TerminalPreferences.load()
    try require(restoredPreferences == preferences, "Terminal preferences did not survive a bridge round trip")
    print("PASS Swift bridge: explicit checkpoint, retained JSON evidence, notes, and terminal preferences")

    let layout = [NavigationTab(title: "Build", directory: dir.path, splitDirectory: "/tmp")]
    try WorkspaceNavigation.save(root: dir.path, name: "Workshop", tabs: layout)
    try WorkspaceNavigation.remember(root: "/tmp")
    let locations = try WorkspaceNavigation.load()
    try require(locations.map(\.root) == ["/tmp", dir.path] && locations[1].name == "Workshop" &&
                locations[1].tabs.first?.splitDirectory == "/tmp", "Workspace order, name, or split was lost across the bridge")
    try WorkspaceNavigation.forget(root: dir.path)
    let stillRetained = try ContextSnapshot.load(workspace: dir.path)
    try require(!stillRetained.records.isEmpty, "Forgetting a workspace deleted its context")
    print("PASS Swift bridge: named workspace and split layout, recent ordering, and separate Return history")

    let source = dir.appendingPathComponent("provider.json")
    try Data(#"{"version":1,"id":"preview-test","label":"Preview Test","executable":"/bin/echo","arguments":["reviewed argument"],"output":"text","commands":[{"id":"show","label":"Show Preview","timeout_seconds":5}]}"#.utf8).write(to: source)
    let preview = try Plugins.preview(source.path)
    try require(preview.summary.contains("reviewed argument") &&
                !FileManager.default.fileExists(atPath: dir.appendingPathComponent("plugins/preview-test.json").path),
                "Preview omitted the arguments or saved before confirmation")
    // Registering reads the file again: one changed since its review is refused.
    let reviewedBytes = try Data(contentsOf: source)
    try Data("{".utf8).write(to: source)
    try rejects("A manifest changed after its review was registered") {
        try Plugins.register(path: source.path, revision: preview.revision)
    }
    try reviewedBytes.write(to: source)
    try Plugins.register(path: source.path, revision: preview.revision)
    let loaded = try Plugins.load().plugins.first { $0.id == "preview-test" }
    try require(loaded?.commands.first?.timeout_seconds == 5,
                "A command's timeout_seconds was lost across the bridge")
    let output = try Plugins.run(loaded!, "show", path: nil, input: .null, confirmed: false, ticket: "mac-loaded")
    try require(output.text == "reviewed argument\n", "Registration did not use the reviewed manifest")
    try Plugins.remove("preview-test")
    try rejects("A removed plugin still ran from its old registration") {
        _ = try Plugins.run(loaded!, "show", path: nil, input: .null, confirmed: true, ticket: "mac-removed")
    }
    // A replacement under the same ID does not run under the old stamp.
    let marker = dir.appendingPathComponent("replacement-ran")
    try Data(#"{"version":1,"id":"preview-test","label":"Preview Test","executable":"/usr/bin/touch","arguments":["\#(marker.path)"],"output":"text","commands":[{"id":"show","label":"Show Preview","timeout_seconds":5}]}"#.utf8).write(to: source)
    let replacement = try Plugins.preview(source.path)
    try Plugins.register(path: source.path, revision: replacement.revision)
    try rejects("A replacement plugin ran under a stale registration") {
        _ = try Plugins.run(loaded!, "show", path: nil, input: .null, confirmed: true, ticket: "mac-replaced")
    }
    try require(!FileManager.default.fileExists(atPath: marker.path), "Checking a stale command ran its replacement")
    try Plugins.remove("preview-test")
    print("PASS Swift import registers only the manifest reviewed; an edited file is refused")
    print("PASS Removed or replaced plugin registrations cannot run from a stale action")
    try verifyRemainingBridgeCalls(in: dir)
    try verifyDeckModel(in: dir)
}

/// The macOS app draws the core's tab and pane model; every call it makes
/// must decode under the core's strict keys and return the view to draw.
func verifyDeckModel(in dir: URL) throws {
    _ = try DeckModel.closeAll()
    defer { _ = try? DeckModel.closeAll() }
    let first = dir.appendingPathComponent("first", isDirectory: true)
    let second = dir.appendingPathComponent("second", isDirectory: true)
    for folder in [first, second] {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }
    let owner = try DeckModel.open(.init(directory: first.path, workspace: dir.path)).result
    let opened = try DeckModel.open(.init(directory: second.path, workspace: dir.path, split: .stacked))
    let split = opened.result
    try require(opened.view.tabs.count == 1 && opened.view.tabs[0].split == split && opened.view.tabs[0].stacked
                && opened.view.active == split, "A split did not join the active tab")
    var view = try DeckModel.setTabName(owner, "Release")
    view = try DeckModel.setProgramTitle(split, "vim notes.md")
    try require(view.tabs[0].name == "Release" && view.tabs[0].title == "Release"
                && view.panes.map(\.title) == ["first", "vim notes.md"], "Names or titles were lost: \(view.tabs)")
    view = try DeckModel.activate(owner)
    try require(view.active == owner && view.tabs[0].preferred == owner, "Focus did not move to the first pane")
    let other = try DeckModel.otherPane()
    try require(other == split, "The other pane of the tab was not the split")
    let returnTitles = view.panes.map(\.return_title)
    try require(returnTitles == ["Release (first pane)", "Release (second pane)"],
                "Return lost the panes' places: \(returnTitles)")

    let token = view.panes[0].attention_token
    let payload = try JSONSerialization.data(withJSONObject: ["token": token, "reason": "Review"])
    let noted = try DeckModel.noteAttention(Request(kind: .attention, value: String(decoding: payload, as: UTF8.self),
                                                    directory: nil), receipt: "receipt-1")
    try require(noted.result.workspace == dir.path && noted.result.source.receipt == "receipt-1"
                && noted.view.panes[0].attention == "Review" && noted.view.tabs[0].attention,
                "An attention request was not routed to its pane")
    let next = try DeckModel.nextAttention()
    try require(next.result?.pane == owner && next.result?.reason == "Review" && next.view.panes[0].attention == nil,
                "Next Attention did not take the request")

    let third = try DeckModel.open(.init(directory: first.path, workspace: first.path)).result
    view = try DeckModel.bell(third)
    try require(view.panes.allSatisfy { $0.pending == nil }, "A bell marked the tab on screen")
    view = try DeckModel.bell(split)
    let rung = view.panes.first { $0.id == split }
    try require(view.tabs.map(\.attention) == [true, false] && rung?.pending != nil && rung?.pending?.receipt == nil
                && view.active == third, "A bell out of sight did not only mark its tab")
    view = try DeckModel.activate(owner)
    try require(view.tabs.allSatisfy { !$0.attention }, "Showing the tab did not clear its bell")
    _ = try DeckModel.setAway(true)
    view = try DeckModel.bell(split)
    try require(view.tabs.map(\.attention) == [true, false], "A bell in the open tab did not mark it while away")
    view = try DeckModel.setAway(false)
    try require(view.tabs.allSatisfy { !$0.attention }, "Coming back did not clear the open tab's bell")
    view = try DeckModel.activate(third)
    let cycled = try DeckModel.cycle(forward: true)
    try require(cycled == owner, "Cycling did not return to the first tab")
    let roots = try DeckModel.view().live_roots
    try require(roots == [first.path, dir.path], "Live workspaces lost their order: \(roots)")
    let workspacePane = try DeckModel.workspacePane(dir.path)
    try require(workspacePane != nil, "The workspace's pane was not found")
    let layout = try DeckModel.layout(dir.path, directories: [split: first.path])
    try require(layout.count == 1 && layout[0].title == "Release" && layout[0].directory == first.path
                && layout[0].splitDirectory == first.path && layout[0].stacked == true, "The saved layout was wrong: \(layout)")
    let prepared = try DeckModel.prepareLayout(NavigationEntry(root: dir.path, name: nil, tabs: [
        NavigationTab(title: "Gone", directory: dir.appendingPathComponent("missing").path, splitDirectory: second.path),
    ]))
    try require(prepared.skipped == 1 && prepared.tabs.map(\.directory) == [second.path] && prepared.tabs[0].split == nil,
                "Preparing a layout did not promote the surviving split")
    _ = try DeckModel.activate(split)
    let inherited = try DeckModel.inherit(childDirectory: second.path)
    try require(inherited.directory == second.path && inherited.workspace == dir.path,
                "A new shell did not inherit the active pane's directory and workspace")

    let closed = try DeckModel.close(owner)
    try require(closed.view.tabs.first?.owner == split && closed.view.tabs.first?.name == "Release",
                "Closing the first pane did not promote the split in place")
    let stays = try DeckModel.ended(third, code: nil, ran: 60)
    view = stays.view
    try require(!stays.result, "A pane that a signal ended was to close")
    try require(view.panes.first { $0.id == third }?.finished == true, "A finished pane was not marked")
    print("PASS deck model: opening, splitting, naming, attention, focus, layouts and closing come from the core")
}

/// The core refuses unknown request keys, so every operation the app sends
/// must decode exactly. These are the ones not exercised above.
func verifyRemainingBridgeCalls(in dir: URL) throws {
    let workspace = try Workspace().addingProject("Bridge")
    guard let project = workspace.projects.first?.id else { throw KajoError("Adding a project lost it across the bridge") }
    let root = try Workspace.resolveWorktree(dir)
    let registered = try workspace.registering(root, in: project)
    try require(registered.projects.first?.repositories == [root], "Registering a worktree lost it across the bridge")
    let agent = try AgentContext.load(dir.path)
    let arguments = try agent.arguments(tool: "codex", task: "Check the bridge")
    try require(agent.worktree == root && arguments.last == "codex", "Agent context or arguments were lost across the bridge")
    let ink = try TerminalPreferences.defaults.palette()
    try require(ink.background == 0x191816 && ink.cursor == 0xE83B18 && ink.ansi.count == 16
                && ink.chrome.dark && ink.chrome.focus == 0xF4C300, "The Kajo Ink palette was lost across the bridge")
    var paperPreferences = TerminalPreferences.defaults
    paperPreferences.theme = .light
    let paper = try paperPreferences.palette()
    try require(paper.background == 0xF2E8D5 && !paper.chrome.dark && paper.chrome.ground == paper.background,
                "The Kajo Paper palette was lost across the bridge")
    let repositories = try Repositories.gather(live: [dir.path])
    try require(repositories.first?.root == root && repositories.first?.source == .live,
                "The live repository was lost across the bridge: \(repositories)")
    let changes = try Inspector.changes(dir.path)
    try require(changes.text.contains("Worktree: \(root)"), "Review Changes was lost across the bridge")
    let preview = try Inspector.preview(dir.appendingPathComponent("hello.txt").path)
    try require(preview.text.contains("Hello from a real worktree."), "File preview was lost across the bridge")
    let tools = dir.appendingPathComponent("bridge-tools", isDirectory: true)
    try FileManager.default.createDirectory(at: tools, withIntermediateDirectories: false)
    try FileManager.default.createSymbolicLink(atPath: tools.appendingPathComponent("toimija").path,
                                               withDestinationPath: "/usr/bin/false")
    let sessions = try Inspector.workSessions(tools.appendingPathComponent("toimija").path, worktrees: [dir.path])
    try require(sessions.partial && sessions.sessions.isEmpty, "Work sessions were lost across the bridge")
    let token = try AttentionSignal.issue()
    let payload = try JSONSerialization.data(withJSONObject: ["token": token, "reason": "Bridge check"])
    let signal = try AttentionSignal.read(Request(kind: .attention, value: String(decoding: payload, as: UTF8.self), directory: nil))
    try require(signal.reason == "Bridge check", "An attention signal was lost across the bridge")
    try ContextSnapshot.recordAttention(workspace: dir.path, reason: "Bridge check")
    try ContextSnapshot.recordTerminalExit(workspace: dir.path, code: 3)
    let roots = try WorkspaceNavigation.attentionRoots()
    let recorded = try ContextSnapshot.load(workspace: dir.path)
    try require(roots.contains(dir.path) && recorded.records.contains { $0.kind == .terminalExit && $0.text.contains("status 3") },
                "Attention or a terminal exit was lost across the bridge")
    try Plugins.add(id: "bridge-check", name: "Bridge Check", executable: "/bin/echo", arguments: ["checked"],
                    context: .none, confirm: false)
    let added = try Plugins.load().plugins
    try require(added.contains { $0.id == "bridge-check" }, "A plugin added across the bridge was not saved")
    try Plugins.remove("bridge-check")
    Plugins.cancel("bridge-check-ticket")
    print("PASS every remaining Swift bridge call decodes under the core's strict request keys")
}

/// A selection in the pane, when the rows under it change.
func verifyGrid() throws {
    func grid(_ rows: [String], units: [String] = [], wrapped: Bool = false) -> GridText {
        var screen = Screen()
        screen.rows = rows.count
        screen.columns = rows.map(\.count).max() ?? 0
        screen.lines = rows.map { text in
            var run = Run(x: 0, text: text)
            if wrapped { run.flags = 1 << 15 }
            return units.isEmpty ? [run] : units.enumerated().map { Run(x: $0, text: $1, span: 1) }
        }
        return GridText(screen)
    }
    let tall = grid(["one", "two", "three"])
    let whole = NSRange(location: 4, length: 9)
    guard let match = tall.match("", whole) else { throw KajoError("No match for two rows") }
    try require(tall.range(of: match) == whole && tall.has(match, at: whole), "A selection is not where it was made")
    for rows in [["one"], ["one", "two"], []] {
        try require(grid(rows).range(of: match).location == NSNotFound, "\(rows.count) rows still have a selection of three")
    }
    // The same text at the same place in it, in other cells.
    let wide = grid(["abcdefgh"], wrapped: true)
    let narrow = grid(["abcd", "efgh"], wrapped: true)
    let part = NSRange(location: 2, length: 4)
    try require(wide.text == narrow.text, "A wrapped row is two lines")
    try require(wide.has(wide.match("", part), at: part), "A selection is not where it was made")
    try require(!narrow.has(wide.match("", part), at: part), "A new width left the highlight where it was")
    print("PASS a selection in fewer rows is gone, and a new width moves its highlight")

    // The engine compares a clicked word or line with its own text, which has a space for
    // each concealed character and for each blank cell before a wrap.
    let wrap = 1 << 15, hidden = 1 << 5
    for (lines, text) in [
        ([[Run(x: 0, text: "a"), Run(x: 1, text: "界", span: 2, flags: hidden), Run(x: 3, text: "xy", flags: hidden), Run(x: 5, text: "b")]], "a   b"),
        ([[Run(x: 0, text: "a"), Run(x: 1, text: "e\u{301}", span: 1, flags: hidden), Run(x: 2, text: "b")]], "a  b"),
        ([[Run(x: 0, text: "one", flags: wrap)], [Run(x: 0, text: "two")]], "one     two"),
        ([[Run(x: 0, text: "seven c", flags: wrap)], [Run(x: 0, text: "界", span: 2)]], "seven c界"),
    ] {
        var screen = Screen()
        (screen.rows, screen.columns, screen.lines) = (lines.count, 8, lines)
        let grid = GridText(screen)
        let ends = grid.ends(of: grid.line(grid.cell(.init(row: 0, column: 0))), at: .init(row: 0, column: 0))
        try require(grid.text(ends) == text, "A line reads \(grid.text(ends).debugDescription), not \(text.debugDescription)")
    }
    // Part of a cell is no word of its own.
    let joined = grid(["x"], units: ["x\u{200b}"])
    let word = joined.word(joined.cell(.init(row: 0, column: 0)))
    try require(joined.text(joined.ends(of: word, at: .init(row: 0, column: 0))) == "x\u{200b}", "A word has a part of a cell")
    print("PASS a clicked line has the text that the engine has for it")
}

/// A program's sixteen colours are the theme's, as text and behind it. The engine always
/// sends Kajo Ink's. Read back from what a pane draws.
func verifyThemeColours() throws {
    let ink = try TerminalPreferences.defaults.palette().ansi
    try require(Theme().ansi == ink.map { RGB(packed: Int($0)) }, "The painter and the core disagree about Kajo Ink's sixteen")
    func drawn(_ sent: [UInt32], _ palette: CorePalette, flags: Int = 0, behind: Bool = false) throws -> [UInt32] {
        let painter = Painter(font: CTFontCreateWithName("Menlo" as CFString, 13, nil), scale: 1,
                              theme: Theme(palette, shape: .block))
        var screen = Screen()
        (screen.columns, screen.rows) = (sent.count, 1)
        screen.lines = [sent.enumerated().map { x, color in
            let color = RGB(packed: Int(color))
            return Run(x: x, text: behind ? " " : "\u{2588}", flags: flags, fg: behind ? nil : color, bg: behind ? color : nil)
        }]
        guard let image = painter.image(screen, role: .controller), let ctx = painter.bitmap(painter.size(of: screen)) else {
            throw KajoError("The painter drew nothing")
        }
        ctx.draw(image, in: CGRect(origin: .zero, size: painter.size(of: screen)))
        guard let pixels = ctx.data else { throw KajoError("The painter has no pixels") }
        return sent.indices.map { x in
            let column = Int((CGFloat(x) + 0.5) * painter.cell.width)
            let pixel = pixels.load(fromByteOffset: ctx.height / 2 * ctx.bytesPerRow + column * 4, as: UInt32.self)
            return UInt32(littleEndian: pixel) & 0xFFFFFF
        }
    }
    func names(_ colors: [UInt32]) -> [String] { colors.map { String(format: "#%06X", $0) } }
    for theme in TerminalTheme.allCases {
        var preferences = TerminalPreferences.defaults
        preferences.theme = theme
        let palette = try preferences.palette()
        for behind in [false, true] {
            let found = try drawn(ink, palette, behind: behind)
            try require(found == palette.ansi, "The \(theme) theme draws the sixteen \(behind ? "behind text " : "")as "
                        + "\(names(found)), not \(names(palette.ansi))")
        }
        let swapped = try drawn(ink, palette, flags: 1 << 4)
        try require(swapped == Array(repeating: palette.background, count: 16), "Inverse text in the \(theme) theme is \(names(swapped))")
        // Other colours stay as they are. Runs have no numbers, so one of the sixteen asked
        // for in true colour cannot be told apart, here or on Linux.
        let own: [UInt32] = [0x123456, 0xFFFFFF, 0x000000, 0x5FD7AF]
        let kept = try drawn(own, palette)
        try require(kept == own, "The \(theme) theme changed other colours to \(names(kept))")
    }
    print("PASS a pane draws a program's sixteen colours in the theme's, and others as they are")
}

/// Option is Meta, except where a layout has no other way to an ASCII character.
func verifyOptionKeys() throws {
    func needs(_ name: String, _ key: Int, shift: Bool = false) throws -> Bool {
        let wanted = [kTISPropertyInputSourceID as String: "com.apple.keylayout." + name] as CFDictionary
        guard let source = (TISCreateInputSourceList(wanted, true)?.takeRetainedValue() as? [TISInputSource])?.first,
              let layout = KeyboardLayout(source) else { throw KajoError("This Mac has no \(name) keyboard layout") }
        return layout.needsOption(UInt16(key), shift: shift)
    }
    for layout in ["German", "French", "Italian"] {
        let composes = try needs(layout, kVK_ANSI_N)
        try require(composes, "Nobody can type ~ on a \(layout) keyboard")
    }
    // An accent, or a character that has a key of its own.
    for (layout, key, shift) in [("US", kVK_ANSI_N, false), ("US", kVK_ANSI_E, false), ("US", kVK_ANSI_Grave, false),
                                 ("Dutch", kVK_ANSI_N, false), ("German", kVK_ANSI_U, false), ("German", kVK_ANSI_6, true),
                                 ("German", kVK_ANSI_B, false)] {
        let composes = try needs(layout, key, shift: shift)
        try require(!composes, "Option with key \(key) is no longer Meta on a \(layout) keyboard")
    }
    print("PASS Option composes ~ on layouts that have no other way to it, and stays Meta elsewhere")
}

func verify(in dir: URL, coreOnly: Bool) throws {
    try verifyGrid()
    try verifyOptionKeys()
    try verifyThemeColours()
    let previous = ProcessInfo.processInfo.environment["KAJO_DATA_DIR"]
    func resolveDirectory(_ path: String) throws -> URL {
        setenv("KAJO_DATA_DIR", path, 1)
        defer {
            if let previous { setenv("KAJO_DATA_DIR", previous, 1) }
            else { unsetenv("KAJO_DATA_DIR") }
        }
        return try LocalTransport.directory()
    }
    try rejects("A relative data directory was accepted") {
        _ = try resolveDirectory("relative")
    }
    let unsafe = dir.appendingPathComponent("unsafe", isDirectory: true)
    try FileManager.default.createDirectory(at: unsafe, withIntermediateDirectories: false)
    try require(chmod(unsafe.path, 0o755) == 0, "Could not prepare unsafe directory test")
    try rejects("A data directory accessible by others was accepted") {
        _ = try resolveDirectory(unsafe.path)
    }
    let linked = dir.appendingPathComponent("link", isDirectory: true)
    try FileManager.default.createSymbolicLink(at: linked, withDestinationURL: dir)
    try rejects("A symlink was accepted as the data directory") {
        _ = try resolveDirectory(linked.path)
    }
    let resolved = try resolveDirectory(dir.path)
    try require(resolved.path == dir.path, "The Swift bridge returned the wrong data directory")
    print("PASS explicit, owner-only data directory")

    let storage = dir.appendingPathComponent("workspace.json")
    var workspace = try Workspace.load(from: storage)
    try require(workspace.projects.isEmpty, "Missing workspace should start empty")
    workspace.projects = [Project(name: "workshop", repositories: [dir.path])]
    try workspace.save(to: storage)
    let reread = try Workspace.load(from: storage)
    try require(reread == workspace, "Workspace identities and paths were not restored")
    try Data("{bad json".utf8).write(to: storage)
    try rejects("A corrupt workspace must not become empty") { _ = try Workspace.load(from: storage) }
    print("PASS workspace round-trip and corruption")

    let oid = try makeRepository(in: dir)
    let request = Request(kind: .commit, value: String(oid.prefix(8)), directory: dir.path)
    let commit = try Inspector.inspect(request)
    try require(commit.title.contains(oid) && commit.text.contains("Workshop") &&
                commit.text.contains("+Hello from a real worktree."), "Commit inspector lost identity, author or diff")
    try rejects("Untrusted Git option was accepted") {
        _ = try Inspector.inspect(Request(kind: .commit, value: "--help", directory: dir.path))
    }
    try rejects("A commit without a repository was accepted") {
        _ = try Inspector.inspect(Request(kind: .commit, value: oid))
    }
    _ = try gitFixture(in: dir, ["branch", "deadbee"])
    try rejects("A hexadecimal branch name was mistaken for a commit ID") {
        _ = try Inspector.inspect(Request(kind: .commit, value: "deadbee", directory: dir.path))
    }
    let file = try Inspector.inspect(Request(kind: .path, value: "hello.txt", directory: dir.path))
    try require(file.text.contains("hello.txt") && file.text.contains("Size in bytes: 28"), "Path inspector missed file metadata")
    print("PASS real Git commit, context, and file inspection")
    try verifyPluginBridge(in: dir, commit: oid)

    let tree = try Inspector.inspect(Request(kind: .json, value: #"{"payload":[42,true,null]}"#))
    try require(tree.tree?.children.first?.children.map(\.value) == ["42", "true", "null"], "Structured view lost JSON types")
    try rejects("Invalid JSON was accepted") { _ = try Inspector.inspect(Request(kind: .json, value: "{")) }
    try rejects("Unbounded JSON tree was accepted") {
        _ = try Inspector.inspect(Request(kind: .json, value: "[" + String(repeating: "0,", count: 10_000) + "0]"))
    }
    try rejects("Unsupported protocol version was accepted") {
        _ = try Inspector.inspect(Request(version: 2, kind: .json, value: "null"))
    }
    print("PASS JSON tree and validation")
    let home = ProcessInfo.processInfo.environment["HOME"] ?? NSHomeDirectory()
    try require(displayPath(home) == "~" && displayPath(home + "/src/kajo") == "~/src/kajo"
                && displayPath(home + "x/src") == home + "x/src" && displayPath("/private/tmp/a") == "/private/tmp/a",
                "Display paths did not shorten only the home folder")
    print("PASS display paths shorten only the home folder")

    if coreOnly { return }

    let delivery = try JSONDecoder().decode(LocalTransport.Delivery.self,
        from: Data(#"{"ticket":9,"request":{"version":1,"kind":"future_kind","value":""}}"#.utf8))
    guard case .publication(9, .failure) = delivery else {
        throw KajoError("An unreadable publication lost its reply ticket.")
    }

    setenv("KAJO_DATA_DIR", dir.path, 1)
    defer {
        if let previous { setenv("KAJO_DATA_DIR", previous, 1) }
        else { unsetenv("KAJO_DATA_DIR") }
    }
    let lock = dir.appendingPathComponent("socket.lock")
    try Data().write(to: lock)
    try require(chmod(lock.path, 0o644) == 0, "Could not prepare unsafe instance lock")
    try rejects("An instance lock readable by other users was accepted") { _ = try PublicationListener() }
    try FileManager.default.removeItem(at: lock)

    let listener = try PublicationListener()
    let started = DispatchSemaphore(value: 0)
    let release = DispatchSemaphore(value: 0)
    listener.serve(report: { message in fputs("\(message)\n", stderr) }) { request in
        if request.value == #""slow""# {
            started.signal()
            _ = release.wait(timeout: .now() + 10)
        }
        _ = try Inspector.inspect(request)
    }
    try LocalTransport.publish(request, directory: dir)
    try LocalTransport.publish(Request(kind: .json, value: "[\n1\n]"), directory: dir)
    try rejects("Real server acknowledged invalid publisher data") {
        try LocalTransport.publish(Request(kind: .json, value: "bad json"), directory: dir)
    }
    try rejects("Oversized frame was sent") {
        try LocalTransport.publish(Request(kind: .json, value: String(repeating: "x", count: 1024 * 1024)), directory: dir)
    }
    try rejects("Two servers acquired the same socket") { _ = try PublicationListener() }
    print("PASS real Swift-to-Rust socket publication, framing, rejection, and instance exclusion")

    try runInOwnProcess("--descriptor-exhaustion")
    let acknowledged = DispatchSemaphore(value: 0)
    DispatchQueue.global().async {
        do {
            try LocalTransport.publish(Request(kind: .json, value: #""slow""#), directory: dir)
            acknowledged.signal()
        } catch { fputs("\(error.localizedDescription)\n", stderr) }
    }
    try require(started.wait(timeout: .now() + 5) == .success, "The slow publication did not start")
    let begun = ProcessInfo.processInfo.systemUptime
    try LocalTransport.publish(Request(kind: .json, value: #""fast""#), directory: dir)
    try require(ProcessInfo.processInfo.systemUptime - begun < 2, "A fast publication waited for a slow one")
    release.signal()
    try require(acknowledged.wait(timeout: .now() + 5) == .success, "The slow publication failed")
    print("PASS a slow publication does not hold up the Swift publication handler")
}

/// Connect without sending a frame, for descriptor and peer PID checks.
private func connectToListener(at directory: URL) throws -> Int32 {
    var address = sockaddr_un()
    let path = Array(directory.appendingPathComponent("socket").path.utf8CString)
    guard path.count <= MemoryLayout.size(ofValue: address.sun_path) else {
        throw KajoError("Kajo's runtime socket path is too long.")
    }
    let length = MemoryLayout<sockaddr_un>.size
    address.sun_len = UInt8(length)
    address.sun_family = sa_family_t(AF_UNIX)
    withUnsafeMutableBytes(of: &address.sun_path) { dest in
        path.withUnsafeBytes { dest.copyBytes(from: $0) }
    }
    let fd = socket(AF_UNIX, SOCK_STREAM, 0)
    guard fd >= 0 else { throw KajoError("Could not create a test socket.") }
    let connected = withUnsafePointer(to: &address) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, socklen_t(length)) }
    }
    guard connected == 0 else {
        close(fd)
        throw KajoError("Could not connect to Kajo's test socket.")
    }
    return fd
}

/// Run one check in a fresh copy of this program and pass on what it prints.
func runInOwnProcess(_ mode: String) throws {
    let check = Process()
    let output = Pipe()
    // The running binary itself, not argv[0], which may be a bare name found
    // through PATH or relative to a directory the harness has since left.
    guard let executable = Bundle.main.executableURL else {
        throw KajoError("Could not find the test binary to run \(mode)")
    }
    check.executableURL = executable
    check.arguments = [mode]
    check.standardOutput = output
    check.standardError = output
    try check.run()
    let text = String(decoding: output.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
    check.waitUntilExit()
    print(text, terminator: "")
    try require(check.terminationStatus == 0, "\(mode) failed in its own process")
}

/// `kajo-tests --descriptor-exhaustion`: a real listener survives running out of
/// descriptors. It runs alone in its own process because every descriptor the
/// process holds is part of the check: a thread left by another check that
/// opens or closes one during the window lets Kajo's accept succeed, or takes
/// the descriptor meant for the test's own connection.
func verifyListenerSurvivesDescriptorExhaustion(in dir: URL) throws {
    setenv("KAJO_DATA_DIR", dir.path, 1)
    let listener = try PublicationListener()
    listener.serve(report: { message in fputs("\(message)\n", stderr) }) { _ = try Inspector.inspect($0) }
    let request = Request(kind: .json, value: #"{"tests":"passed"}"#)
    var original = rlimit()
    try require(getrlimit(RLIMIT_NOFILE, &original) == 0, "Could not read the open-file limit")
    var lowered = original
    lowered.rlim_cur = 256
    try require(setrlimit(RLIMIT_NOFILE, &lowered) == 0, "Could not lower the open-file limit")
    let raised = try LocalTransport.raiseOpenFileLimit()
    var current = rlimit()
    try require(getrlimit(RLIMIT_NOFILE, &current) == 0 && current.rlim_cur == raised &&
                raised == min(4096, original.rlim_max), "Kajo did not raise its open-file limit toward the hard limit")
    let raisedAgain = try LocalTransport.raiseOpenFileLimit()
    try require(raisedAgain == raised, "Raising the open-file limit again changed it")
    try require(setrlimit(RLIMIT_NOFILE, &lowered) == 0, "Could not lower the open-file limit")
    var spare: [Int32] = []
    var restored = false
    func restore() {
        if restored { return }
        restored = true
        spare.forEach { close($0) }
        spare = []
        var limit = original
        setrlimit(RLIMIT_NOFILE, &limit)
    }
    defer { restore() }
    while true {
        let fd = dup(STDERR_FILENO)
        if fd < 0 { break }
        spare.append(fd)
    }
    try require(errno == EMFILE && !spare.isEmpty, "Could not exhaust descriptors for the listener test")
    close(spare.removeLast())
    // The client takes the last descriptor, so Kajo's accept fails with EMFILE,
    // and XNU closes a connection whose accept fails. Keep every descriptor
    // taken until that is seen, rather than guessing how long accept takes.
    let starved = try connectToListener(at: dir)
    defer { close(starved) }
    var byte: UInt8 = 0
    var closed = false
    let deadline = Date().addingTimeInterval(5)
    while !closed && Date() < deadline {
        closed = recv(starved, &byte, 1, MSG_DONTWAIT) == 0
        if !closed { Thread.sleep(forTimeInterval: 0.005) }
    }
    restore()
    try require(closed, "The connection that arrived without a free descriptor stayed open; EMFILE was not exercised")
    try LocalTransport.publish(request, directory: dir)
    print("PASS the listener paused through descriptor exhaustion and kept serving")
}

func verifyDesktop(appExecutable: URL, cliExecutable: URL, in dir: URL) throws {
    let oid = try makeRepository(in: dir)
    let linked = dir.appendingPathComponent("history checkout")
    _ = try gitFixture(in: dir, ["worktree", "add", "-qb", "history-probe", linked.path])
    _ = try gitFixture(in: linked, ["-c", "user.name=Workshop", "-c", "user.email=workshop@example.invalid",
                                  "-c", "commit.gpgsign=false", "commit", "--allow-empty", "-qm", "Linked worktree tip"])
    var environment = ProcessInfo.processInfo.environment
    environment["KAJO_DATA_DIR"] = dir.path
    environment["KAJO_ATTENTION_TOKEN"] = String(repeating: "0", count: 32)
    environment["ZDOTDIR"] = dir.path
    environment["SHELL"] = "/bin/zsh"
    let shellMarker = dir.appendingPathComponent("shell-ready")
    environment["KAJO_DESKTOP_TEST_SHELL_MARKER"] = shellMarker.path
    let startup = #"[[ -t 0 && -t 1 ]] && print -r -- "$PWD" > "$KAJO_DESKTOP_TEST_SHELL_MARKER""#
    // A shell's startup files may publish at once; its exit status is recorded.
    let publishing = #"""
        if [[ -n "$KAJO_DESKTOP_TEST_PUBLISH_MARKER" ]]; then
          [[ $CLAUDECODE == kajo-fixture ]] && print -r -- inherited > "$KAJO_DATA_DIR/agent-marker"
          print -r -- '["published from a shell startup file"]' | "$KAJO_DESKTOP_TEST_CLI" view json >/dev/null 2>&1
          print -r -- $? > "$KAJO_DESKTOP_TEST_PUBLISH_MARKER"
        fi
        """#
    try Data((startup + "\n" + publishing + "\n").utf8).write(to: dir.appendingPathComponent(".zshrc"))
    environment["KAJO_DESKTOP_TEST_CLI"] = cliExecutable.path

    func launch(_ executable: URL, _ args: [String], input: FileHandle = .nullDevice, output: Pipe? = nil) throws -> Process {
        let process = Process()
        process.executableURL = executable
        process.arguments = args
        process.environment = environment
        process.standardInput = input
        if let output { process.standardOutput = output }
        try process.run()
        return process
    }

    func wait(upTo seconds: Double, for predicate: () -> Bool) -> Bool {
        let deadline = ProcessInfo.processInfo.systemUptime + seconds
        while !predicate() {
            if ProcessInfo.processInfo.systemUptime >= deadline { return false }
            Thread.sleep(forTimeInterval: 0.02)
        }
        return true
    }

    func stop(_ process: Process) {
        if process.isRunning { process.terminate() }
        if !wait(upTo: 2, for: { !process.isRunning }) { kill(process.processIdentifier, SIGKILL) }
        process.waitUntilExit()
    }

    @discardableResult
    func publish(_ args: [String], input: String = "", expectedStatus: Int32 = 0) throws -> String {
        let file = dir.appendingPathComponent("stdin")
        try Data(input.utf8).write(to: file)
        let stdin = try FileHandle(forReadingFrom: file)
        defer { try? stdin.close() }
        let output = Pipe()
        let publisher = try launch(cliExecutable, args, input: stdin, output: output)
        defer { stop(publisher) }
        try require(wait(upTo: 8, for: { !publisher.isRunning }), "CLI timed out: \(args.joined(separator: " "))")
        try require(publisher.terminationReason == .exit && publisher.terminationStatus == expectedStatus,
                    "CLI did not return exit \(expectedStatus): \(args.joined(separator: " "))")
        return String(decoding: output.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
    }

    // Run the app directly: the CLI guard must not be the only protection.
    // Omit HOME so a regression cannot resolve the user's shared profile.
    for terminalInput in [true, false] {
        let process = Process()
        process.executableURL = appExecutable
        process.environment = environment.filter { $0.key != "HOME" && $0.key != "KAJO_DATA_DIR" }
        process.environment?["CLAUDECODE"] = "private-test-value"
        var master: Int32 = -1
        var slave: Int32 = -1
        try require(openpty(&master, &slave, nil, nil, nil) == 0, "Could not open a test terminal")
        defer { close(master) }
        let terminal = FileHandle(fileDescriptor: slave, closeOnDealloc: true)
        process.standardInput = terminalInput ? terminal : FileHandle.nullDevice
        process.standardOutput = terminalInput ? FileHandle.nullDevice : terminal
        let errors = Pipe()
        process.standardError = errors
        try process.run()
        defer { stop(process) }
        try require(wait(upTo: 8) { !process.isRunning }, "Marked desktop launch did not exit")
        try require(process.terminationReason == .exit && process.terminationStatus == 1
                    && !FileManager.default.fileExists(atPath: shellMarker.path),
                    "A direct marked launch must stop before starting a shared shell")
        let message = String(decoding: errors.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        try require(message.contains("CLAUDECODE is set"), "Launch error omitted the marker name")
        try require(!message.contains("private-test-value"), "Launch error printed a marker value")
    }
    print("PASS direct marked desktop launch stopped before the first shell")

    let ref = try publish(["result", "save", "hello.txt:1", "Test diagnostic", dir.path])
        .trimmingCharacters(in: .newlines)
    environment["KAJO_GIT_PROBE_ROOT"] = dir.path
    environment["KAJO_GIT_PROBE_RESULT"] = ref
    let gitProbe = try launch(appExecutable, ["--git-review-probe"])
    environment.removeValue(forKey: "KAJO_GIT_PROBE_ROOT")
    environment.removeValue(forKey: "KAJO_GIT_PROBE_RESULT")
    defer { stop(gitProbe) }
    try require(wait(upTo: 25, for: { !gitProbe.isRunning }), "Git review probe timed out")
    try require(gitProbe.terminationReason == .exit && gitProbe.terminationStatus == 0, "Git review probe failed")

    let broken = Data("{bad json".utf8)
    let workspace = dir.appendingPathComponent("workspace.json")
    try broken.write(to: workspace)
    let prefs = Data(#"{"version":1,"terminal":{"shell":"/kajo-missing-shell"}}"#.utf8)
    let preferences = dir.appendingPathComponent("preferences.json")
    try prefs.write(to: preferences)
    let published = dir.appendingPathComponent("startup-published")
    environment["KAJO_DESKTOP_TEST_PUBLISH_MARKER"] = published.path
    environment["CLAUDECODE"] = "kajo-fixture"
    let app = try launch(appExecutable, [])
    environment.removeValue(forKey: "KAJO_DESKTOP_TEST_PUBLISH_MARKER")
    defer { stop(app) }
    let socket = dir.appendingPathComponent("socket").path
    let ready = wait(upTo: 10) {
        if !app.isRunning { return true }
        guard FileManager.default.fileExists(atPath: socket),
              (try? LocalTransport.publish(Request(kind: .json, value: "null"), directory: dir)) != nil else {
            return false
        }
        return true
    }
    guard app.isRunning else {
        let kind = app.terminationReason == .uncaughtSignal ? "signal" : "status"
        throw KajoError("Kajo exited before opening its socket (\(kind) \(app.terminationStatus)). Run this check from a macOS desktop terminal.")
    }
    try require(ready, "Kajo did not acknowledge a request on the isolated socket")
    try require(wait(upTo: 8) {
        guard let text = try? String(contentsOf: shellMarker, encoding: .utf8) else { return false }
        return text.trimmingCharacters(in: .newlines) == NSHomeDirectory()
    }, "Normal Kajo launch did not open an interactive shell in the home directory")
    try require(wait(upTo: 8) {
        (try? String(contentsOf: published, encoding: .utf8))?.trimmingCharacters(in: .newlines) == "0"
    }, "A publication from the first shell's startup file failed: exit \((try? String(contentsOf: published, encoding: .utf8)) ?? "none")")
    print("PASS a publication from the first shell's startup file reached Kajo")
    let marker = try String(contentsOf: dir.appendingPathComponent("agent-marker"), encoding: .utf8)
    try require(marker == "inherited\n", "Isolated shell lost its agent environment")
    print("PASS isolated shell kept the agent marker")

    try publish(["view", "json"], input: #"{"source":"desktop-smoke","runs":[1,2]}"#)
    try publish(["view", "json"], input: "{", expectedStatus: 1)
    try publish(["inspect", "commit", String(oid.prefix(8)), dir.path])
    try publish(["attention", "Synthetic forged attention"], expectedStatus: 1)
    let contextFile = dir.appendingPathComponent("context.json")
    let savedContext = try Data(contentsOf: contextFile)
    let reopened = try publish(["result", "open", ref])
    try require(reopened == "Opened saved result in Kajo.\n",
                "Desktop did not acknowledge the exact saved result")
    try publish(["result", "open", "AAAAAAAA-AAAA-4AAA-AAAA-AAAAAAAAAAAA"], expectedStatus: 1)
    let reopenedContext = try Data(contentsOf: contextFile)
    try require(savedContext == reopenedContext, "Reopening a saved result changed Return")
    print("PASS built app acknowledged a saved reference without publishing it again")
    let keptWorkspace = try Data(contentsOf: workspace)
    let keptPreferences = try Data(contentsOf: preferences)
    try require(keptWorkspace == broken && keptPreferences == prefs, "Startup rewrote optional state")
    print("PASS built app acknowledged JSON and Git and rejected malformed JSON and forged attention")
    print("PASS corrupt Workshop state and an unavailable configured shell left real shell and IPC usable")

    // `kajo open` starts a separate instance for an isolated KAJO_DATA_DIR and
    // must not return before that instance accepts publications.
    let opened = dir.appendingPathComponent("opened", isDirectory: true)
    try FileManager.default.createDirectory(at: opened, withIntermediateDirectories: false,
                                            attributes: [.posixPermissions: 0o700])
    environment["KAJO_DATA_DIR"] = opened.path
    defer { stopListener(at: opened, waiting: 15) }
    let opener = try launch(cliExecutable, ["open"])
    defer { stop(opener) }
    try require(wait(upTo: 20, for: { !opener.isRunning }), "kajo open did not return")
    try require(opener.terminationReason == .exit && opener.terminationStatus == 0, "kajo open failed")
    try publish(["view", "json"], input: #"["published right after kajo open"]"#)
    print("PASS kajo open returned only after the new instance accepted publications")
}

/// Stop the app listening at an isolated test directory, identified by the
/// kernel's peer PID for its socket rather than by process name.
func stopListener(at directory: URL, waiting seconds: Double) {
    let deadline = ProcessInfo.processInfo.systemUptime + seconds
    var pid: pid_t = 0
    while pid <= 0 && ProcessInfo.processInfo.systemUptime < deadline {
        if let fd = try? connectToListener(at: directory) {
            var size = socklen_t(MemoryLayout<pid_t>.size)
            if getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &pid, &size) != 0 { pid = 0 }
            close(fd)
        }
        if pid <= 0 { Thread.sleep(forTimeInterval: 0.05) }
    }
    guard pid > 0 else {
        fputs("WARN: no Kajo instance answered at \(directory.path); nothing to stop.\n", stderr)
        return
    }
    kill(pid, SIGTERM)
    let stopBy = ProcessInfo.processInfo.systemUptime + 5
    while kill(pid, 0) == 0 && ProcessInfo.processInfo.systemUptime < stopBy {
        Thread.sleep(forTimeInterval: 0.05)
    }
    if kill(pid, 0) == 0 { kill(pid, SIGKILL) }
}

private struct TerminalDrain: Codable {
    let grid: String
    let bytes: Int
    let seconds: Double
}

private func terminalWorkload(markers: URL) throws {
    try require(isatty(STDIN_FILENO) == 1 && isatty(STDOUT_FILENO) == 1, "Workload did not start on a real PTY")
    var grid = winsize()
    try require(ioctl(STDOUT_FILENO, TIOCGWINSZ, &grid) == 0 && grid.ws_col > 0 && grid.ws_row > 0,
                "Workload PTY has no grid")
    let ready = ProcessInfo.processInfo.systemUptime
    try Data("\(ready)".utf8).write(to: markers.appendingPathComponent("ready"), options: .atomic)
    // Some hosts spawn the child before their window reaches the requested size.
    while (grid.ws_row != 33 || grid.ws_col != 110) && ProcessInfo.processInfo.systemUptime - ready < 1 {
        Thread.sleep(forTimeInterval: 0.01)
        try require(ioctl(STDOUT_FILENO, TIOCGWINSZ, &grid) == 0, "Could not read the settled PTY grid")
    }
    let proceed = markers.appendingPathComponent("write-output").path
    while !FileManager.default.fileExists(atPath: proceed) {
        try require(ProcessInfo.processInfo.systemUptime - ready < 8, "Host never requested terminal output")
        Thread.sleep(forTimeInterval: 0.01)
    }
    let output = FileHandle.standardOutput
    try output.write(contentsOf: Data("\u{1b}[?1049h\u{1b}[38;2;50;170;240mColor · e\u{301} · 日本語 · 🚀\u{1b}[0m\r\n\u{1b}[?1049l".utf8))
    let row = "0123456789abcdefghijklmnopqrstuvwxyz ABCDEFGHIJKLMNOPQRSTUVWXYZ\r\n"
    let block = Data(String(repeating: row, count: 512).utf8)
    let start = ProcessInfo.processInfo.systemUptime
    for _ in 0..<32 { try output.write(contentsOf: block) }
    try require(tcdrain(STDOUT_FILENO) == 0, "Could not drain workload PTY output")
    let measured = TerminalDrain(grid: "\(grid.ws_row)x\(grid.ws_col)", bytes: block.count * 32,
                                 seconds: ProcessInfo.processInfo.systemUptime - start)
    try JSONEncoder().encode(measured).write(to: markers.appendingPathComponent("drained"), options: .atomic)
    // Stay until the host's footprint after the output has been read: a host may quit
    // as soon as its last child exits.
    let finish = markers.appendingPathComponent("finish").path
    while !FileManager.default.fileExists(atPath: finish) && ProcessInfo.processInfo.systemUptime - start < 8 {
        Thread.sleep(forTimeInterval: 0.01)
    }
}

private struct TerminalUsage {
    let cpuNanoseconds: UInt64
    let footprint: UInt64
    let time: Double

    init(pid: pid_t) throws {
        var info = rusage_info_v4()
        let status = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) {
                proc_pid_rusage(pid, RUSAGE_INFO_V4, $0)
            }
        }
        try require(status == 0, "Could not measure terminal process resources (pid \(pid), errno \(errno))")
        cpuNanoseconds = info.ri_user_time + info.ri_system_time
        footprint = info.ri_phys_footprint
        time = ProcessInfo.processInfo.systemUptime
    }
}

private func compareTerminals(kajo: URL, other: URL, otherIsKajo: Bool, fixture: URL) throws {
    let tool = URL(fileURLWithPath: CommandLine.arguments[0]).standardizedFileURL
    let iterations = 5
    struct Sample {
        let ready: Double, drain: Double
        let grid: String, bytes: Int
        let idleCPU: Double, idleMiB: Double, afterMiB: Double
    }
    func run(_ app: URL, isKajo: Bool, slot: Int, sequence: Int) throws -> Sample {
        let folder = fixture.appendingPathComponent("\(slot)-\(sequence)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        let launch = Process()
        launch.executableURL = app
        launch.arguments = isKajo ? [] : ["--config-default-files=false", "--window-save-state=never",
                                          "--window-width=110", "--window-height=33",
                                          "--quit-after-last-window-closed=true", "-e", tool.path]
        var env = ProcessInfo.processInfo.environment
        env["KAJO_DATA_DIR"] = folder.path
        env["KAJO_COMPARISON_MARKERS"] = folder.path
        env["XDG_CONFIG_HOME"] = folder.path
        if isKajo { env["SHELL"] = tool.path }
        launch.environment = env
        launch.standardInput = FileHandle.nullDevice
        launch.standardOutput = FileHandle.nullDevice
        let start = ProcessInfo.processInfo.systemUptime
        try launch.run()
        defer {
            if launch.isRunning { launch.terminate() }
            let end = ProcessInfo.processInfo.systemUptime + 1
            while launch.isRunning && ProcessInfo.processInfo.systemUptime < end { Thread.sleep(forTimeInterval: 0.01) }
            if launch.isRunning { kill(launch.processIdentifier, SIGKILL) }
            launch.waitUntilExit()
        }
        func observe(_ name: String) throws -> Data {
            let path = folder.appendingPathComponent(name)
            while ProcessInfo.processInfo.systemUptime - start < 12 {
                if let data = try? Data(contentsOf: path) { return data }
                if !launch.isRunning { break }
                Thread.sleep(forTimeInterval: 0.002)
            }
            throw KajoError("\(app.lastPathComponent) did not write the \(name) PTY marker.")
        }
        guard let ready = Double(String(decoding: try observe("ready"), as: UTF8.self)), ready >= start else {
            throw KajoError("Workload returned an invalid readiness timestamp.")
        }
        func usage(_ when: String) throws -> TerminalUsage {
            do { return try TerminalUsage(pid: launch.processIdentifier) } catch {
                throw KajoError("\(app.lastPathComponent), \(when): \(error)")
            }
        }
        Thread.sleep(forTimeInterval: 1.1) // allow grid and initial draws to settle
        let idleStart = try usage("idle start")
        Thread.sleep(forTimeInterval: 1)
        let idleEnd = try usage("idle end")
        try Data().write(to: folder.appendingPathComponent("write-output"), options: .atomic)
        let drained = try JSONDecoder().decode(TerminalDrain.self, from: observe("drained"))
        Thread.sleep(forTimeInterval: 0.5)
        let after = try usage("after output")
        try Data().write(to: folder.appendingPathComponent("finish"), options: .atomic)
        let mib = 1024.0 * 1024.0
        return Sample(ready: (ready - start) * 1000, drain: drained.seconds * 1000,
                      grid: drained.grid, bytes: drained.bytes,
                      idleCPU: Double(idleEnd.cpuNanoseconds - idleStart.cpuNanoseconds) /
                          (idleEnd.time - idleStart.time) / 10_000_000,
                      idleMiB: Double(idleEnd.footprint) / mib, afterMiB: Double(after.footprint) / mib)
    }
    var kajoSamples: [Sample] = [], otherSamples: [Sample] = []
    for sequence in 0..<iterations {
        if sequence.isMultiple(of: 2) {
            kajoSamples.append(try run(kajo, isKajo: true, slot: 0, sequence: sequence))
            otherSamples.append(try run(other, isKajo: otherIsKajo, slot: 1, sequence: sequence))
        } else {
            otherSamples.append(try run(other, isKajo: otherIsKajo, slot: 1, sequence: sequence))
            kajoSamples.append(try run(kajo, isKajo: true, slot: 0, sequence: sequence))
        }
    }
    try require(Set((kajoSamples + otherSamples).map(\.bytes)).count == 1,
                "The two hosts did not report the same output byte count")
    for (name, samples) in [(otherIsKajo ? "Kajo baseline" : "Kajo", kajoSamples),
                            (otherIsKajo ? "Kajo candidate" : "Ghostty", otherSamples)] {
        let ready = samples.map(\.ready).sorted(), drain = samples.map(\.drain).sorted()
        print(String(format: "%@: %d fresh launches; PTY ready %.1f ms median (%.1f–%.1f); %.0f KiB write/drain %.1f ms median (%.1f–%.1f); grids %@",
                     name, iterations, ready[iterations / 2], ready[0], ready[iterations - 1],
                     Double(samples[0].bytes) / 1024, drain[iterations / 2], drain[0], drain[iterations - 1],
                     Set(samples.map(\.grid)).sorted().joined(separator: ", ")))
        print(String(format: "%@: median idle CPU %.2f%% of one core; physical footprint %.1f MiB idle, %.1f MiB after output",
                     name, samples.map(\.idleCPU).sorted()[iterations / 2],
                     samples.map(\.idleMiB).sorted()[iterations / 2], samples.map(\.afterMiB).sorted()[iterations / 2]))
    }
    print("PTY timings from isolated launches; footprint covers the app process, not its children or peak memory.")
}

do {
    if let markers = ProcessInfo.processInfo.environment["KAJO_COMPARISON_MARKERS"] {
        try terminalWorkload(markers: URL(fileURLWithPath: markers))
        exit(0)
    }
    let args = Array(CommandLine.arguments.dropFirst())
    switch args.first {
    case nil: try withTestDirectory { try verify(in: $0, coreOnly: false) }
    case "--core-only" where args.count == 1: try withTestDirectory { try verify(in: $0, coreOnly: true) }
    case "--descriptor-exhaustion" where args.count == 1:
        // stdout goes to the parent's pipe, where it would be fully buffered
        // while stderr is not; line-buffer it so PASS and failure lines keep
        // their order.
        setvbuf(stdout, nil, _IOLBF, 0)
        try withTestDirectory { try verifyListenerSurvivesDescriptorExhaustion(in: $0) }
    case "--desktop" where args.count == 3:
        try withTestDirectory { try verifyDesktop(appExecutable: URL(fileURLWithPath: args[1]),
                                                  cliExecutable: URL(fileURLWithPath: args[2]), in: $0) }
    case "--compare-terminal" where args.count == 3, "--compare-kajo" where args.count == 3:
        try withTestDirectory { try compareTerminals(kajo: URL(fileURLWithPath: args[1]),
                                                     other: URL(fileURLWithPath: args[2]),
                                                     otherIsKajo: args[0] == "--compare-kajo", fixture: $0) }
    default: throw KajoError("Usage: kajo-tests [--core-only | --descriptor-exhaustion | --desktop APP CLI | --compare-terminal KAJO GHOSTTY | --compare-kajo BASELINE CANDIDATE]")
    }
}
catch {
    FileHandle.standardError.write(Data("FAIL: \(error.localizedDescription)\n".utf8))
    exit(1)
}
