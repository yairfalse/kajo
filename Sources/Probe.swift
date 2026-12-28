import AppKit

/// The self-tests `make test-terminal` runs against the real app, chosen by
/// a single command-line argument. Each one opens hermetic shells, uses its
/// own data directory where it writes, and exits with its result. The launch
/// probe starts your own login shell instead with KAJO_PROBE_OWN_SHELL=1.
enum Probe: String, CaseIterable {
    // A caller's GIT_DIR or GIT_WORK_TREE overrides even an explicit cwd.
    // Keep global Git config and hooks out of the disposable history too.
    static func gitFixture(in directory: URL, arguments: [String]) throws {
        let git = Process()
        git.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        git.environment = ["PATH": "/usr/bin:/bin", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"]
        git.currentDirectoryURL = directory
        git.arguments = ["-c", "core.hooksPath=/dev/null", "-c", "user.name=Kajo",
                         "-c", "user.email=probe@example.invalid", "-c", "commit.gpgsign=false"] + arguments
        try git.run()
        git.waitUntilExit()
        guard git.terminationStatus == 0 else {
            throw KajoError("git \(arguments.joined(separator: " ")) failed in the fixture.")
        }
    }

#if KAJO_NATIVE
    case native = "--native-probe"
    case reference = "--swiftterm-reference"

    // Use the native shell and tracing setup, but never let inherited
    // environment settings replace the default regression suite.
    static let nativeLoad: String? = {
        let prefix = "--native-load="
        guard CommandLine.arguments.count == 2, CommandLine.arguments[1].hasPrefix(prefix) else { return nil }
        return String(CommandLine.arguments[1].dropFirst(prefix.count))
    }()
#endif
    case terminal = "--terminal-probe"
    case typing = "--typing-probe"
    case launch = "--launch-probe"
    case gitReview = "--git-review-probe"
    case workspace = "--workspace-probe"
    case repository = "--repository-probe"
    case shortcut = "--shortcut-probe"
    case deck = "--deck-probe"
    case tabs = "--tabs-probe"
    case switches = "--switch-probe"
    case busy = "--busy-probe"
    case views = "--views-probe"

    /// The probe this launch runs: exactly one argument that names it.
    static let current: Probe? = {
#if KAJO_NATIVE
        if nativeLoad != nil { return .native }
#endif
        return CommandLine.arguments.count == 2 ? Probe(rawValue: CommandLine.arguments[1]) : nil
    }()
}

// Drive the mounted pane. Accessing .terminal on a native session would
// silently create a second, disconnected SwiftTerm view.
@MainActor
extension TerminalSession {
    // The native worker publishes its PID with the first frame. Check
    // synchronous launch here and require a real PID once it responds.
    var probeStarted: Bool {
#if KAJO_NATIVE
        if native != nil { return processStartedAt != nil }
#endif
        return shellPID > 0
    }

    func probeType(_ text: String) {
#if KAJO_NATIVE
        if let native { native.text(text); return }
#endif
        terminal.send(txt: text)
    }

    var probeOutput: String {
#if KAJO_NATIVE
        // Use the same soft-wrap boundaries as Find and Copy. A split
        // beside an inspector can be narrower than the shell's marker.
        if let native { return native.accessibilityValue() as? String ?? "" }
#endif
        return String(decoding: terminal.getBufferAsData(), as: UTF8.self)
    }

    var probeRows: Int {
#if KAJO_NATIVE
        if let native { return native.cut?.screen.rows ?? 0 }
#endif
        return Int(terminal.getWindowSize().ws_row)
    }

    var probeColumns: Int {
#if KAJO_NATIVE
        if let native { return native.cut?.screen.columns ?? 0 }
#endif
        return terminal.terminalStateSnapshot().dimensions.cols
    }

    var probeSelectionActive: Bool {
#if KAJO_NATIVE
        if let native { return native.selection != nil }
#endif
        return terminal.selectionActive
    }

    func probeBackground(_ rgb: UInt32) -> Bool {
#if KAJO_NATIVE
        if let native { return native.ground == RGB(packed: Int(rgb)) }
#endif
        return terminal.nativeBackgroundColor == NSColor(rgb: rgb)
    }
}

@MainActor
extension KajoApp {
    func exitDesktopProbe(_ status: Int32) {
#if KAJO_NATIVE
        PaneWorker.exits.notify(queue: .main) { exit(status) }
#else
        exit(status)
#endif
    }

    /// Add plugins that run these shell scripts, never to a folder someone uses. A script finds
    /// `path` in `$0`. Call what this returns to take the plugins away again.
    func addProbePlugins(_ scripts: [(id: String, script: String)], path: String = "sh") throws -> () -> Void {
        let folder = try LocalTransport.directory().appendingPathComponent("plugins", isDirectory: true)
        guard ProcessInfo.processInfo.environment["KAJO_DATA_DIR"] != nil,
              !FileManager.default.fileExists(atPath: folder.path) else {
            throw KajoError("Set KAJO_DATA_DIR to a new folder: this check adds plugins.")
        }
        // Only its own plugins, and the folder if nothing else is in it.
        let remove = {
            for (id, _) in scripts {
                try? FileManager.default.removeItem(at: folder.appendingPathComponent("\(id).json"))
            }
            _ = rmdir(folder.path)
        }
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            for (id, script) in scripts {
                let command: [String: Any] = ["id": "run", "label": id, "context": "none", "arguments": ["-c", script, path],
                                              "timeout_seconds": 60]
                let manifest: [String: Any] = ["version": 1, "id": id, "label": id, "executable": "/bin/sh",
                                               "commands": [command]]
                try JSONSerialization.data(withJSONObject: manifest)
                    .write(to: folder.appendingPathComponent("\(id).json"))
            }
        } catch {
            remove()
            throw error
        }
        model.loadPlugins()
        return remove
    }
}

/// Git Graph as the probes reach it: the bundled Git plugin's pinned
/// command. Kajo's own code names no plugin; the probes test that one.
extension Workshop {
    var probeGitGraph: (PluginManifest, PluginCommand)? {
        pinnedCommands.first { $0.0.id == "kajo.git" }
    }

    func probeOpenGitGraph() {
        guard let (provider, command) = probeGitGraph else { status = "No Git Graph to open."; return }
        openPlugin(provider, command: command)
    }

    var probeGitGraphVisible: Bool { probeGitGraph.map { pinnedVisible($0.0, $0.1) } ?? false }
}
