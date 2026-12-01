import AppKit
import Darwin
import SwiftUI
import SwiftTerm
import os

enum TerminalEnvironment {
    static func inherited() -> [String: String] {
        var environment = ProcessInfo.processInfo.environment
        let home = NSHomeDirectory()
        var seen = Set<String>()
        let path = (environment["PATH"] ?? "").split(separator: ":").map(String.init)
            + ["\(home)/.local/bin", "\(home)/.cargo/bin", "/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"]
        environment["PATH"] = path.filter { seen.insert($0).inserted }.joined(separator: ":")
        return environment
    }

    static func executable(_ name: String) -> String? {
        inherited()["PATH"]?.split(separator: ":").map { "\($0)/\(name)" }
            .first { $0.hasPrefix("/") && FileManager.default.isExecutableFile(atPath: $0) }
    }
}

final class MountedTerminal: LocalProcessTerminalView {
    var onMount: (() -> Void)?
    var shouldFocusOnMount: (() -> Bool)?
    var onClick: (() -> Void)?

    override func mouseDown(with event: NSEvent) {
        onClick?()
        super.mouseDown(with: event)
    }

    func enableFastRenderer() {
        guard ProcessInfo.processInfo.environment["KAJO_RENDERER"] != "cpu" else { return }
        do { try setUseMetal(true) }
        catch { Logger(subsystem: "app.kajo.instrument", category: "terminal").info("Metal unavailable; using Core Graphics") }
    }

    @MainActor
    func measureEcho() async throws -> [Double] {
        struct Measurement { var start: UInt64?; var parsed = false; var milliseconds: Double? }
        let sample = OSAllocatedUnfairLock(initialState: Measurement())
        setCursorStyle(.steadyBlock)
        setProcessOutputHandler { sample.withLock { $0.parsed = $0.start != nil } }
        TerminalView.onFramePresented = {
            let now = DispatchTime.now().uptimeNanoseconds
            sample.withLock { state in
                guard let start = state.start, state.parsed, state.milliseconds == nil, now >= start else { return }
                state.milliseconds = Double(now - start) / 1_000_000
            }
        }
        defer { TerminalView.onFramePresented = nil; setProcessOutputHandler(nil) }
        var measurements: [Double] = []
        for _ in 0..<20 {
            try await Task.sleep(for: .milliseconds(240))
            sample.withLock { $0 = Measurement(start: DispatchTime.now().uptimeNanoseconds) }
            send(txt: "x")
            let deadline = ContinuousClock.now.advanced(by: .seconds(1))
            while sample.withLock({ $0.milliseconds == nil }) && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(2))
            }
            let result = sample.withLock { $0 }
            guard let elapsed = result.milliseconds else {
                throw KajoError(result.parsed ? "No rendered frame after PTY echo." : "No PTY output after typing sample.")
            }
            measurements.append(elapsed)
        }
        return measurements.sorted()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        guard window != nil else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, let window = self.window, !self.isHiddenOrHasHiddenAncestor else { return }
            if self.shouldFocusOnMount?() == true { window.makeFirstResponder(self) }
            self.onMount?()
        }
    }
}

final class TerminalSession: NSObject, ObservableObject, Identifiable, LocalProcessTerminalViewDelegate {
    static let fontLimits: ClosedRange<CGFloat> = 8...48
    let id = UUID()
    let sourceID = UUID().uuidString.replacingOccurrences(of: "-", with: "")
    var paneToken: String { id.uuidString.replacingOccurrences(of: "-", with: "").lowercased() }
    let terminal = MountedTerminal(frame: NSRect(x: 0, y: 0, width: 560, height: 350))
    let title: String
    let startingDirectory: String
    let worktree: String?
    let workspaceKey: String
    let token: String
    let isAgent: Bool
    @Published var finished = false
    @Published var pending: String?
    var attentionReceipt: String?
    var onNaturalExit: ((String, UInt8?) -> Void)?
    @Published var failure: String?
    @Published private(set) var hasOutput = false
    @Published private(set) var programTitle: String?
    private lazy var boundary = TerminalBoundary(terminal)
    private var started = false
    private var explicitlyStopped = false
    private(set) var launchedAt: UInt64?

