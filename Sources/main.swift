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
    @Published var pluginSetup: PluginSetupMode?
    @Published var bindings: [String: String] = [:]
    var defaultShortcuts: [MenuShortcut] = []
    var recordingShortcut = false
    var pluginOrigin: UUID?
    var pluginSetupChanged = false
    let pluginLoadQueue = DispatchQueue(label: "app.kajo.plugins", qos: .utility)
    private var resultOrigin: UUID?
    private var deferredPublication: (view: ViewData, origin: UUID?)?
    let palette = PaletteState()
    let terminals = TerminalDeck()
    private var directory: URL?
    private var server: LocalServer?
    private var extraSessionRoot: String?
    private nonisolated static let contextLog = Logger(subsystem: "app.kajo.instrument", category: "return")
    private let exitQueue = DispatchQueue(label: "app.kajo.return.exits", qos: .utility)
    private let exitSlots = DispatchSemaphore(value: 16)

    func start() {
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            do {
                let directory = try LocalTransport.directory()
                let server = try LocalServer(directory: directory)
                let loaded = Result { try Workspace.load(from: directory.appendingPathComponent("workspace.json")) }
                DispatchQueue.main.async {
                    guard let self else { return }
                    self.server = server
                    self.terminals.onNaturalExit = { [weak self] workspace, code in
                        self?.recordExit(workspace: workspace, code: code)
                    }
                    switch loaded {
                    case let .success(workspace):
                        self.directory = directory
                        self.workspace = workspace
                        self.project = workspace.projects.first?.id
                        self.repository = self.repositories.first
                    case let .failure(error):
                        self.status = "Workshop unavailable: \(error.localizedDescription)"
                    }
                    self.loadPlugins()
                    server.serve(stopped: { [weak self] message in DispatchQueue.main.async { self?.status = message } }) { [weak self] request in
                        if request.kind == .attention {
                            let signal = try AttentionSignal.read(request)
                            let receipt = UUID().uuidString.replacingOccurrences(of: "-", with: "")
                            let (workspace, source) = try DispatchQueue.main.sync {
                                guard let self else { throw KajoError("Kajo is closing.") }
                                return try self.terminals.note(signal, receipt: receipt)
                            }
                            self?.recordContext {
                                try ContextSnapshot.recordAttention(workspace: workspace, reason: signal.reason, source: source)
                            }
                        } else {
                            let view = try Inspector.inspect(request)
                            let route: (String, ContextSource)? = DispatchQueue.main.sync {
                                guard let self else { return nil }
                                let origin = request.pane.flatMap(self.terminals.pane)
                                self.showPublication(view, from: origin ?? self.terminals.active)
                                return origin.flatMap {
                                    $0.finished || ($0.terminal.process?.shellPid ?? 0) <= 0 ? nil :
                                        ($0.workspaceKey, ContextSource(terminal: $0.sourceID, receipt: nil))
                                }
                            }
                            if let (workspace, source) = route {
                                self?.recordContext {
                                    try ContextSnapshot.recordPublication(workspace: workspace, view: view, source: source)
                                }
                            }
                        }
                    }
                }
            } catch {
                DispatchQueue.main.async { self?.status = "Workshop unavailable: \(error.localizedDescription)" }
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
        guard let window = terminals.active?.terminal.window, window.attachedSheet == nil else { return }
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
        if !session.finished {
            let alert = NSAlert()
            alert.messageText = "Close this terminal and its local session?"
            alert.addButton(withTitle: "Cancel")
            alert.addButton(withTitle: "Close Terminal")
            guard alert.runModal() == .alertSecondButtonReturn else { terminals.focus(); return }
        }
        terminals.close(session)
        terminals.focus()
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
        terminals.sessions.filter { $0.workspaceKey == workspace && !$0.finished && ($0.terminal.process?.shellPid ?? 0) > 0 }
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
        guard let selection = session.terminal.getSelection(), !selection.isEmpty,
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

    func tool(_ name: String) {
        guard let executable = TerminalEnvironment.executable(name) else {
            status = "\(name) isn’t installed or isn’t on Kajo’s PATH."
            return
        }
        let session = terminals.active
        let run: (String) -> Void = { [weak self] directory in
            self?.present(from: session) { try Inspector.tool(name, executable: executable, directory: directory) }
        }
        if name == "vessa" { run(NSHomeDirectory()) }
        else if let path = chosenWorktree { run(path) }
        else { chooseWorktree(run) }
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
        let hash = session.terminal.getSelection()?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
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

struct WorkshopView: View {
    @ObservedObject var model: Workshop

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                TextField("New project name", text: $model.newProjectName).onSubmit(addProject)
                Button("Add Project", action: addProject)
                Spacer()
            }
            HStack {
                Picker("Project", selection: $model.project) {
                    Text("Choose a project").tag(UUID?.none)
                    ForEach(model.workspace.projects) { Text($0.name).tag(Optional($0.id)) }
                }.onChange(of: model.project) { _, _ in
                    if !model.repositories.contains(model.repository ?? "") { model.repository = model.repositories.first }
                }
                Picker("Repository", selection: $model.repository) {
                    Text("Choose a repository").tag(String?.none)
                    ForEach(model.repositories, id: \.self) { Text($0).tag(Optional($0)) }
                }
                Button("Register…", action: model.addRepository).disabled(model.project == nil)
            }
            Divider()
            HStack {
                Picker("Inspect", selection: $model.kind) {
                    Text("Git commit").tag(Selection.commit)
                    Text("Local path").tag(Selection.path)
                    Text("JSON").tag(Selection.json)
                }.fixedSize()
                TextField("Selection", text: $model.selection).onSubmit(model.inspect)
                Button("Paste & Inspect") {
                    guard let text = NSPasteboard.general.string(forType: .string) else { return }
                    model.selection = text
                    model.inspect()
                }.disabled(model.busy)
                Button("Inspect", action: model.inspect).disabled(model.busy)
            }
            Divider()
            Text(model.status.isEmpty ? "⌘⇧T  Open Terminal    ⌘⇧I  Paste & Inspect" : model.status)
                .font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
        }.padding(12).frame(minWidth: 380, minHeight: 350)
    }

    private func addProject() { model.addProject(model.newProjectName); model.newProjectName = "" }
}

extension JSONNode {
    var branches: [JSONNode]? { children.isEmpty ? nil : children }
}

struct TerminalTab: View {
    @Environment(\.kajoChrome) private var chrome
    @ObservedObject var session: TerminalSession
    let customName: String?
    let selected: Bool
    let activate: () -> Void
    let close: () -> Void
    let rename: () -> Void
    @StateObject private var hover = Hover()
    private var hovering: Bool { hover.on }

    private var title: String { customName ?? session.displayTitle }

    var body: some View {
        let _ = chrome // redraw on theme change
        HStack(spacing: 0) {
            Button(action: activate) {
                HStack(spacing: 7) {
                    if session.pending != nil {
                        // Signal marks a request; the words carry the meaning.
                        Rectangle().fill(Color(nsColor: InstrumentStyle.attention)).frame(width: 6, height: 6)
                            .accessibilityHidden(true)
                    }
                    Text(title).lineLimit(1).truncationMode(.middle)
                        .strikethrough(session.finished, color: Color(nsColor: InstrumentStyle.detail))
                }.padding(.leading, 12).padding(.trailing, 4).frame(height: 36)
                    .contentShape(Rectangle())
            }
            .help(session.worktree.map { "\(title)\n\($0)" } ?? title)
            .accessibilityAddTraits(selected ? .isSelected : [])
            .accessibilityValue([session.pending == nil ? nil : "Needs attention",
                                 session.finished ? "Ended" : nil].compactMap { $0 }.joined(separator: ", "))
            Button(action: close) {
                Image(systemName: "xmark").font(.system(size: 8, weight: .bold))
                    .frame(width: 22, height: 36).contentShape(Rectangle())
            }
                .opacity(selected || hovering ? 1 : 0)
                .accessibilityLabel("Close terminal")
        }.buttonStyle(.plain)
            .font(.system(size: 12, weight: selected ? .medium : .regular))
            .foregroundStyle(Color(nsColor: selected ? InstrumentStyle.paper : InstrumentStyle.detail))
            .background(hovering && !selected ? Color(nsColor: InstrumentStyle.rail) : .clear)
            .overlay(alignment: .bottom) {
                Rectangle().fill(selected ? Color(nsColor: InstrumentStyle.focus) : .clear).frame(height: 2)
                    .accessibilityHidden(true)
            }
            .frame(maxWidth: 220)
            .onHover { hover.on = $0 }
            .contextMenu { Button("Rename Tab…", action: rename) }
    }
}

