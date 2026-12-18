import AppKit

/// `kajo --views-probe`: opens each bundled plugin view on a disposable demo
/// repository (a merge, a tag, an unmerged branch and an agent's worktree):
/// Git Graph, and the Workflow plugin's Work, Proof Status, Knowledge and
/// Digest where their tools are installed. Each must open with rows. With
/// KAJO_PROBE_IMAGES set to an absolute folder, it also renders its own
/// window to `<view>.png` there, the way the window draws itself: it never
/// captures the screen, so it needs no screen-recording permission. Views
/// whose tool is not installed are skipped and said so. Knowledge and Digest
/// show the person's own data (their knowledge, their pull requests and
/// sessions), so their images are written only with KAJO_PROBE_PERSONAL=1.
extension KajoApp {
    @MainActor
    func runViewsProbe(_ window: NSWindow) {
        // Show the window without activating Kajo, so the probe never takes
        // the keyboard from whatever the person is typing in.
        window.orderFrontRegardless()
        Task { @MainActor in
            var result: Int32 = 0
            let fixture = URL(fileURLWithPath: "/private/tmp", isDirectory: true)
                .appendingPathComponent("kajo-views-probe-\(UUID().uuidString)")
            do {
                try FileManager.default.createDirectory(at: fixture.appendingPathComponent("store"),
                                                        withIntermediateDirectories: true,
                                                        attributes: [.posixPermissions: 0o700])
                guard setenv("KAJO_DATA_DIR", fixture.appendingPathComponent("store").path, 1) == 0 else {
                    throw KajoError("Could not isolate the views probe data directory.")
                }
                try await verifyViews(in: fixture, window: window)
            } catch {
                fputs("FAIL Kajo views probe: \(error.localizedDescription)\n", stderr)
                result = 1
            }
            model.terminals.stopAll()
            try? FileManager.default.removeItem(at: fixture)
            exitDesktopProbe(result)
        }
    }

    @MainActor
    private func verifyViews(in fixture: URL, window: NSWindow) async throws {
        let images = ProcessInfo.processInfo.environment["KAJO_PROBE_IMAGES"]
            .flatMap { $0.hasPrefix("/") ? URL(fileURLWithPath: $0, isDirectory: true) : nil }
        func waitFor(_ description: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(30))
            while !condition() {
                guard ContinuousClock.now < deadline else { throw KajoError("Timed out waiting for \(description).") }
                try await Task.sleep(for: .milliseconds(10))
            }
        }
        func git(_ directory: String, _ arguments: [String]) throws {
            let git = Process()
            git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
            git.currentDirectoryURL = URL(fileURLWithPath: directory)
            git.arguments = ["-c", "user.name=Kajo", "-c", "user.email=probe@example.invalid",
                             "-c", "commit.gpgsign=false"] + arguments
            try git.run()
            git.waitUntilExit()
            guard git.terminationStatus == 0 else { throw KajoError("git \(arguments.joined(separator: " ")) failed in the fixture.") }
        }
        func commit(_ message: String) -> [String] { ["commit", "-q", "--allow-empty", "-m", message] }

        // The demo repository: main with a merged branch and a tag, an
        // unmerged branch, an agent's worktree, and origin/main behind main.
        let parent = fixture.appendingPathComponent("src")
        try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
        guard let real = realpath(parent.path, nil) else { throw KajoError("Could not resolve the fixture.") }
        let root = String(cString: real)
        free(real)
        let repo = root + "/kajo-demo"
        let agent = root + "/agent-work"
        try FileManager.default.createDirectory(atPath: repo, withIntermediateDirectories: true)
        for step in [
            ["init", "-q", "-b", "main"], commit("Start the instrument"), commit("Speak through a red cursor block"),
            ["checkout", "-q", "-b", "palette"], commit("Draw the palette over the terminal"),
            commit("Return focus to the shell on Esc"), ["checkout", "-q", "main"], commit("Name the colour roles"),
            ["merge", "-q", "--no-ff", "palette", "-m", "Merge the palette overlay"], ["tag", "v0.2"],
            ["update-ref", "refs/remotes/origin/main", "HEAD"],
            ["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"],
            ["checkout", "-q", "-b", "feature/search"], commit("Index the scrollback"), commit("Search view"),
            ["checkout", "-q", "main"], ["worktree", "add", "-q", "-b", "agent/fix-paths", agent],
        ] {
            try git(repo, step)
        }
        for message in ["Canonicalise paths", "Test symlinked folders"] { try git(agent, commit(message)) }
        try git(repo, commit("Offer the repositories you work in"))

