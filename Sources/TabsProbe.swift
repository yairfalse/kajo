import AppKit
import os
import SwiftTerm

/// `kajo --tabs-probe`: what several open tabs cost. It prints in six tabs, one after another,
/// waits until the hidden ones have given back what draws them, and reports the app's memory
/// footprint. Then it switches tabs, once with the renderers kept and once with them given
/// back, and reports the first picture, the first Metal frame, and the longest the
/// main thread was held up while leaving a tab that floods output. Last come CPU use and
/// the visible shell's typing echo beside animated hidden tabs. A drawn frame is not yet a displayed one,
/// and a switch waits for the display's next refresh, so compare builds by alternating
/// them. Measurements only: it sets no limits. Like the typing probe, it measures SwiftTerm
/// in every build. It takes about a minute.
extension KajoApp {
    private static let probeTabs = 6

    private struct Frames { var first: UInt64?; var metal: UInt64? }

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
        // Core Graphics frames end on the main thread, Metal ones on a thread of Metal's.
        let frames = OSAllocatedUnfairLock(initialState: Frames())
        TerminalView.onFramePresented = {
            let now = DispatchTime.now().uptimeNanoseconds, metal = !Thread.isMainThread
            frames.withLock {
                if $0.first == nil { $0.first = now }
                if metal && $0.metal == nil { $0.metal = now }
            }
        }
        defer { TerminalView.onFramePresented = nil }

        guard let first = deck.active else { throw KajoError("The probe shell did not open.") }
        let cpu = ProcessInfo.processInfo.environment["KAJO_RENDERER"] == "cpu"
        try await waitFor("the first tab to draw") {
            first.hasOutput && first.terminal.isOnScreen && frames.withLock { cpu ? $0.first != nil : $0.metal != nil }
        }
        try await Task.sleep(for: .milliseconds(400))
        let alone = try Self.usage()
        while deck.sessions.count < Self.probeTabs { try deck.openShell(probe: true) }
        for session in deck.sessions {
            deck.activate(session)
            try await waitFor("a shell to start") { session.hasOutput && session.terminal.window != nil }
            session.terminal.setCursorStyle(.steadyBlock)
            // Half a second of steady output, as a build or an agent prints: one burst is
            // drawn in a frame or two and never fills the renderer's set of buffers.
            session.probeType("zmodload zsh/zselect; for i in {1..200}; do print -P \"%F{$((i % 200 + 16))}$i%f the quick brown fox jumps over the lazy dog $RANDOM\"; ((i % 4)) || zselect -t 1; done; print TABS_$((1+2))\r")
            try await waitFor("a full screen") { session.probeOutput.contains("TABS_3") }
        }
        let visited = try Self.usage()
        let usual = MountedTerminal.releaseDelay
        defer { MountedTerminal.releaseDelay = usual }
        try await Task.sleep(for: .seconds(usual + 1))
        let rested = try Self.usage()
        let mib = 1024.0 * 1024
        print(String(format: "Tabs: footprint %.1f MiB with one, %.1f MiB with %d just visited, %.1f MiB %.0f s later",
                     Double(alone.footprint) / mib, Double(visited.footprint) / mib, deck.sessions.count,
                     Double(rested.footprint) / mib, usual + 1))

        // Each round starts with every tab visited, so its first samples match the rest.
        let rounds = [("kept", usual), ("given back", 0)]
        for (renderer, delay) in rounds {
            MountedTerminal.releaseDelay = delay
            var pictures: [Double] = [], metal: [Double] = []
            for index in 0..<(Self.probeTabs * 6) {
                // Quiet shells and steady cursors: the next frame can only be the new tab's.
                try await Task.sleep(for: .milliseconds(120))
                frames.withLock { $0 = Frames() }
                let start = DispatchTime.now().uptimeNanoseconds
                deck.cycle(1)
                try await waitFor("a frame after tab switch \(index + 1)") {
                    frames.withLock { cpu ? $0.first != nil : $0.metal != nil }
                }
                guard index >= Self.probeTabs else { continue }
                let drawn = frames.withLock { $0 }
                if let at = drawn.first { pictures.append(Double(at - start) / 1_000_000) }
                if let at = drawn.metal { metal.append(Double(at - start) / 1_000_000) }
            }
            print("Tab switch, renderer \(renderer): first picture \(Self.summary(pictures)), Metal frame \(Self.summary(metal))")
        }

        for session in deck.sessions {
            session.probeType("while :; do print -P \"%F{$((RANDOM % 200 + 16))}$RANDOM the quick brown fox%f jumps $RANDOM over the lazy dog $RANDOM\"; done\r")
        }
        try await Task.sleep(for: .milliseconds(300))
        for (renderer, delay) in rounds {
            MountedTerminal.releaseDelay = delay
            var gaps: [Double] = []
            for index in 0..<(Self.probeTabs * 6) {
                deck.cycle(1)
                let start = DispatchTime.now().uptimeNanoseconds
                var last = start, longest: UInt64 = 0
                while last - start < 120_000_000 {
                    await withCheckedContinuation { turn in DispatchQueue.main.async { turn.resume() } }
                    let now = DispatchTime.now().uptimeNanoseconds
                    longest = max(longest, now - last)
                    last = now
                }
                if index >= Self.probeTabs { gaps.append(Double(longest) / 1_000_000) }
            }
            print("Leaving a flooding tab, renderer \(renderer): main thread held up \(Self.summary(gaps))")
        }
        MountedTerminal.releaseDelay = usual

        guard let shown = deck.active else { throw KajoError("No tab is shown.") }
        let hidden = deck.sessions.filter { $0 !== shown }
        for session in deck.sessions { session.probeType("\u{3}") }
        try await Task.sleep(for: .milliseconds(300))
        for session in hidden {
            session.probeType("clear; zmodload zsh/zselect; while :; do for c in - '\\' '|' /; do print -nP \"\\r%F{208}$c%f Working $RANDOM$RANDOM\"; zselect -t 8; done; done\r")
        }
        func animated() -> [String] { hidden.map(\.probeOutput) }
        try await waitFor("the hidden tabs to animate") { animated().allSatisfy { $0.contains(" Working ") } }
        let earlier = animated(), before = try Self.usage()
        try await Task.sleep(for: .seconds(4))
        let after = try Self.usage()
        guard zip(earlier, animated()).allSatisfy({ $0 != $1 }) else {
            throw KajoError("A hidden tab stopped animating, so its CPU use means nothing.")
        }
        let echo = try await shown.terminal.measureEcho()
        print(String(format: "With %d hidden tabs animating: %.2f%% of one core; typing echo median %.2f ms, max %.2f ms",
                     hidden.count, Double(after.cpu - before.cpu) / Double(after.at - before.at) * 100,
                     echo[echo.count / 2], echo.last ?? 0))
    }

    private static func summary(_ samples: [Double]) -> String {
        guard !samples.isEmpty else { return "not drawn" }
        let sorted = samples.sorted()
        return String(format: "median %.2f ms, p95 %.2f ms, max %.2f ms (%d samples)",
                      sorted[sorted.count / 2], sorted[sorted.count * 95 / 100], sorted[sorted.count - 1], sorted.count)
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