/// Pointer hover for chrome controls (this toolchain has no SwiftUI macro plugins).
final class Hover: ObservableObject {
    @Published var on = false
}

/// A quiet text action in the title bar. Active instruments read in full ink.
private struct ChromeAction: View {
    @Environment(\.kajoChrome) private var chrome
    let title: String
    var active = false
    let help: String
    let action: () -> Void
    @StateObject private var hover = Hover()
    private var hovering: Bool { hover.on }

    var body: some View {
        let _ = chrome // redraw on theme change
        Button(action: action) {
            Text(title).font(.system(size: 12, weight: active ? .medium : .regular))
                .foregroundStyle(Color(nsColor: active || hovering ? InstrumentStyle.paper : InstrumentStyle.detail))
                .padding(.horizontal, 2).frame(height: 36)
                .overlay(alignment: .bottom) {
                    Rectangle().fill(active ? Color(nsColor: InstrumentStyle.focus) : .clear).frame(height: 2)
                }
                .contentShape(Rectangle())
        }.buttonStyle(.plain).help(help).onHover { hover.on = $0 }
            .accessibilityAddTraits(active ? .isSelected : [])
    }
}

private struct SingleTerminalTitle: View {
    @ObservedObject var session: TerminalSession
    let customName: String?
    var body: some View { Text(customName ?? session.displayTitle) }
}

private struct TitlebarDragRegion: NSViewRepresentable {
    final class DragView: NSView {
        override func mouseDown(with event: NSEvent) {
            window?.performDrag(with: event)
        }
    }

    func makeNSView(context: Context) -> DragView { DragView() }
    func updateNSView(_ view: DragView, context: Context) {}
}

/// Shown once the shell is ready, never in front of it, and gone for good when dismissed.
struct IntroLine: View {
    @Environment(\.kajoChrome) private var chrome
    let dismiss: () -> Void

    var body: some View {
        let _ = chrome // redraw on theme change
        HStack(spacing: 14) {
            ForEach([("⌘K", "commands"), ("⌘T", "new tab"), ("⌘D", "split"), ("⌘F", "find"),
                     ("⌘,", "settings")], id: \.0) { key, label in
                HStack(spacing: 5) {
                    Text(key).font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(Color(nsColor: InstrumentStyle.paper))
                    Text(label)
                }
            }
            Spacer()
            Button("Got it", action: dismiss).buttonStyle(.plain)
                .foregroundStyle(Color(nsColor: InstrumentStyle.paper))
                .help("Hide these hints. The command palette lists everything.")
        }.font(.system(size: 11)).foregroundStyle(Color(nsColor: InstrumentStyle.detail))
            .padding(.horizontal, 12).frame(height: 24)
            .background(Color(nsColor: InstrumentStyle.field))
            .overlay(alignment: .top) { Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1) }
            .accessibilityElement(children: .contain)
            .accessibilityLabel("Keyboard hints")
    }
}

struct TerminalNotice: View {
    @Environment(\.kajoChrome) private var chrome
    @ObservedObject var session: TerminalSession
    let openShell: () -> Void

    @ViewBuilder
    var body: some View {
        let _ = chrome // redraw on theme change
        if let failure = session.failure {
            Text(failure).foregroundStyle(Color(nsColor: InstrumentStyle.attention))
        } else if session.pending != nil {
            Text("Terminal needs attention · ⌘⇧N").foregroundStyle(Color(nsColor: InstrumentStyle.attention))
        } else if session.finished {
            HStack(spacing: 12) {
                Text("Session ended")
                Button("New Shell", action: openShell)
            }.foregroundStyle(Color(nsColor: InstrumentStyle.detail))
        }
    }
}

struct KajoView: View {
    @ObservedObject var model: Workshop
    @ObservedObject var deck: TerminalDeck

    var commands: [KajoCommand] {
        let builtins: [KajoCommand] = [
            .init(title: "New Shell", detail: "Open another terminal in the current local directory",
                  shortcut: "⌘T", action: model.terminal),
            .init(title: "Rename Tab", detail: "Name the active tab; leave it blank to use the shell title",
                  action: { if let active = deck.active { model.renameTab(active) } }),
            .init(title: "Move Tab Left", detail: "Move the active tab without restarting its shells",
                  action: { deck.moveTab(-1) }),
            .init(title: "Move Tab Right", detail: "Move the active tab without restarting its shells",
                  action: { deck.moveTab(1) }),
            .init(title: "Split Terminal", detail: "Open a second shell alongside the active pane",
                  shortcut: "⌘D", action: { model.splitTerminal() }),
            .init(title: "Split Terminal Below", detail: "Open a second shell below the active pane",
                  action: { model.splitTerminal(stacked: true) }),
            .init(title: "Focus Other Pane", detail: "Switch terminals within this tab", action: deck.focusOtherPane),
            .init(title: "Widen Pane", detail: "Move the terminal divider", action: { deck.resizePane(48) }),
            .init(title: "Narrow Pane", detail: "Move the terminal divider", action: { deck.resizePane(-48) }),
            .init(title: "Back to Terminal", detail: "Dismiss the current instrument and return to its pane",
                  action: {
                      if model.returnTarget != nil { model.closeReturn() }
                      else if model.pluginVisible { model.closePlugin() }
                      else { model.hideResult() }
                  }),
            .init(title: "Return", detail: "See what changed and pick up notes for this workspace",
                  action: model.toggleReturn),
            .init(title: "Git Graph", detail: "History of this shell’s repository, or pick one you work in",
                  action: model.openGitGraph),
            .init(title: "Git Graph for Another Repository",
                  detail: "Choose from repositories in your shells, workspaces and Workshop",
                  action: model.switchGitGraphRepository),
            .init(title: "Workspaces", detail: "Find a named or recent local workspace", action: model.showWorkspaces),
            .init(title: "Save Workspace", detail: "Name this workspace and save its terminal layout",
                  action: model.saveCurrentWorkspace),
            .init(title: "Previous Workspace", detail: "Switch to the last workspace with an open terminal",
                  action: model.previousWorkspace),
            .init(title: "Terminal Settings", detail: "Font, theme, scrollback, and shell",
                  shortcut: "⌘,", action: { model.terminalSettingsVisible = true }),
            .init(title: "Find in Terminal", detail: "Search the active pane’s scrollback", shortcut: "⌘F", action: deck.showFind),
            .init(title: "Increase Text Size", detail: "Active terminal", shortcut: "⌘+", action: { deck.zoom(1) }),
            .init(title: "Decrease Text Size", detail: "Active terminal", shortcut: "⌘−", action: { deck.zoom(-1) }),
            .init(title: "Reset Text Size", detail: "Restore the configured terminal font size",
                  shortcut: "⌘0", action: { deck.zoom(nil) }),
            .init(title: "Open Worktree Shell", detail: "Choose a Git worktree", action: model.openWorktreeShell),
            .init(title: "Open Directory Shell", detail: "Choose a local folder without requiring Git",
                  action: model.openDirectoryShell),
            .init(title: "Start Agent", detail: "Codex or Claude Code via Toimija", action: model.startAgent),
            .init(title: "Next Attention", detail: "Jump to a marked terminal", shortcut: "⌘⇧N", action: deck.nextAttention),
            .init(title: "Review Changes", detail: "Staged and unstaged Git diff", action: model.review),
            .init(title: "Open File", detail: "Read-only preview", shortcut: "⌘P", action: model.openFile),
            .init(title: "Open File Reference", detail: "Resolve selected path:line in this tab", action: model.openReference),
            .init(title: "Inspect Commit", detail: "Resolve selected Git hash in this tab", action: model.inspectSelection),
            .init(title: "Workshop", detail: "Projects and registered worktrees", action: model.toggleWorkshop),
            .init(title: "Ohjaa · Briefing", detail: "Accepted knowledge for a worktree", action: { model.tool("ohjaa") }),
            .init(title: "Agent Sessions", detail: "Toimija · Who’s working, why, and where", shortcut: "⌘⇧S", action: model.openSessions),
            .init(title: "Vessa · Token Usage", detail: "Local recorded usage by UTC day", action: { model.tool("vessa") }),
            .init(title: "Sykli · Proof Status", detail: "Read local proof and review status", action: { model.tool("sykli") }),
        ]
        return model.customize(builtins) + model.pluginCommands + deck.tabs.map { session in
            .init(title: "Switch to \(deck.customTabName(for: session) ?? session.displayTitle)", detail: session.startingDirectory,
                  identity: session.id.uuidString,
                  action: { deck.activate(deck.preferredPane(in: session)); deck.focus() })
        }
    }

