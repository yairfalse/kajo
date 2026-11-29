import AppKit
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
            guard let elapsed = sample.withLock({ $0.milliseconds }) else { throw KajoError("No rendered frame after PTY echo.") }
            measurements.append(elapsed)
        }
        return measurements.sorted()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        guard window != nil else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, let window = self.window, !self.isHiddenOrHasHiddenAncestor else { return }
            window.makeFirstResponder(self)
            self.onMount?()
        }
    }
}

final class TerminalSession: NSObject, ObservableObject, Identifiable, LocalProcessTerminalViewDelegate {
    let id = UUID()
    let terminal = MountedTerminal(frame: NSRect(x: 0, y: 0, width: 560, height: 350))
    let title: String
    let worktree: String?
    let token: String?
    @Published var finished = false
    @Published var pending: String?
    @Published var failure: String?
    @Published private(set) var hasOutput = false
    @Published private(set) var programTitle: String?
    private lazy var boundary = TerminalBoundary(terminal)
    private var started = false
    private(set) var launchedAt: UInt64?

    init(title: String, directory: String, worktree: String?, executable: String,
         arguments: [String], token: String?) {
        self.title = title
        self.worktree = worktree
        self.token = token
        super.init()
        InstrumentStyle.apply(to: terminal)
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
            self.terminal.startProcess(executable: executable, args: arguments,
                                       environment: environment.map { "\($0.key)=\($0.value)" },
                                       currentDirectory: directory)
        }
    }

    func stop() { if started && !finished { terminal.terminate() } }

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
        return token == nil ? programTitle : "\(title) — \(programTitle)"
    }
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
    func processTerminated(source: TerminalView, exitCode: Int32?) { finished = true }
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
    @Published private(set) var sessions: [TerminalSession] = []
    @Published private(set) var active: TerminalSession?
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

    func openShell(worktree: String? = nil, probe: Bool = false) throws {
        let directory = probe ? "/private/tmp" : (worktree ?? NSHomeDirectory())
        let candidate = ProcessInfo.processInfo.environment["SHELL"] ?? "/bin/zsh"
        let shell = candidate.hasPrefix("/") && FileManager.default.isExecutableFile(atPath: candidate)
            ? candidate : "/bin/zsh"
        try open(directory: directory, worktree: worktree, titlePrefix: nil,
                 executable: probe ? "/bin/zsh" : shell, arguments: probe ? ["-dfi"] : ["-il"], token: nil)
    }

    func openAgent(context: AgentContext, tool: String, command: [String]) throws {
        guard let program = command.first, let path = TerminalEnvironment.executable(program)
        else { throw KajoError("Toimija is not on Kajo’s PATH. Launch Kajo from an environment that includes it.") }
        try open(directory: context.worktree, worktree: context.worktree,
                 titlePrefix: tool == "claude" ? "Claude Code" : "Codex",
                 executable: path, arguments: Array(command.dropFirst()), token: AttentionSignal.issue())
    }

    private func open(directory: String, worktree: String?, titlePrefix: String?,
                      executable: String, arguments: [String], token: String?) throws {
        guard sessions.count < 12 else { throw KajoError("Close a terminal before opening another.") }
        var isDirectory: ObjCBool = false
        guard directory.hasPrefix("/"),
              FileManager.default.fileExists(atPath: directory, isDirectory: &isDirectory),
              isDirectory.boolValue else { throw KajoError("The terminal starting directory is unavailable.") }
        let name = URL(fileURLWithPath: directory).lastPathComponent
        let title = titlePrefix.map { "\($0) · \(name)" } ?? name
        let session = TerminalSession(title: title, directory: directory, worktree: worktree,
                                      executable: executable, arguments: arguments, token: token)
        sessions.append(session)
        activate(session)
        status = ""
    }

    func activate(_ session: TerminalSession) {
        guard active !== session else { return }
        dismissFind(restoreFocus: false)
        active = session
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
            session.token != nil && !session.finished && session.worktree == row.worktree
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
        guard let active, let index = sessions.firstIndex(where: { $0 === active }) else { return }
        activate(sessions[(index + direction + sessions.count) % sessions.count])
    }

    func focus() { if let view = active?.terminal { view.window?.makeFirstResponder(view) } }

    func zoom(_ step: Int?) {
        guard let terminal = active?.terminal else { return }
        let font = terminal.font
        let size = step.map { min(max(font.pointSize + CGFloat($0), 8), 32) } ?? InstrumentStyle.fontSize
        guard size != font.pointSize,
              let resized = NSFont(descriptor: font.fontDescriptor, size: size) else { return }
        terminal.font = resized
    }

    func note(_ signal: AttentionSignal) throws {
        guard let session = sessions.first(where: { $0.token == signal.token }) else {
            throw KajoError("No open Kajo agent tab matches this attention token.")
        }
        if session.pending == nil { pending.append(session.id) }
        session.pending = signal.reason
        status = "An agent requested attention. Press ⌘⇧N to go there."
    }

    func nextAttention() {
        while !pending.isEmpty {
            let id = pending.removeFirst()
            guard let session = sessions.first(where: { $0.id == id }), let reason = session.pending else { continue }
            session.pending = nil
            activate(session)
            focus()
            status = "Attention: \(reason)"
            return
        }
        status = "No tabs have requested attention."
    }

    var hasLiveSessions: Bool { sessions.contains { !$0.finished } }

    func close(_ session: TerminalSession) {
        guard let index = sessions.firstIndex(where: { $0 === session }) else { return }
        if active === session { dismissFind(restoreFocus: false) }
        session.stop()
        pending.removeAll { $0 == session.id }
        sessions.remove(at: index)
        if active === session { active = sessions.isEmpty ? nil : sessions[min(index, sessions.count - 1)] }
    }

    func stopAll() {
        dismissFind(restoreFocus: false)
        sessions.forEach { $0.stop() }
        sessions.removeAll()
        pending.removeAll()
        active = nil
    }
}
