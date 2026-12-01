import SwiftUI

struct KajoCommand: Identifiable {
    let title: String
    let detail: String
    var identity: String? = nil
    var shortcut: String? = nil
    let action: () -> Void
    var id: String { identity ?? title + detail }
    var isBindable: Bool { identity?.contains(".") == true }

    static func matching(_ query: String, in commands: [Self]) -> [Self] {
        let terms = query.split(whereSeparator: \.isWhitespace)
        guard !terms.isEmpty else { return commands }
        let phrase = terms.joined(separator: " ")
        var ranked = Array(repeating: [Self](), count: 5)
        for command in commands {
            if command.title.compare(phrase, options: [.caseInsensitive, .diacriticInsensitive]) == .orderedSame {
                ranked[0].append(command)
            } else if command.title.range(of: phrase, options: [.anchored, .caseInsensitive, .diacriticInsensitive]) != nil {
                ranked[1].append(command)
            } else if terms.allSatisfy({ command.title.localizedStandardContains($0) }) {
                ranked[2].append(command)
            } else if terms.allSatisfy({ (command.title + " " + command.detail).localizedStandardContains($0) }) {
                ranked[3].append(command)
            } else if terms.count == 1, phrase.count >= 3, isAbbreviation(phrase, of: command.title) {
                ranked[4].append(command)
            }
        }
        return ranked.flatMap { $0 }
    }

    private static func isAbbreviation(_ query: String, of title: String) -> Bool {
        func folded(_ text: String) -> String {
            text.folding(options: [.caseInsensitive, .diacriticInsensitive], locale: .current)
        }
        var letters = folded(title).makeIterator()
        return folded(query).allSatisfy { wanted in
            while let letter = letters.next() {
                if letter == wanted { return true }
            }
            return false
        }
    }
}

enum PaletteMode {
    case commands, plugins, repositories

    var prompt: String {
        switch self {
        case .commands: "Run a command or switch to a tab"
        case .plugins: "Search plugin commands"
        case .repositories: "Git Graph · choose a repository"
        }
    }
}

final class PaletteState: ObservableObject {
    @Published var query = ""
    @Published var selected: String?
    var mode = PaletteMode.commands
    /// Commands supplied by the caller for `.repositories`.
    var choices: [KajoCommand] = []
    var pluginsOnly: Bool { mode == .plugins }
    var pending: (() -> Void)?
}

/// The command palette floats over the terminal and appears in the next frame:
/// no sheet animation, no window-modal state. Esc or a click outside closes it.
struct CommandPalette: View {
    @Environment(\.kajoChrome) private var chrome
    let commands: [KajoCommand]
    let choose: (KajoCommand) -> Void
    let setShortcut: (KajoCommand) -> Void
    let setup: [KajoCommand]
    let close: () -> Void
    @ObservedObject var state: PaletteState
    @FocusState private var focused: Bool

    private var matches: [KajoCommand] {
        KajoCommand.matching(state.query, in: commands)
    }

    private func selected(in commands: [KajoCommand]) -> String? {
        state.selected.flatMap { id in commands.first { $0.id == id }?.id } ?? commands.first?.id
    }

    private var ink: Color { Color(nsColor: InstrumentStyle.paper) }
    private var detail: Color { Color(nsColor: InstrumentStyle.detail) }

