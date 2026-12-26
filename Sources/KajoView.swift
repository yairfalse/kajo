import AppKit
import Combine
import SwiftUI
import SwiftTerm

extension JSONNode {
    var branches: [JSONNode]? { children.isEmpty ? nil : children }
}

struct TerminalTab: View {
    @Environment(\.kajoChrome) private var chrome
    @ObservedObject var session: TerminalSession
    let customName: String?
    let selected: Bool
    /// Why the tab needs attention, if it does.
    let attention: String?
    let activate: () -> Void
    let close: () -> Void
    let rename: () -> Void
    @StateObject private var hover = Hover()
    private var hovering: Bool { hover.on }

    private var title: String { customName ?? session.displayTitle }

    var body: some View {
        let _ = chrome // redraw on theme change
        HStack(spacing: 0) {
            Button(action: activate) {
                HStack(spacing: 7) {
                    if attention != nil {
                        // Signal marks a request or a bell; the words carry the meaning.
                        Rectangle().fill(Color(nsColor: InstrumentStyle.attention)).frame(width: 6, height: 6)
                            .accessibilityHidden(true)
                    }
                    Text(title).lineLimit(1).truncationMode(.middle)
                        .strikethrough(session.finished, color: Color(nsColor: InstrumentStyle.detail))
                }.padding(.leading, 12).padding(.trailing, 4).frame(height: 36)
                    .contentShape(Rectangle())
            }
            .help([title, attention.map { "Needs attention: \($0)" }, session.worktree]
                .compactMap { $0 }.joined(separator: "\n"))
            .accessibilityAddTraits(selected ? .isSelected : [])
            .accessibilityValue([attention.map { "Needs attention: \($0)" },
                                 session.finished ? "Ended" : nil].compactMap { $0 }.joined(separator: ", "))
            Button(action: close) {
                Image(systemName: "xmark").font(.system(size: 8, weight: .bold))
                    .frame(width: 22, height: 36).contentShape(Rectangle())
            }
                .opacity(selected || hovering ? 1 : 0)
                .accessibilityLabel("Close terminal")
        }.buttonStyle(.plain)
            .font(.system(size: 12, weight: selected ? .medium : .regular))
            .foregroundStyle(Color(nsColor: selected ? InstrumentStyle.paper : InstrumentStyle.detail))
            .background(hovering && !selected ? Color(nsColor: InstrumentStyle.rail) : .clear)
            .overlay(alignment: .bottom) {
                Rectangle().fill(selected ? Color(nsColor: InstrumentStyle.focus) : .clear).frame(height: 2)
                    .accessibilityHidden(true)
            }
            .frame(maxWidth: 220)
            .onHover { hover.on = $0 }
            .contextMenu { Button("Rename Tab…", action: rename) }
    }
}

/// Pointer hover for chrome controls (this toolchain has no SwiftUI macro plugins).
final class Hover: ObservableObject {
    @Published var on = false
}

/// A quiet text action in the title bar. Active instruments read in full ink.
private struct ChromeAction: View {
    @Environment(\.kajoChrome) private var chrome
    let title: String
    var active = false
    let help: String
    let action: () -> Void
    @StateObject private var hover = Hover()
    private var hovering: Bool { hover.on }

    var body: some View {
        let _ = chrome // redraw on theme change
        Button(action: action) {
            Text(title).font(.system(size: 12, weight: active ? .medium : .regular))
                .foregroundStyle(Color(nsColor: active || hovering ? InstrumentStyle.paper : InstrumentStyle.detail))
                .padding(.horizontal, 2).frame(height: 36)
                .overlay(alignment: .bottom) {
                    Rectangle().fill(active ? Color(nsColor: InstrumentStyle.focus) : .clear).frame(height: 2)
                }
                .contentShape(Rectangle())
        }.buttonStyle(.plain).help(help).onHover { hover.on = $0 }
            .accessibilityAddTraits(active ? .isSelected : [])
    }
}