    init(title: String, directory: String, worktree: String?, workspaceKey: String, executable: String,
         arguments: [String], isAgent: Bool, token: String, preferences: TerminalPreferences, palette: CorePalette) {
        self.title = title
        self.startingDirectory = directory
        self.worktree = worktree
        self.workspaceKey = workspaceKey
        self.isAgent = isAgent
        self.token = token
        super.init()
        terminal.font = InstrumentStyle.defaultFont()
        apply(preferences, palette: palette)
        terminal.terminalDelegate = boundary
        terminal.processDelegate = self
        let firstOutput = OSAllocatedUnfairLock(initialState: false)
        terminal.setProcessOutputHandler { [weak self] in
            let first = firstOutput.withLock { seen in
                if seen { return false }
                seen = true
                return true
            }
            guard first else { return }
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.hasOutput = true
                self.terminal.setProcessOutputHandler(nil)
            }
        }
        terminal.onMount = { [weak self] in
            guard let self, !self.started else { return }
            self.started = true
            self.terminal.enableFastRenderer()
            self.launchedAt = UInt64(Date().timeIntervalSince1970)
            var environment = TerminalEnvironment.inherited()
            environment["TERM"] = "xterm-256color"
            environment["COLORTERM"] = "truecolor"
            environment["KAJO_ATTENTION_TOKEN"] = token
            environment["KAJO_PANE_TOKEN"] = self.paneToken
            self.terminal.startProcess(executable: executable, args: arguments,
                                       environment: environment.map { "\($0.key)=\($0.value)" },
                                       currentDirectory: directory)
        }
    }

    func stop() {
        explicitlyStopped = true
        if started && !finished { terminal.terminate() }
    }

    @MainActor
    func apply(_ preferences: TerminalPreferences, palette: CorePalette, replacing previous: TerminalPreferences? = nil) {
        let baseline = previous ?? .defaults
        let themeChanged = preferences.theme != baseline.theme || preferences.colors != baseline.colors
        if previous == nil || themeChanged { palette.apply(to: terminal) }
        if previous == nil || themeChanged || preferences.cursor != baseline.cursor {
            preferences.applyCursor(to: terminal)
        }
        if preferences.fontSize != baseline.fontSize || preferences.fontFamily != baseline.fontFamily {
            let offset = previous.map { terminal.font.pointSize - CGFloat($0.fontSize) } ?? 0
            let size = Self.clampedFontSize(CGFloat(preferences.fontSize) + offset)
            terminal.font = preferences.font(at: size)
        }
        if preferences.scrollbackLines != baseline.scrollbackLines {
            terminal.changeScrollback(preferences.scrollbackLines == 0 ? nil : Int(preferences.scrollbackLines))
        }
        if preferences.lineSpacing != baseline.lineSpacing {
            terminal.lineSpacing = CGFloat(preferences.lineSpacing)
        }
    }

    static func clampedFontSize(_ size: CGFloat) -> CGFloat {
        min(max(size, fontLimits.lowerBound), fontLimits.upperBound)
    }

    var childDirectory: String? {
        guard let pid = terminal.process?.shellPid, pid > 0, !finished else { return nil }
        var info = proc_vnodepathinfo()
        let size = Int32(MemoryLayout.size(ofValue: info))
        // Read the local process directory, not the directory reported by terminal output.
        guard proc_pidinfo(pid, PROC_PIDVNODEPATHINFO, 0, &info, size) == size else { return nil }
        let path = withUnsafeBytes(of: &info.pvi_cdir.vip_path) {
            String(bytes: $0.prefix { $0 != 0 }, encoding: .utf8)
        }
        return path?.hasPrefix("/") == true ? path : nil
    }

    func sizeChanged(source: LocalProcessTerminalView, newCols: Int, newRows: Int) {}
    func setTerminalTitle(source: LocalProcessTerminalView, title: String) {
        let raw = String.UnicodeScalarView(title.unicodeScalars.prefix(256).filter {
            !CharacterSet.controlCharacters.contains($0) && !CharacterSet.newlines.contains($0)
        })
        let cleaned = String(String(raw).trimmingCharacters(in: .whitespaces).prefix(80))
        let next = cleaned.isEmpty ? nil : cleaned
        if programTitle != next { programTitle = next }
    }

    var displayTitle: String {
        guard let programTitle else { return worktree == nil ? "Shell" : title }
        return isAgent ? "\(title) — \(programTitle)" : programTitle
    }
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
    func processTerminated(source: TerminalView, exitCode: Int32?) {
        guard !finished else { return }
        finished = true
        pending = nil
        attentionReceipt = nil
        if !explicitlyStopped {
            onNaturalExit?(workspaceKey, exitCode.flatMap { UInt8(exactly: $0) })
        }
    }
    func processFailedToStart(source: TerminalView, error: LocalProcessError) {
        failure = "Could not start terminal process: \(error)"
        finished = true
    }
}

