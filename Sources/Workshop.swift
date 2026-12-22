import AppKit
import Combine
import SwiftUI
import SwiftTerm
import os

@MainActor
final class Workshop: ObservableObject {
    @Published var newProjectName = ""
    @Published var workspace = Workspace()
    @Published var project: UUID?
    @Published var repository: String?
    @Published var selection = ""
    @Published var kind = Selection.commit
    @Published var inspector: ViewData?
    @Published var status = ""
    @Published var busy = false
    @Published var visible = false {
        didSet { if visible { returnTarget = nil } }
    }
    @Published var resultVisible = false
    @Published var paletteVisible = false
    /// A one-line introduction to the keyboard, until the person dismisses it.
    @Published var introVisible = false
    static let introDismissedKey = "KajoIntroDismissed"

    func dismissIntro() {
        introVisible = false
        UserDefaults.standard.set(true, forKey: Self.introDismissedKey)
        terminals.focus()
    }
    @Published var workspaceNavigatorVisible = false
    @Published var workspaceSaveRequest: WorkspaceSaveRequest?
    @Published var terminalSettingsVisible = false
    @Published private(set) var returnTarget: ReturnTarget?
    @Published var sessionsVisible = false
    @Published private(set) var loadingSessions = false
    @Published private(set) var sessionReport: WorkSessionReport?
    @Published private(set) var sessionError: String?
    @Published var previewURL: URL?
    @Published var pluginManifests: [PluginManifest] = []
    @Published var pluginPages: [PluginPage] = []
    @Published var pluginVisible = false {
        didSet { if pluginVisible { returnTarget = nil } }
    }
    @Published var pluginRevision = 0
    @Published var pluginSelection: Int?
    @Published var pluginTicket: String?
    @Published var pluginError: String?
    @Published var graph: GraphPane?
    @Published var graphProjects: Repositories.Projects?
    var graphProjectRequest: UUID?
    var recheckGraph = false
    var pluginWantsFocus = true
    @Published var pluginSetup: PluginSetupMode?
    /// Commands, titles and keys from the core; see Commands.swift.
    @Published var registry = CommandRegistry.empty
    var shortcutBindings: [String: String] = [:]
    /// Bound keys with no menu item, which the window's key monitor runs.
    var monitoredKeys: [CommandRegistry.Key: String] = [:]
    var recordingShortcut = false
    /// Probes open hermetic shells (`zsh -dfi`) instead of the user's own.
    var probeShells = false
    var pluginOrigin: UUID?
    var pluginSetupChanged = false
    let pluginLoadQueue = DispatchQueue(label: "app.kajo.plugins", qos: .utility)
    private var resultOrigin: UUID?
    private var deferredPublication: (view: ViewData, origin: UUID?)?
    let palette = PaletteState()
    let terminals = TerminalDeck()
    private var directory: URL?
    private var extraSessionRoot: String?
    private nonisolated static let contextLog = Logger(subsystem: "app.kajo.instrument", category: "return")
    private let exitQueue = DispatchQueue(label: "app.kajo.return.exits", qos: .utility)
    private let exitSlots = DispatchSemaphore(value: 16)

    func start(tracking startup: DispatchGroup? = nil) {
        terminals.onNaturalExit = { [weak self] workspace, code in
            self?.recordExit(workspace: workspace, code: code)
        }
        // Bound here, before the first shell starts: a `kajo` command in its startup files
        // connects at once. The core's listener accepts it and holds the publication, on
        // the core's publication timeout, until it is served below. Binding takes about a
        // millisecond; loading the workspace stays off the main thread.
        let publicationListener = Result { try PublicationListener() }
        // Enqueue each continuation before the preceding group member
        // returns, so probe cleanup cannot run between the two loads.
        DispatchQueue.global(qos: .userInitiated).async(group: startup) { [weak self] in
            let loaded = Result {
                let directory = try LocalTransport.directory()
                let workspace = try Workspace.load(from: directory.appendingPathComponent("workspace.json"))
                return (directory, workspace)
            }
            DispatchQueue.main.async(group: startup) {
                guard let self else { return }
                var failures: [String] = []
                switch loaded {
                case let .success((directory, workspace)):
                    self.directory = directory
                    self.workspace = workspace
                    self.project = workspace.projects.first?.id
                    self.repository = self.repositories.first
                case let .failure(error):
                    failures.append("Workshop unavailable: \(error.localizedDescription)")
                }
                self.loadPlugins(tracking: startup)
                switch publicationListener {
                case let .success(listener):
                    listener.serve(report: { [weak self] message in
                        DispatchQueue.main.async { self?.status = message }
                    }) { [weak self] request in
                        guard let self else { throw KajoError("Kajo is closing.") }
                        try self.acceptPublication(request)
                    }
                case let .failure(error):
                    failures.append("Publications unavailable: \(error.localizedDescription)")
                }
                if !failures.isEmpty {
                    self.status = failures.joined(separator: " · ")
                }
            }
        }
    }

