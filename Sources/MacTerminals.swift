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
        // The Dock starts Kajo without any of these, and then "ü" is two characters to a shell.
        // The same rule as `characters` in Experiments/PersistentTerminal/src/io.rs.
        if ["LC_ALL", "LC_CTYPE", "LANG"].allSatisfy({ (environment[$0] ?? "").isEmpty }) {
            environment["LC_CTYPE"] = ["C.UTF-8", "en_US.UTF-8"].first {
                guard let found = newlocale(LC_CTYPE_MASK, $0, nil) else { return false }
                freelocale(found)
                return true
            }
        }
        return environment
    }

    static func executable(_ name: String) -> String? {
        inherited()["PATH"]?.split(separator: ":").map { "\($0)/\(name)" }
            .first { $0.hasPrefix("/") && FileManager.default.isExecutableFile(atPath: $0) }
    }
}

final class MountedTerminal: LocalProcessTerminalView {
    /// How long a terminal out of sight keeps what draws it. Drawing it afresh holds up the
    /// main thread, so moving back and forth between tabs should not have to.
    static var releaseDelay: TimeInterval = 10
    private var release: DispatchWorkItem?
    var onMount: (() -> Void)?
    var shouldFocusOnMount: (() -> Bool)?
    var onClick: (() -> Void)?

    override func mouseDown(with event: NSEvent) {
        onClick?()
        super.mouseDown(with: event)
    }

    /// Programs may set the pointer over their terminal (OSC 22), as in Ghostty, but not
    /// hide it: SwiftTerm hides it over the whole view, and Kajo's find bar and palette
    /// sit on top of that view.
    nonisolated override func supportsMousePointerShape(source: Terminal, shape: MousePointerShape) -> Bool {
        shape != .hidden && super.supportsMousePointerShape(source: source, shape: shape)
    }

    func enableFastRenderer() {
        guard ProcessInfo.processInfo.environment["KAJO_RENDERER"] != "cpu" else { return }
        do { try setUseMetal(true) }
        catch { Logger(subsystem: "app.kajo.instrument", category: "terminal").info("Metal unavailable; using Core Graphics") }
    }

    /// Gives back what draws a terminal that is in no window: SwiftTerm's Metal renderer
    /// and Core Graphics' bitmap, each with buffers the size of the window. The shell and
    /// its scrollback stay. Shown again, it draws as a new terminal does: Core Graphics
    /// first, then Metal.
    private func releaseDrawing() {
        do { try setUseMetal(false) }
        catch {
            Logger(subsystem: "app.kajo.instrument", category: "terminal").info("Renderer busy; a hidden terminal keeps it")
            return
        }
        layer?.contents = nil
        needsDisplay = true
    }

    /// What SwiftTerm's frame driver needs before it draws: the app shown and this
    /// view's window present, not minimised and at least partly visible.
    @MainActor
    var isOnScreen: Bool {
        guard let window, !NSApp.isHidden, !window.isMiniaturized else { return false }
        return window.occlusionState.contains(.visible)
    }