struct TerminalSurface: NSViewRepresentable {
    let session: TerminalSession
    func makeNSView(context: Context) -> MountedTerminal { session.terminal }
    func updateNSView(_ view: MountedTerminal, context: Context) {}
}

@MainActor
final class TerminalDeck: ObservableObject {
    @Published private(set) var preferences = TerminalPreferences.defaults
    /// Resolved once per settings change and shared by every pane and the window chrome.
    @Published private(set) var palette = CorePalette.resolve(.defaults)
    @Published private(set) var sessions: [TerminalSession] = []
    @Published private(set) var active: TerminalSession?
    @Published private var tabNames: [UUID: String] = [:]
    @Published private var splits: [UUID: UUID] = [:]
    @Published private var stackedTabs: Set<UUID> = []
    private var lastFocused: [UUID: UUID] = [:]
    private var workspaceFocus: [TerminalSession.ID] = []
    @Published var status = ""
    @Published private(set) var findVisible = false
    @Published private(set) var findFocus = 0
    @Published private(set) var findStatus = ""
    @Published var findQuery = "" {
        didSet {
            if findQuery != oldValue {
                clearFindMatch()
                findStatus = ""
            }
        }
    }
    private var selectedFindMatch = false
    private var pending: [UUID] = []
    var onNaturalExit: ((String, UInt8?) -> Void)?
    private static let paneLimit = 12

    func openShell(worktree: String? = nil, directory explicitDirectory: String? = nil,
                   probe: Bool = false, split: Bool = false,
                   inheritDirectory: Bool = false, workspaceKey: String? = nil,
                   stacked: Bool = false) throws {
        let splitOwner: UUID?
        if split {
            guard let active else { throw KajoError("Open a shell before splitting.") }
            let owner = tabID(for: active)
            guard splits[owner] == nil else { throw KajoError("This tab already has two panes.") }
            splitOwner = owner
        } else {
            splitOwner = nil
        }
        let source = inheritDirectory && explicitDirectory == nil && worktree == nil ? active : nil
        let directory = explicitDirectory ?? worktree ?? [source?.childDirectory, source?.startingDirectory].compactMap { $0 }
            .first(where: Self.isDirectory) ?? (probe ? "/private/tmp" : NSHomeDirectory())
        let root = source == nil ? worktree : source?.worktree.flatMap { Self.belongs(directory, to: $0) ? $0 : nil }
        let inherited = ProcessInfo.processInfo.environment["SHELL"] ?? "/bin/zsh"
        let shell = probe ? "/bin/zsh" : [preferences.shell, inherited].compactMap { $0 }
            .first(where: Self.canLaunch) ?? "/bin/zsh"
        try open(directory: directory, worktree: root, workspaceKey: workspaceKey ?? source?.workspaceKey, titlePrefix: nil,
                 executable: shell, arguments: probe ? ["-dfi"] : ["-il"],
                 splitOwner: splitOwner, stacked: stacked)
    }

