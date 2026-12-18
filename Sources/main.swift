import AppKit

#if KAJO_NATIVE
if CommandLine.arguments.count == 2, ["--pane-flood-child", "--pane-lag-child", "--pane-backlog-child"].contains(CommandLine.arguments[1]) {
    do {
        try runPaneFloodChild(lag: CommandLine.arguments[1] == "--pane-lag-child",
                              backlog: CommandLine.arguments[1] == "--pane-backlog-child")
        exit(0)
    } catch {
        fputs("Flood child: \(error)\n", stderr)
        exit(1)
    }
}
#endif

MainActor.assumeIsolated { runKajo() }
