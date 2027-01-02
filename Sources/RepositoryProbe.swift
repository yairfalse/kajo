import AppKit

/// `kajo --repository-probe`: drives the real app through Git Graph's repository
/// Projects, shell following, the palette overlay and a theme change.
/// With KAJO_PROBE_SNAPSHOTS=1 it pauses at each view and prints `SNAPSHOT <name>`
/// so a screenshot can be taken from outside; it never captures the screen itself.
/// KAJO_PROBE_IMAGES can instead render the Projects window to an absolute output folder.
/// Snapshot runs also stage a presentable scene (a larger window, named tabs and a
/// colour `git log`). KAJO_PROBE_REPOSITORIES may name a new directory in an
/// existing disposable folder, so paths read as `~/src/kajo-demo`.
extension KajoApp {
    @MainActor
    func runRepositoryProbe(_ window: NSWindow) {
        // Show the window without activating Kajo, so the probe never takes the
        // keyboard from whatever the person is typing in.
        window.orderFrontRegardless()
        Task { @MainActor in
            var result: Int32 = 0
            let fixture = URL(fileURLWithPath: "/private/tmp", isDirectory: true)
                .appendingPathComponent("kajo-repository-probe-\(UUID().uuidString)")
            do {
                try FileManager.default.createDirectory(at: fixture.appendingPathComponent("store"),
                                                        withIntermediateDirectories: true,
                                                        attributes: [.posixPermissions: 0o700])
                guard setenv("KAJO_DATA_DIR", fixture.appendingPathComponent("store").path, 1) == 0 else {
                    throw KajoError("Could not isolate the repository probe data directory.")
                }
                try await verifyRepositories(in: fixture, window: window)
            } catch {
                fputs("FAIL Kajo repository probe: \(error.localizedDescription)\n", stderr)
                result = 1
            }
            model.terminals.stopAll()
            try? FileManager.default.removeItem(at: fixture)
            exitDesktopProbe(result)
        }
    }