    /// The desktop comparison commits through NSTextInputClient and checks
    /// zsh's prompt after each sample. Keep the original raw send probe too.
    @MainActor
    func measureEcho(prompt: String? = nil) async throws -> [Double] {
        struct Measurement { var start: UInt64?; var parsed: UInt64?; var milliseconds: Double? }
        let sample = OSAllocatedUnfairLock(initialState: Measurement())
        setCursorStyle(.steadyBlock)
        setProcessOutputHandler {
            sample.withLock {
                if $0.start != nil && $0.parsed == nil { $0.parsed = DispatchTime.now().uptimeNanoseconds }
            }
        }
        TerminalView.onFramePresented = {
            let now = DispatchTime.now().uptimeNanoseconds
            sample.withLock { state in
                guard let start = state.start, let parsed = state.parsed, state.milliseconds == nil, now >= parsed else { return }
                state.milliseconds = Double(now - start) / 1_000_000
            }
        }
        defer { TerminalView.onFramePresented = nil; setProcessOutputHandler(nil) }
        // SwiftTerm draws nothing while the window is off screen and resumes when it
        // returns, so a sample started off screen could time the absence: none is.
        let offScreen = KajoError("The window is off screen (hidden, minimised, covered or on another Space), "
            + "and SwiftTerm draws no frame for it.")
        var measurements: [Double] = []
        for count in 1...20 {
            try await Task.sleep(for: .milliseconds(240))
            guard isOnScreen else { throw offScreen }
            sample.withLock { $0 = Measurement(start: DispatchTime.now().uptimeNanoseconds) }
            if prompt != nil {
                insertText("x", replacementRange: NSRange(location: NSNotFound, length: 0))
            } else {
                send(txt: "x")
            }
            let deadline = ContinuousClock.now.advanced(by: .seconds(1))
            while sample.withLock({ $0.milliseconds == nil }) && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(2))
            }
            let result = sample.withLock { $0 }
            guard let parsed = result.parsed, let start = result.start else {
                throw KajoError("No PTY output after typing sample.")
            }
            guard isOnScreen else { throw offScreen }
            guard let elapsed = result.milliseconds else { throw KajoError("No rendered frame after PTY echo.") }
            if let prompt {
                let expected = prompt + String(repeating: "x", count: count)
                guard window?.firstResponder === self,
                      String(decoding: getBufferAsData(), as: UTF8.self).contains(expected) else {
                    throw KajoError("Wrong SwiftTerm echo after frame \(count)")
                }
                print("reference-us \(count) \((parsed - start)/1000) \(Int(elapsed * 1000))")
            }
            measurements.append(elapsed)
        }
        return measurements.sorted()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        release?.cancel()
        guard window != nil else {
            let release = DispatchWorkItem { [weak self] in self?.releaseDrawing() }
            self.release = release
            DispatchQueue.main.asyncAfter(deadline: .now() + Self.releaseDelay, execute: release)
            return
        }
        DispatchQueue.main.async { [weak self] in
            guard let self, let window = self.window, !self.isHiddenOrHasHiddenAncestor else { return }
            if self.shouldFocusOnMount?() == true { window.makeFirstResponder(self) }
            self.onMount?()
        }
    }
}

/// One pane: its terminal view and process. What it is called, where it
/// works and whether it asked for attention come from the core's deck.
final class TerminalSession: NSObject, ObservableObject, Identifiable, LocalProcessTerminalViewDelegate {
    static let fontLimits: ClosedRange<CGFloat> = 8...48
    let id = UUID()
    /// The pane in the core's deck.
    let paneID: UInt64
    let sourceID: String
    let paneToken: String
    private(set) lazy var terminal = MountedTerminal(frame: NSRect(x: 0, y: 0, width: 560, height: 350))
#if KAJO_NATIVE
    private(set) var native: GhostPane?
#endif
    var surface: NSView {
#if KAJO_NATIVE
        if let native { return native }
#endif
        return terminal
    }

    var shellPID: pid_t {
#if KAJO_NATIVE
        if let native { return native.pid }
#endif
        return terminal.process?.shellPid ?? 0
    }

    var hosted: Bool {
#if KAJO_NATIVE
        return native?.attach != nil
#else
        return false
#endif
    }

    /// Selection for local commands, not the pane's own Find or Copy.
    func selection() -> String? {
#if KAJO_NATIVE
        if let native { return hosted ? nil : native.selection }
#endif
        return terminal.getSelection()
    }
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
    /// The program set a title; the deck cleans and stores it.
    var onTitle: ((String) -> Void)?
    /// The terminal bell rang.
    var onBell: (() -> Void)?
    /// The process ended, with this code unless a signal ended it, or never started.
    var onFinished: ((UInt8?) -> Void)?
    @Published var failure: String?
    @Published private(set) var hasOutput = false
    /// SwiftTerm records the first parse; the native launch probe records
    /// acceptance of the first frame with nonblank shell output.
    private(set) var firstOutputAt: Date?
    /// When this pane asked for its process to start.
    private(set) var processStartedAt: Date?
    @Published private(set) var displayTitle: String
    private lazy var boundary = TerminalBoundary(terminal)
    private var started = false
    private let executable: String
    private let arguments: [String]
    private var explicitlyStopped = false
    private(set) var launchedAt: UInt64?