    func applyPreferences(_ settings: TerminalPreferences) {
        guard settings != preferences else { return }
        let palette = CorePalette.resolve(settings)
        InstrumentStyle.chrome = palette.chrome
        for session in sessions { session.apply(settings, palette: palette, replacing: preferences) }
        self.palette = palette
        preferences = settings
    }

    static func canLaunch(_ path: String) -> Bool {
        path.hasPrefix("/") && !isDirectory(path) && FileManager.default.isExecutableFile(atPath: path)
    }

    private static func isDirectory(_ path: String) -> Bool {
        var directory: ObjCBool = false
        return path.hasPrefix("/") && FileManager.default.fileExists(atPath: path, isDirectory: &directory)
            && directory.boolValue
    }

    private static func belongs(_ path: String, to root: String) -> Bool {
        var directory = URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath()
        let worktree = URL(fileURLWithPath: root, isDirectory: true).resolvingSymlinksInPath()
        guard directory.pathComponents.starts(with: worktree.pathComponents) else { return false }
        while directory.path != worktree.path {
            // A nested checkout or linked worktree is not the original checkout.
            if FileManager.default.fileExists(atPath: directory.appendingPathComponent(".git").path) { return false }
            directory.deleteLastPathComponent()
        }
        return true
    }

    nonisolated static func workspaceKey(for path: String) -> String {
        URL(fileURLWithPath: path, isDirectory: true).resolvingSymlinksInPath().path
    }

    func openAgent(context: AgentContext, tool: String, command: [String]) throws {
        guard let program = command.first, let path = TerminalEnvironment.executable(program)
        else { throw KajoError("Toimija is not on Kajo’s PATH. Launch Kajo from an environment that includes it.") }
        try open(directory: context.worktree, worktree: context.worktree,
                 titlePrefix: tool == "claude" ? "Claude Code" : "Codex",
                 executable: path, arguments: Array(command.dropFirst()))
    }

    private func open(directory: String, worktree: String?, workspaceKey: String? = nil, titlePrefix: String?,
                      executable: String, arguments: [String], splitOwner: UUID? = nil,
                      stacked: Bool = false) throws {
        guard sessions.count < Self.paneLimit else { throw KajoError("Close a terminal before opening another.") }
        guard Self.isDirectory(directory) else { throw KajoError("The terminal starting directory is unavailable.") }
        let name = URL(fileURLWithPath: directory).lastPathComponent
        let title = titlePrefix.map { "\($0) · \(name)" } ?? name
        let key = workspaceKey ?? Self.workspaceKey(for: worktree ?? directory)
        let session = TerminalSession(title: title, directory: directory, worktree: worktree,
                                      workspaceKey: key,
                                      executable: executable, arguments: arguments, isAgent: titlePrefix != nil,
                                      token: try AttentionSignal.issue(), preferences: preferences,
                                      palette: palette)
        session.onNaturalExit = { [weak self, weak session] workspace, code in
            DispatchQueue.main.async {
                guard let self else { return }
                if let session { self.pending.removeAll { $0 == session.id } }
                self.onNaturalExit?(workspace, code)
            }
        }
        session.terminal.shouldFocusOnMount = { [weak self, weak session] in
            self?.active === session
        }
        session.terminal.onClick = { [weak self, weak session] in
            guard let self, let session else { return }
            self.activate(session)
        }
        sessions.append(session)
        if let splitOwner {
            if stacked { stackedTabs.insert(splitOwner) }
            splits[splitOwner] = session.id
        }
        activate(session)
        status = ""
    }

    func activate(_ session: TerminalSession) {
        guard active !== session, sessions.contains(where: { $0 === session }) else { return }
        dismissFind(restoreFocus: false)
        lastFocused[tabID(for: session)] = session.id
        workspaceFocus.removeAll { $0 == session.id }
        workspaceFocus.insert(session.id, at: 0)
        active = session
    }

    private var liveWorkspacePanes: [TerminalSession] {
        workspaceFocus.compactMap { id in sessions.first { $0.id == id && !$0.finished } }
    }

    var liveWorkspaceRoots: [String] {
        var visited = Set<String>()
        return liveWorkspacePanes.map(\.workspaceKey).filter { visited.insert($0).inserted }
    }

