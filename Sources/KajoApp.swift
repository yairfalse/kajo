import AppKit
import Combine
import SwiftUI

@MainActor
final class KajoApp: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private(set) var window: NSWindow?
    let model = Workshop()
    private let probeMode = Probe.current
    private var probe: Bool { probeMode == .terminal }
    private var gitReviewProbe: Bool { probeMode == .gitReview }
    private var shortcutMonitor: Any?
    private var paletteObserver: AnyCancellable?
    private var waitingObserver: AnyCancellable?
    /// Whether Kajo is the app in front, as macOS last said. The self-tests never are,
    /// and run as if they were.
    private var inFront = true
    /// When `main` began, for `--launch-probe`.
    static var mainStarted: Date?
    /// The launch probe's temporary data folder, removed when it exits.
    static var launchProbeData: URL?
    static let launchProbeUsers = DispatchGroup()
    private var launchBegan: Date?
    private var appKitFinished: Date?

    /// Settings, the publication socket and the first shell come before AppKit finishes
    /// launching and before the window exists. A login shell's startup files take longer
    /// than all of that, so the shell starts as soon as the app object can host its view.
    func applicationWillFinishLaunching(_ notification: Notification) {
        launchBegan = Date()
        if probeMode == .launch { Self.useLaunchProbeData() }
        // The launch probe takes the usual path; only its shell is the probes' own.
        let usualLaunch = probeMode == nil || probeMode == .launch
        if usualLaunch {
            do {
                let settings = try TerminalPreferences.load()
                model.terminals.applyPreferences(settings)
                if let shell = settings.shell, !TerminalDeck.canLaunch(shell) {
                    model.status = "The configured shell is unavailable. Using the default shell."
                }
            }
            catch { model.status = "Terminal settings could not be loaded: \(error.localizedDescription)" }
        }
        // The publication listener starts first: the first shell starts before the
        // window exists, and a `kajo` command in its startup files must find the socket.
        if usualLaunch || probeMode == .gitReview {
            model.start(tracking: probeMode == .launch ? Self.launchProbeUsers : nil)
            // An early shell exit must not queue a Return write that can
            // recreate the disposable profile after the probe removes it.
            if probeMode == .launch { model.terminals.onNaturalExit = nil }
        }
        // With KAJO_PROBE_OWN_SHELL=1 the launch probe starts your own shell, as a launch does.
        let ownShell = probeMode == .launch && ProcessInfo.processInfo.environment["KAJO_PROBE_OWN_SHELL"] == "1"
        do { try model.terminals.openShell(probe: probeMode != nil && !ownShell) }
        catch { model.status = error.localizedDescription }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        appKitFinished = Date()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 580),
                              styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
                              backing: .buffered, defer: false)
        window.title = "Kajo"
        window.appearance = NSAppearance(named: InstrumentStyle.chrome.dark ? .darkAqua : .aqua)
        window.backgroundColor = InstrumentStyle.field
        window.titlebarAppearsTransparent = true
        window.titleVisibility = .hidden
        window.delegate = self
        // Native controls and the frame follow the terminal theme's lightness.
        paletteObserver = model.terminals.$palette.sink { [weak window] palette in
            window?.appearance = NSAppearance(named: palette.chrome.dark ? .darkAqua : .aqua)
            window?.backgroundColor = NSColor(rgb: palette.chrome.ground)
        }
        // How many tabs wait for you, for when another app is in front.
        waitingObserver = model.terminals.$view.map { $0.tabs.filter(\.attention).count }.removeDuplicates()
            .sink { NSApplication.shared.dockTile.badgeLabel = $0 == 0 ? nil : String($0) }
        let probing = probeMode != nil
        model.introVisible = !probing && !UserDefaults.standard.bool(forKey: Workshop.introDismissedKey)
        window.contentView = NSHostingView(rootView: KajoView(model: model, deck: model.terminals))
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window
        model.probeShells = probe || gitReviewProbe || probeMode == .deck
        model.reloadCommands()
        // Keys bound to commands without a menu item, such as plugin commands.
        shortcutMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, event.window === self.window, self.window?.attachedSheet == nil,
                  !self.model.recordingShortcut, !self.model.paletteVisible,
                  NSApplication.shared.modalWindow == nil else { return event }
            if self.leavesSideView(event) {
                if !event.isARepeat { self.model.backToTerminal() }
                return nil
            }
            guard let key = CommandRegistry.Key(event), let id = self.model.monitoredKeys[key] else { return event }
            if !event.isARepeat { self.model.run(id) }
            return nil
        }
        switch probeMode {
#if KAJO_NATIVE
        case .native, .reference: runNativeProbe(window)
#endif
        case .repository: runRepositoryProbe(window)
        case .shortcut: runShortcutProbe(window)
        case .deck: runDeckProbe(window)
        case .tabs: runTabsProbe(window)
        case .switches: runSwitchProbe(window)
        case .busy: runBusyProbe(window)
        case .views: runViewsProbe(window)
        case .workspace: runWorkspaceProbe(window)
        case .gitReview:
            runGitReviewProbe()
        case .typing: runTypingProbe()
        case .launch: runLaunchProbe(began: launchBegan ?? Date(), appKitFinished: appKitFinished ?? Date())
        case .terminal: runProbe(window)
        case nil:
            NSApplication.shared.activate(ignoringOtherApps: true)
            readPresence()
        }
    }

    /// Escape in the text of a result, a plugin's answer or Return closes it. In a build made
    /// with a newer SDK, macOS's selectable text keeps the key and `onExitCommand` never runs.
    /// Rows and fields you type in have their own Escape.
    private func leavesSideView(_ event: NSEvent) -> Bool {
        guard event.keyCode == 53, event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty,
              model.resultVisible || model.pluginVisible || model.returnTarget != nil,
              let focus = window?.firstResponder as? NSView, !(focus is NSTableView),
              (focus as? NSText)?.isEditable != true else { return false }
        // Only from its own column of the split: not a terminal's, nor the status line below.
        var column = focus
        while let above = column.superview, !(above is NSSplitView) { column = above }
        return column.superview is NSSplitView
            && !model.terminals.visiblePanes.contains { $0.surface.isDescendant(of: column) }
    }

    /// macOS may open Kajo behind another app, and then no notification follows.
    func readPresence() { notePresence(inFront: NSApplication.shared.isActive) }
    func applicationDidBecomeActive(_ notification: Notification) { notePresence(inFront: true) }
    func applicationDidResignActive(_ notification: Notification) { notePresence(inFront: false) }
    func windowDidMiniaturize(_ notification: Notification) { notePresence(inFront: inFront) }
    func windowDidDeminiaturize(_ notification: Notification) { notePresence(inFront: inFront) }

    /// You see the open tab while Kajo is in front and its window is not minimized.
    private func notePresence(inFront: Bool) {
        self.inFront = inFront
        model.terminals.setAway(!inFront || window?.isMiniaturized == true)
    }

    /// Every registry command in the menu bar runs through here.
    @objc func runCommand(_ sender: NSMenuItem) {
        guard let item = sender as? CommandMenuItem else { return }
        model.run(item.commandID)
    }
    @objc func selectTab(_ sender: NSMenuItem) {
        let tabs = model.terminals.tabs
        let target = sender.tag == 9 ? tabs.last : (tabs.indices.contains(sender.tag - 1) ? tabs[sender.tag - 1] : nil)
        if let target { model.terminals.activate(model.terminals.preferredPane(in: target)) }
        model.terminals.focus()
    }
    @objc func commands() { model.showCommands() }

    func windowShouldClose(_ sender: NSWindow) -> Bool { confirmClose() }
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        window?.deminiaturize(nil)
        window?.makeKeyAndOrderFront(nil)
        return false
    }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard confirmClose() else { return .terminateCancel }
