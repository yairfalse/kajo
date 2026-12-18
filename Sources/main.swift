import AppKit

#if KAJO_NATIVE
if CommandLine.arguments.count == 2, let child = PaneFlood(rawValue: CommandLine.arguments[1]) {
    do {
        try runPaneFloodChild(child)
        exit(0)
    } catch {
        fputs("Flood child: \(error)\n", stderr)
        exit(1)
    }
}
#endif

MainActor.assumeIsolated { runKajo() }