    @discardableResult
    func activateWorkspace(_ root: String) -> Bool {
        guard let pane = liveWorkspacePanes.first(where: { $0.workspaceKey == root }) else { return false }
        activate(pane)
        focus()
        return true
    }

    func activatePreviousWorkspace() -> Bool {
        guard let pane = liveWorkspacePanes.first(where: { $0.workspaceKey != active?.workspaceKey }) else { return false }
        activate(pane)
        focus()
        return true
    }

    func workspaceLayout(_ root: String) -> [NavigationTab] {
        tabs.filter { $0.workspaceKey == root }.map { tab in
            let peer = splits[tab.id].flatMap { id in sessions.first { $0.id == id } }
            return NavigationTab(title: customTabName(for: tab),
                                 directory: tab.childDirectory ?? tab.startingDirectory,
                                 splitDirectory: peer.map { $0.childDirectory ?? $0.startingDirectory },
                                 stacked: stackedTabs.contains(tab.id))
        }
    }

    // Returns the number of unavailable pane directories skipped during restore.
    func restoreWorkspace(_ entry: NavigationEntry, worktree: String?, probe: Bool = false) throws -> Int {
        var skipped = 0
        var layout: [NavigationTab] = []
        for tab in entry.tabs {
            let directories = [tab.directory, tab.splitDirectory].compactMap { $0 }.filter {
                if Self.isDirectory($0) { return true }
                skipped += 1
                return false
            }
            if let first = directories.first {
                layout.append(NavigationTab(title: tab.title, directory: first,
                                            splitDirectory: directories.dropFirst().first,
                                            stacked: directories.count == 2 && tab.stacked == true))
            }
        }
        if layout.isEmpty {
            guard Self.isDirectory(entry.root) else {
                throw KajoError("The workspace and its saved terminal directories are unavailable.")
            }
            layout = [NavigationTab(title: nil, directory: entry.root, splitDirectory: nil)]
        }
        let count = layout.reduce(0) { $0 + ($1.splitDirectory == nil ? 1 : 2) }
        guard sessions.count + count <= Self.paneLimit else {
            throw KajoError("Close some terminals before restoring this workspace (\(count) panes).")
        }
        let original = active
        let previous = Set(sessions.map(\.id))
        func openPane(_ directory: String, split: Bool, stacked: Bool = false) throws {
            let checkout = worktree.flatMap { Self.belongs(directory, to: $0) ? $0 : nil }
            try openShell(worktree: checkout, directory: directory, probe: probe,
                          split: split, workspaceKey: entry.root, stacked: stacked)
        }
        do {
            var first: TerminalSession?
            for tab in layout {
                try openPane(tab.directory, split: false)
                guard let owner = active else { continue }
                if first == nil { first = owner }
                if let title = tab.title { setTabName(title, for: owner) }
                if let peer = tab.splitDirectory { try openPane(peer, split: true, stacked: tab.stacked == true) }
            }
            if let first { activate(first) }
        } catch {
            for session in sessions.reversed() where !previous.contains(session.id) { close(session) }
            if let original { activate(original) }
            throw error
        }
        return skipped
    }

    func tabID(for session: TerminalSession) -> UUID {
        splits.first { $0.value == session.id }?.key ?? session.id
    }

    func customTabName(for session: TerminalSession) -> String? {
        tabNames[tabID(for: session)]
    }

    func returnTitle(for session: TerminalSession) -> String {
        let title = customTabName(for: session) ?? session.displayTitle
        let owner = tabID(for: session)
        guard splits[owner] != nil else { return title }
        return title + (owner == session.id ? " (first pane)" : " (second pane)")
    }

    func setTabName(_ name: String, for session: TerminalSession) {
        guard sessions.contains(where: { $0 === session }) else { return }
        let plain = name.unicodeScalars.filter {
            !CharacterSet.controlCharacters.contains($0) && !CharacterSet.newlines.contains($0)
        }
        let trimmed = String(String.UnicodeScalarView(plain)).trimmingCharacters(in: .whitespacesAndNewlines)
        tabNames[tabID(for: session)] = trimmed.isEmpty ? nil : String(trimmed.prefix(80))
    }

