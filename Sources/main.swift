import AppKit

#if KAJO_NATIVE
if CommandLine.arguments.count == 2, CommandLine.arguments[1] == "--pane-flood-child" {
    do {
        try runPaneFloodChild()
        exit(0)
    } catch {
        fputs("Flood child: \(error)\n", stderr)
        exit(1)
    }
}
#endif

MainActor.assumeIsolated { runKajo() }