    private nonisolated func acceptPublication(_ request: Request) throws {
        if request.kind == .saved {
            let view = try Inspector.inspect(request)
            DispatchQueue.main.sync {
                showPublication(view, from: terminals.active)
            }
        } else if request.kind == .attention || request.kind == .review {
            let signal = try AttentionSignal.read(request)
            let receipt = UUID().uuidString.replacingOccurrences(of: "-", with: "")
            if let review = signal.review {
                let (workspace, source) = try DispatchQueue.main.sync {
                    try terminals.attentionRoute(signal, receipt: receipt)
                }
                try ContextSnapshot.recordAttention(workspace: workspace, reason: signal.reason, source: source, review: review)
                DispatchQueue.main.sync {
                    // The review is already saved if its terminal closed in the meantime.
                    _ = try? terminals.note(request, signal: signal, receipt: receipt)
                }
            } else {
                let (workspace, source) = try DispatchQueue.main.sync {
                    try terminals.note(request, signal: signal, receipt: receipt)
                }
                recordContext {
                    try ContextSnapshot.recordAttention(workspace: workspace, reason: signal.reason, source: source)
                }
            }
        } else {
            let view = try Inspector.inspect(request)
            let route: (String, ContextSource)? = DispatchQueue.main.sync {
                let origin = request.pane.flatMap(terminals.pane)
                showPublication(view, from: origin ?? terminals.active)
                return origin.flatMap {
                    $0.finished || $0.shellPID <= 0 ? nil :
                        ($0.workspaceKey, ContextSource(terminal: $0.sourceID, receipt: nil))
                }
            }
            if let (workspace, source) = route {
                recordContext {
                    try ContextSnapshot.recordPublication(workspace: workspace, view: view, source: source)
                }
            }
        }
    }

    private func recordExit(workspace: String, code: UInt8?) {
        let slots = exitSlots
        guard slots.wait(timeout: .now()) == .success else {
            status = "A terminal exit was not saved because Return is busy."
            return
        }
        exitQueue.async { [weak self] in
            defer { slots.signal() }
            self?.recordContext { try ContextSnapshot.recordTerminalExit(workspace: workspace, code: code) }
        }
    }

    private nonisolated func recordContext(_ record: () throws -> Void) {
        do { try record() }
        catch {
            let message = error.localizedDescription
            Self.contextLog.error("Could not save a Return entry: \(message, privacy: .private)")
            DispatchQueue.main.async { [weak self] in self?.status = "Return entry not saved: \(message)" }
        }
    }

    var repositories: [String] { workspace.projects.first { $0.id == project }?.repositories ?? [] }

    func addProject(_ name: String) {
        do {
            let next = try workspace.addingProject(name)
            if save(next) { project = next.projects.last?.id; repository = nil }
        } catch { status = error.localizedDescription }
    }

    func addRepository() {
        guard let project else { status = "Create a project first."; return }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.prompt = "Register"
        panel.begin { [weak self] result in
            guard result == .OK, let url = panel.url, let self else { return }
            DispatchQueue.global(qos: .userInitiated).async {
                let result = Result { try Workspace.resolveWorktree(url) }
                DispatchQueue.main.async { self.register(result, in: project) }
            }
        }
    }

    private func register(_ result: Result<String, Error>, in project: UUID) {
        do {
            let path = try result.get()
            let next = try workspace.registering(path, in: project)
            if save(next) { self.project = project; repository = path }
        } catch { status = error.localizedDescription }
    }