    func pane(_ token: String) -> TerminalSession? {
        sessions.first { $0.paneToken == token }
    }

    var tabs: [TerminalSession] {
        sessions.filter { tabID(for: $0) == $0.id }
    }

    var activeSplitIsStacked: Bool { active.map { stackedTabs.contains(tabID(for: $0)) } ?? false }

    func moveTab(_ offset: Int) {
        guard let active else { return }
        var ordered = tabs
        guard let from = ordered.firstIndex(where: { $0.id == tabID(for: active) }),
              ordered.indices.contains(from + offset) else { return }
        ordered.swapAt(from, from + offset)
        let byID = Dictionary(uniqueKeysWithValues: sessions.map { ($0.id, $0) })
        sessions = ordered.flatMap { tab in
            if let peer = splits[tab.id].flatMap({ byID[$0] }) { return [tab, peer] }
            return [tab]
        }
        focus()
    }

    var visiblePanes: [TerminalSession] {
        guard let active else { return [] }
        let owner = tabID(for: active)
        let ids = [owner, splits[owner]].compactMap { $0 }
        return ids.compactMap { id in sessions.first { $0.id == id } }
    }

    func preferredPane(in tab: TerminalSession) -> TerminalSession {
        sessions.first { $0.id == lastFocused[tab.id] } ?? tab
    }

    func focusOtherPane() {
        guard let peer = visiblePanes.first(where: { $0 !== active }) else { return }
        activate(peer)
        focus()
    }

    @discardableResult
    func resizePane(_ amount: CGFloat) -> Bool {
        let panes = visiblePanes
        guard panes.count == 2,
              let first = panes.first?.terminal,
              let second = panes.last?.terminal else { return false }
        // Use the native divider that contains both terminals, not the inspector divider.
        var ancestor = first.superview
        while let view = ancestor {
            if let split = view as? NSSplitView, split.arrangedSubviews.count == 2,
               first.isDescendant(of: split.arrangedSubviews[0]),
               second.isDescendant(of: split.arrangedSubviews[1]) {
                let frame = split.arrangedSubviews[0].frame
                let divider = split.isVertical ? frame.maxX : frame.maxY
                let direction: CGFloat = active === panes[0] ? 1 : -1
                let next = divider + direction * amount
                split.setPosition(min(max(next, split.minPossiblePositionOfDivider(at: 0)),
                                      split.maxPossiblePositionOfDivider(at: 0)), ofDividerAt: 0)
                return true
            }
            ancestor = view.superview
        }
        return false
    }

    func showFind() {
        guard active != nil else { return }
        findVisible = true
        findFocus &+= 1
    }

    func find(forward: Bool) {
        guard findVisible else { showFind(); return }
        guard !findQuery.isEmpty, let terminal = active?.terminal else { return }
        guard findQuery.utf8.count <= 512 else {
            findStatus = "Use 512 UTF-8 bytes or fewer."
            return
        }
        let found = forward ? terminal.findNext(findQuery) : terminal.findPrevious(findQuery)
        selectedFindMatch = selectedFindMatch || found
        findStatus = found ? "Match" : "No matches"
    }

    func dismissFind(restoreFocus: Bool = true) {
        guard findVisible else { return }
        clearFindMatch()
        findQuery = ""
        findStatus = ""
        findVisible = false
        if restoreFocus { focus() }
    }

    private func clearFindMatch() {
        if selectedFindMatch { active?.terminal.clearSearch() }
        selectedFindMatch = false
    }

    func tab(for row: WorkSessionRow) -> TerminalSession? {
        guard row.pid > 0, row.liveness == "active", row.pid_check == "alive" else { return nil }
        return sessions.first { session in
            session.isAgent && !session.finished && session.worktree == row.worktree
                && session.launchedAt.map { $0 <= row.started_at } == true
                && session.terminal.process.shellPid == row.pid
        }
    }