private struct SingleTerminalTitle: View {
    @ObservedObject var session: TerminalSession
    let customName: String?
    var body: some View { Text(customName ?? session.displayTitle) }
}

private struct TitlebarDragRegion: NSViewRepresentable {
    final class DragView: NSView {
        override func mouseDown(with event: NSEvent) {
            window?.performDrag(with: event)
        }
    }

    func makeNSView(context: Context) -> DragView { DragView() }
    func updateNSView(_ view: DragView, context: Context) {}
}

/// Shown once the shell is ready, never in front of it, and gone for good when dismissed.
struct IntroLine: View {
    @Environment(\.kajoChrome) private var chrome
    /// Key labels from the registry, beside what they do.
    let hints: [(key: String, label: String)]
    let dismiss: () -> Void

    var body: some View {
        let _ = chrome // redraw on theme change
        HStack(spacing: 14) {
            ForEach(hints, id: \.key) { key, label in
                HStack(spacing: 5) {
                    Text(key).font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(Color(nsColor: InstrumentStyle.paper))
                    Text(label)
                }
            }
            Spacer()
            Button("Got it", action: dismiss).buttonStyle(.plain)
                .foregroundStyle(Color(nsColor: InstrumentStyle.paper))
                .help("Hide these hints. The command palette lists everything.")
        }.accessibilityElement(children: .contain)
            .accessibilityLabel("Keyboard hints")
    }
}

struct TerminalNotice: View {
    @Environment(\.kajoChrome) private var chrome
    @ObservedObject var session: TerminalSession
    let openShell: () -> Void

    @ViewBuilder
    var body: some View {
        let _ = chrome // redraw on theme change
        if let failure = session.failure {
            Text(failure).foregroundStyle(Color(nsColor: InstrumentStyle.attention))
        } else if session.pending != nil {
            Text("Terminal needs attention · ⌘⇧N").foregroundStyle(Color(nsColor: InstrumentStyle.attention))
        } else if session.finished {
            HStack(spacing: 12) {
                Text("Session ended")
                Button("New Shell", action: openShell)
            }.foregroundStyle(Color(nsColor: InstrumentStyle.detail))
        } else {
#if KAJO_NATIVE
            if session.native?.attach != nil {
                Text(session.hasOutput ? "Hosted terminal · Closing this pane detaches" : "Connecting to hosted terminal…")
            }
#endif
        }
    }
}

struct KajoView: View {
    @ObservedObject var model: Workshop
    @ObservedObject var deck: TerminalDeck

    /// The first keys a new user needs, as they are bound now.
    private var introHints: [(key: String, label: String)] {
        [(model.registry.palette?.label, "commands")].compactMap { key, label in key.map { ($0, label) } }
            + [("new-shell", "new tab"), ("split-terminal", "split"),
               ("find-in-terminal", "find"), ("terminal-settings", "settings")]
            .compactMap { id, label in model.shortcutLabel("builtin." + id).map { ($0, label) } }
    }

    /// Every command from the registry, then one row per tab.
    var commands: [KajoCommand] {
        return model.registryCommands + deck.tabs.map { session in
            .init(title: "Switch to \(deck.customTabName(for: session) ?? session.displayTitle)", detail: session.startingDirectory,
                  identity: session.id.uuidString,
                  action: { deck.activate(deck.preferredPane(in: session)); deck.focus() })
        }
    }