    private var paletteCommands: [KajoCommand] {
        switch model.palette.mode {
        case .commands: commands
        case .plugins: model.pluginCommands
        case .repositories: model.palette.choices
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            titlebar
            HSplitView {
                if let active = deck.active {
                    if deck.activeSplitIsStacked {
                        VSplitView { paneViews(active, stacked: true) }
                    } else {
                        HSplitView { paneViews(active, stacked: false) }
                    }
                } else {
                    Button("New Shell", action: model.terminal)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                if model.visible { WorkshopView(model: model).frame(idealWidth: 440) }
                if model.pluginVisible { PluginPane(model: model) }
                else if let target = model.returnTarget {
                    ReturnPane(target: target, close: model.closeReturn,
                               showEvidence: { model.openReturnEvidence($0, target: target) },
                               liveShells: { model.returnShells(in: target.workspace) },
                               jumpToShell: { model.jumpFromReturn(to: $0, target: target) },
                               dismissed: { deck.dismissAttention($0, workspace: target.workspace) }).id(target.id)
                }
                else if model.resultVisible, let inspector = model.inspector { resultPane(inspector) }
            }
            if let active = deck.active {
                TerminalNotice(session: active, openShell: model.terminal)
                    .font(.system(size: 11)).padding(.horizontal, 12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color(nsColor: InstrumentStyle.field))
            }
            let message = deck.status.isEmpty ? model.status : deck.status
            if !message.isEmpty {
                HStack(spacing: 10) {
                    Text(message).lineLimit(1).truncationMode(.middle).help(message).textSelection(.enabled)
                    Spacer()
                    Button("Dismiss", systemImage: "xmark") {
                        deck.status = ""
                        model.status = ""
                    }.labelStyle(.iconOnly).buttonStyle(.plain)
                }.font(.system(size: 11)).foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                    .padding(.horizontal, 12).frame(height: 24)
                    .background(Color(nsColor: InstrumentStyle.field))
                    .overlay(alignment: .top) {
                        Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1)
                    }
            } else if model.introVisible {
                IntroLine(dismiss: model.dismissIntro)
            }
        }.frame(minWidth: 650, minHeight: 320)
            .background(Color(nsColor: InstrumentStyle.field))
            .ignoresSafeArea(.container, edges: .top)
            .overlay(alignment: .top) {
                if model.paletteVisible {
                    ZStack(alignment: .top) {
                        Color.black.opacity(0.16).contentShape(Rectangle())
                            .onTapGesture { model.paletteVisible = false }
                            .accessibilityHidden(true)
                        CommandPalette(commands: paletteCommands, choose: { command in
                            model.palette.pending = command.action
                            model.paletteVisible = false
                        }, setShortcut: { command in
                            model.palette.pending = { model.setShortcut(command) }
                            model.paletteVisible = false
                        }, setup: model.pluginSetupCommands, close: { model.paletteVisible = false },
                           state: model.palette)
                            .padding(.top, 52)
                    }
                } else if model.workspaceNavigatorVisible {
                    ZStack(alignment: .top) {
                        Color.black.opacity(0.16).contentShape(Rectangle())
                            .onTapGesture { model.workspaceNavigatorVisible = false }
                            .accessibilityHidden(true)
                        WorkspaceNavigator(liveRoots: deck.liveWorkspaceRoots,
                                           open: { try await model.openWorkspace($0) },
                                           dismiss: { model.workspaceNavigatorVisible = false })
                            .padding(.top, 52)
                    }
                }
            }
            .onChange(of: model.workspaceNavigatorVisible) { _, visible in
                if !visible { deck.focus() }
            }
            .onChange(of: model.paletteVisible) { _, visible in
                // Let the overlay leave first so a chosen action can present its own UI.
                if !visible { DispatchQueue.main.async { model.paletteClosed() } }
            }
            .sheet(isPresented: $model.sessionsVisible, onDismiss: { deck.focus() }) {
                WorkSessionsView(model: model, deck: deck)
            }
            .sheet(item: $model.workspaceSaveRequest, onDismiss: { deck.focus() }) { request in
                SaveWorkspaceSheet(request: request) { model.workspaceStatus("Saved workspace “\($0)”.") }
            }
            .sheet(isPresented: $model.terminalSettingsVisible, onDismiss: { deck.focus() }) {
                TerminalSettings(apply: deck.applyPreferences)
            }
            .sheet(item: $model.pluginSetup, onDismiss: {
                if model.pluginSetupChanged {
                    model.pluginSetupChanged = false
                    model.showCommands(pluginsOnly: true)
                } else { deck.focus() }
            }) { mode in
                PluginSetupView(model: model, mode: mode)
            }
            // Last, so overlays and sheets inherit it too.
            .environment(\.kajoChrome, deck.palette.chrome)
    }

    private func paneViews(_ active: TerminalSession, stacked: Bool) -> some View {
        ForEach(deck.visiblePanes) { pane in
            TerminalSurface(session: pane).id(pane.id)
                .padding(.horizontal, 8).padding(.vertical, 4)
                .frame(minWidth: !stacked && deck.visiblePanes.count > 1 ? 160 : 300,
                       minHeight: stacked ? 110 : 220)
                .background(Color(nsColor: deck.preferences.background))
                .overlay(alignment: .top) {
                    if deck.visiblePanes.count > 1 && active === pane {
                        Rectangle().fill(Color(nsColor: InstrumentStyle.focus))
                            .frame(height: 2).allowsHitTesting(false).accessibilityHidden(true)
                    }
                }
                .overlay(alignment: .topTrailing) {
                    if deck.findVisible && active === pane { TerminalFind(deck: deck) }
                }
        }
    }

    private var titlebar: some View {
        HStack(spacing: 0) {
            TitlebarDragRegion().frame(width: 78)
            if deck.tabs.count > 1 {
                tabStrip
            } else {
                ZStack(alignment: .leading) {
                    TitlebarDragRegion()
                    if let active = deck.active {
                        SingleTerminalTitle(session: active, customName: deck.customTabName(for: active))
                            .lineLimit(1).truncationMode(.middle).font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                            .padding(.trailing, 10)
                            .contextMenu { Button("Rename Tab…") { model.renameTab(active) } }
                    }
                }
            }
            HStack(spacing: 16) {
                ChromeAction(title: "Plugins", active: model.pluginVisible && !model.gitGraphVisible,
                             help: "Browse and run plugin commands") { model.showCommands(pluginsOnly: true) }
                ChromeAction(title: "Return", active: model.returnTarget != nil,
                             help: "What changed in this workspace since you last looked", action: model.toggleReturn)
                ChromeAction(title: "Git Graph", active: model.gitGraphVisible,
                             help: "History of the repository this shell is in, or one you work in",
                             action: model.openGitGraph)
                Button { model.showCommands() } label: {
                    HStack(spacing: 6) {
                        Text("Commands")
                        Text("⌘K").font(.system(size: 11, design: .monospaced))
                            .padding(.horizontal, 4).padding(.vertical, 1)
                            .overlay(Rectangle().stroke(Color(nsColor: InstrumentStyle.rule), lineWidth: 1))
                    }.font(.system(size: 12)).foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                        .frame(height: 36).contentShape(Rectangle())
                }.buttonStyle(.plain).help("Open the command palette (⌘K)")
            }.padding(.leading, 12)
        }.frame(height: 36)
            .padding(.trailing, 14)
            .background(Color(nsColor: InstrumentStyle.field))
            .overlay(alignment: .bottom) {
                Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1).allowsHitTesting(false)
            }
    }

    private var tabStrip: some View {
        ScrollViewReader { scroll in
            ScrollView(.horizontal) {
                HStack(spacing: 0) {
                    ForEach(deck.tabs) { session in
                        TerminalTab(session: session, customName: deck.customTabName(for: session),
                                    selected: deck.active.map { deck.tabID(for: $0) } == session.id,
                                    activate: { deck.activate(deck.preferredPane(in: session)); deck.focus() },
                                    close: { model.closeTerminal(deck.preferredPane(in: session)) },
                                    rename: { model.renameTab(session) })
                            .id(session.id)
                    }
                    Button(action: model.terminal) {
                        Image(systemName: "plus").font(.system(size: 11, weight: .medium))
                            .frame(width: 30, height: 36).contentShape(Rectangle())
                    }.buttonStyle(.plain).accessibilityLabel("New Shell").help("New Shell (⌘T)")
                }
            }.scrollIndicators(.hidden)
                .onChange(of: deck.active.map { deck.tabID(for: $0) }, initial: true) { _, id in
                    if let id { scroll.scrollTo(id) }
                }
        }.font(.system(size: 12))
            .foregroundStyle(Color(nsColor: InstrumentStyle.detail))
            // Empty title bar space still moves the window.
            .background(TitlebarDragRegion())
    }

    private func resultPane(_ inspector: ViewData) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 12) {
                Text(inspector.title).font(.system(size: 13, weight: .semibold)).lineLimit(2)
                    .textSelection(.enabled).accessibilityAddTraits(.isHeader)
                Spacer(minLength: 0)
                if let url = model.previewURL {
                    Button("Open in TextEdit") {
                        guard let editor = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.TextEdit") else {
                            model.status = "TextEdit is unavailable."
                            return
                        }
                        NSWorkspace.shared.open([url], withApplicationAt: editor,
                                                configuration: NSWorkspace.OpenConfiguration())
                    }.font(.system(size: 12))
                }
                Button("Back to Terminal", systemImage: "xmark", action: model.hideResult)
                    .labelStyle(.iconOnly).help("Back to Terminal (Esc)")
            }.buttonStyle(.borderless).padding(.horizontal, 16).frame(height: 44)
            Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1)
            if let tree = inspector.tree {
                ScrollView { OutlineGroup([tree], id: \.id, children: \.branches) { node in
                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        Text(node.key).foregroundStyle(Color(nsColor: InstrumentStyle.paper))
                        Text(node.value).foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                    }.font(.system(size: 12, design: .monospaced)).textSelection(.enabled)
                }.padding(.horizontal, 12).padding(.vertical, 8) }
            } else {
                ScrollView([.vertical, .horizontal]) {
                    Text(inspector.text).font(.system(size: 12, design: .monospaced)).textSelection(.enabled)
                        .padding(16).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }.frame(minWidth: 300, idealWidth: 420, maxHeight: .infinity, alignment: .topLeading)
            .background(Color(nsColor: InstrumentStyle.rail))
            .onExitCommand(perform: model.hideResult)
    }

}