    func jump(to row: WorkSessionRow) -> Bool {
        guard let session = tab(for: row) else { return false }
        activate(session)
        return true
    }

    func cycle(_ direction: Int) {
        let tabs = self.tabs
        guard let active, let index = tabs.firstIndex(where: { $0.id == tabID(for: active) }), tabs.count > 1 else { return }
        activate(preferredPane(in: tabs[(index + direction + tabs.count) % tabs.count]))
        focus()
    }

    func focus() { if let view = active?.terminal { view.window?.makeFirstResponder(view) } }

    func zoom(_ step: Int?) {
        guard let terminal = active?.terminal else { return }
        let font = terminal.font
        let size = step.map { TerminalSession.clampedFontSize(font.pointSize + CGFloat($0)) }
            ?? CGFloat(preferences.fontSize)
        guard size != font.pointSize,
              let resized = NSFont(descriptor: font.fontDescriptor, size: size) else { return }
        terminal.font = resized
    }

    func note(_ signal: AttentionSignal, receipt: String) throws -> (String, ContextSource) {
        guard let session = sessions.first(where: {
            $0.token == signal.token && !$0.finished && ($0.terminal.process?.shellPid ?? 0) > 0
        }) else {
            throw KajoError("No open Kajo terminal matches this attention token.")
        }
        if session.pending == nil { pending.append(session.id) }
        session.pending = signal.reason
        session.attentionReceipt = receipt
        status = "A terminal requested attention. Press ⌘⇧N to go there."
        return (session.workspaceKey, ContextSource(terminal: session.sourceID, receipt: receipt))
    }

    func dismissAttention(_ source: ContextSource, workspace: String) {
        guard let receipt = source.receipt,
              let session = sessions.first(where: {
                  $0.sourceID == source.terminal && $0.workspaceKey == workspace && $0.attentionReceipt == receipt
              }) else { return }
        pending.removeAll { $0 == session.id }
        session.pending = nil
        session.attentionReceipt = nil
    }

    func nextAttention() {
        while !pending.isEmpty {
            let id = pending.removeFirst()
            guard let session = sessions.first(where: { $0.id == id && !$0.finished }), let reason = session.pending else { continue }
            session.pending = nil
            session.attentionReceipt = nil
            activate(session)
            focus()
            status = "Attention: \(reason)"
            return
        }
        status = "No terminals have requested attention."
    }

    var hasLiveSessions: Bool { sessions.contains { !$0.finished } }

    func close(_ session: TerminalSession) {
        guard let index = sessions.firstIndex(where: { $0 === session }) else { return }
        let owner = tabID(for: session)
        let sibling = splits[owner].flatMap { peer in sessions.first { $0.id == (owner == session.id ? peer : owner) } }
        let fallback = tabs.firstIndex { $0.id == owner } ?? 0
        if active === session { dismissFind(restoreFocus: false) }
        session.stop()
        workspaceFocus.removeAll { $0 == session.id }
        pending.removeAll { $0 == session.id }
        splits.removeValue(forKey: owner)
        stackedTabs.remove(owner)
        lastFocused.removeValue(forKey: owner)
        if owner == session.id, let name = tabNames.removeValue(forKey: owner), let sibling {
            tabNames[sibling.id] = name
        }
        sessions.remove(at: index)
        if owner == session.id, let sibling, let peerIndex = sessions.firstIndex(where: { $0 === sibling }) {
            // Closing the left pane promotes its sibling without moving the tab.
            sessions.remove(at: peerIndex)
            sessions.insert(sibling, at: min(index, sessions.count))
        }
        if active === session {
            let tabs = self.tabs
            active = sibling ?? (tabs.isEmpty ? nil : preferredPane(in: tabs[min(fallback, tabs.count - 1)]))
        }
    }

    func stopAll() {
        dismissFind(restoreFocus: false)
        sessions.forEach { $0.stop() }
        sessions.removeAll()
        pending.removeAll()
        splits.removeAll()
        stackedTabs.removeAll()
        lastFocused.removeAll()
        workspaceFocus.removeAll()
        tabNames.removeAll()
        active = nil
    }
}
