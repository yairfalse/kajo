import AppKit
import SwiftTerm

/// `kajo --git-review-probe`: Git Graph and Review Changes in a linked worktree,
/// Return and plugin refresh.
extension KajoApp {
    func runGitReviewProbe() {
        Task { @MainActor in
            guard let root = ProcessInfo.processInfo.environment["KAJO_GIT_PROBE_ROOT"] else { exit(2) }
            do {
                guard let window else { throw KajoError("Kajo did not open a window.") }
                try await verifyGitReviewVisibility(root, window: window)
                model.terminals.stopAll()
                exitDesktopProbe(0)
            } catch {
                fputs("FAIL: \(error.localizedDescription)\n", stderr)
                model.terminals.stopAll()
                exitDesktopProbe(1)
            }
        }
    }

    private func verifyGitReviewVisibility(_ root: String, window: NSWindow) async throws {
        let linked = try Workspace.resolveWorktree(URL(fileURLWithPath: root).appendingPathComponent("history checkout"))
        try model.terminals.openShell(worktree: root, probe: true)
        try model.terminals.openShell(worktree: root, probe: true, split: true)
        guard let origin = model.terminals.active else { throw KajoError("The probe shell did not open.") }
#if KAJO_NATIVE
        guard origin.native != nil else { throw KajoError("Git review did not use the Ghostty pane.") }
#endif
        model.repository = root
        model.pluginManifests = try Plugins.load().plugins
        func waitFor(_ condition: () -> Bool) async throws -> Bool {
            let deadline = ContinuousClock.now.advanced(by: .seconds(4))
            while !condition() && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(25))
            }
            return condition()
        }
        func openHistory() async throws {
            model.probeOpenGitGraph()
            guard try await waitFor({ model.pluginPages.last?.reply.title == "Git: History" || model.pluginError != nil }),
                  model.pluginVisible, model.pluginPages.last?.reply.title == "Git: History" else {
                throw KajoError("Git History did not open: \(model.pluginError ?? "no plugin result").")
            }
            let page = model.pluginPages.last
            guard page?.worktree == linked,
                  page?.reply.rows.first?.label == "Linked worktree tip" else {
                throw KajoError("Git History opened \(page?.worktree ?? "no checkout") at \(page?.reply.rows.first?.label ?? "no commit"); expected \(linked) at Linked worktree tip.")
            }
        }
        func postKey(_ key: String, code: UInt16, modifiers: NSEvent.ModifierFlags = []) throws {
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil,
                                               characters: key, charactersIgnoringModifiers: key,
                                               isARepeat: false, keyCode: code) else {
                throw KajoError("Could not create a key event for the Git History probe.")
            }
            NSApp.postEvent(event, atStart: false)
        }
        guard try await waitFor({ origin.hasOutput && window.firstResponder === origin.surface }) else {
            throw KajoError("The probe shell did not start and take focus.")
        }
        origin.probeType("cd 'history checkout' && print -r -- KAJO_${ZSH_NAME}_LINKED_WORKTREE")
        try postKey("\r", code: 36)
        guard try await waitFor({
            origin.probeOutput.contains("KAJO_zsh_LINKED_WORKTREE")
        }) else {
            throw KajoError("The probe shell did not enter the linked checkout.")
        }
        guard let peer = model.terminals.visiblePanes.first(where: { $0 !== origin }) else {
            throw KajoError("The probe lost its split.")
        }
        peer.probeType("echo K_")
        guard try await waitFor({ peer.probeOutput.contains("echo K_") }) else {
            throw KajoError("The split did not retain the unfinished command.")
        }
        try await openHistory()
        print("PASS Kajo.app: Git Graph opened the branch in the focused shell after cd to a linked worktree.")
        guard try await waitFor({ model.pluginSelection != nil && window.firstResponder !== origin.surface }) else {
            throw KajoError("Git History did not take keyboard focus.")
        }
        guard let graph = window.firstResponder else { throw KajoError("The probe lost Git focus.") }
        let directory = try LocalTransport.directory()
        guard try await waitFor({ FileManager.default.fileExists(atPath: directory.appendingPathComponent("socket").path) }) else {
            throw KajoError("The probe's local publication socket did not start.")
        }
        let request = Request(kind: .json, value: "{\"source\":\"other pane\"}", directory: nil, pane: peer.paneToken)
        try await Task.detached { try LocalTransport.publish(request, directory: directory) }.value
        guard model.pluginVisible, !model.resultVisible, window.firstResponder === graph else {
            throw KajoError("A background publication displaced the focused Git graph.")
        }
        model.terminals.activate(peer)
        try postKey("\u{1b}", code: 53)
        guard try await waitFor({ !model.pluginVisible }) else {
            throw KajoError("Escape did not dismiss the focused Git History pane.")
        }
        guard try await waitFor({ window.firstResponder === peer.surface }),
              model.terminals.active === peer else {
            throw KajoError("Closing Git History took focus away from the newly active shell.")
        }
        // Complete the draft without retyping the prefix. Only Return
        // through AppKit should execute it in the original shell.
        peer.probeType("${ZSH_NAME}_R")
        try postKey("\r", code: 36)
        guard try await waitFor({
            peer.probeOutput.contains("K_zsh_R")
        }) else {
            throw KajoError("The active shell did not receive keyboard input after closing Git History (focus: \(window.firstResponder === peer.surface), rows: \(peer.probeRows), finished: \(peer.finished)).")
        }
        print("PASS Kajo.app: Escape closed the focused Git graph and Return reached the newly active zsh PTY.")
        guard model.resultVisible, model.inspector?.title == "JSON" else {
            throw KajoError("Closing Git History did not reveal the waiting publication.")
        }
        guard model.graph == nil, model.pluginPages.isEmpty, model.pluginTicket == nil else {
            throw KajoError("Closing Git History left its pages or its program behind.")
        }
        model.backToTerminal()
        guard window.firstResponder === peer.surface, model.terminals.active === peer else {
            throw KajoError("Closing the published JSON did not refocus its sending pane.")
        }
        model.terminals.activate(origin)
        model.terminals.focus()
        print("PASS Kajo.app: socket publication preserved typing focus and returned to its sending pane on dismissal.")
        try await openHistory()
        try postKey("f", code: 3, modifiers: .command)
        guard try await waitFor({ model.terminals.findVisible && window.firstResponder is NSTextView }) else {
            throw KajoError("⌘F did not open Terminal Find over Git History.")
        }
        try postKey("x", code: 7)
        guard try await waitFor({ model.terminals.findQuery == "x" }) else {
            throw KajoError("Terminal Find did not receive keyboard input over Git History.")
        }
        try postKey("\u{1b}", code: 53)
        guard try await waitFor({ !model.terminals.findVisible || !model.pluginVisible }),
              !model.terminals.findVisible, model.pluginVisible,
              window.firstResponder === origin.surface else {
            throw KajoError("Escape did not dismiss Terminal Find and refocus the shell without closing Git History.")
        }
        print("PASS Kajo.app: Escape dismissed Terminal Find and left Git History open.")
        model.review()
        guard try await waitFor({ !model.busy }),
              model.resultVisible, model.inspector?.title == "Worktree changes", !model.pluginVisible else {
            throw KajoError("Review Changes completed but did not replace the Git History pane.")
        }
        guard model.terminals.active === origin else {
            throw KajoError("Review Changes moved the active terminal.")
        }
        model.terminals.focusOtherPane()
        guard model.terminals.active !== origin else { throw KajoError("The other pane did not take focus.") }
        model.backToTerminal()
        guard try await waitFor({ !model.resultVisible && window.firstResponder === origin.surface }) else {
            throw KajoError("Closing the inspector did not return focus to the pane that opened it.")
        }
        print("PASS Kajo.app: Git History and review retain their originating pane inside a live split.")
        print("PASS Kajo.app: Git History opened; Review Changes replaced it without changing tabs.")
        try await verifyReturn(origin: origin, linked: linked, directory: directory, window: window)
        try await verifyWorkshop(origin: origin, directory: directory, window: window)
        try await verifySlowPlugin(root, window: window)
        if let reference = ProcessInfo.processInfo.environment["KAJO_GIT_PROBE_RESULT"] {
            let workspace = origin.workspaceKey
            let worktree = try Workspace.resolveWorktree(URL(fileURLWithPath: workspace))
            let payload = try JSONSerialization.data(withJSONObject: [
                "token": origin.token, "reason": "Two checks passed",
                "review": ["worktree": worktree, "diagnostic": reference]
            ])
            let handoff = Request(kind: .review, value: String(decoding: payload, as: UTF8.self))
            let snapshot = try await Task.detached {
                try LocalTransport.publish(handoff, directory: directory)
                return try ContextSnapshot.load(workspace: workspace)
            }.value
            guard let card = snapshot.records.first(where: { $0.review != nil }), card.outstanding,
                  card.source?.terminal == origin.sourceID, card.review?.worktree == worktree,
                  snapshot.reviewDiagnostics?.contains(card.id) == true,
                  card.text == "Two checks passed" else {
                throw KajoError("Return did not save the requested review with its live origin.")
            }
            let saved = try ContextSnapshot.reviewView(workspace: workspace, id: card.id, action: .diagnostic)
            let diff = try ContextSnapshot.reviewView(workspace: workspace, id: card.id, action: .diff)
            guard saved.text.contains("Published diagnostic: Test diagnostic"), diff.title == "Worktree changes",
                  window.firstResponder === origin.surface else {
                throw KajoError("The review lost its actions or moved keyboard focus.")
            }
            print("PASS Kajo.app: a review links its live shell, diff and saved diagnostic without moving focus.")
            // A directory in place of the lock rejects writes while the
            // existing review and its diagnostic stay readable.
            let lock = directory.appendingPathComponent("context.lock")
            let backup = directory.appendingPathComponent("context.lock.backup")
            try FileManager.default.moveItem(at: lock, to: backup)
            do {
                defer {
                    try? FileManager.default.removeItem(at: lock)
                    try? FileManager.default.moveItem(at: backup, to: lock)
                }
                try FileManager.default.createDirectory(at: lock, withIntermediateDirectories: false)
                let accepted: Void? = try? await Task.detached { try LocalTransport.publish(handoff, directory: directory) }.value
                guard accepted == nil, let receipt = card.source?.receipt, origin.attentionReceipt == receipt else {
                    throw KajoError("A failed review save displaced the older attention badge.")
                }
            }
            print("PASS Kajo.app: a failed review save leaves the earlier attention badge alone.")
            try await openHistory()
            let request = Request(kind: .saved, value: reference)
            try await Task.detached { try LocalTransport.publish(request, directory: directory) }.value
            guard model.pluginVisible, !model.resultVisible else {
                throw KajoError("Opening a saved result displaced the Git graph.")
            }
            model.backToTerminal()
            guard model.resultVisible,
                  model.inspector?.text.contains("Published diagnostic: Test diagnostic") == true,
                  window.firstResponder === origin.surface else {
                throw KajoError("Closing Git Graph did not reveal the saved diagnostic and restore shell focus.")
            }
            model.backToTerminal()
            print("PASS Kajo.app: a saved diagnostic waited for Git Graph and appeared without stealing shell focus.")
        }
        try Plugins.add(id: "setup-echo", name: "Setup Echo", executable: "/bin/echo",
                        arguments: ["literal $HOME"], context: .none, confirm: false)
        model.showCommands(pluginsOnly: true)
        guard try await waitFor({ model.pluginCommands.contains { $0.identity == "setup-echo.run" } }) else {
            throw KajoError("The open macOS app did not discover a new registration.")
        }
        guard let registered = model.pluginManifests.first(where: { $0.id == "setup-echo" }) else {
            throw KajoError("The refreshed Plugins picker lost the command registration.")
        }
        let output = try Plugins.run(registered, "run", path: nil, input: .null, confirmed: false,
                                     ticket: UUID().uuidString)
        guard output.text == "literal $HOME\n" else {
            throw KajoError("The newly registered command did not preserve its literal argument.")
        }
        try Plugins.remove("setup-echo")
        model.paletteVisible = false
        model.showCommands(pluginsOnly: true)
        guard try await waitFor({ !model.pluginCommands.contains { $0.identity == "setup-echo.run" } }) else {
            throw KajoError("The open macOS app did not remove a deleted registration.")
        }
        print("PASS Kajo.app: the Plugins picker refreshed added and removed commands without a restart.")
    }

    private func verifyReturn(origin: TerminalSession, linked: String, directory: URL, window: NSWindow) async throws {
        let workspace = origin.workspaceKey
        let token = origin.token
        model.toggleReturn()
        guard let target = model.returnTarget, target.workspace == workspace,
              origin.childDirectory == linked, window.firstResponder === origin.surface else {
            throw KajoError("Return did not open on the starting workspace while preserving shell focus.")
        }
        let snapshot = try await Task.detached {
            let before = try ContextSnapshot.load(workspace: workspace)
            guard let recorded = before.records.first(where: { $0.kind == .publication && $0.hasEvidence }),
                  try ContextSnapshot.evidence(workspace: workspace, id: recorded.id).tree != nil else {
                throw KajoError("A tagged socket publication was not stored as evidence.")
            }
            try LocalTransport.publish(Request(kind: .json, value: "null"), directory: directory)
            let reason = try JSONSerialization.data(withJSONObject: ["token": token, "reason": "Return probe"])
            try LocalTransport.publish(Request(kind: .attention, value: String(decoding: reason, as: UTF8.self)),
                                       directory: directory)
            let after = try ContextSnapshot.load(workspace: workspace)
            guard after.records.filter({ $0.kind == .publication }).count == before.records.filter({ $0.kind == .publication }).count,
                  after.records.contains(where: { $0.kind == .attention && $0.outstanding }),
                  try ContextSnapshot.load(workspace: linked).records.isEmpty else {
                throw KajoError("Return stored an unattributed publication or lost an authorized attention request.")
            }
            return after
        }.value
        guard model.returnTarget == target, window.firstResponder === origin.surface,
              let attention = snapshot.records.first(where: { $0.kind == .attention }) else {
            throw KajoError("A background publication or attention request displaced Return or stole focus.")
        }
        model.terminals.nextAttention()
        let stillOutstanding = try await Task.detached {
            try ContextSnapshot.load(workspace: workspace).records.contains { $0.id == attention.id && $0.outstanding }
        }.value
        guard stillOutstanding else { throw KajoError("Jumping to attention dismissed it from Return.") }
        let sourceID = origin.sourceID
        let paneToken = origin.paneToken
        let (older, newer) = try await Task.detached {
            for reason in ["Older review", "Newer review"] {
                let signal = try JSONSerialization.data(withJSONObject: ["token": token, "reason": reason])
                try LocalTransport.publish(Request(kind: .attention, value: String(decoding: signal, as: UTF8.self)),
                                           directory: directory)
            }
            let records = try ContextSnapshot.load(workspace: workspace).records
            guard let older = records.first(where: { $0.text == "Older review" }),
                  let newer = records.first(where: { $0.text == "Newer review" }),
                  let first = older.source, let last = newer.source,
                  first.terminal == sourceID, last.terminal == sourceID,
                  sourceID != paneToken, sourceID != token,
                  let receipt = last.receipt, receipt != first.receipt, receipt != token, receipt != paneToken else {
                throw KajoError("Attention did not retain separate, noncredential source and request references.")
            }
            try ContextSnapshot.change(workspace: workspace, action: .dismissAttention(id: older.id))
            return (first, newer)
        }.value
        model.terminals.dismissAttention(older, workspace: workspace)
        guard origin.pending == "Newer review", let newestSource = newer.source else {
            throw KajoError("Dismissing older attention cleared a newer live badge.")
        }
        try await Task.detached {
            try ContextSnapshot.change(workspace: workspace, action: .dismissAttention(id: newer.id))
        }.value
        model.terminals.dismissAttention(newestSource, workspace: workspace)
        guard origin.pending == nil else { throw KajoError("Dismissing current attention left a live badge.") }
        model.backToTerminal()
        guard model.returnTarget == nil, window.firstResponder === origin.surface else {
            throw KajoError("Closing Return did not restore its terminal focus.")
        }
        model.backToTerminal()
        model.toggleReturn()
        guard let refreshedTarget = model.returnTarget,
              let other = model.returnShells(in: workspace).first(where: { $0.id != origin.id }),
              let destination = model.terminals.sessions.first(where: { $0.id == other.id }),
              snapshot.changes != nil else {
            throw KajoError("Return did not include the other live pane or the Git counts.")
        }
        let shellPid = destination.shellPID
        try await Task.detached {
            try LocalTransport.publish(Request(kind: .json, value: "{\"marker\":\"return-jump-publication\"}"),
                                       directory: directory)
        }.value
        guard !model.resultVisible, model.returnTarget == refreshedTarget else {
            throw KajoError("An untagged publication interrupted Return instead of waiting.")
        }
        model.jumpFromReturn(to: other.id, target: refreshedTarget)
        let deadline = ContinuousClock.now.advanced(by: .seconds(3))
        while window.firstResponder !== destination.surface && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        guard model.returnTarget == nil, window.firstResponder === destination.surface,
              destination.shellPID == shellPid else {
            throw KajoError("Choosing a live terminal from Return did not focus its existing PTY.")
        }
        guard model.resultVisible,
              model.inspector?.tree?.children.first(where: { $0.key == "marker" })?.value == "return-jump-publication" else {
            throw KajoError("Jumping from Return stranded a deferred untagged publication.")
        }
        destination.probeType("exit 37\r")
        let exitDeadline = ContinuousClock.now.advanced(by: .seconds(5))
        var ended = false
        while ContinuousClock.now < exitDeadline {
            if destination.finished {
                ended = try await Task.detached {
                    try ContextSnapshot.load(workspace: workspace).records.contains {
                        $0.kind == .terminalExit && $0.text == "Terminal process exited with status 37." && !$0.outstanding
                    }
                }.value
                if ended { break }
            }
            try await Task.sleep(for: .milliseconds(25))
        }
        guard ended, !model.returnShells(in: workspace).contains(where: { $0.id == other.id }) else {
            throw KajoError("An observed exit was not recorded or its pane was still presented as live.")
        }
        model.backToTerminal()
        model.terminals.activate(origin)
        model.terminals.focus()
        print("PASS Kajo.app: dismissing older attention preserved the newer badge; dismissing the current request cleared it.")
        print("PASS Kajo.app: a real shell exit was recorded as historical, non-attention evidence.")
        print("PASS Kajo.app: Return includes Git counts and can focus another live pane without replacing its PTY.")
        print("PASS Kajo.app: jumping from Return revealed the deferred untagged publication without moving terminal focus.")
        print("PASS Kajo.app: Return uses the stable workspace, stores tagged publications and attention only, and leaves keyboard focus with the shell.")
    }

    /// A result that waits behind Workshop is still there after you review
    /// changes in between, and Back to Terminal closes each view in turn.
    private func verifyWorkshop(origin: TerminalSession, directory: URL, window: NSWindow) async throws {
        model.toggleWorkshop()
        guard model.visible, window.firstResponder === origin.surface else {
            throw KajoError("Workshop did not open beside the focused shell.")
        }
        try await Task.detached {
            try LocalTransport.publish(Request(kind: .json, value: "{\"marker\":\"behind-workshop\"}"), directory: directory)
        }.value
        guard model.visible, !model.resultVisible,
              model.status == "JSON received. Close the current view to see it." else {
            throw KajoError("A publication took over Workshop instead of waiting. Status: \(model.status)")
        }
        model.review()
        let deadline = ContinuousClock.now.advanced(by: .seconds(5))
        while model.busy && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(25)) }
        guard model.resultVisible, !model.visible, model.inspector?.title == "Worktree changes" else {
            throw KajoError("Review Changes did not replace Workshop.")
        }
        model.builtinActions["builtin.back-to-terminal"]?()
        guard model.resultVisible,
              model.inspector?.tree?.children.first(where: { $0.key == "marker" })?.value == "behind-workshop" else {
            throw KajoError("The publication that waited behind Workshop was lost after Review Changes.")
        }
        model.toggleWorkshop()
        guard model.visible, !model.resultVisible else { throw KajoError("Workshop did not replace the result.") }
        model.builtinActions["builtin.back-to-terminal"]?()
        guard model.side.open == nil, window.firstResponder === origin.surface else {
            throw KajoError("Back to Terminal did not close Workshop.")
        }
        print("PASS Kajo.app: a publication waited behind Workshop, survived Review Changes and appeared; Back to Terminal closed Workshop.")
    }

    /// A plugin takes two seconds, and another fails, while you work in the shells beside it.
    private func verifySlowPlugin(_ root: String, window: NSWindow) async throws {
        func waitFor(_ condition: () -> Bool, _ seconds: Double = 6) async throws -> Bool {
            let deadline = ContinuousClock.now.advanced(by: .seconds(seconds))
            while !condition() && ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(5)) }
            return condition()
        }
        // Rows take the keyboard when a view opens, as the bundled ones do. A text answer has none.
        let answer = #"{"version":1,"view":{"title":"Slow","rows":[{"label":"late"}]}}"#
        let folder = try LocalTransport.directory().appendingPathComponent("plugins", isDirectory: true)
        // This adds plugins, so never to a folder someone uses.
        guard ProcessInfo.processInfo.environment["KAJO_DATA_DIR"] != nil,
              !FileManager.default.fileExists(atPath: folder.path) else {
            throw KajoError("Set KAJO_DATA_DIR to a new folder: this check adds plugins.")
        }
        // Only its own three plugins, and the folder if nothing else is in it.
        defer {
            for id in ["probe-rows", "probe-slow", "probe-fail"] {
                try? FileManager.default.removeItem(at: folder.appendingPathComponent("\(id).json"))
            }
            rmdir(folder.path)
        }
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        for (id, script) in [("probe-rows", "echo '\(answer)'"), ("probe-slow", "sleep 2; echo '\(answer)'"),
                             ("probe-fail", "sleep 1; echo broken >&2; exit 3")] {
            let command: [String: Any] = ["id": "run", "label": id, "context": "none", "arguments": ["-c", script]]
            let manifest: [String: Any] = ["version": 1, "id": id, "label": id, "executable": "/bin/sh", "commands": [command]]
            try JSONSerialization.data(withJSONObject: manifest).write(to: folder.appendingPathComponent("\(id).json"))
        }
        model.loadPlugins()
        guard try await waitFor({ ["probe-rows.run", "probe-slow.run", "probe-fail.run"].allSatisfy { model.pluginActions[$0] != nil } }) else {
            throw KajoError("The slow and failing plugins did not load.")
        }
        let before = model.terminals.active
        try model.terminals.openShell(worktree: root, probe: true)
        guard let origin = model.terminals.active else { throw KajoError("The first shell did not open.") }
        try model.terminals.openShell(worktree: root, probe: true, split: true)
        guard let peer = model.terminals.active, peer !== origin,
              try await waitFor({ origin.hasOutput && peer.hasOutput }) else {
            throw KajoError("The shells for the slow plugin did not start.")
        }
        // Stay where you are, and the rows you asked for take the keyboard.
        model.terminals.activate(origin)
        model.terminals.focus()
        model.run("probe-rows.run")
        guard try await waitFor({ model.pluginPages.last?.provider.id == "probe-rows" && window.firstResponder is NSTableView }) else {
            throw KajoError("A plugin's rows did not take the keyboard from the pane that opened them: it is with \(window.firstResponder.map { String(describing: type(of: $0)) } ?? "nothing"), \(model.pluginError ?? "no error").")
        }
        model.backToTerminal()
        // Short markers: a split beside the plugin view is narrow, and a long word wraps.
        for (id, mark) in [("probe-slow", "S"), ("probe-fail", "F")] {
            model.terminals.activate(origin)
            model.terminals.focus()
            origin.probeType("echo D\(mark)")
            guard try await waitFor({ origin.probeOutput.contains("echo D\(mark)") }) else {
                throw KajoError("The first pane did not take a half-written line.")
            }
            model.run("\(id).run")
            guard model.pluginVisible, model.pluginTicket != nil else { throw KajoError("\(id) did not start.") }
            // Work in the other pane while it runs.
            model.terminals.activate(peer)
            model.terminals.focus()
            let asked = ContinuousClock.now
            peer.probeType("echo B\(mark)$((6*7))\r")
            guard try await waitFor({ peer.probeOutput.contains("B\(mark)42") }), model.pluginTicket != nil,
                  asked.duration(to: .now) < .seconds(1) else {
                throw KajoError("A shell did not answer within a second beside \(id), still running: \(model.pluginTicket != nil), after \(asked.duration(to: .now)), shell ended: \(peer.finished), it shows: \(peer.probeOutput.suffix(160).debugDescription)")
            }
            guard try await waitFor({ model.pluginTicket == nil }),
                  id == "probe-fail" ? model.pluginError?.contains("broken") == true
                      : model.pluginPages.last?.provider.id == id else {
                throw KajoError("\(id) did not end as expected: \(model.pluginError ?? "no error").")
            }
            // Its answer is drawn now. The keyboard stays where you moved it.
            try await Task.sleep(for: .milliseconds(250))
            guard model.pluginVisible, model.terminals.active === peer, window.firstResponder === peer.surface else {
                throw KajoError("The late answer of \(id) took the keyboard from the pane you moved to: it is with \(window.firstResponder.map { String(describing: type(of: $0)) } ?? "nothing"), in the second pane: \(model.terminals.active === peer), asked for: \(model.pluginWantsFocus), view open: \(model.pluginVisible).")
            }
            guard !origin.finished, !peer.finished, origin.probeOutput.contains("echo D\(mark)") else {
                throw KajoError("\(id) ended a shell or lost its half-written line.")
            }
            model.backToTerminal()
            guard model.terminals.active === origin, window.firstResponder === origin.surface else {
                throw KajoError("Closing \(id) did not return to the pane it was opened from.")
            }
            origin.probeType("$((40+2))\r")
            guard try await waitFor({ origin.probeOutput.contains("D\(mark)42") }) else {
                throw KajoError("The half-written line did not survive \(id).")
            }
        }
        // JSON published while you type opens beside the line, and Escape in it comes back.
        func press(_ key: String, code: UInt16) throws {
            guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                                               timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: window.windowNumber, context: nil, characters: key,
                                               charactersIgnoringModifiers: key, isARepeat: false, keyCode: code) else {
                throw KajoError("Could not create a key event.")
            }
            NSApp.postEvent(event, atStart: false)
        }
        model.terminals.activate(origin)
        model.terminals.focus()
        origin.probeType("echo DJ")
        guard try await waitFor({ origin.probeOutput.contains("echo DJ") }) else {
            throw KajoError("The first pane did not take a line to publish beside.")
        }
        let directory = try LocalTransport.directory()
        let request = Request(kind: .json, value: "{\"beside\":\"a draft\"}", directory: nil, pane: origin.paneToken)
        try await Task.detached { try LocalTransport.publish(request, directory: directory) }.value
        guard try await waitFor({ model.resultVisible && model.inspector?.title == "JSON" }) else {
            throw KajoError("JSON published beside a half-written line did not open.")
        }
        try await Task.sleep(for: .milliseconds(250))
        guard window.firstResponder === origin.surface else {
            throw KajoError("Published JSON took the keyboard from the shell.")
        }
        // Escape in the shell is the shell's. Two, so zsh does not take the next key with it.
        for _ in 0..<2 { try press("\u{1b}", code: 53) }
        try await Task.sleep(for: .milliseconds(100))
        guard model.resultVisible, window.firstResponder === origin.surface else {
            throw KajoError("Escape in the shell closed the published JSON.")
        }
        // Click text. In a build made with a newer SDK, macOS's text does not take the
        // keyboard in a window that is not the active one, as here: then hand it over.
        func enterText(at spot: NSPoint) async throws -> Bool {
            for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
                guard let click = NSEvent.mouseEvent(with: type, location: spot, modifierFlags: [],
                                                     timestamp: ProcessInfo.processInfo.systemUptime,
                                                     windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                     clickCount: 1, pressure: 1) else { throw KajoError("Could not create a click.") }
                NSApp.postEvent(click, atStart: false)
            }
            if try await !waitFor({ window.firstResponder !== origin.surface }, 0.5),
               let text = window.contentView?.hitTest(spot), text.acceptsFirstResponder {
                window.makeFirstResponder(text)
            }
            guard let text = window.firstResponder as? NSView else { return false }
            return text === window.contentView?.hitTest(spot) && !(text is NSControl)
        }
        // Escape in the status line below the panes has nothing to do with the JSON.
        model.status = "A message long enough to click"
        try await Task.sleep(for: .milliseconds(100))
        let shells = peer.surface.convert(peer.surface.bounds, to: nil)
        guard try await enterText(at: NSPoint(x: 40, y: shells.minY / 2)) else {
            throw KajoError("The status line's text did not take the keyboard.")
        }
        try press("\u{1b}", code: 53)
        try await Task.sleep(for: .milliseconds(100))
        guard model.resultVisible else { throw KajoError("Escape in the status line closed the published JSON.") }
        model.terminals.focus()
        guard try await enterText(at: NSPoint(x: shells.maxX + 58, y: shells.maxY - 58)), model.resultVisible else {
            throw KajoError("The published JSON's text did not take the keyboard.")
        }
        try press("\u{1b}", code: 53)
        guard try await waitFor({ !model.resultVisible && window.firstResponder === origin.surface }) else {
            throw KajoError("Escape in the published JSON did not return to the shell: open \(model.resultVisible).")
        }
        origin.probeType("$((40+2))")
        try press("\r", code: 36)
        guard try await waitFor({ origin.probeOutput.contains("DJ42") }), !origin.finished else {
            throw KajoError("The half-written line did not survive the published JSON.")
        }
        // Find or the palette, opened in the same pane meanwhile, keeps the keyboard too.
        for place in ["Find", "Find again", "the palette"] {
            model.terminals.activate(origin)
            if place == "Find again" { model.terminals.showFind() } else { model.terminals.dismissFind() }
            model.terminals.focus()
            model.run("probe-slow.run")
            if place == "the palette" { model.paletteVisible = true } else { model.terminals.showFind() }
            guard try await waitFor({ window.firstResponder is NSTextView }), model.pluginTicket != nil else {
                throw KajoError("\(place) did not take the keyboard while a plugin ran.")
            }
            guard try await waitFor({ model.pluginTicket == nil }), model.pluginPages.last?.provider.id == "probe-slow" else {
                throw KajoError("The slow plugin did not answer beside \(place): \(model.pluginError ?? "no error").")
            }
            try await Task.sleep(for: .milliseconds(250))
            guard place == "the palette" ? model.paletteVisible : model.terminals.findVisible, window.firstResponder is NSTextView else {
                throw KajoError("The late answer took the keyboard from \(place): it is with \(window.firstResponder.map { String(describing: type(of: $0)) } ?? "nothing").")
            }
            model.paletteVisible = false
            model.backToTerminal()
        }
        if let before { model.terminals.activate(before) }
        print("PASS Kajo.app: shells answered beside a slow and a failing plugin; the late answer left the keyboard, Find, the palette, the drafts and both shells alone. So did JSON published while typing; Escape in it came back, and Escape in the shell left it open.")
    }
}