#if KAJO_NATIVE
        if PaneWorker.exits.wait(timeout: .now()) == .timedOut {
            PaneWorker.exits.notify(queue: .main) { sender.reply(toApplicationShouldTerminate: true) }
            return .terminateLater
        }
#endif
        return .terminateNow
    }

    private func confirmClose() -> Bool {
        guard model.terminals.hasLiveSessions else { return true }
        let alert = NSAlert()
        alert.messageText = "Close Kajo and its local terminal sessions?"
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Close Kajo")
        guard alert.runModal() == .alertSecondButtonReturn else { return false }
        model.terminals.stopAll()
        return true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

@MainActor
func runKajo() {
    KajoApp.mainStarted = Date()
    _ = try? LocalTransport.raiseOpenFileLimit()
    let app = NSApplication.shared
#if KAJO_NATIVE
    let usual = Probe.current == nil || Probe.current == .launch || Probe.current == .native || Probe.current == .reference
#else
    let usual = Probe.current == nil || Probe.current == .launch
#endif
    _ = app.setActivationPolicy(usual ? .regular : .accessory)
    // The delegate starts the first shell before the window exists. Check
    // direct app launches too, not just the CLI that may have opened us.
    if Probe.current == nil {
        do {
            try LocalTransport.checkDesktopLaunch()
        } catch {
            fputs("kajo: \(error.localizedDescription)\n", stderr)
            // A terminal launch already has somewhere to show the error.
            if [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO].contains(where: { isatty($0) == 1 }) {
                exit(1)
            }
            let alert = NSAlert()
            alert.messageText = "Kajo couldn’t start a shared desktop"
            alert.informativeText = error.localizedDescription
            alert.addButton(withTitle: "Quit")
            app.activate(ignoringOtherApps: true)
            alert.runModal()
            exit(1)
        }
    }
    let delegate = KajoApp()
    app.mainMenu = mainMenu(delegate: delegate)
    app.delegate = delegate
    app.run()
}