    private var paletteCommands: [KajoCommand] {
        switch model.palette.mode {
        case .commands: commands
        case .plugins: model.pluginCommands
        case .repositories: model.palette.choices
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            titlebar
            HSplitView {
                if let active = deck.active {
                    // Closing and restoring a tab can coalesce into one SwiftUI update.
                    // Replace its split container, but keep it when only focus changes.
                    Group {
                        if deck.activeSplitIsStacked {
                            VSplitView { paneViews(active, stacked: true) }
                        } else {
                            HSplitView { paneViews(active, stacked: false) }
                        }
                    }
                    .id(deck.tabID(for: active))
                } else {
                    Button("New Shell", action: model.terminal)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
                if model.visible { WorkshopView(model: model).frame(idealWidth: 440) }
                if model.pluginVisible { PluginPane(model: model) }
                else if let target = model.returnTarget {
                    ReturnPane(target: target, close: model.backToTerminal,
                               showEvidence: { model.openReturnEvidence($0, target: target) },
                               liveShells: { model.returnShells(in: target.workspace) },
                               jumpToShell: { model.jumpFromReturn(to: $0, target: target) },
                               dismissed: { deck.dismissAttention($0, workspace: target.workspace) }).id(target.id)
                }
                else if model.resultVisible, let inspector = model.inspector { resultPane(inspector) }
            }
            if let active = deck.active {
                TerminalNotice(session: active, openShell: model.terminal)
                    .font(.system(size: 11)).padding(.horizontal, 12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color(nsColor: InstrumentStyle.field))
            }
            let message = deck.status.isEmpty ? model.status : deck.status
            // One line that is always there, so a message or the hints never resize the terminals.
            ZStack(alignment: .leading) {
                if !message.isEmpty {
                    HStack(spacing: 10) {
                        Text(message).lineLimit(1).truncationMode(.middle).help(message).textSelection(.enabled)
                        Spacer()
                        Button("Dismiss", systemImage: "xmark") {
                            deck.status = ""
                            model.status = ""
                        }.labelStyle(.iconOnly).buttonStyle(.plain)
                    }
                } else if model.introVisible {
                    IntroLine(hints: introHints, dismiss: model.dismissIntro)
                }
            }.font(.system(size: 11)).foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                .padding(.horizontal, 12).frame(maxWidth: .infinity, maxHeight: 24, alignment: .leading)
                .frame(height: 24)
                .background(Color(nsColor: InstrumentStyle.field))
                .overlay(alignment: .top) { Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1) }
        }.frame(minWidth: 650, minHeight: 320)
            .background(Color(nsColor: InstrumentStyle.field))
            .ignoresSafeArea(.container, edges: .top)
            .overlay(alignment: .top) {
                if model.paletteVisible {
                    ZStack(alignment: .top) {
                        Color.black.opacity(0.16).contentShape(Rectangle())
                            .onTapGesture { model.paletteVisible = false }
                            .accessibilityHidden(true)
                        CommandPalette(commands: paletteCommands, choose: { command in
                            model.palette.pending = command.action
                            model.paletteVisible = false
                        }, setShortcut: { command in
                            model.palette.pending = { model.setShortcut(command) }
                            model.paletteVisible = false
                        }, describe: { command in
                            model.palette.pending = { model.describe(command) }
                            model.paletteVisible = false
                        }, setup: model.pluginSetupCommands, close: { model.paletteVisible = false },
                           state: model.palette)
                            .padding(.top, 52)
                    }
                } else if model.workspaceNavigatorVisible {
                    ZStack(alignment: .top) {
                        Color.black.opacity(0.16).contentShape(Rectangle())
                            .onTapGesture { model.workspaceNavigatorVisible = false }
                            .accessibilityHidden(true)
                        WorkspaceNavigator(liveRoots: deck.liveWorkspaceRoots,
                                           open: { try await model.openWorkspace($0) },
                                           dismiss: { model.workspaceNavigatorVisible = false })
                            .padding(.top, 52)
                    }
                }
            }
            .onChange(of: model.workspaceNavigatorVisible) { _, visible in
                if !visible { deck.focus() }
            }
            .onChange(of: model.paletteVisible) { _, visible in
                // Let the overlay leave first so a chosen action can present its own UI.
                if !visible { DispatchQueue.main.async { model.paletteClosed() } }
            }
            .sheet(isPresented: $model.sessionsVisible, onDismiss: { deck.focus() }) {
                WorkSessionsView(model: model, deck: deck)
            }
            .sheet(item: $model.workspaceSaveRequest, onDismiss: { deck.focus() }) { request in
                SaveWorkspaceSheet(request: request) { model.workspaceStatus("Saved workspace “\($0)”.") }
            }
            .sheet(isPresented: $model.terminalSettingsVisible, onDismiss: { deck.focus() }) {
                TerminalSettings(apply: deck.applyPreferences)
            }
            .sheet(item: $model.pluginSetup, onDismiss: {
                if model.pluginSetupChanged {
                    model.pluginSetupChanged = false
                    model.showCommands(pluginsOnly: true)
                } else { deck.focus() }
            }) { mode in
                PluginSetupView(model: model, mode: mode)
            }
            // Last, so overlays and sheets inherit it too.
            .environment(\.kajoChrome, deck.palette.chrome)
    }