        window.setContentSize(NSSize(width: 1280, height: 800))
        window.center()
        let deck = model.terminals
        try deck.openShell(directory: repo, probe: true)
        try await waitFor("the demo repository's shell") {
            deck.active?.hasOutput == true && deck.active?.childDirectory == repo
        }
        deck.active?.probeType("clear && git --no-pager log --oneline -5\r")
        model.loadPlugins()
        // Git is bundled. Workflow may not be offered at all when none of
        // its tools is installed; each unavailable view reports a skip.
        try await waitFor("the bundled Git plugin") {
            model.pluginManifests.contains { $0.id == "kajo.git" }
        }

        let personalImages = ProcessInfo.processInfo.environment["KAJO_PROBE_PERSONAL"] == "1"
        /// Open one command, wait for its rows, render the window, close it.
        func show(_ pluginID: String, _ commandID: String, title: String, name: String,
                  personal: Bool = false) async throws {
            guard let provider = model.pluginManifests.first(where: { $0.id == pluginID }),
                  let command = provider.commands.first(where: { $0.id == commandID && !$0.hidden }) else {
                print("SKIP \(name): not offered here (its tool is not installed)")
                return
            }
            model.pluginError = nil
            model.openPlugin(provider, command: command)
            try await waitFor(name) {
                (model.pluginPages.last?.reply.title == title && model.pluginTicket == nil) || model.pluginError != nil
            }
            if let error = model.pluginError { throw KajoError("\(name): \(error)") }
            guard let reply = model.pluginPages.last?.reply, !reply.rows.isEmpty else {
                throw KajoError("\(name) opened with no rows.")
            }
            // A view of nothing but "Unknown" is its tool failing, not the view.
            if reply.rows.allSatisfy({ $0.label == "Unknown" }) {
                throw KajoError("\(name) could not read its tool: \(reply.rows.first?.detail ?? "")")
            }
            if commandID == "proof", !reply.rows.contains(where: { row in
                row.label == "main" && row.actions.contains { $0.command == "commit-proof" }
            }) {
                throw KajoError("\(name) did not show proof status for the demo repository’s main branch.")
            }
            // Let SwiftUI lay out and draw the rows before rendering.
            try await Task.sleep(for: .milliseconds(700))
            if let images, !personal || personalImages {
                try renderWindow(window, to: images.appendingPathComponent("\(name).png"))
            } else if images != nil {
                print("NOTE \(name): its image holds your own data; set KAJO_PROBE_PERSONAL=1 to write it")
            }
            print("PASS Kajo.app: \(name) opened with \(reply.rows.count) rows\(reply.partial == nil ? "" : ", partial")")
            fflush(stdout)
            model.closePlugin()
            try await waitFor("\(name) to close") { !model.pluginVisible }
        }
        try await show("kajo.git", "history", title: "Git: History", name: "git-graph")
        try await show("kajo.workflow", "work", title: "Toimija: Work", name: "work")
        try await show("kajo.workflow", "proof", title: "Sykli: Proof Status", name: "proof-status")
        try await show("kajo.workflow", "knowledge", title: "Ohjaa: Knowledge", name: "knowledge", personal: true)
        try await show("kajo.workflow", "digest", title: "Vessa: Digest", name: "digest", personal: true)
    }
}

/// Render `window` as it draws itself, title bar included, to a PNG at
/// `url`. Only this window's own views are drawn: never the screen.
@MainActor
func renderWindow(_ window: NSWindow, to url: URL) throws {
    guard let view = window.contentView?.superview ?? window.contentView,
          let image = view.bitmapImageRepForCachingDisplay(in: view.bounds) else {
        throw KajoError("The window has no view to render.")
    }
    view.cacheDisplay(in: view.bounds, to: image)
    guard let png = image.representation(using: .png, properties: [:]) else {
        throw KajoError("The window did not render to PNG.")
    }
    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    try png.write(to: url)
}
