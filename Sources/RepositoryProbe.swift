import AppKit

/// `kajo --repository-probe`: drives the real app through Git Graph's repository
/// chooser, the palette overlay and a theme change, in disposable fixtures.
/// With KAJO_PROBE_SNAPSHOTS=1 it pauses at each view and prints `SNAPSHOT <name>`
/// so a screenshot can be taken from outside; it never captures the screen itself.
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
            exit(result)
        }
    }

    @MainActor
    private func verifyRepositories(in fixture: URL, window: NSWindow) async throws {
        let snapshots = ProcessInfo.processInfo.environment["KAJO_PROBE_SNAPSHOTS"] == "1"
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
        func repository(_ name: String) throws -> String {
            let path = fixture.appendingPathComponent(name).path
            try FileManager.default.createDirectory(atPath: path + "/src", withIntermediateDirectories: true)
            for arguments in [["init", "-q", "-b", "main"],
                              ["commit", "-q", "--allow-empty", "-m", "Start \(name)"],
                              ["commit", "-q", "--allow-empty", "-m", "Shape \(name)"]] {
                let git = Process()
                git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
                git.currentDirectoryURL = URL(fileURLWithPath: path)
                git.arguments = ["-c", "user.name=Kajo", "-c", "user.email=probe@example.invalid",
                                 "-c", "commit.gpgsign=false"] + arguments
                try git.run()
                git.waitUntilExit()
                guard git.terminationStatus == 0 else { throw KajoError("git \(arguments[0]) failed in the fixture.") }
            }
            // Git and the process table report real paths (/private/tmp, not /tmp).
            guard let real = realpath(path, nil) else { throw KajoError("Could not resolve \(path).") }
            defer { free(real) }
            return String(cString: real)
        }

        let alpha = try repository("alpha")
        let beta = try repository("beta")
        let store = fixture.appendingPathComponent("store/navigation.json")
        let recent = try JSONSerialization.data(withJSONObject: [
            "version": 1, "entries": [["root": beta, "name": NSNull(), "tabs": []]],
        ])
        try recent.write(to: store)

        let deck = model.terminals
        guard let origin = deck.active else { throw KajoError("The probe shell did not open.") }
        try await waitFor("the probe shell") { origin.hasOutput }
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
        await snapshot("tabs-and-split")

        // From a shell outside any repository, Git Graph lists the repositories in use.
        model.openGitGraph()
        try await waitFor("the repository chooser") { model.paletteVisible && model.palette.mode == .repositories }
        let titles = model.palette.choices.map(\.title)
        guard titles == ["alpha", "beta", "Choose Folder…"] else {
            throw KajoError("The chooser offered \(titles), not the live then recent repositories.")
        }
        guard model.palette.choices[0].detail.hasPrefix("main"),
              model.palette.choices[0].detail.hasSuffix("Open in a shell"),
              model.palette.choices[1].detail.hasSuffix("Recent") else {
            throw KajoError("Repository details did not name the branch and source: \(model.palette.choices.map(\.detail))")
        }
        try await waitFor("palette focus") { window.firstResponder is NSTextView }
        await snapshot("repository-chooser")
        model.palette.pending = model.palette.choices[0].action
        model.paletteVisible = false
        try await waitFor("Git Graph for alpha") {
            model.gitGraphVisible && model.pluginPages.last?.worktree == alpha
                && model.pluginPages.last?.reply.rows.isEmpty == false
        }
        print("PASS Kajo.app: Git Graph outside a repository offers live then recent repositories and opens the choice.")
        await snapshot("git-graph")

        // Inside Git Graph, switch to another repository without leaving it.
        model.switchGitGraphRepository()
        try await waitFor("the chooser from Git Graph") { model.paletteVisible && model.palette.mode == .repositories }
        guard let second = model.palette.choices.first(where: { $0.title == "beta" }) else {
            throw KajoError("The chooser from Git Graph did not list beta.")
        }
        model.palette.pending = second.action
        model.paletteVisible = false
        try await waitFor("Git Graph for beta") { model.gitGraphVisible && model.pluginPages.last?.worktree == beta }
        model.closePlugin()
        try await waitFor("focus back in the originating shell") {
            !model.pluginVisible && window.firstResponder === deck.active?.terminal && deck.active === origin
        }
        print("PASS Kajo.app: Git Graph switches repositories in place and Esc returns to the originating shell.")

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
        try await waitFor("focus back in the shell after the palette") { window.firstResponder === origin.terminal }
        let workspacesStart = ContinuousClock.now
        model.showWorkspaces()
        try await waitFor("the Workspaces picker") {
            model.workspaceNavigatorVisible && window.firstResponder is NSTextView && window.attachedSheet == nil
        }
        let workspacesFocus = ContinuousClock.now - workspacesStart
        await snapshot("workspaces")
        model.workspaceNavigatorVisible = false
        try await waitFor("focus back in the shell after Workspaces") { window.firstResponder === origin.terminal }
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
                && origin.terminal.nativeBackgroundColor == NSColor(rgb: 0xF2E8D5)
                && InstrumentStyle.chrome.ground == 0xF2E8D5
        }
        await snapshot("paper-theme")
        if snapshots {
            model.showCommands()
            try await waitFor("the palette on Paper") { model.paletteVisible && window.firstResponder is NSTextView }
            await snapshot("paper-palette")
            model.paletteVisible = false
            try await waitFor("focus back after the Paper palette") { window.firstResponder === origin.terminal }
        }
        var ink = paper
        ink.theme = .kajo
        deck.applyPreferences(ink)
        try await waitFor("the Ink theme") {
            window.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
                && origin.terminal.nativeBackgroundColor == NSColor(rgb: 0x191816)
        }
        print("PASS Kajo.app: window appearance, chrome and open panes follow the terminal theme.")
        model.toggleReturn()
        try await waitFor("Return") { model.returnTarget != nil }
        await snapshot("return")
        model.closeReturn()
    }
}