    var body: some View {
        let _ = chrome // redraw on theme change
        let visibleCommands = matches
        let selection = selected(in: visibleCommands)
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                // The cursor block marks where typing goes (DESIGN.md).
                Rectangle().fill(Color(nsColor: InstrumentStyle.focus)).frame(width: 8, height: 18)
                    .accessibilityHidden(true)
                TextField(state.mode.prompt, text: $state.query)
                    .textFieldStyle(.plain).font(.system(size: 15)).foregroundStyle(ink)
                    .focused($focused)
                    .onChange(of: state.query) { state.selected = nil }
                    .onSubmit { if let command = visibleCommands.first(where: { $0.id == selection }) { choose(command) } }
                    .onKeyPress(.downArrow, phases: [.down, .repeat]) { _ in move(1); return .handled }
                    .onKeyPress(.upArrow, phases: [.down, .repeat]) { _ in move(-1); return .handled }
                    .onKeyPress(.escape) { close(); return .handled }
                    .accessibilityLabel(state.mode.prompt)
            }.padding(.horizontal, 14).frame(height: 46)
            if state.pluginsOnly {
                HStack(spacing: 14) {
                    ForEach(setup) { item in
                        Button(item.title) { choose(item) }.buttonStyle(.plain).foregroundStyle(detail)
                    }
                }.font(.system(size: 12)).padding(.horizontal, 14).padding(.bottom, 8)
            }
            Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1)
            ScrollViewReader { scroll in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(visibleCommands) { command in
                            row(command, selected: command.id == selection)
                        }
                    }.padding(.vertical, 4)
                }.onChange(of: selection) { _, id in if let id { scroll.scrollTo(id) } }
                    .onChange(of: state.query) { if let id = visibleCommands.first?.id { scroll.scrollTo(id, anchor: .top) } }
            }.frame(maxHeight: 340)
            if visibleCommands.isEmpty {
                Text(state.pluginsOnly && commands.isEmpty
                     ? "No plugin commands yet. Add a command or import a manifest above."
                     : "Nothing matches “\(state.query)”.")
                    .font(.system(size: 12)).foregroundStyle(detail).padding(14)
            }
            Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1)
            Text("↑↓  select     ↵  run     esc  close")
                .font(.system(size: 11, design: .monospaced)).foregroundStyle(detail)
                .padding(.horizontal, 14).frame(height: 28)
        }
        .frame(width: 560)
        .background(Color(nsColor: InstrumentStyle.rail))
        .overlay(Rectangle().stroke(Color(nsColor: InstrumentStyle.rule), lineWidth: 1))
        .shadow(color: .black.opacity(0.28), radius: 18, y: 8)
        .onAppear { focused = true }
    }

    private func row(_ command: KajoCommand, selected: Bool) -> some View {
        HStack(alignment: .center, spacing: 10) {
            Rectangle().fill(selected ? Color(nsColor: InstrumentStyle.focus) : .clear).frame(width: 2)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(command.title).font(.system(size: 13, weight: selected ? .medium : .regular)).foregroundStyle(ink)
                Text(command.detail).font(.system(size: 11)).foregroundStyle(detail).lineLimit(1)
                    .truncationMode(.middle)
            }.frame(maxWidth: .infinity, alignment: .leading)
            if selected && command.isBindable {
                Button(command.shortcut == nil ? "Set Shortcut" : "Change") { setShortcut(command) }
                    .buttonStyle(.plain).font(.system(size: 11)).foregroundStyle(detail)
                    .accessibilityLabel("Set shortcut for \(command.title)")
            }
            if let shortcut = command.shortcut {
                Text(shortcut).font(.system(size: 11, design: .monospaced)).foregroundStyle(detail)
                    .padding(.horizontal, 5).padding(.vertical, 1)
                    .overlay(Rectangle().stroke(Color(nsColor: InstrumentStyle.rule), lineWidth: 1))
            }
        }
        .padding(.trailing, 14).padding(.vertical, 6).frame(minHeight: 40)
        .background(selected ? Color(nsColor: InstrumentStyle.field).opacity(0.55) : .clear)
        .contentShape(Rectangle())
        .onTapGesture { choose(command) }
        .id(command.id)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(selected ? [.isSelected, .isButton] : .isButton)
    }

    private func move(_ direction: Int) {
        let matches = self.matches
        guard !matches.isEmpty else { return }
        let selection = selected(in: matches)
        let index = matches.firstIndex { $0.id == selection } ?? 0
        state.selected = matches[(index + direction + matches.count) % matches.count].id
    }
}