@MainActor
final class KajoApp: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private(set) var window: NSWindow?
    let model = Workshop()
    private let probe = CommandLine.arguments.dropFirst() == ["--terminal-probe"]
    private let typingProbe = CommandLine.arguments.dropFirst() == ["--typing-probe"]
    private let gitReviewProbe = CommandLine.arguments.dropFirst() == ["--git-review-probe"]
    private let workspaceProbe = CommandLine.arguments.dropFirst() == ["--workspace-probe"]
    private let repositoryProbe = CommandLine.arguments.dropFirst() == ["--repository-probe"]
    private var shortcutMonitor: Any?
    private var paletteObserver: AnyCancellable?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 580),
                              styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
                              backing: .buffered, defer: false)
        window.title = "Kajo"
        window.appearance = NSAppearance(named: InstrumentStyle.chrome.dark ? .darkAqua : .aqua)
        window.backgroundColor = InstrumentStyle.field
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        window.delegate = self
        if !probe && !typingProbe && !gitReviewProbe && !workspaceProbe && !repositoryProbe {
            do {
                let settings = try TerminalPreferences.load()
                model.terminals.applyPreferences(settings)
                if let shell = settings.shell, !TerminalDeck.canLaunch(shell) {
                    model.status = "The configured shell is unavailable. Using the default shell."
                }
            }
            catch { model.status = "Terminal settings could not be loaded: \(error.localizedDescription)" }
        }
        do { try model.terminals.openShell(probe: probe || typingProbe || gitReviewProbe || workspaceProbe
                                                   || repositoryProbe) }
        catch { model.status = error.localizedDescription }
        // Native controls and the frame follow the terminal theme's lightness.
        paletteObserver = model.terminals.$palette.sink { [weak window] palette in
            window?.appearance = NSAppearance(named: palette.chrome.dark ? .darkAqua : .aqua)
            window?.backgroundColor = NSColor(rgb: palette.chrome.ground)
        }
        let probing = probe || typingProbe || gitReviewProbe || workspaceProbe || repositoryProbe
        model.introVisible = !probing && !UserDefaults.standard.bool(forKey: Workshop.introDismissedKey)
        window.contentView = NSHostingView(rootView: KajoView(model: model, deck: model.terminals))
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window
        if let menu = NSApplication.shared.mainMenu { model.defaultShortcuts = MenuShortcut.all(menu) }
        shortcutMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, event.window === self.window, self.window?.attachedSheet == nil,
                  !self.model.recordingShortcut, !self.model.paletteVisible,
                  NSApplication.shared.modalWindow == nil, let chord = MenuShortcut.chord(event),
                  let key = self.model.bindings.first(where: { $0.value == chord })?.key,
                  let command = KajoView(model: self.model, deck: self.model.terminals).commands.first(where: { $0.identity == key }) else { return event }
            if !event.isARepeat { command.action() }
            return nil
        }
        if repositoryProbe {
            runRepositoryProbe(window)
        } else if workspaceProbe {
            runWorkspaceProbe(window)
        } else if gitReviewProbe {
            model.start()
            runGitReviewProbe()
        } else if typingProbe {
            runTypingProbe()
        } else if probe {
            runProbe(window)
        } else {
            model.start()
            NSApplication.shared.activate(ignoringOtherApps: true)
        }
    }

    @objc func newShell() {
        if probe { try? model.terminals.openShell(probe: true, inheritDirectory: true) }
        else { model.terminal() }
    }
    @objc func renameTab() {
        if let active = model.terminals.active { model.renameTab(active) }
    }
    @objc func closeTab() {
        if let active = model.terminals.active { model.closeTerminal(active) }
        else { window?.performClose(nil) }
    }
    @objc func selectTab(_ sender: NSMenuItem) {
        let tabs = model.terminals.tabs
        let target = sender.tag == 9 ? tabs.last : (tabs.indices.contains(sender.tag - 1) ? tabs[sender.tag - 1] : nil)
        if let target { model.terminals.activate(model.terminals.preferredPane(in: target)) }
        model.terminals.focus()
    }
    @objc func commands() { model.showCommands() }
    @objc func terminalSettings() { model.terminalSettingsVisible = true }
    @objc func showReturn() { model.toggleReturn() }
    @objc func openFile() { model.openFile() }
    @objc func openDirectoryShell() { model.openDirectoryShell() }
    @objc func workshop() { model.toggleWorkshop() }
    @objc func inspectHere() { model.inspectSelection() }
    @objc func startAgent() { model.startAgent() }
    @objc func agentSessions() { model.openSessions() }
    @objc func nextAttention() { model.terminals.nextAttention() }
    @objc func review() { model.review() }
    @objc func nextPane() { model.terminals.cycle(1) }
    @objc func previousPane() { model.terminals.cycle(-1) }
    @objc func splitTerminal() { model.splitTerminal(probe: probe || gitReviewProbe) }
    @objc func splitTerminalBelow() { model.splitTerminal(probe: probe || gitReviewProbe, stacked: true) }
    @objc func moveTabLeft() { model.terminals.moveTab(-1) }
    @objc func moveTabRight() { model.terminals.moveTab(1) }
    @objc func focusOtherPane() { model.terminals.focusOtherPane() }
    @objc func widenPane() { model.terminals.resizePane(48) }
    @objc func narrowPane() { model.terminals.resizePane(-48) }
    @objc func increaseText() { model.terminals.zoom(1) }
    @objc func decreaseText() { model.terminals.zoom(-1) }
    @objc func resetText() { model.terminals.zoom(nil) }
    @objc func findInTerminal() { model.terminals.showFind() }
    @objc func nextMatch() { model.terminals.find(forward: true) }
    @objc func previousMatch() { model.terminals.find(forward: false) }

    func windowShouldClose(_ sender: NSWindow) -> Bool { confirmClose() }
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        window?.deminiaturize(nil)
        window?.makeKeyAndOrderFront(nil)
        return false
    }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        confirmClose() ? .terminateNow : .terminateCancel
    }

    private func confirmClose() -> Bool {
        guard model.terminals.hasLiveSessions else { return true }
        let alert = NSAlert()
        alert.messageText = "Close Kajo and its local terminal sessions?"
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Close Kajo")
        guard alert.runModal() == .alertSecondButtonReturn else { return false }
        model.terminals.stopAll()
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }

    @MainActor
    private func runTypingProbe() {
        NSApplication.shared.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
        Task { @MainActor in
            guard let session = model.terminals.active else { exit(1) }
            let deadline = ContinuousClock.now.advanced(by: .seconds(4))
            while !session.hasOutput && ContinuousClock.now < deadline { try? await Task.sleep(for: .milliseconds(20)) }
            var status: Int32 = 0
            do {
                guard session.hasOutput else { throw KajoError("The probe shell did not start.") }
                let times = try await session.terminal.measureEcho()
                print(String(format: "PTY input to rendered echo (%@): %d samples, median %.2f ms, max %.2f ms",
                             session.terminal.isUsingMetalRenderer ? "Metal" : "Core Graphics", times.count,
                             times[times.count / 2], times.last ?? 0))
            } catch { fputs("FAIL: \(error.localizedDescription)\n", stderr); status = 1 }
            model.terminals.stopAll()
            exit(status)
        }
    }

    @MainActor
    private func runProbe(_ window: NSWindow) {
        Task { @MainActor in
            guard let session = model.terminals.active else { exit(1) }
            let view = session.terminal
            @MainActor func pressCommand(_ key: String, code: UInt16,
                                         modifiers: NSEvent.ModifierFlags = .command) -> Bool {
                guard let command = NSEvent.keyEvent(with: .keyDown, location: .zero,
                                                modifierFlags: modifiers, timestamp: 0,
                                                windowNumber: window.windowNumber, context: nil,
                                                characters: key, charactersIgnoringModifiers: key,
                                                isARepeat: false, keyCode: code) else { return false }
                return NSApp.mainMenu?.performKeyEquivalent(with: command) == true
            }
            guard pressCommand("k", code: 40), model.paletteVisible else {
                fputs("FAIL: ⌘K did not reach the command palette.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let commands = KajoView(model: model, deck: model.terminals).commands
            guard KajoCommand.matching("return", in: commands).first?.title == "Return",
                  KajoCommand.matching("directory shell", in: commands).first?.title == "Open Directory Shell",
                  KajoCommand.matching("odsh", in: commands).contains(where: { $0.title == "Open Directory Shell" }),
                  KajoCommand.matching("no matching operation here", in: commands).isEmpty else {
                fputs("FAIL: Palette search did not prefer command titles over help text.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            model.paletteVisible = false
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            @MainActor
            func waitFor(_ predicate: () -> Bool) async -> Bool {
                while ContinuousClock.now < deadline {
                    if predicate() { return true }
                    try? await Task.sleep(for: .milliseconds(25))
                }
                return false
            }
            func buffer() -> String { String(decoding: view.getBufferAsData(), as: UTF8.self) }
            try? await Task.sleep(for: .milliseconds(400))
            view.send(txt: "[[ -t 0 && -t 1 && $PWD == /private/tmp ]] && print -r -- KAJO_${ZSH_NAME}_PTY_OK\r")
            guard await waitFor({ session.hasOutput && buffer().contains("KAJO_zsh_PTY_OK") }) else {
                fputs("FAIL: Kajo did not report and render interactive zsh output.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: #"/bin/bash --noprofile --norc -ic '[[ -t 0 && -t 1 ]] && printf "KAJO_%s_PTY_OK\n" bash'"# + "\r")
            guard await waitFor({ buffer().contains("KAJO_bash_PTY_OK") }) else {
                fputs("FAIL: Interactive bash did not write through the terminal.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: both zsh and bash ran interactively on the live PTY.")
            guard view.layer?.backgroundColor == InstrumentStyle.field.cgColor else {
                fputs("FAIL: Kajo did not apply the terminal background.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let frame = view.convert(view.bounds, to: nil)
            let topInset = window.frame.height - frame.maxY
            guard (39...41).contains(topInset),
                  window.standardWindowButton(.closeButton)?.isHidden == false else {
                fputs("FAIL: Terminal does not sit below the native controls (top inset: \(topInset)).\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "print -n -- $'\\e]2;Kajo live title\\a'\r")
            guard await waitFor({ session.displayTitle == "Kajo live title" }) else {
                fputs("FAIL: The shell's title did not reach the tab.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let normalGrid = view.terminalStateSnapshot().dimensions
            let normalFont = view.font.pointSize
            guard pressCommand("=", code: 24), await waitFor({
                let grid = view.terminalStateSnapshot().dimensions
                return view.font.pointSize == normalFont + 1 && grid.rows < normalGrid.rows && grid.cols <= normalGrid.cols
            }) else {
                fputs("FAIL: Terminal zoom did not enlarge the font and reduce the grid.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let zoomedGrid = view.terminalStateSnapshot().dimensions
            view.send(txt: "print -r -- ZOOM_$(stty size)_OK\r")
            guard await waitFor({ buffer().contains("ZOOM_\(zoomedGrid.rows) \(zoomedGrid.cols)_OK") }),
                  pressCommand("0", code: 29), await waitFor({
                      let grid = view.terminalStateSnapshot().dimensions
                      return view.font.pointSize == normalFont && grid.rows == normalGrid.rows && grid.cols == normalGrid.cols
                  }) else {
                fputs("FAIL: The PTY did not follow zoom or reset did not restore the original grid.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "print -r -- RESET_$(stty size)_OK\r")
            guard await waitFor({ buffer().contains("RESET_\(normalGrid.rows) \(normalGrid.cols)_OK") }) else {
                fputs("FAIL: The PTY did not restore the original grid after zoom reset.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let pid = view.process.shellPid
            var settings = TerminalPreferences.defaults
            settings.fontSize = 22
            settings.theme = .light
            settings.cursor = .bar
            settings.lineSpacing = 1.2
            settings.colors = TerminalColors(foreground: nil, background: "#E8DCC7", selection: nil, ansi: nil)
            settings.scrollbackLines = 200
            model.terminals.applyPreferences(settings)
            guard await waitFor({
                view.font.pointSize == 22 && view.nativeBackgroundColor == settings.background
                    && view.lineSpacing == 1.2 && view.terminalStateSnapshot().cursorStyle == .steadyBar
                    && view.process.shellPid == pid && view.terminalStateSnapshot().dimensions.rows < normalGrid.rows
            }), pressCommand("=", code: 24), pressCommand("0", code: 29), view.font.pointSize == 22 else {
                fputs("FAIL: Applying appearance did not update the live terminal or set its zoom baseline.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            model.terminals.applyPreferences(.defaults)
            guard await waitFor({
                view.font.pointSize == normalFont && view.nativeBackgroundColor == InstrumentStyle.field
                    && view.lineSpacing == 1
                    && view.terminalStateSnapshot().dimensions.rows == normalGrid.rows
            }) else {
                fputs("FAIL: Reapplying default appearance did not restore the live terminal.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: custom color, cursor and line spacing update the existing PTY and its zoom baseline.")
            let before = view.terminalStateSnapshot().dimensions.cols
            let size = window.contentView?.bounds.size ?? .zero
            window.setContentSize(NSSize(width: size.width + 180, height: size.height))
            guard await waitFor({ view.terminalStateSnapshot().dimensions.cols > before }) else {
                fputs("FAIL: Kajo did not resize the terminal grid.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            let grid = view.terminalStateSnapshot().dimensions
            view.send(txt: "print -r -- GRID_$(stty size)_OK\r")
            guard await waitFor({ buffer().contains("GRID_\(grid.rows) \(grid.cols)_OK") }) else {
                fputs("FAIL: app grid resized but the shell did not see it.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "print -r -- '[''a+b'']'; repeat 90 print -r -- filler; print -r -- KAJO_SEARCH_$((1+2))\r")
            let deck = model.terminals
            guard await waitFor({ buffer().contains("KAJO_SEARCH_3") }),
                  pressCommand("f", code: 3), deck.findVisible,
                  await waitFor({ window.firstResponder is NSTextView }) else {
                fputs("FAIL: Terminal Find did not open with keyboard focus.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            deck.findQuery = "[A+B]"
            guard pressCommand("g", code: 5), view.getSelection() == "[a+b]" else {
                fputs("FAIL: Terminal Find did not select the literal scrollback match.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            view.send(txt: "cd /private/var/tmp\r")
            guard await waitFor({ session.childDirectory == "/private/var/tmp" }) else {
                fputs("FAIL: Could not change the original shell’s local directory.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            guard pressCommand("t", code: 17), let second = model.terminals.active, second !== session,
                  !deck.findVisible, deck.findQuery.isEmpty,
                  await waitFor({ second.hasOutput && window.firstResponder === second.terminal }),
                  pressCommand("1", code: 18), await waitFor({ window.firstResponder === view }),
                  model.terminals.active === session,
                  pressCommand("9", code: 25), await waitFor({ window.firstResponder === second.terminal }),
                  model.terminals.active === second else {
                fputs("FAIL: tab shortcuts did not open, select, and focus the expected shells.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            guard second.childDirectory == "/private/var/tmp", second.workspaceKey == session.workspaceKey else {
                fputs("FAIL: New tab did not inherit the focused shell’s local directory and Return workspace.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            second.terminal.send(txt: "exit\r")
            guard await waitFor({ second.finished }), pressCommand("w", code: 13),
                  model.terminals.sessions.count == 1, model.terminals.active === session,
                  await waitFor({ window.firstResponder === view }) else {
                fputs("FAIL: ⌘W did not close the ended tab and refocus the original terminal.\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
            guard pressCommand("d", code: 2), let peer = deck.active, peer !== session,
                  await waitFor({
                      deck.tabs.count == 1 && deck.visiblePanes.count == 2 && peer.hasOutput
                          && window.firstResponder === peer.terminal && view.window === window
                  }) else {
                fputs("FAIL: Split Terminal did not open a second live pane in the same tab.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let originalPID = view.process.shellPid
            let peerColumns = peer.terminal.terminalStateSnapshot().dimensions.cols
            guard peer.childDirectory == "/private/var/tmp", peer.workspaceKey == session.workspaceKey else {
                fputs("FAIL: Split did not inherit the focused shell’s local directory and Return workspace.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: new tabs and splits inherit the focused shell's local directory and Return workspace.")
            guard originalPID > 0, peer.terminal.process.shellPid > 0,
                  peer.terminal.process.shellPid != originalPID else {
                fputs("FAIL: The panes did not have distinct PTYs.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let widened = pressCommand("=", code: 24, modifiers: [.command, .option])
            guard widened, await waitFor({ peer.terminal.terminalStateSnapshot().dimensions.cols > peerColumns }) else {
                let columns = peer.terminal.terminalStateSnapshot().dimensions.cols
                fputs("FAIL: Widen Pane did not resize the PTY (menu: \(widened), columns: \(peerColumns) → \(columns)).\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let wasPeer = deck.active === peer
            let switched = pressCommand("o", code: 31, modifiers: [.command, .option])
            guard switched,
                  await waitFor({ window.firstResponder === view && deck.active === session }) else {
                fputs("FAIL: Focus Other Pane did not select the original terminal (menu: \(switched), started in peer: \(wasPeer)).\n", stderr)
                deck.stopAll()
                exit(1)
            }
            deck.focusOtherPane()
            peer.terminal.send(txt: "exit\r")
            guard await waitFor({ peer.finished }), pressCommand("w", code: 13),
                  await waitFor({ deck.visiblePanes.count == 1 && window.firstResponder === view }),
                  view.process.shellPid == originalPID else {
                fputs("FAIL: Closing the split did not preserve and refocus the original PTY.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: keyboard split, resize, switch and close preserve separate PTYs and the original shell.")
            @MainActor func renameThroughSheet(_ name: String) async -> Bool {
                func control<T: NSView>(in view: NSView, matching: (T) -> Bool) -> T? {
                    if let match = view as? T, matching(match) { return match }
                    for child in view.subviews {
                        if let match = control(in: child, matching: matching) { return match }
                    }
                    return nil
                }
                renameTab()
                guard await waitFor({ window.attachedSheet != nil }),
                      let content = window.attachedSheet?.contentView,
                      let field = control(in: content, matching: { (field: NSTextField) in field.isEditable }),
                      let save = control(in: content, matching: { (button: NSButton) in button.title == "Save" }) else {
                    return false
                }
                field.stringValue = name
                // End text editing before clicking so the field editor cannot restore its old value.
                field.currentEditor()?.string = name
                save.performClick(nil)
                return await waitFor({ window.attachedSheet == nil && window.firstResponder === deck.active?.terminal })
            }
            guard await renameThroughSheet("Release notes"),
                  deck.customTabName(for: session) == "Release notes" else {
                fputs("FAIL: Rename Tab did not save the custom tab name.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            try? deck.openShell(probe: true)
            guard let last = deck.active, last !== session,
                  deck.customTabName(for: last) == nil,
                  await waitFor({ last.hasOutput }), pressCommand("1", code: 18),
                  pressCommand("d", code: 2), let surviving = deck.active, surviving !== session,
                  deck.customTabName(for: surviving) == "Release notes",
                  await waitFor({ surviving.hasOutput }) else {
                fputs("FAIL: Could not prepare the first-pane close probe.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            let survivingPID = surviving.terminal.process.shellPid
            deck.focusOtherPane()
            view.send(txt: "exit\r")
            guard await waitFor({ session.finished }), pressCommand("w", code: 13),
                  await waitFor({ window.firstResponder === surviving.terminal }),
                  deck.tabs.first === surviving, deck.tabs.last === last,
                  deck.customTabName(for: surviving) == "Release notes",
                  survivingPID > 0, surviving.terminal.process.shellPid == survivingPID else {
                fputs("FAIL: Closing the first pane did not preserve the sibling's tab order and live PTY.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: closing the first pane keeps its sibling in the original tab position.")
            surviving.terminal.send(txt: "printf '\\033]2;Shell task running\\007'\r")
            guard await waitFor({ surviving.programTitle == "Shell task running" }),
                  deck.customTabName(for: surviving) == "Release notes",
                  await renameThroughSheet(""),
                  deck.customTabName(for: surviving) == nil else {
                fputs("FAIL: The custom name did not override and restore the current shell title.\n", stderr)
                deck.stopAll()
                exit(1)
            }
            print("PASS Kajo.app: tab naming survives split and owner-pane close; clearing restores the shell title.")
            do {
                try deck.openShell(directory: "/private/var/tmp", probe: true)
                guard let folder = deck.active, folder.worktree == nil, folder.workspaceKey != session.workspaceKey,
                      await waitFor({ folder.hasOutput && folder.childDirectory == "/private/var/tmp" }) else {
                    throw KajoError("Opening a plain folder did not create a shell with its own Return workspace.")
                }
                print("PASS Kajo.app: Command Palette ranks titles first; a plain local folder opens its own workspace.")
            } catch {
                fputs("FAIL: \(error.localizedDescription)\n", stderr)
                deck.stopAll()
                exit(1)
            }
            if let root = ProcessInfo.processInfo.environment["KAJO_SESSION_PROBE_ROOT"] {
                do { try await verifyAgentSessionJump(root, window: window) }
                catch {
                    fputs("FAIL: \(error.localizedDescription)\n", stderr)
                    model.terminals.stopAll()
                    exit(1)
                }
            }
            print("PASS Kajo.app: literal scrollback find with keyboard focus and tab isolation; title, zoom, native controls and tab shortcuts; zsh PTY resized from \(before) to \(grid.cols) columns.")
            model.terminals.stopAll()
            exit(0)
        }
    }

    private func runGitReviewProbe() {
        Task { @MainActor in
            guard let root = ProcessInfo.processInfo.environment["KAJO_GIT_PROBE_ROOT"] else { exit(2) }
            do {
                guard let window else { throw KajoError("Kajo did not open a window.") }
                try await verifyGitReviewVisibility(root, window: window)
                model.terminals.stopAll()
                exit(0)
            } catch {
                fputs("FAIL: \(error.localizedDescription)\n", stderr)
                model.terminals.stopAll()
                exit(1)
            }
        }
    }

    private func runWorkspaceProbe(_ window: NSWindow) {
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
            exit(result)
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
        func waitFor(_ description: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(5))
            while !condition() {
                guard ContinuousClock.now < deadline else { throw KajoError(description) }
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
        let oldPID = first.terminal.process.shellPid
        first.terminal.send(txt: "cd ../elsewhere\r")
        try await waitFor("The real shell did not enter the external directory.") { first.childDirectory == outside }
        try deck.openShell(directory: split, probe: true, split: true, workspaceKey: root, stacked: true)
        guard let peer = deck.active else { throw KajoError("Could not open a live split.") }
        try await waitFor("The split shell did not start in its directory.") { peer.childDirectory == split }
        try await waitFor("Split Below did not place both live panes on the vertical axis.") {
            let top = first.terminal.convert(first.terminal.bounds, to: nil)
            let bottom = peer.terminal.convert(peer.terminal.bounds, to: nil)
            return top.midY > bottom.midY + 50 && abs(top.midX - bottom.midX) < 20
        }
        deck.setTabName("Primary", for: peer)
        try deck.openShell(directory: additional, probe: true, workspaceKey: root)
        guard let second = deck.active else { throw KajoError("Could not open the second workspace tab.") }
        deck.setTabName("Second", for: second)
        try await waitFor("The second tab did not start.") { second.hasOutput }
        try deck.openShell(directory: missing, probe: true, workspaceKey: root)
        guard let unavailable = deck.active else { throw KajoError("Could not open the unavailable-directory fixture tab.") }
        deck.activate(second)
        guard let moveLeft = commands.first(where: { $0.title == "Move Tab Left" }),
              let moveRight = commands.first(where: { $0.title == "Move Tab Right" }) else {
            throw KajoError("The palette does not offer tab reordering.")
        }
        moveLeft.action()
        guard deck.tabs.filter({ $0.workspaceKey == root }).map(\.id) == [second.id, first.id, unavailable.id],
              deck.active === second, first.terminal.process.shellPid == oldPID else {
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
        guard deck.active === peer, deck.sessions.count == count, first.terminal.process.shellPid == oldPID,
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
        try await waitFor("Restored terminals did not start fresh PTYs in the saved directories.") {
            restored.hasOutput && restoredPeer.hasOutput && restored.childDirectory == outside
                && restoredPeer.childDirectory == split && restored.terminal.process.shellPid != oldPID
                && window.firstResponder === restored.terminal
        }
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
        guard model.returnTarget?.workspace == alternate else {
            throw KajoError("Return did not follow the newly chosen workspace.")
        }
        model.closeReturn()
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

    private func verifyGitReviewVisibility(_ root: String, window: NSWindow) async throws {
        let linked = try Workspace.resolveWorktree(URL(fileURLWithPath: root).appendingPathComponent("history checkout"))
        try model.terminals.openShell(worktree: root, probe: true)
        try model.terminals.openShell(worktree: root, probe: true, split: true)
        guard let origin = model.terminals.active else { throw KajoError("The probe shell did not open.") }
        model.repository = root
        model.pluginManifests = try Plugins.load()
        func waitFor(_ condition: () -> Bool) async throws -> Bool {
            let deadline = ContinuousClock.now.advanced(by: .seconds(4))
            while !condition() && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(25))
            }
            return condition()
        }
        func openHistory() async throws {
            model.openGitGraph()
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
        guard try await waitFor({ origin.hasOutput && window.firstResponder === origin.terminal }) else {
            throw KajoError("The probe shell did not start and take focus.")
        }
        origin.terminal.send(txt: "cd 'history checkout' && print -r -- KAJO_${ZSH_NAME}_LINKED_WORKTREE")
        try postKey("\r", code: 36)
        guard try await waitFor({
            String(decoding: origin.terminal.getBufferAsData(), as: UTF8.self).contains("KAJO_zsh_LINKED_WORKTREE")
        }) else {
            throw KajoError("The probe shell did not enter the linked checkout.")
        }
        try await openHistory()
        print("PASS Kajo.app: Git Graph opened the branch in the focused shell after cd to a linked worktree.")
        guard try await waitFor({ model.pluginSelection != nil && window.firstResponder !== origin.terminal }) else {
            throw KajoError("Git History did not take keyboard focus.")
        }
        guard let peer = model.terminals.visiblePanes.first(where: { $0 !== origin }),
              let graph = window.firstResponder else { throw KajoError("The probe lost its split or Git focus.") }
        let directory = try LocalTransport.directory()
        guard try await waitFor({ FileManager.default.fileExists(atPath: directory.appendingPathComponent("socket").path) }) else {
            throw KajoError("The probe's local publication socket did not start.")
        }
        let request = Request(kind: .json, value: "{\"source\":\"other pane\"}", directory: nil, pane: peer.paneToken)
        let published = try await Task.detached { try LocalTransport.call(request, directory: directory) }.value
        guard published.error == nil, model.pluginVisible, !model.resultVisible, window.firstResponder === graph else {
            throw KajoError("A background publication displaced the focused Git graph.")
        }
        model.terminals.activate(peer)
        try postKey("\u{1b}", code: 53)
        guard try await waitFor({ !model.pluginVisible }) else {
            throw KajoError("Escape did not dismiss the focused Git History pane.")
        }
        guard try await waitFor({ window.firstResponder === origin.terminal }),
              model.terminals.active === origin else {
            throw KajoError("Closing Git History did not refocus its originating shell.")
        }
        // Execute a command already at the prompt; Return must go through AppKit to reach the shell.
        origin.terminal.send(txt: "print -r -- KAJO_${ZSH_NAME}_HISTORY_RETURN")
        try postKey("\r", code: 36)
        guard try await waitFor({
            String(decoding: origin.terminal.getBufferAsData(), as: UTF8.self).contains("KAJO_zsh_HISTORY_RETURN")
        }) else {
            throw KajoError("The originating shell did not receive keyboard input after closing Git History.")
        }
        print("PASS Kajo.app: Escape closed the focused Git graph and Return reached its original zsh PTY.")
        guard model.resultVisible, model.inspector?.title == "JSON" else {
            throw KajoError("Closing Git History did not reveal the waiting publication.")
        }
        model.hideResult()
        guard window.firstResponder === peer.terminal, model.terminals.active === peer else {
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
              window.firstResponder === origin.terminal else {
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
        model.hideResult()
        guard try await waitFor({ !model.resultVisible && window.firstResponder === origin.terminal }) else {
            throw KajoError("Closing the inspector did not return focus to the pane that opened it.")
        }
        print("PASS Kajo.app: Git History and review retain their originating pane inside a live split.")
        print("PASS Kajo.app: Git History opened; Review Changes replaced it without changing tabs.")
        try await verifyReturn(origin: origin, linked: linked, directory: directory, window: window)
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
              origin.childDirectory == linked, window.firstResponder === origin.terminal else {
            throw KajoError("Return did not open on the starting workspace while preserving shell focus.")
        }
        let snapshot = try await Task.detached {
            let before = try ContextSnapshot.load(workspace: workspace)
            guard let recorded = before.records.first(where: { $0.kind == .publication && $0.hasEvidence }),
                  try ContextSnapshot.evidence(workspace: workspace, id: recorded.id).tree != nil else {
                throw KajoError("A tagged socket publication was not stored as evidence.")
            }
            let untagged = try LocalTransport.call(Request(kind: .json, value: "null"), directory: directory)
            let reason = try JSONSerialization.data(withJSONObject: ["token": token, "reason": "Return probe"])
            let attention = try LocalTransport.call(Request(kind: .attention, value: String(decoding: reason, as: UTF8.self)),
                                                    directory: directory)
            let after = try ContextSnapshot.load(workspace: workspace)
            guard untagged.error == nil, attention.error == nil,
                  after.records.filter({ $0.kind == .publication }).count == before.records.filter({ $0.kind == .publication }).count,
                  after.records.contains(where: { $0.kind == .attention && $0.outstanding }),
                  try ContextSnapshot.load(workspace: linked).records.isEmpty else {
                throw KajoError("Return stored an unattributed publication or lost an authorized attention request.")
            }
            return after
        }.value
        guard model.returnTarget == target, window.firstResponder === origin.terminal,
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
                let reply = try LocalTransport.call(Request(kind: .attention, value: String(decoding: signal, as: UTF8.self)),
                                                    directory: directory)
                if let error = reply.error { throw KajoError(error) }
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
        model.closeReturn()
        guard model.returnTarget == nil, window.firstResponder === origin.terminal else {
            throw KajoError("Closing Return did not restore its terminal focus.")
        }
        model.hideResult()
        model.toggleReturn()
        guard let refreshedTarget = model.returnTarget,
              let other = model.returnShells(in: workspace).first(where: { $0.id != origin.id }),
              let destination = model.terminals.sessions.first(where: { $0.id == other.id }),
              snapshot.changes != nil else {
            throw KajoError("Return did not include the other live pane or the Git counts.")
        }
        let shellPid = destination.terminal.process.shellPid
        let deferred = try await Task.detached {
            try LocalTransport.call(Request(kind: .json, value: "{\"marker\":\"return-jump-publication\"}"),
                                    directory: directory)
        }.value
        guard deferred.error == nil, !model.resultVisible, model.returnTarget == refreshedTarget else {
            throw KajoError("An untagged publication interrupted Return instead of waiting.")
        }
        model.jumpFromReturn(to: other.id, target: refreshedTarget)
        let deadline = ContinuousClock.now.advanced(by: .seconds(3))
        while window.firstResponder !== destination.terminal && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        guard model.returnTarget == nil, window.firstResponder === destination.terminal,
              destination.terminal.process.shellPid == shellPid else {
            throw KajoError("Choosing a live terminal from Return did not focus its existing PTY.")
        }
        guard model.resultVisible,
              model.inspector?.tree?.children.first(where: { $0.key == "marker" })?.value == "return-jump-publication" else {
            throw KajoError("Jumping from Return stranded a deferred untagged publication.")
        }
        destination.terminal.send(txt: "exit 37\r")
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
        model.hideResult()
        model.terminals.activate(origin)
        model.terminals.focus()
        print("PASS Kajo.app: dismissing older attention preserved the newer badge; dismissing the current request cleared it.")
        print("PASS Kajo.app: a real SwiftTerm exit was recorded as historical, non-attention evidence.")
        print("PASS Kajo.app: Return includes Git counts and can focus another live pane without replacing its PTY.")
        print("PASS Kajo.app: jumping from Return revealed the deferred untagged publication without moving terminal focus.")
        print("PASS Kajo.app: Return uses the stable workspace, stores tagged publications and attention only, and leaves keyboard focus with the shell.")
    }

    private func verifyAgentSessionJump(_ root: String, window: NSWindow) async throws {
        let deck = model.terminals
        let context = try AgentContext.load(root)
        guard let executable = TerminalEnvironment.executable("toimija") else {
            throw KajoError("The agent session probe needs Toimija on PATH.")
        }
        func launch(_ intent: String) throws -> TerminalSession {
            try deck.openAgent(context: context, tool: "codex",
                               command: ["toimija", "run", "--intent=\(intent)", "--", "/bin/sleep", "15"])
            guard let tab = deck.active else { throw KajoError("The agent probe tab did not open.") }
            return tab
        }
        let first = try launch("Probe first tab")
        let deadline = ContinuousClock.now.advanced(by: .seconds(8))
        while first.terminal.process.shellPid == 0 && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(25))
        }
        guard first.terminal.process.shellPid > 0 else { throw KajoError("First wrapper did not start.") }
        let second = try launch("Probe second tab")
        while ContinuousClock.now < deadline {
            let report = try Inspector.workSessions(executable, worktrees: [context.worktree, context.worktree])
            if let a = report.sessions.first(where: { $0.intent == "Probe first tab" }),
               let b = report.sessions.first(where: { $0.intent == "Probe second tab" }) {
                guard !report.partial, a.id != b.id, deck.tab(for: a) === first, deck.tab(for: b) === second,
                      deck.jump(to: a) else {
                    throw KajoError("The real Toimija report did not map both wrappers to the right tabs.")
                }
                while window.firstResponder !== first.terminal && ContinuousClock.now < deadline {
                    try await Task.sleep(for: .milliseconds(25))
                }
                guard window.firstResponder === first.terminal else { throw KajoError("The jump did not focus the first agent tab.") }
                print("PASS Kajo.app: two real Toimija wrappers in one worktree resolve to separate tabs; jump focuses the intended terminal.")
                return
            }
            try await Task.sleep(for: .milliseconds(60))
        }
        throw KajoError("Toimija did not report both probe sessions.")
    }
}

@MainActor
func runKajo() {
    LocalTransport.raiseOpenFileLimit()
    let app = NSApplication.shared
    let probe = CommandLine.arguments.count == 2 &&
        ["--terminal-probe", "--typing-probe", "--git-review-probe", "--workspace-probe",
         "--repository-probe"].contains(CommandLine.arguments[1])
    _ = app.setActivationPolicy(probe ? .accessory : .regular)
    let menu = NSMenu()
    let delegate = KajoApp()
    let application = NSMenuItem()
    application.submenu = NSMenu()
    application.submenu?.addItem(withTitle: "Terminal Settings…", action: #selector(KajoApp.terminalSettings),
                                 keyEquivalent: ",").target = delegate
    application.submenu?.addItem(.separator())
    application.submenu?.addItem(withTitle: "Quit Kajo", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
    menu.addItem(application)
    let edit = NSMenuItem()
    edit.submenu = NSMenu(title: "Edit")
    edit.submenu?.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
    edit.submenu?.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
    edit.submenu?.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
    let find = NSMenuItem(title: "Find", action: nil, keyEquivalent: "")
    find.submenu = NSMenu(title: "Find")
    let findShortcuts: [(String, Selector, String, NSEvent.ModifierFlags)] = [
        ("Find in Terminal", #selector(KajoApp.findInTerminal), "f", .command),
        ("Next Match", #selector(KajoApp.nextMatch), "g", .command),
        ("Previous Match", #selector(KajoApp.previousMatch), "g", [.command, .shift])
    ]
    for (title, action, key, modifiers) in findShortcuts {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.target = delegate
        item.keyEquivalentModifierMask = modifiers
        find.submenu?.addItem(item)
    }
    edit.submenu?.addItem(find)
    menu.addItem(edit)
    let terminalMenu = NSMenuItem()
    terminalMenu.submenu = NSMenu(title: "Terminal")
    for (title, action, key) in [
        ("New Shell", #selector(KajoApp.newShell), "t"),
        ("Open Directory Shell…", #selector(KajoApp.openDirectoryShell), ""),
        ("Rename Tab", #selector(KajoApp.renameTab), ""),
        ("Move Tab Left", #selector(KajoApp.moveTabLeft), ""),
        ("Move Tab Right", #selector(KajoApp.moveTabRight), ""),
        ("Close Pane", #selector(KajoApp.closeTab), "w"),
        ("Split Terminal", #selector(KajoApp.splitTerminal), "d"),
        ("Split Terminal Below", #selector(KajoApp.splitTerminalBelow), ""),
        ("Commands", #selector(KajoApp.commands), "k"),
        ("Open File", #selector(KajoApp.openFile), "p")
    ] {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.target = delegate
        terminalMenu.submenu?.addItem(item)
    }
    for (title, action, key) in [
        ("New Shell", #selector(KajoApp.newShell), "t"),
        ("Workshop", #selector(KajoApp.workshop), "k"),
        ("Inspect Here", #selector(KajoApp.inspectHere), "i"),
        ("Start Agent", #selector(KajoApp.startAgent), "a"),
        ("Agent Sessions", #selector(KajoApp.agentSessions), "s"),
        ("Next Attention", #selector(KajoApp.nextAttention), "n"),
        ("Review Changes", #selector(KajoApp.review), "r"),
        ("Next Tab", #selector(KajoApp.nextPane), "]"),
        ("Previous Tab", #selector(KajoApp.previousPane), "[")
    ] {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = [.command, .shift]
        item.target = delegate
        terminalMenu.submenu?.addItem(item)
    }
    let tabs = NSMenuItem(title: "Go to Tab", action: nil, keyEquivalent: "")
    tabs.submenu = NSMenu(title: "Go to Tab")
    for number in 1...9 {
        let item = NSMenuItem(title: number == 9 ? "Last Tab" : "Tab \(number)",
                              action: #selector(KajoApp.selectTab(_:)), keyEquivalent: "\(number)")
        item.target = delegate
        item.tag = number
        tabs.submenu?.addItem(item)
    }
    terminalMenu.submenu?.addItem(tabs)
    for (title, action, key) in [
        ("Widen Pane", #selector(KajoApp.widenPane), "="),
        ("Narrow Pane", #selector(KajoApp.narrowPane), "-"),
        ("Focus Other Pane", #selector(KajoApp.focusOtherPane), "o")
    ] {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = [.command, .option]
        item.target = delegate
        terminalMenu.submenu?.addItem(item)
    }
    menu.addItem(terminalMenu)
    let viewMenu = NSMenuItem()
    viewMenu.submenu = NSMenu(title: "View")
    for (title, action, key) in [
        ("Return", #selector(KajoApp.showReturn), ""),
        ("Increase Text Size", #selector(KajoApp.increaseText), "+"),
        ("Increase Text Size", #selector(KajoApp.increaseText), "="),
        ("Decrease Text Size", #selector(KajoApp.decreaseText), "-"),
        ("Reset Text Size", #selector(KajoApp.resetText), "0")
    ] {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.target = delegate
        if key == "=" {
            item.isHidden = true
            item.allowsKeyEquivalentWhenHidden = true
        }
        viewMenu.submenu?.addItem(item)
    }
    menu.addItem(viewMenu)
    app.mainMenu = menu
    app.delegate = delegate
    app.run()
}

MainActor.assumeIsolated { runKajo() }