    init(pane: DeckModel.View.Pane, executable: String, arguments: [String],
         preferences: TerminalPreferences, palette: CorePalette) {
        paneID = pane.id
        sourceID = pane.source_id
        paneToken = pane.pane_token
        token = pane.attention_token
        title = pane.title
        displayTitle = pane.title
        startingDirectory = pane.directory
        worktree = pane.worktree
        workspaceKey = pane.workspace
        isAgent = pane.agent != nil
        self.executable = executable
        self.arguments = arguments
        super.init()
#if KAJO_NATIVE
        // Only the SwiftTerm-specific measurement and renderer probes
        // need the reference widget. Workbench tests use the real pane.
        if ![Probe.reference, .terminal, .typing, .tabs].contains(where: { $0 == Probe.current }) {
            let view = GhostPane(session: self, attach: GhostPane.takeAttachment())
            native = view
            view.configure(preferences, palette)
            return
        }
#endif
        terminal.font = InstrumentStyle.defaultFont()
        apply(preferences, palette: palette)
        boundary.onBell = { [weak self] in self?.onBell?() }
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
            let arrived = Date()
            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                self.firstOutputAt = arrived
                self.hasOutput = true
                self.terminal.setProcessOutputHandler(nil)
            }
        }
        terminal.onMount = { [weak self] in
            guard let self else { return }
            // The fast renderer needs the window; the process may already be running. Its
            // first frame comes later, so have Core Graphics' picture behind it by then.
            self.terminal.displayIfNeeded()
            self.terminal.enableFastRenderer()
            self.start()
        }
    }

    /// Starts the pane's process, once. The deck starts a pane it opens at once, so the
    /// shell is ready before the window's first frame; a restored workspace starts only
    /// the tab it shows, and the other tabs' panes start when first shown. Its view
    /// resizes it as usual once laid out.
    func start() {
        guard !started else { return }
        started = true
        let now = Date()
        processStartedAt = now
        launchedAt = UInt64(now.timeIntervalSince1970)
        var environment = TerminalEnvironment.inherited()
        if Probe.current == .repository || Probe.current == .views {
            // These demo shells display git log in the window being captured.
            environment = environment.filter { !$0.key.hasPrefix("GIT_") }
            environment["GIT_CONFIG_GLOBAL"] = "/dev/null"
            environment["GIT_CONFIG_NOSYSTEM"] = "1"
        }
        environment["TERM"] = "xterm-256color"
        environment["COLORTERM"] = "truecolor"
        // Else a program sees the terminal that Kajo was started from.
        environment["TERM_PROGRAM"] = "Kajo"
        environment["TERM_PROGRAM_VERSION"] = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        environment["KAJO_ATTENTION_TOKEN"] = token
        environment["KAJO_PANE_TOKEN"] = paneToken
#if KAJO_NATIVE
        if let native {
            native.start(executable, arguments, startingDirectory, environment)
            return
        }
#endif
        terminal.startProcess(executable: executable, args: arguments,
                              environment: environment.map { "\($0.key)=\($0.value)" },
                              currentDirectory: startingDirectory)
    }

    /// Take what the deck now says about this pane.
    func update(from pane: DeckModel.View.Pane) {
        if displayTitle != pane.title { displayTitle = pane.title }
        // A process that ended stays ended. The deck hears about the exit
        // asynchronously, so a view sent before that still says running.
        if pane.finished && !finished { finished = true }
        if self.pending != pane.attention { self.pending = pane.attention }
        attentionReceipt = pane.pending?.receipt
    }

    func stop() {
        explicitlyStopped = true
#if KAJO_NATIVE
        if let native { native.worker.close(); return }
#endif
        if started && !finished { terminal.terminate() }
    }

    @MainActor
    func apply(_ preferences: TerminalPreferences, palette: CorePalette, replacing previous: TerminalPreferences? = nil) {
#if KAJO_NATIVE
        if let native { native.configure(preferences, palette); return }
#endif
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
        // SwiftTerm starts with fewer lines than the default.
        if previous == nil || preferences.scrollbackLines != baseline.scrollbackLines {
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
        let pid = shellPID
        guard pid > 0, !finished else { return nil }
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
        guard !finished else { return }
        onTitle?(title)
    }
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
    func processTerminated(source: TerminalView, exitCode: Int32?) {
        ended(exitCode)
    }

#if KAJO_NATIVE
    func receivedOutput() {
        if !hasOutput { firstOutputAt = Date(); hasOutput = true }
    }
#endif

    func ended(_ exitCode: Int32?, observed: Bool = true) {
        guard !finished else { return }
        finished = true
        pending = nil
        attentionReceipt = nil
        let code = exitCode.flatMap { UInt8(exactly: $0) }
        onFinished?(code)
        if observed && !explicitlyStopped { onNaturalExit?(workspaceKey, code) }
    }
    func processFailedToStart(source: TerminalView, error: LocalProcessError) {
        failure = "Could not start terminal process: \(error)"
        finished = true
        onFinished?(nil)
    }
}

