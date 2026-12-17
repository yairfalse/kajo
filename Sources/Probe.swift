/// The self-tests `make test-terminal` runs against the real app, chosen by
/// a single command-line argument. Each one opens hermetic shells, uses its
/// own data directory where it writes, and exits with its result. The launch
/// probe starts your own login shell instead with KAJO_PROBE_OWN_SHELL=1.
enum Probe: String, CaseIterable {
#if KAJO_NATIVE
    case native = "--native-probe"
    case reference = "--swiftterm-reference"
#endif
    case terminal = "--terminal-probe"
    case typing = "--typing-probe"
    case launch = "--launch-probe"
    case gitReview = "--git-review-probe"
    case workspace = "--workspace-probe"
    case repository = "--repository-probe"
    case shortcut = "--shortcut-probe"
    case deck = "--deck-probe"
    case views = "--views-probe"

    /// The probe this launch runs: exactly one argument that names it.
    static let current: Probe? = CommandLine.arguments.count == 2 ? Probe(rawValue: CommandLine.arguments[1]) : nil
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
