import AppKit
import os
import SwiftTerm

/// `kajo --tabs-probe`: what several open tabs cost. It fills six tabs, visits each
/// one, and reports the app's memory footprint, the time from switching tabs to
/// the first frame drawn after it, and then, with an animated status line running in every
/// hidden tab, the app's CPU use and the visible shell's typing echo. A drawn
/// frame is not yet a displayed one, and a switch waits for the display's next refresh,
/// so compare builds by alternating them. Measurements only: it sets no limits. Like the
/// typing probe, it measures SwiftTerm in every build.
extension KajoApp {
    private static let probeTabs = 6

    @MainActor
    func runTabsProbe(_ window: NSWindow) {
        // SwiftTerm and SwiftUI draw nothing in a covered window. Float above the others
        // instead of activating, which would take the keyboard from whoever is using this Mac.
        window.level = .floating
        window.setContentSize(NSSize(width: 1500, height: 700))
        window.center()
        window.orderFrontRegardless()
        Task { @MainActor in
            var status: Int32 = 0
            do { try await measureTabs() } catch {
                fputs("FAIL: \(error.localizedDescription)\n", stderr)
                status = 1
            }
            model.terminals.stopAll()
            exitDesktopProbe(status)
        }
    }

    @MainActor
    private func measureTabs() async throws {
        let deck = model.terminals
        func waitFor(_ what: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            while !condition() {
                guard ContinuousClock.now < deadline else {
                    let visible = window?.occlusionState.contains(.visible) == true
                    throw KajoError("Timed out waiting for \(what).\(visible ? "" : " The window is off screen.")")
                }
                try await Task.sleep(for: .milliseconds(2))
            }
        }
        // The first frame drawn since `frame` was cleared.
        let frame = OSAllocatedUnfairLock<UInt64?>(initialState: nil)
        TerminalView.onFramePresented = {
            let now = DispatchTime.now().uptimeNanoseconds
            frame.withLock { if $0 == nil { $0 = now } }
        }
        defer { TerminalView.onFramePresented = nil }

        guard let first = deck.active else { throw KajoError("The probe shell did not open.") }
        try await waitFor("the window") { first.terminal.isOnScreen }
        let alone = try Self.usage()
        while deck.sessions.count < Self.probeTabs { try deck.openShell(probe: true) }
        for session in deck.sessions {
            deck.activate(session)
            try await waitFor("a shell to start") { session.hasOutput && session.terminal.window != nil }
            session.terminal.setCursorStyle(.steadyBlock)
            session.probeType("for i in {1..200}; do print -P \"%F{$((i % 200 + 16))}$i%f the quick brown fox jumps over the lazy dog $RANDOM\"; done; print TABS_$((1+2))\r")
            try await waitFor("a full screen") { session.probeOutput.contains("TABS_3") }
        }
        try await Task.sleep(for: .milliseconds(400))
        let visited = try Self.usage()

        var switches: [Double] = []
        for index in 0..<(Self.probeTabs * 5) {
            // Quiet shells and steady cursors: the next frame can only be the new tab's.
            try await Task.sleep(for: .milliseconds(120))
            frame.withLock { $0 = nil }
            let start = DispatchTime.now().uptimeNanoseconds
            deck.cycle(1)
            try await waitFor("a frame after tab switch \(index + 1)") { frame.withLock { $0 != nil } }
            guard let drawn = frame.withLock({ $0 }) else { continue }
            switches.append(Double(drawn - start) / 1_000_000)
        }
        switches.sort()

        guard let shown = deck.active else { throw KajoError("No tab is shown.") }
        for session in deck.sessions where session !== shown {
            session.probeType("zmodload zsh/zselect; while :; do for c in - '\\' '|' /; do print -nP \"\\r%F{208}$c%f Working $RANDOM$RANDOM\"; zselect -t 8; done; done\r")
        }
        try await Task.sleep(for: .milliseconds(500))
        let before = try Self.usage()
        try await Task.sleep(for: .seconds(4))
        let after = try Self.usage()
        let echo = try await shown.terminal.measureEcho()

        let mib = 1024.0 * 1024
        print(String(format: "Tabs: footprint %.1f MiB with one, %.1f MiB with %d visited, %.1f MiB after switching",
                     Double(alone.footprint) / mib, Double(visited.footprint) / mib, deck.sessions.count,
                     Double(before.footprint) / mib))
        print(String(format: "Tab switch to drawn frame: %d samples, median %.2f ms, p95 %.2f ms, max %.2f ms",
                     switches.count, switches[switches.count / 2], switches[switches.count * 95 / 100],
                     switches.last ?? 0))
        print(String(format: "With %d hidden tabs animating: %.2f%% of one core; typing echo median %.2f ms, max %.2f ms",
                     deck.sessions.count - 1, Double(after.cpu - before.cpu) / Double(after.at - before.at) * 100,
                     echo[echo.count / 2], echo.last ?? 0))
    }

    private static func usage() throws -> (footprint: UInt64, cpu: UInt64, at: UInt64) {
        var info = rusage_info_v4()
        let status = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) {
                proc_pid_rusage(getpid(), RUSAGE_INFO_V4, $0)
            }
        }
        guard status == 0 else { throw KajoError("Could not read the app's own resource use.") }
        // Both clocks count Mach ticks.
        return (info.ri_phys_footprint, info.ri_user_time + info.ri_system_time, mach_absolute_time())
    }
}