    private func paneViews(_ active: TerminalSession, stacked: Bool) -> some View {
        ForEach(deck.visiblePanes) { pane in
            TerminalSurface(session: pane).id(pane.id)
                .padding(.horizontal, 8).padding(.vertical, 4)
                .frame(minWidth: !stacked && deck.visiblePanes.count > 1 ? 160 : 300,
                       minHeight: stacked ? 110 : 220)
                .background(Color(nsColor: deck.preferences.background))
                .overlay(alignment: .top) {
                    if deck.visiblePanes.count > 1 && active === pane {
                        Rectangle().fill(Color(nsColor: InstrumentStyle.focus))
                            .frame(height: 2).allowsHitTesting(false).accessibilityHidden(true)
                    }
                }
                .overlay(alignment: .topTrailing) {
                    if deck.findVisible && active === pane { TerminalFind(deck: deck) }
                }
        }
    }

    private var titlebar: some View {
        HStack(spacing: 0) {
            TitlebarDragRegion().frame(width: 78)
            if deck.tabs.count > 1 {
                tabStrip
            } else {
                ZStack(alignment: .leading) {
                    TitlebarDragRegion()
                    if let active = deck.active {
                        SingleTerminalTitle(session: active, customName: deck.customTabName(for: active))
                            .lineLimit(1).truncationMode(.middle).font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                            .padding(.trailing, 10)
                            .contextMenu { Button("Rename Tab…") { model.renameTab(active) } }
                    }
                }
            }
            HStack(spacing: 16) {
                if deck.visiblePanes.count > 1, let active = deck.active {
                    ChromeAction(title: "Close Pane",
                                 help: model.shortcutLabel("builtin.close-pane").map { "Close the active pane (\($0))" }
                                     ?? "Close the active pane") { model.closeTerminal(active) }
                }
                ChromeAction(title: "Plugins", active: model.pluginVisible && !model.anyPinnedVisible,
                             help: "Browse and run plugin commands") { model.showCommands(pluginsOnly: true) }
                ChromeAction(title: "Return", active: model.returnTarget != nil,
                             help: "What changed in this workspace since you last looked", action: model.toggleReturn)
                // Two plugins may name a command alike: key each button by its place.
                ForEach(Array(model.pinnedCommands.enumerated()), id: \.offset) { _, pinned in
                    let (provider, command) = pinned
                    ChromeAction(title: command.label, active: model.pinnedVisible(provider, command),
                                 help: "\(provider.label): \(command.label)") { model.togglePinned(provider, command) }
                }
                Button { model.showCommands() } label: {
                    HStack(spacing: 6) {
                        Text("Commands")
                        if let key = model.registry.palette?.label {
                            Text(key).font(.system(size: 11, design: .monospaced))
                                .padding(.horizontal, 4).padding(.vertical, 1)
                                .overlay(Rectangle().stroke(Color(nsColor: InstrumentStyle.rule), lineWidth: 1))
                        }
                    }.font(.system(size: 12)).foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                        .frame(height: 36).contentShape(Rectangle())
                }.buttonStyle(.plain)
                    .help(model.registry.palette.map { "Open the command palette (\($0.label))" } ?? "Open the command palette")
            }.padding(.leading, 12)
        }.frame(height: 36)
            .padding(.trailing, 14)
            .background(Color(nsColor: InstrumentStyle.field))
            .overlay(alignment: .bottom) {
                Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1).allowsHitTesting(false)
            }
    }

    private var tabStrip: some View {
        ScrollViewReader { scroll in
            ScrollView(.horizontal) {
                HStack(spacing: 0) {
                    ForEach(deck.tabs) { session in
                        TerminalTab(session: session, customName: deck.customTabName(for: session),
                                    selected: deck.active.map { deck.tabID(for: $0) } == session.id,
                                    attention: deck.attention(tabOf: session),
                                    activate: { deck.activate(deck.preferredPane(in: session)); deck.focus() },
                                    close: { model.closeTerminal(deck.preferredPane(in: session)) },
                                    rename: { model.renameTab(session) })
                            .id(session.id)
                    }
                    Button(action: model.terminal) {
                        Image(systemName: "plus").font(.system(size: 11, weight: .medium))
                            .frame(width: 30, height: 36).contentShape(Rectangle())
                    }.buttonStyle(.plain).accessibilityLabel("New Shell")
                        .help(model.shortcutLabel("builtin.new-shell").map { "New Shell (\($0))" } ?? "New Shell")
                }
            }.scrollIndicators(.hidden)
                .onChange(of: deck.active.map { deck.tabID(for: $0) }, initial: true) { _, id in
                    if let id { scroll.scrollTo(id) }
                }
        }.font(.system(size: 12))
            .foregroundStyle(Color(nsColor: InstrumentStyle.detail))
            // Empty title bar space still moves the window.
            .background(TitlebarDragRegion())
    }

    private func resultPane(_ inspector: ViewData) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 12) {
                Text(inspector.title).font(.system(size: 13, weight: .semibold)).lineLimit(2)
                    .textSelection(.enabled).accessibilityAddTraits(.isHeader)
                Spacer(minLength: 0)
                if let url = model.previewURL {
                    Button("Open in TextEdit") {
                        guard let editor = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.TextEdit") else {
                            model.status = "TextEdit is unavailable."
                            return
                        }
                        NSWorkspace.shared.open([url], withApplicationAt: editor,
                                                configuration: NSWorkspace.OpenConfiguration())
                    }.font(.system(size: 12))
                }
                Button("Back to Terminal", systemImage: "xmark", action: model.backToTerminal)
                    .labelStyle(.iconOnly).help("Back to Terminal (Esc)")
            }.buttonStyle(.borderless).padding(.horizontal, 16).frame(height: 44)
            Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1)
            if let tree = inspector.tree {
                ScrollView { OutlineGroup([tree], id: \.id, children: \.branches) { node in
                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        Text(node.key).foregroundStyle(Color(nsColor: InstrumentStyle.paper))
                        Text(node.value).foregroundStyle(Color(nsColor: InstrumentStyle.detail))
                    }.font(.system(size: 12, design: .monospaced)).textSelection(.enabled)
                }.padding(.horizontal, 12).padding(.vertical, 8) }
#if KAJO_NATIVE
                .onChange(of: tree.id, initial: true) { _, id in
                    if Probe.current == .native { KajoApp.observeInspector(id) }
                }
#endif
            } else {
                ScrollView([.vertical, .horizontal]) {
                    Text(inspector.text).font(.system(size: 12, design: .monospaced)).textSelection(.enabled)
                        .padding(16).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }.frame(minWidth: 300, idealWidth: 420, maxHeight: .infinity, alignment: .topLeading)
            .background(Color(nsColor: InstrumentStyle.rail))
            .onExitCommand(perform: model.backToTerminal)
    }

}
