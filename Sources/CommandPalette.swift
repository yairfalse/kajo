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

final class PaletteState: ObservableObject {
    @Published var query = ""
    @Published var selected: String?
    var pluginsOnly = false
    var pending: (() -> Void)?
}

struct CommandPalette: View {
    let commands: [KajoCommand]
    let choose: (KajoCommand) -> Void
    let setShortcut: (KajoCommand) -> Void
    let setup: [KajoCommand]
    @ObservedObject var state: PaletteState
    @FocusState private var focused: Bool
    @Environment(\.dismiss) private var dismiss

    private var matches: [KajoCommand] {
        KajoCommand.matching(state.query, in: commands)
    }

    private func selected(in commands: [KajoCommand]) -> String? {
        state.selected.flatMap { id in commands.first { $0.id == id }?.id } ?? commands.first?.id
    }

    var body: some View {
        let visibleCommands = matches
        let selection = selected(in: visibleCommands)
        VStack(alignment: .leading, spacing: 8) {
            if state.pluginsOnly {
                HStack {
                    ForEach(setup) { item in
                        Button(item.title) { choose(item) }
                    }
                }
            }
            TextField(state.pluginsOnly ? "Search plugin commands" : "Run a command or switch session", text: $state.query)
                .textFieldStyle(.roundedBorder).font(.title3).focused($focused)
                .onChange(of: state.query) { state.selected = nil }
                .onSubmit { if let command = visibleCommands.first(where: { $0.id == selection }) { choose(command) } }
                .onKeyPress(.downArrow, phases: [.down, .repeat]) { _ in move(1); return .handled }
                .onKeyPress(.upArrow, phases: [.down, .repeat]) { _ in move(-1); return .handled }
            ScrollViewReader { scroll in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 2) {
                        ForEach(visibleCommands) { command in
                            HStack {
                                Button { choose(command) } label: {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(command.title)
                                        Text(command.detail).font(.caption).foregroundStyle(.secondary)
                                    }.frame(maxWidth: .infinity, alignment: .leading)
                                }.buttonStyle(.plain)
                                if let shortcut = command.shortcut { Text(shortcut).font(.caption.monospaced()) }
                                if command.isBindable {
                                    Button("Set Shortcut") { setShortcut(command) }.controlSize(.small)
                                        .accessibilityLabel("Set shortcut for \(command.title)")
                                }
                            }.padding(7).background(command.id == selection ? Color.accentColor.opacity(0.15) : .clear,
                                                     in: RoundedRectangle(cornerRadius: 6))
                                .accessibilityAddTraits(command.id == selection ? .isSelected : [])
                        }
                    }
                }.onChange(of: selection) { _, id in if let id { scroll.scrollTo(id) } }
                    .onChange(of: state.query) { if let id = visibleCommands.first?.id { scroll.scrollTo(id, anchor: .top) } }
            }
            if visibleCommands.isEmpty {
                Text(state.pluginsOnly && commands.isEmpty
                     ? "No plugin commands available. Add a command or import a manifest above."
                     : "No matching commands.")
                    .foregroundStyle(.secondary)
            }
            Text("↑ ↓  Select     ↵  Run     Esc  Close").font(.caption).foregroundStyle(.secondary)
        }
        .padding(12).frame(width: 530, height: 390)
        .onExitCommand { dismiss() }
        .onAppear { focused = true }
    }

    private func move(_ direction: Int) {
        let matches = self.matches
        guard !matches.isEmpty else { return }
        let selection = selected(in: matches)
        let index = matches.firstIndex { $0.id == selection } ?? 0
        state.selected = matches[(index + direction + matches.count) % matches.count].id
    }
}