struct TerminalSurface: NSViewRepresentable {
    let session: TerminalSession
    func makeNSView(context: Context) -> NSView { session.surface }
    func updateNSView(_ view: NSView, context: Context) {}
}

/// The terminals of the window, drawn from the core's deck: it decides
/// what is open, which pane has focus, what each tab is called and who
/// asked for attention. This class owns the terminal views and processes,
/// tells the deck what happened and publishes the view it returns.
@MainActor
final class TerminalDeck: ObservableObject {
    @Published private(set) var preferences = TerminalPreferences.defaults
    /// Resolved once per settings change and shared by every pane and the window chrome.
    @Published private(set) var palette = CorePalette.resolve(.defaults)
    /// What the deck said last.
    @Published private(set) var view = DeckModel.View.empty
    private var byPane: [UInt64: TerminalSession] = [:]
    @Published var status = ""
    @Published private(set) var findVisible = false
    @Published private(set) var findFocus = 0
    /// Not while the palette is open over Find.
    var findHasKeyboard = false
    @Published private(set) var findStatus = ""
    @Published var findQuery = "" {
        didSet {
            if !findQuery.utf8.elementsEqual(oldValue.utf8) {
                clearFindMatch()
                findStatus = ""
            }
        }
    }
    private var selectedFindMatch = false
    /// The pane in sight only because another one ended while you typed outside the
    /// terminals, as in the palette. It leaves the keyboard there until you go to it.
    private weak var uninvited: TerminalSession?
    var onNaturalExit: ((String, UInt8?) -> Void)?

    /// Every pane, tab by tab: each tab's first pane, then its split.
    var sessions: [TerminalSession] {
        view.tabs.flatMap { [$0.owner, $0.split].compactMap { $0.flatMap { byPane[$0] } } }
    }

    var active: TerminalSession? { view.active.flatMap { byPane[$0] } }

    /// Draw what the deck now says.
    private func show(_ next: DeckModel.View) {
        for pane in next.panes { byPane[pane.id]?.update(from: pane) }
        if view != next { view = next }
    }

    /// Run a deck operation; a refusal becomes the status line.
    private func deck<Result>(_ operation: () throws -> Result) -> Result? {
        do { return try operation() }
        catch {
            status = error.localizedDescription
            return nil
        }
    }

    /// While a workspace is restored, opened panes wait to be started.
    private var holdingStarts = false

    private func tab(of session: TerminalSession) -> DeckModel.View.Tab? {
        view.tabs.first { $0.owner == session.paneID || $0.split == session.paneID }
    }