    private func save(_ next: Workspace) -> Bool {
        do {
            guard let directory else { throw KajoError("Workspace is unavailable. Fix the startup error and reopen Kajo.") }
            try next.save(to: directory.appendingPathComponent("workspace.json"))
            workspace = next
            status = "Workspace saved."
            return true
        } catch { status = error.localizedDescription; return false }
    }

    func terminal() {
        do {
            if visible, let repository { try terminals.openShell(worktree: repository) }
            else if terminals.active != nil { try terminals.openShell(inheritDirectory: true) }
            else { try terminals.openShell(worktree: repository) }
        }
        catch { status = error.localizedDescription }
    }

    func splitTerminal(probe: Bool = false, stacked: Bool = false) {
        do { try terminals.openShell(probe: probe, split: true, inheritDirectory: true, stacked: stacked) }
        catch { status = error.localizedDescription }
    }

    func renameTab(_ session: TerminalSession) {
        guard let window = terminals.active?.surface.window, window.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Rename Tab"
        alert.informativeText = "Leave the name blank to use the shell title."
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 280, height: 24))
        field.stringValue = terminals.customTabName(for: session) ?? ""
        field.placeholderString = session.displayTitle
        field.setAccessibilityLabel("Tab name")
        alert.accessoryView = field
        alert.addButton(withTitle: "Save")
        alert.addButton(withTitle: "Cancel")
        alert.window.initialFirstResponder = field
        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self else { return }
            if response == .alertFirstButtonReturn {
                self.terminals.setTabName(field.stringValue, for: session)
            }
            self.terminals.focus()
        }
    }

    func closeTerminal(_ session: TerminalSession) {
        guard !session.finished else {
            terminals.close(session)
            terminals.focus()
            return
        }
        guard let window = session.surface.window ?? NSApp.keyWindow, window.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Close this terminal and its local session?"
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Close Terminal")
        alert.beginSheetModal(for: window) { [weak self] response in
            guard let self else { return }
            if response == .alertSecondButtonReturn { self.terminals.close(session) }
            self.terminals.focus()
        }
    }

    func toggleWorkshop() {
        visible.toggle()
        if visible { resultVisible = false; if pluginVisible { closePlugin() } }
        if !visible { showDeferredPublication(); terminals.focus() }
    }

    func hideResult() {
        let returnTo = resultVisible ? resultOrigin : nil
        resultVisible = false
        if let origin = returnTo.flatMap({ id in terminals.sessions.first { $0.id == id } }) {
            terminals.activate(origin)
        }
        resultOrigin = nil
        showDeferredPublication()
        terminals.focus()
    }

    func toggleReturn() {
        guard let session = terminals.active else { status = "Open a terminal to see its Return history."; return }
        if returnTarget?.workspace == session.workspaceKey { closeReturn(); return }
        if pluginVisible { discardPlugin() }
        visible = false
        resultVisible = false
        resultOrigin = nil
        returnTarget = ReturnTarget(workspace: session.workspaceKey, pane: session.id)
        terminals.focus()
    }

    func closeReturn() {
        guard let target = returnTarget else { return }
        returnTarget = nil
        if terminals.active?.workspaceKey == target.workspace,
           let origin = terminals.sessions.first(where: { $0.id == target.pane }) {
            terminals.activate(origin)
        }
        showDeferredPublication()
        terminals.focus()
    }

    func openReturnEvidence(_ view: ViewData, target: ReturnTarget) {
        guard returnTarget == target else { return }
        let origin = terminals.sessions.first { $0.id == target.pane }
        show(view, from: origin, clearDeferred: false)
    }

    func returnShells(in workspace: String) -> [ReturnPane.LiveShell] {
        terminals.sessions.filter { $0.workspaceKey == workspace && !$0.finished && $0.shellPID > 0 }
            .map { ReturnPane.LiveShell(id: $0.id, sourceID: $0.sourceID, title: terminals.returnTitle(for: $0)) }
    }

    func jumpFromReturn(to id: UUID, target: ReturnTarget) {
        guard returnTarget == target else { return }
        guard returnShells(in: target.workspace).contains(where: { $0.id == id }),
              let pane = terminals.sessions.first(where: { $0.id == id }) else {
            status = "That terminal is no longer live. Refresh Return."
            return
        }
        returnTarget = nil
        terminals.activate(pane)
        showDeferredPublication()
        terminals.focus()
    }

    func showCommands(pluginsOnly: Bool = false) {
        guard !paletteVisible else { return }
        loadPlugins()
        palette.mode = pluginsOnly ? .plugins : .commands
        palette.choices = []
        palette.query = ""
        palette.selected = nil
        paletteVisible = true
    }

    /// Ask the person to pick from a short list, using the palette.
    func showChoices(_ mode: PaletteMode, _ choices: [KajoCommand]) {
        palette.mode = mode
        palette.choices = choices
        palette.query = ""
        palette.selected = nil
        paletteVisible = true
    }

    /// Close the palette, then run what was chosen or give focus back to the shell.
    func paletteClosed() {
        if let action = palette.pending {
            palette.pending = nil
            action()
        } else { terminals.focus() }
    }

    func showWorkspaces() { workspaceNavigatorVisible = true }

    func saveCurrentWorkspace() {
        guard let root = terminals.active?.workspaceKey else {
            status = "Open a terminal before saving a workspace."
            return
        }
        workspaceSaveRequest = WorkspaceSaveRequest(root: root, tabs: terminals.workspaceLayout(root))
    }

    func previousWorkspace() {
        guard terminals.activatePreviousWorkspace() else {
            workspaceStatus("No other workspace has an open terminal.")
            return
        }
        workspaceActivated()
        workspaceStatus("")
    }

    func workspaceStatus(_ message: String) {
        terminals.status = ""
        status = message
    }

    private func workspaceActivated() {
        if let target = returnTarget, target.workspace != terminals.active?.workspaceKey {
            returnTarget = nil
            showDeferredPublication()
        }
        terminals.focus()
    }

    func openWorkspace(_ entry: NavigationEntry, probe: Bool = false) async throws {
        try await openWorkspace(root: entry.root, saved: entry, probe: probe)
    }

    private func openWorkspace(root: String, saved: NavigationEntry?, probe: Bool) async throws {
        var skipped = 0
        if !terminals.activateWorkspace(root) {
            let (entry, worktree) = try await WorkspaceNavigationIO.run {
                // A store error should not prevent opening a folder. If it persists,
                // remember below reports it without discarding the newly opened shell.
                let entry = saved ?? (try? WorkspaceNavigation.load().first { $0.root == root })
                    ?? NavigationEntry(root: root, name: nil, tabs: [])
                let path = try? Workspace.resolveWorktree(URL(fileURLWithPath: root))
                let worktree = path.flatMap { TerminalDeck.workspaceKey(for: $0) == root ? $0 : nil }
                return (entry, worktree)
            }
            if !terminals.activateWorkspace(root) {
                skipped = try terminals.restoreWorkspace(entry, worktree: worktree, probe: probe)
            }
        }
        workspaceActivated()
        let notice = skipped == 0 ? "" : "Skipped \(skipped) unavailable workspace pane\(skipped == 1 ? "" : "s")."
        do {
            try await WorkspaceNavigationIO.run { try WorkspaceNavigation.remember(root: root) }
            workspaceStatus(notice)
        } catch {
            let warning = "Workspace opened, but could not be added to recents: \(error.localizedDescription)"
            workspaceStatus(notice.isEmpty ? warning : "\(notice) \(warning)")
        }
    }

    func openExplicitWorkspace(_ path: String, worktreeOnly: Bool, probe: Bool = false) async throws {
        let root = try await WorkspaceNavigationIO.run {
            let url = URL(fileURLWithPath: path, isDirectory: true)
            return TerminalDeck.workspaceKey(for: worktreeOnly ? try Workspace.resolveWorktree(url) : path)
        }
        try await openWorkspace(root: root, saved: nil, probe: probe)
    }

    private var chosenWorktree: String? {
        visible ? repository ?? terminals.active?.worktree : terminals.active?.worktree ?? repository
    }

    func chooseWorktree(_ completion: @escaping (String) -> Void) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.prompt = "Choose Worktree"
        panel.message = "Select a directory inside a local Git worktree."
        panel.begin { [weak self] result in
            if result == .OK, let path = panel.url?.path { completion(path) }
            else { self?.terminals.focus() }
        }
    }

    func openWorktreeShell() {
        chooseWorktree { [weak self] path in
            guard let self else { return }
            self.openChosenWorkspace(path, worktreeOnly: true)
        }
    }

    private func openChosenWorkspace(_ path: String, worktreeOnly: Bool) {
        Task {
            do { try await openExplicitWorkspace(path, worktreeOnly: worktreeOnly) }
            catch { workspaceStatus(error.localizedDescription); terminals.focus() }
        }
    }

    func openDirectoryShell() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = false
        panel.prompt = "Open Shell"
        panel.message = "Choose a local folder to open or return to its workspace."
        if let session = terminals.active {
            panel.directoryURL = URL(fileURLWithPath: session.childDirectory ?? session.startingDirectory, isDirectory: true)
        }
        panel.begin { [weak self] response in
            guard let self else { return }
            guard response == .OK, let url = panel.url else { self.terminals.focus(); return }
            self.openChosenWorkspace(url.path, worktreeOnly: false)
        }
    }

    func openFile() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.prompt = "Preview"
        if let root = chosenWorktree { panel.directoryURL = URL(fileURLWithPath: root) }
        let session = terminals.active
        panel.begin { [weak self] response in
            guard let self else { return }
            guard response == .OK, let url = panel.url else { self.terminals.focus(); return }
            self.present(from: session, preview: url) { try Inspector.preview(url.path) }
        }
    }

    func openReference() {
        guard let session = terminals.active, let worktree = session.worktree else {
            status = "Open a worktree shell before resolving a terminal reference."
            return
        }
        guard let selection = session.selection(), !selection.isEmpty,
              selection.utf8.count <= 4096 else {
            status = "Select a file path or path:line in the terminal first."
            return
        }
        let alert = NSAlert()
        alert.messageText = "Open a local file reference?"
        alert.informativeText = "\(selection)\n\nResolve inside: \(worktree)"
        alert.addButton(withTitle: "Preview")
        alert.addButton(withTitle: "Cancel")
        if alert.runModal() == .alertFirstButtonReturn {
            present(from: session) { try Inspector.preview(worktree, reference: selection) }
        } else { terminals.focus() }
    }


    func openSessions() {
        guard !loadingSessions else { return }
        if sessionRoots.isEmpty {
            chooseWorktree { [weak self] path in
                self?.extraSessionRoot = path
                self?.refreshSessions()
                self?.sessionsVisible = true
            }
        } else {
            refreshSessions()
            sessionsVisible = true
        }
    }

    private var sessionRoots: [String] {
        [terminals.active?.worktree, repository, extraSessionRoot].compactMap { $0 }
            + terminals.sessions.compactMap(\.worktree) + workspace.projects.flatMap(\.repositories)
    }

    func refreshSessions() {
        guard !loadingSessions else { return }
        sessionReport = nil
        sessionError = nil
        guard let executable = TerminalEnvironment.executable("toimija") else {
            sessionError = "Toimija isn’t installed or isn’t on Kajo’s PATH."
            return
        }
        let roots = sessionRoots
        loadingSessions = true
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try Inspector.workSessions(executable, worktrees: roots) }
            DispatchQueue.main.async {
                guard let self else { return }
                self.loadingSessions = false
                switch result {
                case let .success(report): self.sessionReport = report
                case let .failure(error): self.sessionError = error.localizedDescription
                }
            }
        }
    }

    func inspectSelection() {
        guard let session = terminals.active, let worktree = session.worktree else {
            status = "Open a shell in a registered worktree first."
            return
        }
        let hash = session.selection()?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard (7...64).contains(hash.utf8.count), hash.utf8.allSatisfy({
            (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0)
        }) else { status = "Select only the hexadecimal Git commit ID."; return }
        let alert = NSAlert()
        alert.messageText = "Inspect commit \(hash) locally?"
        alert.informativeText = "Worktree: \(worktree)\nNo terminal command will be run."
        alert.addButton(withTitle: "Inspect")
        alert.addButton(withTitle: "Cancel")
        if alert.runModal() == .alertFirstButtonReturn {
            present(from: session) { try Inspector.inspect(Request(kind: .commit, value: hash, directory: worktree)) }
        } else { terminals.focus() }
    }

    func review() {
        let session = terminals.active
        if let worktree = session?.worktree ?? repository {
            present(from: session) { try Inspector.changes(worktree) }
        } else {
            chooseWorktree { [weak self] path in self?.present(from: session) { try Inspector.changes(path) } }
        }
    }

    private func present(from session: TerminalSession?, preview: URL? = nil, _ resolve: @escaping () throws -> ViewData) {
        guard !busy else { status = "Wait for the current command to finish."; return }
        terminals.status = ""
        busy = true
        status = "Working…"
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try resolve() }
            DispatchQueue.main.async {
                guard let self else { return }
                self.busy = false
                guard self.terminals.active === session else {
                    self.status = "Result not opened: the active pane changed."
                    return
                }
                switch result {
                case let .success(view): self.show(view, from: session); self.previewURL = preview
                case let .failure(error): self.status = error.localizedDescription
                }
                self.terminals.focus()
            }
        }
    }

    func startAgent() {
        if let target = chosenWorktree { startAgent(in: target) }
        else { chooseWorktree { [weak self] path in self?.startAgent(in: path) } }
    }

    private func startAgent(in target: String) {
        guard !busy else { return }
        busy = true
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try AgentContext.load(target) }
            DispatchQueue.main.async {
                guard let self else { return }
                switch result {
                case let .success(context): self.previewAgent(context)
                case let .failure(error): self.busy = false; self.status = error.localizedDescription
                }
            }
        }
    }

    private func previewAgent(_ context: AgentContext) {
        let alert = NSAlert()
        alert.messageText = "Start an agent"
        alert.informativeText = "Worktree: \(context.worktree)\nBranch: \(context.branch)\nToimija adds its current repository packet at launch."
        let tool = NSPopUpButton(frame: NSRect(x: 0, y: 32, width: 400, height: 26))
        tool.addItems(withTitles: ["Codex", "Claude Code"])
        let task = NSTextField(frame: NSRect(x: 0, y: 0, width: 400, height: 24))
        task.placeholderString = "What should the agent do?"
        let form = NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 60))
        form.addSubview(tool)
        form.addSubview(task)
        alert.accessoryView = form
        alert.window.initialFirstResponder = task
        alert.addButton(withTitle: "Start")
        alert.addButton(withTitle: "Cancel")
        guard alert.runModal() == .alertFirstButtonReturn else { busy = false; terminals.focus(); return }
        let name = tool.indexOfSelectedItem == 1 ? "claude" : "codex"
        let prompt = task.stringValue
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let command = Result {
                guard try AgentContext.load(context.worktree) == context else {
                    throw KajoError("The worktree or branch changed. Review the launch again.")
                }
                return try context.arguments(tool: name, task: prompt)
            }
            DispatchQueue.main.async {
                guard let self else { return }
                self.busy = false
                do { try self.terminals.openAgent(context: context, tool: name, command: command.get()) }
                catch { self.status = error.localizedDescription }
                self.terminals.focus()
            }
        }
    }

    func inspect() {
        guard !busy else { return }
        busy = true
        let origin = terminals.active
        let request = Request(kind: kind, value: selection, directory: repository)
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try Inspector.inspect(request) }
            DispatchQueue.main.async {
                guard let self else { return }
                self.busy = false
                switch result {
                case let .success(view): self.show(view, from: origin)
                case let .failure(error): self.status = error.localizedDescription
                }
            }
        }
    }

    private func showPublication(_ view: ViewData, from origin: TerminalSession?) {
        guard !pluginVisible && !visible && returnTarget == nil else {
            deferredPublication = (view, origin?.id)
            status = "\(view.title) received. Close the current view to see it."
            return
        }
        show(view, from: origin)
    }

    func showDeferredPublication() {
        guard !pluginVisible && !visible && returnTarget == nil, let publication = deferredPublication else { return }
        let origin = terminals.sessions.first { $0.id == publication.origin }
        show(publication.view, from: origin)
    }

    private func show(_ view: ViewData, from origin: TerminalSession?, clearDeferred: Bool = true) {
        if clearDeferred { deferredPublication = nil }
        returnTarget = nil
        if pluginVisible { discardPlugin() }
        inspector = view
        resultOrigin = origin?.id
        previewURL = nil
        visible = false
        resultVisible = true
        status = "Inspecting \(view.title)."
    }
}
