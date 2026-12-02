/// The self-tests `make test-terminal` runs against the real app, chosen by
/// a single command-line argument. Each one opens hermetic shells, uses its
/// own data directory where it writes, and exits with its result.
enum Probe: String, CaseIterable {
    case terminal = "--terminal-probe"
    case typing = "--typing-probe"
    case gitReview = "--git-review-probe"
    case workspace = "--workspace-probe"
    case repository = "--repository-probe"
    case shortcut = "--shortcut-probe"
    case deck = "--deck-probe"

    /// The probe this launch runs: exactly one argument that names it.
    static let current: Probe? = CommandLine.arguments.count == 2 ? Probe(rawValue: CommandLine.arguments[1]) : nil
}