    func openShell(worktree: String? = nil, directory explicitDirectory: String? = nil,
                   probe: Bool = false, split: Bool = false,
                   inheritDirectory: Bool = false, workspaceKey: String? = nil,
                   stacked: Bool = false) throws {
        var directory = explicitDirectory ?? worktree
        var root = worktree
        var key = workspaceKey
        if inheritDirectory && explicitDirectory == nil && worktree == nil, let source = active {
            let inherited = try DeckModel.inherit(childDirectory: source.childDirectory)
            directory = inherited.directory
            root = inherited.worktree
            key = key ?? inherited.workspace
        }
#if KAJO_NATIVE
        // The next shell consumes an attachment. Do not register a local
        // checkout in the deck, even if its path matches the host's.
        if GhostPane.attachment != nil {
            directory = nil
            root = nil
            key = nil
        }
#endif
        let inheritedShell = ProcessInfo.processInfo.environment["SHELL"] ?? "/bin/zsh"
        let shell = probe ? "/bin/zsh" : [preferences.shell, inheritedShell].compactMap { $0 }
            .first(where: Self.canLaunch) ?? "/bin/zsh"
        try open(directory: directory ?? (probe ? "/private/tmp" : NSHomeDirectory()), worktree: root,
                 workspaceKey: key, agent: nil, executable: shell, arguments: probe ? ["-dfi"] : ["-il"],
                 split: split ? (stacked ? .stacked : .beside) : nil)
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
        try open(directory: context.worktree, worktree: context.worktree, workspaceKey: nil,
                 agent: tool == "claude" ? "Claude Code" : "Codex",
                 executable: path, arguments: Array(command.dropFirst()))
    }

    private func open(directory: String, worktree: String?, workspaceKey: String?, agent: String?,
                      executable: String, arguments: [String], split: DeckModel.Open.Side? = nil) throws {
        guard Self.isDirectory(directory) else { throw KajoError("The terminal starting directory is unavailable.") }
        let key = workspaceKey ?? Self.workspaceKey(for: worktree ?? directory)
        let opened = try DeckModel.open(.init(directory: directory, worktree: worktree, workspace: key,
                                              agent: agent, split: split))
        guard let pane = opened.view.panes.first(where: { $0.id == opened.result }) else {
            // Leave no pane in the deck that has no terminal here.
            if let closed = deck({ try DeckModel.close(opened.result) }) { show(closed.view) }
            throw KajoError("The deck did not report the new pane.")
        }
        let session = TerminalSession(pane: pane, executable: executable, arguments: arguments,
                                      preferences: preferences, palette: palette)
        session.onNaturalExit = { [weak self] workspace, code in
            DispatchQueue.main.async { self?.onNaturalExit?(workspace, code) }
        }
        session.onTitle = { [weak self, weak session] title in
            DispatchQueue.main.async {
                guard let self, let session, self.byPane[session.paneID] === session else { return }
                if let view = self.deck({ try DeckModel.setProgramTitle(session.paneID, title) }) { self.show(view) }
            }
        }
        session.onBell = { [weak self, weak session] in
            DispatchQueue.main.async {
                guard let self, let session, self.byPane[session.paneID] === session else { return }
                if let view = self.deck({ try DeckModel.bell(session.paneID) }) { self.show(view) }
            }
        }
        session.onFinished = { [weak self, weak session] code in
            let ran = session?.processStartedAt.map { Date().timeIntervalSince($0) } ?? 0
            DispatchQueue.main.async {
                guard let self, let session, self.byPane[session.paneID] === session,
                      let ended = self.deck({ try DeckModel.ended(session.paneID, code: code, ran: ran) }) else { return }
                if ended.result { self.closeEnded(session) } else { self.show(ended.view) }
            }
        }
        let shouldFocus = { [weak self, weak session] in
            self?.active === session && self?.uninvited !== session
        }
        let clicked = { [weak self, weak session] in
            guard let self, let session else { return }
            self.activate(session)
        }
#if KAJO_NATIVE
        session.native?.shouldFocus = shouldFocus
        session.native?.clicked = clicked
        session.native?.onFound = { [weak self, weak session] status in
            guard let self, self.active === session, self.findVisible, !self.findQuery.isEmpty else { return }
            self.findStatus = status
        }
        session.native?.onLink = { [weak self] target in
            // The engine tells web addresses only. Nothing else may leave the app from here.
            guard let url = URL(string: target), ["http", "https"].contains(url.scheme?.lowercased()),
                  NSWorkspace.shared.open(url) else { self?.status = "Could not open the link."; return }
        }
#endif
        if let view = session.surface as? MountedTerminal {
            view.shouldFocusOnMount = shouldFocus
            view.onClick = clicked
        }
        byPane[pane.id] = session
        // Clear the find match while `active` is still the pane it is in.
        dismissFind(restoreFocus: false)
        show(opened.view)
        // A pane opened starts now, not after the window has drawn it; a restore holds
        // its tabs and starts only the one it shows.
        if !holdingStarts { session.start() }
        status = ""
    }

