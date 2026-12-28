import AppKit
import SwiftTerm

/// `kajo --workspace-probe`: recents, named workspaces, Previous, tab order and
/// restoring split layouts, in a disposable data directory.
extension KajoApp {
    func runWorkspaceProbe(_ window: NSWindow) {
        NSApplication.shared.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        Task { @MainActor in
            var result: Int32 = 0
            do {
                let fixture = URL(fileURLWithPath: "/private/tmp", isDirectory: true)
                    .appendingPathComponent("kajo-workspace-probe-\(UUID().uuidString)")
                try FileManager.default.createDirectory(at: fixture, withIntermediateDirectories: false,
                                                        attributes: [.posixPermissions: 0o700])
                defer { try? FileManager.default.removeItem(at: fixture) }
                guard setenv("KAJO_DATA_DIR", fixture.appendingPathComponent("store").path, 1) == 0 else {
                    throw KajoError("Could not isolate the workspace probe data directory.")
                }
                try await verifyWorkspaceNavigation(in: fixture, window: window)
            } catch {
                fputs("FAIL Kajo workspace probe: \(error.localizedDescription)\n", stderr)
                result = 1
            }
            model.terminals.stopAll()
            exitDesktopProbe(result)
        }
    }

    private func verifyWorkspaceNavigation(in fixture: URL, window: NSWindow) async throws {
        let deck = model.terminals
        let initial = try await WorkspaceNavigationIO.run { try WorkspaceNavigation.load() }
        let commands = KajoView(model: model, deck: deck).commands
        guard initial.isEmpty, let startup = deck.active,
              commands.contains(where: { $0.title == "Workspaces" }),
              let save = commands.first(where: { $0.title == "Save Workspace" }),
              let previous = commands.first(where: { $0.title == "Previous Workspace" }) else {
            throw KajoError("Startup created a recent entry, or the palette is missing workspace commands.")
        }
        func folder(_ name: String) throws -> String {
            let path = fixture.appendingPathComponent(name).path
            try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: false)
            return path
        }
        @MainActor
        func waitFor(_ description: @autoclosure () -> String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(5))
            while !condition() {
                guard ContinuousClock.now < deadline else { throw KajoError(description()) }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        let rootDirectory = try folder("starting-root")
        let root = TerminalDeck.workspaceKey(for: rootDirectory)
        let outside = try folder("elsewhere")
        let split = try folder("split-pane")
        let additional = try folder("additional-tab")
        let missing = try folder("soon-unavailable")
        let otherDirectory = try folder("other-workspace")
        let alternate = TerminalDeck.workspaceKey(for: otherDirectory)
        let alias = fixture.appendingPathComponent("alias")
        try FileManager.default.createSymbolicLink(at: alias, withDestinationURL: URL(fileURLWithPath: rootDirectory))
        try await model.openExplicitWorkspace(alias.path, worktreeOnly: false, probe: true)
        guard let first = deck.active, first.workspaceKey == root else {
            throw KajoError("Opening a folder alias did not use the canonical workspace key.")
        }
        try await waitFor("The initial workspace PTY did not start.") { first.hasOutput }
        let oldPID = first.shellPID
        first.probeType("cd ../elsewhere\r")
        try await waitFor("The real shell did not enter the external directory.") { first.childDirectory == outside }
        try deck.openShell(directory: split, probe: true, split: true, workspaceKey: root, stacked: true)
        guard let peer = deck.active else { throw KajoError("Could not open a live split.") }
        try await waitFor("The split shell did not start in its directory.") { peer.childDirectory == split }
        @MainActor
        func visiblyStacked(_ upper: NSView, _ lower: NSView) -> Bool {
            guard upper.window === window, lower.window === window,
                  !upper.isHiddenOrHasHiddenAncestor, !lower.isHiddenOrHasHiddenAncestor,
                  !upper.visibleRect.isEmpty, !lower.visibleRect.isEmpty else { return false }
            let top = upper.convert(upper.bounds, to: nil)
            let bottom = lower.convert(lower.bounds, to: nil)
            return top.midY > bottom.midY + 50 && abs(top.midX - bottom.midX) < 20
        }
        try await waitFor("Split Below did not place both live panes on the vertical axis.") {
            visiblyStacked(first.surface, peer.surface)
        }
        deck.setTabName("Primary", for: peer)
        try deck.openShell(directory: additional, probe: true, workspaceKey: root)
        guard let second = deck.active else { throw KajoError("Could not open the second workspace tab.") }
        deck.setTabName("Second", for: second)
        try await waitFor("The second tab did not start.") { second.hasOutput }
        try deck.openShell(directory: missing, probe: true, workspaceKey: root)
        guard let unavailable = deck.active else { throw KajoError("Could not open the unavailable-directory fixture tab.") }
        // Until the new process has changed its directory, it is in Kajo's.
        try await waitFor("The third shell did not start in its directory.") { unavailable.childDirectory == missing }
        deck.activate(second)
        guard let moveLeft = commands.first(where: { $0.title == "Move Tab Left" }),
              let moveRight = commands.first(where: { $0.title == "Move Tab Right" }) else {
            throw KajoError("The palette does not offer tab reordering.")
        }
        moveLeft.action()
        guard deck.tabs.filter({ $0.workspaceKey == root }).map(\.id) == [second.id, first.id, unavailable.id],
              deck.active === second, first.shellPID == oldPID else {
            throw KajoError("Moving the active tab reordered panes or replaced a running shell.")
        }
        moveRight.action()
        deck.activate(peer)
        save.action()
        guard let request = model.workspaceSaveRequest, request.root == root,
              request.tabs.count == 3, request.tabs[0].title == "Primary",
              request.tabs[0].directory == outside, request.tabs[0].splitDirectory == split, request.tabs[0].stacked == true,
              request.tabs[1].directory == additional, request.tabs[2].directory == missing else {
            throw KajoError("Save did not capture the tab names and real local directories.")
        }
        model.workspaceSaveRequest = nil
        try await WorkspaceNavigationIO.run {
            try WorkspaceNavigation.save(root: request.root, name: "Named Workspace", tabs: request.tabs)
        }
        try await model.openExplicitWorkspace(otherDirectory, worktreeOnly: false, probe: true)
        guard let other = deck.active, other.workspaceKey == alternate else {
            throw KajoError("The second workspace did not open.")
        }
        let count = deck.sessions.count
        previous.action()
        guard deck.active === peer, deck.sessions.count == count else {
            throw KajoError("Previous Workspace did not reuse the last focused live pane.")
        }
        previous.action()
        guard deck.active === other else { throw KajoError("Previous Workspace did not toggle back.") }
        let named = try await WorkspaceNavigationIO.run { try WorkspaceNavigation.load() }
        guard named.first?.root == alternate,
              let entry = named.first(where: { $0.name == "Named Workspace" && $0.root == root }) else {
            throw KajoError("The navigator did not preserve the saved name and recent order.")
        }
        try await model.openWorkspace(entry, probe: true)
        guard deck.active === peer, deck.sessions.count == count, first.shellPID == oldPID,
              first.childDirectory == outside else {
            throw KajoError("Opening a saved workspace replaced its live layout or process.")
        }
        print("PASS Kajo.app: explicit folder opens record canonical recents; Previous and named reopen reuse the live workspace.")

        for pane in [unavailable, second, peer, first] { deck.close(pane) }
        try FileManager.default.removeItem(atPath: missing)
        try await model.openWorkspace(entry, probe: true)
        let restoredTabs = deck.tabs.filter { $0.workspaceKey == root }
        guard let restored = deck.active, restored !== first, deck.visiblePanes.count == 2, deck.activeSplitIsStacked,
              let restoredPeer = deck.visiblePanes.last, restoredPeer !== peer,
              restored.id != restoredPeer.id,
              deck.visiblePanes.allSatisfy({ $0.workspaceKey == root }),
              restoredTabs.count == 2, restoredTabs.first === restored,
              restoredTabs.map({ deck.customTabName(for: $0) }) == ["Primary", "Second"],
              model.status == "Skipped 1 unavailable workspace pane." else {
            throw KajoError("Saved layout did not restore a named split with the original key and a missing-pane notice.")
        }
        // The tab shown started at the restore itself; the hidden tab waits until shown.
        guard restored.probeStarted, restoredPeer.probeStarted else {
            throw KajoError("Restoring a visible tab did not start both panes.")
        }
        try await waitFor("Both restored PTYs must start.") { restored.shellPID > 0 && restoredPeer.shellPID > 0 }
        let hiddenPID = restoredTabs[1].shellPID
        guard hiddenPID == 0, restoredTabs[1].processStartedAt == nil else {
            throw KajoError("A restore must start the tab it shows and leave the hidden tab (shell \(hiddenPID)) to start when shown.")
        }
        @MainActor
        func restoreFailure() -> String? {
            guard restored.hasOutput, restoredPeer.hasOutput, restored.childDirectory == outside,
                  restoredPeer.childDirectory == split, restored.shellPID != oldPID else {
                return "Restored terminals did not start fresh PTYs in the saved directories."
            }
            guard visiblyStacked(restored.surface, restoredPeer.surface) else {
                return "The restored split did not show both terminals on the vertical axis."
            }
            return window.firstResponder === restored.surface ? nil : "The restored primary pane did not receive focus."
        }
        try await waitFor(restoreFailure() ?? "Workspace restore timed out.") { restoreFailure() == nil }
        let restoredSecond = restoredTabs[1]
        deck.activate(restoredSecond)
        try await waitFor("The second restored tab did not start in its saved directory.") {
            restoredSecond !== second && restoredSecond.hasOutput && restoredSecond.childDirectory == additional
        }
        deck.activate(restored)
        model.toggleReturn()
        guard model.returnTarget?.workspace == root else {
            throw KajoError("Restored panes lost their Return workspace.")
        }
        deck.activate(other)
        model.toggleReturn()
        let alternateReturn = model.returnTarget
        model.previousWorkspace()
        guard alternateReturn?.workspace == alternate, model.returnTarget == nil else {
            throw KajoError("Return stayed open on a workspace that is no longer in front.")
        }
        deck.activate(other)
        model.toggleReturn()
        guard model.returnTarget?.workspace == alternate else {
            throw KajoError("Return did not follow the newly chosen workspace.")
        }
        model.toggleReturn()
        guard model.returnTarget == nil else { throw KajoError("Return did not close from its own command.") }
        model.toggleReturn()
        model.backToTerminal()
        guard deck.active === other else {
            throw KajoError("Closing Return switched back to the previous workspace.")
        }
        deck.activate(restored)
        let reason = "Workspace probe context"
        let context = try await WorkspaceNavigationIO.run {
            try ContextSnapshot.recordAttention(workspace: root, reason: reason)
            try WorkspaceNavigation.forget(root: root)
            return try ContextSnapshot.load(workspace: root)
        }
        let remaining = try await WorkspaceNavigationIO.run { try WorkspaceNavigation.load() }
        let needsAttention = try await WorkspaceNavigationIO.run { try WorkspaceNavigation.attentionRoots() }
        guard remaining.map(\.root) == [alternate], deck.liveWorkspaceRoots.contains(root),
              needsAttention == [root],
              deck.active === restored, !restored.finished,
              restored.childDirectory == outside, deck.sessions.contains(where: { $0 === startup }),
              context.records.contains(where: { $0.text == reason && $0.outstanding }) else {
            throw KajoError("Forgetting a saved layout changed Return history, unrelated recents or live terminals.")
        }
        print("PASS Kajo.app: tab reordering preserves the live PTY; fresh restore preserves the stacked split and skips missing directories. Forget preserves Return history.")
    }
}
