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
                let start = DispatchTime.now().uptimeNanoseconds
                deck.cycle(1)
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

    /// `kajo --switch-probe`: how soon another tab, and a new split's first output, are drawn
    /// in the engine this build uses. Measurements only, about ten seconds, in a window that
    /// floats without taking the keyboard. The engines stop the clock differently, as in the
    /// launch probe: SwiftTerm at its first finished frame, Ghostty at a draw that covers text.
    @MainActor
    func runSwitchProbe(_ window: NSWindow) { floatAndMeasure(window) { try await self.measureSwitches() } }

    /// `kajo --busy-probe`: the command palette, a pane switch and a search, while the split
    /// beside them is quiet, while it prints without end and while a plugin beside them has
    /// not answered yet, in turns. Each is asked for from
    /// outside the main thread, so waiting for a busy one counts. The palette ends when its
    /// field has the keyboard, the switch when the other pane has it, and the search when its
    /// match is selected. Nothing here waits for a drawn frame. Measurements only, less than
    /// a minute, in a window that floats without taking the keyboard from other apps. It needs
    /// a new `KAJO_DATA_DIR`, for the plugin.
    @MainActor
    func runBusyProbe(_ window: NSWindow) { floatAndMeasure(window) { try await self.measureBusy(window) } }

    @MainActor
    private func measureBusy(_ window: NSWindow) async throws {
        let deck = model.terminals
        func waitFor(_ what: String, _ condition: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            while !condition() {
                guard ContinuousClock.now < deadline else {
                    let visible = window.occlusionState.contains(.visible)
                    throw KajoError("Timed out waiting for \(what).\(visible ? "" : " The window is off screen.")")
                }
                try await Task.sleep(for: .milliseconds(1))
            }
        }
        /// Milliseconds from the request until `done`, and how much of that was the wait to begin.
        func time(_ what: String, _ command: @escaping @MainActor () -> Void,
                  until done: () -> Bool) async throws -> (whole: Double, queue: Double) {
            var began: UInt64?
            var asked: UInt64 = 0
            await withCheckedContinuation { (go: CheckedContinuation<Void, Never>) in
                DispatchQueue.global(qos: .userInteractive).async {
                    let now = DispatchTime.now().uptimeNanoseconds
                    DispatchQueue.main.async {
                        asked = now
                        began = DispatchTime.now().uptimeNanoseconds
                        command()
                        go.resume()
                    }
                }
            }
            try await waitFor(what, done)
            let end = DispatchTime.now().uptimeNanoseconds
            return (Double(end - asked) / 1e6, Double((began ?? asked) - asked) / 1e6)
        }
        guard let left = deck.active else { throw KajoError("The probe shell did not open.") }
        try await waitFor("the first shell") { left.hasOutput }
        left.probeType("seq 1 1000\r")
        try await waitFor("a thousand lines") { left.probeOutput.contains("\n1000") }
        try deck.openShell(probe: true, split: true)
        guard let right = deck.active, right !== left else { throw KajoError("The tab did not split.") }
        try await waitFor("the split's shell") { right.hasOutput }
        // Without the last row, which may hold the beginning of a number.
        func lastNumber() -> Int {
            right.probeOutput.split(whereSeparator: \.isNewline).dropLast().reversed().lazy.compactMap { Int($0) }.first ?? 0
        }
        func matched(_ query: String) -> Bool {
#if KAJO_NATIVE
            return left.native?.selection == query
#else
            return left.terminal.getSelection() == query
#endif
        }
        let pidFile = FileManager.default.temporaryDirectory
            .appendingPathComponent("kajo-probe-wait-\(ProcessInfo.processInfo.processIdentifier)")
        let remove = try addProbePlugins([("probe-wait", "echo $$ > \"$0\"; exec sleep 50")], path: pidFile.path)
        defer {
            remove()
            // Its file is there only if a failure left it running.
            if let plugin = waitingPlugin() { kill(plugin, SIGTERM) }
            try? FileManager.default.removeItem(at: pidFile)
        }
        func waitingPlugin() -> pid_t? {
            (try? String(contentsOf: pidFile, encoding: .utf8)).flatMap { pid_t($0.trimmingCharacters(in: .newlines)) }
        }
        try await waitFor("the slow plugin's command") { model.pluginActions["probe-wait.run"] != nil }
        let loads = ["quiet split", "busy split", "slow plugin"]
        var times: [String: [Double]] = [:], printed = 0
        for block in 0..<12 {
            let load = loads[block % loads.count], busy = load == "busy split"
            var ticket: String?
            if load == "slow plugin" {
                model.run("probe-wait.run")
                ticket = model.pluginTicket
                guard ticket != nil, model.pluginVisible else { throw KajoError("The slow plugin did not start.") }
                try await waitFor("the slow plugin to run") { waitingPlugin() != nil }
            }
            if busy {
                right.probeType("seq -f %.0f 1 1000000000\r")
                try await waitFor("the flood") { lastNumber() > 1000 }
            }
            for index in 0..<11 {
                try await Task.sleep(for: .milliseconds(30))
                let before = busy ? lastNumber() : 0
                deck.activate(right)
                deck.focus()
                try await waitFor("the split's keyboard") { window.firstResponder === right.surface }
                let palette = try await time("the palette", { self.model.showCommands() },
                                             until: { window.firstResponder is NSTextView })
                model.paletteVisible = false
                try await waitFor("the shell after the palette") { window.firstResponder === right.surface }
                let pane = try await time("the other pane", { deck.focusOtherPane() },
                                          until: { window.firstResponder === left.surface })
                deck.showFind()
                try await waitFor("the search field") { window.firstResponder is NSTextView }
                // In the history, which keeps the last 500 of the lines, and not on the screen.
                let query = "\(600 + block * 11 + index)"
                deck.findQuery = query
                let search: (whole: Double, queue: Double)
                do {
                    search = try await time("the match for \(query)", { deck.find(forward: true) },
                                            until: { matched(query) })
                } catch {
                    let says = deck.findStatus
                    throw KajoError("\(error.localizedDescription) With the \(load), it says: \(says)")
                }
                deck.dismissFind()
                if busy {
                    // A flood that stopped would make this a second quiet run.
                    let after = lastNumber()
                    guard after > before else { throw KajoError("The flood stopped at \(after).") }
                    printed += after - before
                }
                // One that answered or was stopped would do the same.
                guard model.pluginTicket == ticket else { throw KajoError("The slow plugin did not keep running.") }
                guard index > 0 else { continue }
                for (name, value) in [("palette", palette.whole), ("pane switch", pane.whole), ("search", search.whole),
                                      ("wait to begin", max(palette.queue, pane.queue, search.queue))] {
                    times["\(load) \(name)", default: []].append(value)
                }
            }
            if busy {
                // The shell answers only once the flood has ended.
                right.probeType("\u{3}")
                right.probeType("echo ENDED\(block)_$((6*7))\r")
                try await waitFor("the end of the flood") { right.probeOutput.contains("ENDED\(block)_42") }
            }
            if ticket != nil, let plugin = waitingPlugin() {
                model.backToTerminal()
                // The process itself, or it would run on beside the next quiet block.
                try await waitFor("the slow plugin to end") { !model.pluginVisible && kill(plugin, 0) != 0 }
                try FileManager.default.removeItem(at: pidFile)
            }
        }
#if KAJO_NATIVE
        let engine = "Ghostty"
#else
        let engine = "SwiftTerm"
#endif
        for name in ["palette", "pane switch", "search", "wait to begin"] {
            for load in loads {
                print("\(engine), \(load), \(name): \(Self.summary(times["\(load) \(name)"] ?? []))")
            }
        }
        print("\(engine): the flood printed \(printed) lines between the first and last command of each sample.")
    }

    @MainActor
    private func floatAndMeasure(_ window: NSWindow, _ measure: @escaping @MainActor () async throws -> Void) {
        window.level = .floating
        window.setContentSize(NSSize(width: 1500, height: 700))
        window.center()
        window.orderFrontRegardless()
        Task { @MainActor in
            var status: Int32 = 0
            do { try await measure() } catch {
                fputs("FAIL: \(error.localizedDescription)\n", stderr)
                status = 1
            }
            model.terminals.stopAll()
            exitDesktopProbe(status)
        }
    }

    @MainActor
    private func measureSwitches() async throws {
        let deck = model.terminals
#if KAJO_NATIVE
        let engine = "Ghostty"
        func arm(_ session: TerminalSession) { session.native?.probeNextDraw() }
        func drawn(_ session: TerminalSession) -> Date? { session.native?.launchOutputFrame }
#else
        let engine = "SwiftTerm"
        let frames = OSAllocatedUnfairLock(initialState: [Date]())
        TerminalView.onFramePresented = {
            let now = Date()
            frames.withLock { $0.append(now) }
        }
        defer { TerminalView.onFramePresented = nil }
        func arm(_ session: TerminalSession) { frames.withLock { $0 = [] } }
        func drawn(_ session: TerminalSession) -> Date? {
            guard let output = session.firstOutputAt else { return nil }
            return frames.withLock { $0.first { $0 > output } }
        }
#endif
        func wait(_ session: TerminalSession, _ what: String) async throws -> Date {
            let deadline = ContinuousClock.now.advanced(by: .seconds(8))
            while ContinuousClock.now < deadline {
                if let at = drawn(session) { return at }
                try await Task.sleep(for: .milliseconds(1))
            }
            let visible = window?.occlusionState.contains(.visible) == true
            throw KajoError("\(what) was not drawn.\(visible ? "" : " The window is off screen.")")
        }
        guard let first = deck.active else { throw KajoError("The probe shell did not open.") }
        _ = try await wait(first, "The first shell")
        while deck.tabs.count < 3 {
            try deck.openShell(probe: true)
            guard let tab = deck.active else { throw KajoError("A tab did not open.") }
            _ = try await wait(tab, "A new tab")
        }
        // A steady cursor, set by the shell's output: a blink would count as a frame.
        for tab in deck.tabs { tab.probeType("print -n '\\e[2 q'\r") }
        var switches: [Double] = [], splits: [Double] = []
        for index in 0..<33 {
            // Quiet shells: the next frame can only be the new tab's.
            try await Task.sleep(for: .milliseconds(120))
            let tabs = deck.tabs
            let next = tabs[(index + 1) % tabs.count]
            guard deck.active !== next else { continue }
            arm(next)
            let start = Date()
            deck.activate(next)
            let at = try await wait(next, "Tab switch \(index + 1)")
            if index >= 3 { switches.append(at.timeIntervalSince(start) * 1000) }
        }
        for index in 0..<21 {
            guard let left = deck.active else { throw KajoError("No tab to split.") }
            try await Task.sleep(for: .milliseconds(200))
            arm(left)
            let start = Date()
            try deck.openShell(probe: true, split: true)
            guard let right = deck.active, right !== left else { throw KajoError("The tab did not split.") }
            let at = try await wait(right, "Split \(index + 1)")
            if index >= 1 { splits.append(at.timeIntervalSince(start) * 1000) }
            deck.close(right)
        }
        // Many switches with no pause: the last tab must still be drawn.
        let start = Date()
        for _ in 0..<99 {
            deck.cycle(1)
            await Task.yield()
        }
        let tabs = deck.tabs
        guard let shown = deck.active, let index = tabs.firstIndex(where: { $0 === shown }) else {
            throw KajoError("No tab is shown after 99 switches.")
        }
        let last = tabs[(index + 1) % tabs.count]
        arm(last)
        deck.activate(last)
        let settled = try await wait(last, "The tab after 100 switches")
        print("\(engine): another tab \(Self.summary(switches)); a new split's first output \(Self.summary(splits)); "
              + String(format: "100 switches without a pause %.0f ms", settled.timeIntervalSince(start) * 1000))
    }

    private static func summary(_ samples: [Double]) -> String {
        guard !samples.isEmpty else { return "not drawn" }
        let sorted = samples.sorted()
        // Nearest rank, as in docs/performance.
        func rank(_ percent: Int) -> Double { sorted[(sorted.count * percent + 99) / 100 - 1] }
        return String(format: "median %.2f ms, p95 %.2f ms, max %.2f ms (%d samples)",
                      rank(50), rank(95), rank(100), sorted.count)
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