    func activate(_ session: TerminalSession) {
        uninvited = nil
        guard active !== session, byPane[session.paneID] === session else { return }
        dismissFind(restoreFocus: false)
        if let view = deck({ try DeckModel.activate(session.paneID) }) { show(view) }
    }

    func activate(pane id: UInt64) {
        if let session = byPane[id] { activate(session) }
    }

    var liveWorkspaceRoots: [String] { view.live_roots }

    @discardableResult
    func activateWorkspace(_ root: String) -> Bool {
        guard let id = deck({ try DeckModel.workspacePane(root) }) ?? nil, let pane = byPane[id] else { return false }
        activate(pane)
        focus()
        return true
    }

    func activatePreviousWorkspace() -> Bool {
        guard let id = deck({ try DeckModel.previousWorkspacePane() }) ?? nil, let pane = byPane[id] else { return false }
        activate(pane)
        focus()
        return true
    }

    func workspaceLayout(_ root: String) -> [NavigationTab] {
        var directories: [UInt64: String] = [:]
        for session in sessions {
            if let directory = session.childDirectory { directories[session.paneID] = directory }
        }
        return deck { try DeckModel.layout(root, directories: directories) } ?? []
    }

    // Returns the number of unavailable pane directories skipped during restore.
    func restoreWorkspace(_ entry: NavigationEntry, worktree: String?, probe: Bool = false) throws -> Int {
        let layout = try DeckModel.prepareLayout(entry)
        let original = active
        let previous = Set(sessions.map(\.paneID))
        holdingStarts = true
        defer { holdingStarts = false }
        func openPane(_ directory: String, split: Bool, stacked: Bool = false) throws {
            let checkout = worktree.flatMap { Self.belongs(directory, to: $0) ? $0 : nil }
            try openShell(worktree: checkout, directory: directory, probe: probe,
                          split: split, workspaceKey: entry.root, stacked: stacked)
        }
        do {
            var first: TerminalSession?
            for tab in layout.tabs {
                try openPane(tab.directory, split: false)
                guard let owner = active else { continue }
                if first == nil { first = owner }
                if let title = tab.title { setTabName(title, for: owner) }
                if let peer = tab.split { try openPane(peer, split: true, stacked: tab.stacked) }
            }
            if let first {
                activate(first)
                // The tab shown starts now; the others start when first shown.
                tab(of: first).map { [$0.owner, $0.split].compactMap { $0 } }?
                    .compactMap { byPane[$0] }.forEach { $0.start() }
            }
        } catch {
            for session in sessions.reversed() where !previous.contains(session.paneID) { close(session) }
            if let original { activate(original) }
            throw error
        }
        return layout.skipped
    }

    /// The tab's first pane, by its view ID.
    func tabID(for session: TerminalSession) -> UUID {
        tab(of: session).flatMap { byPane[$0.owner]?.id } ?? session.id
    }

    func customTabName(for session: TerminalSession) -> String? {
        tab(of: session)?.name
    }

    /// Why the tab needs attention, for either of its panes; nil if it does not.
    func attention(tabOf session: TerminalSession) -> String? {
        guard let tab = tab(of: session), tab.attention else { return nil }
        return [tab.owner, tab.split].compactMap { id in view.panes.first { $0.id == id }?.attention }
            .joined(separator: " · ")
    }