    @MainActor
    private func verifyRepositories(in fixture: URL, window: NSWindow) async throws {
        let snapshots = ProcessInfo.processInfo.environment["KAJO_PROBE_SNAPSHOTS"] == "1"
        let images = ProcessInfo.processInfo.environment["KAJO_PROBE_IMAGES"]
            .flatMap { $0.hasPrefix("/") ? URL(fileURLWithPath: $0, isDirectory: true) : nil }
        func snapshot(_ name: String) async {
            guard snapshots else { return }
            print("SNAPSHOT \(name)")
            fflush(stdout)
            try? await Task.sleep(for: .milliseconds(1600))
        }
        func waitFor(_ description: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            while !condition() {
                guard ContinuousClock.now < deadline else { throw KajoError("Timed out waiting for \(description).") }
                try await Task.sleep(for: .milliseconds(5))
            }
        }
        let parent: URL
        if let path = ProcessInfo.processInfo.environment["KAJO_PROBE_REPOSITORIES"] {
            guard path.hasPrefix("/") else { throw KajoError("Use an absolute demo directory.") }
            // Reserve the entire workspace before adding any demo repositories.
            let root = URL(fileURLWithPath: path, isDirectory: true)
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false,
                                                    attributes: [.posixPermissions: 0o700])
            parent = root.resolvingSymlinksInPath()
            // The probe types these paths as single-quoted arguments in an interactive shell.
            guard !parent.path.contains("'"), parent.path.rangeOfCharacter(from: .controlCharacters) == nil else {
                throw KajoError("Use a demo directory without quotes or control characters.")
            }
        } else {
            parent = fixture
        }
        func repository(_ name: String, _ history: [[String]]) throws -> String {
            let path = parent.appendingPathComponent(name).path
            try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: false)
            try FileManager.default.createDirectory(atPath: path + "/src", withIntermediateDirectories: false)
            for arguments in history {
                try Probe.gitFixture(in: URL(fileURLWithPath: path), arguments: arguments)
            }
            // Git and the process table report real paths (/private/tmp, not /tmp).
            guard let real = realpath(path, nil) else { throw KajoError("Could not resolve \(path).") }
            defer { free(real) }
            return String(cString: real)
        }

        func commit(_ message: String) -> [String] { ["commit", "-q", "--allow-empty", "-m", message] }
        let alpha = try repository("kajo-demo", [
            ["init", "-q", "-b", "main"], commit("Start the instrument"), commit("Speak through a red cursor block"),
            ["checkout", "-q", "-b", "palette"], commit("Draw the palette over the terminal"),
            commit("Return focus to the shell on Esc"), ["checkout", "-q", "main"], commit("Name the colour roles"),
            ["merge", "-q", "--no-ff", "palette", "-m", "Merge the palette overlay"],
            commit("Offer the repositories you work in"),
        ])
        let beta = try repository("field-notes", [
            ["init", "-q", "-b", "notes"], commit("Begin field notes"), commit("Note what changed while away"),
        ])
        let store = fixture.appendingPathComponent("store/navigation.json")
        let recent = try JSONSerialization.data(withJSONObject: [
            "version": 1, "entries": [["root": beta, "name": NSNull(), "tabs": []]],
        ])
        try recent.write(to: store)

        let deck = model.terminals
        guard let origin = deck.active else { throw KajoError("The probe shell did not open.") }
        try await waitFor("the probe shell") { origin.hasOutput }
        if images != nil {
            window.setContentSize(NSSize(width: 1180, height: 720))
            window.center()
        }
        if snapshots {
            window.setContentSize(NSSize(width: 1180, height: 720))
            window.center()
            origin.probeType("cd ~ && clear\r")
            try? await Task.sleep(for: .milliseconds(400))
        }
        guard (try? Workspace.resolveWorktree(URL(fileURLWithPath: origin.childDirectory ?? "/"))) == nil else {
            throw KajoError("The probe shell must start outside a Git repository.")
        }
        model.loadPlugins()
        try await waitFor("the bundled Git plugin") { model.pluginManifests.contains { $0.id == "kajo.git" } }
        try deck.openShell(directory: alpha + "/src", probe: true)
        guard let work = deck.active, work !== origin else { throw KajoError("A second tab did not open.") }
        try await waitFor("the repository shell") { work.hasOutput && work.childDirectory == alpha + "/src" }
        deck.activate(origin)
        deck.focus()
        model.splitTerminal(probe: true)
        try await waitFor("a split pane") { deck.visiblePanes.count == 2 }
        deck.activate(origin)
        deck.focus()
        if snapshots {
            deck.setTabName("kajo-demo", for: work)
            deck.setTabName("home", for: origin)
            deck.activate(work)
            deck.focus()
            work.probeType("cd .. && clear && git --no-pager log --oneline --graph --decorate --color=always\r")
            try? await Task.sleep(for: .milliseconds(600))
            model.probeOpenGitGraph()
            try await waitFor("Git Graph beside the shell") {
                model.probeGitGraphVisible && model.pluginPages.last?.reply.rows.isEmpty == false
            }
            await snapshot("hero")
            model.backToTerminal()
            try await waitFor("focus back after the hero") { !model.pluginVisible }
            deck.activate(origin)
            deck.focus()
        }
        await snapshot("tabs-and-split")

        // The workspace is not a checkout. Inspect it without changing shells.
        try FileManager.default.createDirectory(at: parent.appendingPathComponent(".toimija"),
                                                withIntermediateDirectories: false)
        try Data().write(to: parent.appendingPathComponent(".toimija/workspace.yaml"), options: .withoutOverwriting)
        origin.probeType("cd '\(parent.path)'\r")
        try await waitFor("the Projects shell") { origin.childDirectory == parent.path }
        // Other worktree commands still use the ordinary chooser, including
        // switching their repository from an open view.
        guard let (git, _) = model.probeGitGraph,
              let review = git.commands.first(where: { $0.id == "review" }) else {
            throw KajoError("Git review is missing from the test app.")
        }
        model.openPlugin(git, command: review)
        try await waitFor("the ordinary Git Review chooser") {
            model.paletteVisible && model.palette.mode == .repositories
        }
        guard model.palette.choices.map(\.title) == ["kajo-demo", "field-notes", "Choose Folder…"] else {
            throw KajoError("The worktree plugin chooser lost its live, recent or folder entry.")
        }
        model.palette.pending = model.palette.choices[0].action
        model.paletteVisible = false
        try await waitFor("ordinary Git Review") { model.pluginPages.last?.worktree == alpha }
        model.switchRepository()
        try await waitFor("the ordinary in-place switch") {
            model.paletteVisible && model.palette.mode == .repositories
        }
        model.palette.pending = model.palette.choices[1].action
        model.paletteVisible = false
        try await waitFor("ordinary Git Review in the second repository") {
            model.pluginPages.last?.worktree == beta && model.graph == nil
        }
        model.backToTerminal()
        try await waitFor("shell focus after the ordinary chooser") { window.firstResponder === origin.surface }
        model.probeOpenGitGraph()
        try await waitFor("Projects") {
            model.graph?.mode == .projects && model.graphProjects.map { Set($0.repositories.map(\.repository.root)) } == [alpha, beta]
        }
        guard !model.paletteVisible, window.firstResponder === origin.surface else {
            throw KajoError("Projects took the keyboard from the workspace shell.")
        }
        if let images {
            origin.probeType("PROMPT='demo %1~ %# '; clear\r")
            try await Task.sleep(for: .milliseconds(200))
            try renderWindow(window, to: images.appendingPathComponent("projects.png"))
        }
        await snapshot("repository-chooser")

        model.inspectGraphFolder(parent.path)
        try await waitFor("a non-Git folder stays in Projects with an error") {
            model.pluginError != nil && model.graph?.mode == .projects
        }
        model.inspectGraphFolder(alpha + "/src")
        try await waitFor("a chosen subfolder opens its checkout root") {
            model.graph?.path == alpha && model.pluginPages.last?.worktree == alpha
        }
        model.switchRepository()
        try await waitFor("Projects after choosing a subfolder") { model.graphProjects != nil }
        func searchField(in view: NSView) -> NSTextField? {
            if let field = view as? NSTextField, field.placeholderString == "Find a repository" { return field }
            return view.subviews.lazy.compactMap { searchField(in: $0) }.first
        }
        var field: NSTextField?
        try await waitFor("the native Projects search field") {
            field = window.contentView.flatMap(searchField(in:))
            return field != nil
        }
        guard let field, window.makeFirstResponder(field) else {
            throw KajoError("Could not focus Projects search before selecting a repository.")
        }
        model.pickGraph(alpha)
        try await waitFor("Git Graph for kajo-demo") {
            model.probeGitGraphVisible && model.pluginPages.last?.worktree == alpha
                && model.pluginPages.last?.reply.rows.isEmpty == false
        }
        guard model.pluginWantsFocus else {
            throw KajoError("Selecting a repository from Projects lost graph keyboard focus.")
        }
        print("PASS Kajo.app: Projects found both repositories and opened Git Graph without a chooser.")
        await snapshot("git-graph")

        // Reach a review in another repo without moving the shell.
        model.switchRepository()
        try await waitFor("Projects from Git Graph") { model.graphProjects?.repositories.count == 2 }
        model.pickGraph(beta, review: true)
        try await waitFor("Review in field-notes") {
            model.pluginPages.last?.worktree == beta && model.pluginPages.last?.reply.title == "Git: Review Worktree"
        }
        guard origin.childDirectory == parent.path, deck.active === origin else {
            throw KajoError("Review moved the workspace shell.")
        }
        deck.focus()
        origin.probeType("cd '\(alpha)/src'\r")
        try await waitFor("Git Graph to follow cd") {
            model.graph?.mode == .following && model.pluginPages.last?.worktree == alpha
        }
        guard window.firstResponder === origin.surface else {
            throw KajoError("Following Git Graph took the keyboard.")
        }
        model.pinGraph()
        origin.probeType("cd '\(beta)'\r")
        try await waitFor("cd with pinned Graph") { origin.childDirectory == beta }
        try await Task.sleep(for: .milliseconds(650))
        guard model.graph?.mode == .pinned, model.pluginPages.last?.worktree == alpha else {
            throw KajoError("A pinned Git Graph moved with the shell.")
        }
        model.resumeGraph()
        try await waitFor("Git Graph to resume") { model.pluginPages.last?.worktree == beta }
        deck.activate(work)
        deck.focus()
        try await waitFor("Git Graph to follow the focused tab") { model.pluginPages.last?.worktree == alpha }
        work.probeType("cd '\(parent.path)'\r")
        try await waitFor("Projects after leaving Git") { model.graph?.mode == .projects && model.graphProjects != nil }
        model.backToTerminal()
        try await waitFor("focus back in the current shell") {
            !model.pluginVisible && window.firstResponder === work.surface && deck.active === work
        }

        let stationary = parent.appendingPathComponent("stationary")
        try FileManager.default.createDirectory(at: stationary, withIntermediateDirectories: false)
        work.probeType("cd '\(stationary.path)'\r")
        try await waitFor("the stationary shell outside Git") { work.childDirectory == stationary.path }
        model.probeOpenGitGraph()
        try await waitFor("Projects in the stationary shell") { model.graph?.mode == .projects && model.graphProjects != nil }
        guard let activity = model.graph?.activityCaptured else {
            throw KajoError("Projects did not date its activity snapshot.")
        }
        model.refreshPlugin()
        try await waitFor("Refresh retakes the dated snapshot while still outside Git") {
            model.graph?.mode == .projects && model.graphProjects != nil && model.graph?.activityCaptured != activity
        }
        try Probe.gitFixture(in: stationary, arguments: ["init", "-q", "-b", "main"])
        try Probe.gitFixture(in: stationary, arguments: commit("Initialize in place"))
        try await waitFor("Git Graph recovers without a directory change") {
            model.graph?.mode == .following && model.pluginPages.last?.worktree == stationary.path
        }
        guard window.firstResponder === work.surface, work.childDirectory == stationary.path else {
            throw KajoError("Recovering Git Graph moved or took focus from the stationary shell.")
        }
        model.backToTerminal()

        // Hold the real registered plugin request open until we switch
        // between two terminals in the same checkout.
        origin.probeType("cd '\(alpha)'\r")
        work.probeType("cd '\(alpha)'\r")
        try await waitFor("both terminals in the same checkout") {
            origin.childDirectory == alpha && work.childDirectory == alpha
        }
        let switches = fixture.appendingPathComponent("store/disabled-plugins.json")
        guard mkfifo(switches.path, 0o600) == 0 else { throw KajoError("Could not hold the Graph request.") }
        defer { try? FileManager.default.removeItem(at: switches) }
        deck.activate(origin)
        deck.focus()
        model.probeOpenGitGraph()
        var writer: Int32 = -1
        try await waitFor("the Git Graph request reading the switch file") {
            writer = open(switches.path, O_WRONLY | O_NONBLOCK)
            return writer >= 0
        }
        let pipe = FileHandle(fileDescriptor: writer, closeOnDealloc: true)
        deck.activate(work)
        deck.focus()
        try pipe.write(contentsOf: Data(#"{"version":1}"#.utf8))
        try pipe.close()
        try await waitFor("the delayed graph reply") { model.pluginPages.last?.worktree == alpha }
        // Let the view process the completion's focus decision.
        try await Task.sleep(for: .milliseconds(150))
        guard window.firstResponder === work.surface else {
            throw KajoError("A late graph reply took the keyboard from the same-checkout tab.")
        }
        model.backToTerminal()
        try FileManager.default.removeItem(at: switches)

        // Restore the scene for the independent palette and theme checks below.
        origin.probeType("cd '\(parent.path)'\r")
        deck.activate(origin)
        deck.focus()
        print("PASS Kajo.app: Projects opens cross-repo review; Graph follows cd, tab focus and git init without reclaiming the keyboard.")

        // The palette is an overlay: it takes focus at once and gives it back on close.
        let paletteStart = ContinuousClock.now
        model.showCommands()
        try await waitFor("the command palette") { model.paletteVisible && window.firstResponder is NSTextView }
        let paletteFocus = ContinuousClock.now - paletteStart
        guard window.attachedSheet == nil else { throw KajoError("The palette opened as a sheet.") }
        model.palette.query = "graph"
        try await Task.sleep(for: .milliseconds(50))
        await snapshot("palette")
        model.paletteVisible = false
        try await waitFor("focus back in the shell after the palette") { window.firstResponder === origin.surface }
        let workspacesStart = ContinuousClock.now
        model.showWorkspaces()
        try await waitFor("the Workspaces picker") {
            model.workspaceNavigatorVisible && window.firstResponder is NSTextView && window.attachedSheet == nil
        }
        let workspacesFocus = ContinuousClock.now - workspacesStart
        await snapshot("workspaces")
        model.workspaceNavigatorVisible = false
        try await waitFor("focus back in the shell after Workspaces") { window.firstResponder === origin.surface }
        print("PASS Kajo.app: the command palette and Workspaces overlay the terminal without a sheet and restore shell focus.")
        print(String(format: "Palette search focused %.1f ms after ⌘K; Workspaces search focused %.1f ms after opening.",
                     Double(paletteFocus.components.attoseconds) / 1e15 + Double(paletteFocus.components.seconds) * 1000,
                     Double(workspacesFocus.components.attoseconds) / 1e15 + Double(workspacesFocus.components.seconds) * 1000))

        // The frame follows the terminal theme.
        var paper = deck.preferences
        paper.theme = .light
        deck.applyPreferences(paper)
        try await waitFor("the Paper theme") {
            window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .aqua
                && origin.probeBackground(0xF2E8D5)
                && InstrumentStyle.chrome.ground == 0xF2E8D5
        }
        await snapshot("paper-theme")
        if snapshots {
            model.showCommands()
            try await waitFor("the palette on Paper") { model.paletteVisible && window.firstResponder is NSTextView }
            await snapshot("paper-palette")
            model.paletteVisible = false
            try await waitFor("focus back after the Paper palette") { window.firstResponder === origin.surface }
            deck.activate(work)
            deck.focus()
            model.probeOpenGitGraph()
            try await waitFor("Git Graph on Paper") {
                model.probeGitGraphVisible && model.pluginPages.last?.reply.rows.isEmpty == false
            }
            await snapshot("paper-hero")
            model.backToTerminal()
            try await waitFor("Git Graph closed on Paper") { !model.pluginVisible }
            deck.activate(origin)
            deck.focus()
        }
        var ink = paper
        ink.theme = .kajo
        deck.applyPreferences(ink)
        try await waitFor("the Ink theme") {
            window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
                && origin.probeBackground(0x191816)
        }
        print("PASS Kajo.app: window appearance, chrome and open panes follow the terminal theme.")
        model.toggleReturn()
        try await waitFor("Return") { model.returnTarget != nil }
        await snapshot("return")
        model.backToTerminal()
    }
}