    /// Tell the deck whether nobody can see the open tab.
    func setAway(_ away: Bool) {
        if let view = deck({ try DeckModel.setAway(away) }) { show(view) }
    }

    func returnTitle(for session: TerminalSession) -> String {
        view.panes.first { $0.id == session.paneID }?.return_title ?? session.displayTitle
    }

    func setTabName(_ name: String, for session: TerminalSession) {
        guard byPane[session.paneID] === session else { return }
        if let view = deck({ try DeckModel.setTabName(session.paneID, name) }) { show(view) }
    }

    func pane(_ token: String) -> TerminalSession? {
        view.panes.first { $0.pane_token == token }.flatMap { byPane[$0.id] }
    }

    var tabs: [TerminalSession] { view.tabs.compactMap { byPane[$0.owner] } }

    var activeSplitIsStacked: Bool { active.flatMap { tab(of: $0)?.stacked } ?? false }

    func moveTab(_ offset: Int) {
        guard let active else { return }
        _ = deck { try DeckModel.activate(active.paneID) }
        if let moved = deck({ try DeckModel.moveTab(offset) }) { show(moved.view) }
        focus()
    }

    var visiblePanes: [TerminalSession] {
        guard let active, let tab = tab(of: active) else { return [] }
        return [tab.owner, tab.split].compactMap { $0.flatMap { byPane[$0] } }
    }

    func preferredPane(in tab: TerminalSession) -> TerminalSession {
        view.tabs.first { $0.owner == tab.paneID }.flatMap { byPane[$0.preferred] } ?? tab
    }

    func focusOtherPane() {
        guard let active else { return }
        _ = deck { try DeckModel.activate(active.paneID) }
        guard let id = deck({ try DeckModel.otherPane() }) ?? nil, let peer = byPane[id] else { return }
        activate(peer)
        focus()
    }

    @discardableResult
    func resizePane(_ amount: CGFloat) -> Bool {
        let panes = visiblePanes
        guard panes.count == 2,
              let first = panes.first?.surface,
              let second = panes.last?.surface else { return false }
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
        guard !findQuery.isEmpty, let active else { return }
        guard findQuery.utf8.count <= 512 else {
            findStatus = "Use 512 UTF-8 bytes or fewer."
            return
        }
        let found: Bool
#if KAJO_NATIVE
        if let native = active.native, native.search(findQuery, up: !forward) {
            selectedFindMatch = true
            return
        }
        // A host keeps the earlier output of its shells: the grid here, then a sheet.
        if let native = active.native {
            let hasHistory = native.historyAvailable && native.scrollback > 0 && !active.finished
            found = native.find(findQuery, forward: forward, wrap: !hasHistory)
            if !found, hasHistory {
                let query = findQuery
                dismissFind(restoreFocus: false)
                native.showHistory(query)
                return
            }
            selectedFindMatch = selectedFindMatch || found
            findStatus = found ? "Match" : "No matches on screen"
            return
        }
#endif
        let terminal = active.terminal
        found = forward ? terminal.findNext(findQuery) : terminal.findPrevious(findQuery)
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
        if selectedFindMatch {
#if KAJO_NATIVE
            active?.native?.endSearch()
            active?.native?.clearSelection()
#endif
            (active?.surface as? MountedTerminal)?.clearSearch()
        }
        selectedFindMatch = false
    }

    func tab(for row: WorkSessionRow) -> TerminalSession? {
        guard row.pid > 0, row.liveness == "active", row.pid_check == "alive" else { return nil }
        return sessions.first { session in
            session.isAgent && !session.finished && session.worktree == row.worktree
                && session.launchedAt.map { $0 <= row.started_at } == true
                && session.shellPID == row.pid
        }
    }

    func jump(to row: WorkSessionRow) -> Bool {
        guard let session = tab(for: row) else { return false }
        activate(session)
        return true
    }

    func cycle(_ direction: Int) {
        guard let active else { return }
        _ = deck { try DeckModel.activate(active.paneID) }
        guard let id = deck({ try DeckModel.cycle(forward: direction > 0) }) ?? nil, let next = byPane[id] else { return }
        activate(next)
        focus()
    }

    func focus() {
        uninvited = nil
        if let view = active?.surface { view.window?.makeFirstResponder(view) }
    }

    func zoom(_ step: Int?) {
#if KAJO_NATIVE
        if let native = active?.native { native.zoom(step, preferences); return }
#endif
        guard let terminal = active?.terminal else { return }
        let font = terminal.font
        let size = step.map { TerminalSession.clampedFontSize(font.pointSize + CGFloat($0)) }
            ?? CGFloat(preferences.fontSize)
        guard size != font.pointSize,
              let resized = NSFont(descriptor: font.fontDescriptor, size: size) else { return }
        terminal.font = resized
    }

    /// Mark the pane a `kajo attention` request names. Its shell must have
    /// started, so a request cannot reach a pane that never ran.
    func note(_ request: Request, signal: AttentionSignal, receipt: String) throws -> (String, ContextSource) {
        _ = try attentionRoute(signal, receipt: receipt)
        let noted = try DeckModel.noteAttention(request, receipt: receipt)
        show(noted.view)
        status = "A terminal requested attention. Press ⌘⇧N to go there."
        return (noted.result.workspace, noted.result.source)
    }

    func attentionRoute(_ signal: AttentionSignal, receipt: String) throws -> (String, ContextSource) {
        guard let session = sessions.first(where: {
            $0.token == signal.token && !$0.finished && $0.shellPID > 0
        }) else {
            throw KajoError("No open Kajo terminal matches this attention token.")
        }
        return (session.workspaceKey, ContextSource(terminal: session.sourceID, receipt: receipt))
    }

    func dismissAttention(_ source: ContextSource, workspace: String) {
        if let view = deck({ try DeckModel.dismissAttention(workspace: workspace, source: source) }) { show(view) }
    }

    func nextAttention() {
        let previous = active
        guard let next = deck({ try DeckModel.nextAttention() }) else { return }
        // The deck has already moved focus to the pane that asked, so
        // `activate` below returns early: close Find here, while `active`
        // is still the pane its match is in.
        if next.result != nil { dismissFind(restoreFocus: false) }
        show(next.view)
        guard let found = next.result, let session = byPane[found.pane] else {
            status = "No terminals have requested attention."
            return
        }
        // You asked to see it, so a minimized window comes back. The old pane still has the window.
        if let window = previous?.surface.window, window.isMiniaturized { window.deminiaturize(nil) }
        activate(session)
        focus()
        status = "Attention: \(found.reason)"
    }

    var hasLiveSessions: Bool { view.panes.contains { !$0.finished } }

    func close(_ session: TerminalSession) {
        guard byPane[session.paneID] === session else { return }
        // Ask the deck first: if it refuses, the pane stays open in both.
        guard let closed = deck({ try DeckModel.close(session.paneID) }) else { return }
        if active === session { dismissFind(restoreFocus: false) }
        session.stop()
        byPane.removeValue(forKey: session.paneID)
        show(closed.view)
    }

    /// Close a pane whose program ended. The next pane takes the keyboard only from it.
    private func closeEnded(_ session: TerminalSession) {
        let window = session.surface.window ?? active?.surface.window
        let keys = window?.firstResponder
        let finding = findHasKeyboard && active === session
        let here = finding || keys == nil || keys === window || byPane.values.contains { $0.surface === keys }
        close(session)
        if here { focus() } else { uninvited = active }
    }

    func stopAll() {
        dismissFind(restoreFocus: false)
        // The processes always stop. Only when the deck has closed its panes
        // do the terminals go too; otherwise both keep them, as ended panes.
        let closed = deck { try DeckModel.closeAll() }
        byPane.values.forEach { $0.stop() }
        guard let closed else { return }
        byPane.removeAll()
        show(closed)
    }
}
