import SwiftUI

struct KajoCommand: Identifiable {
    let title: String
    let detail: String
    var identity: String? = nil
    var shortcut: String? = nil
    let action: () -> Void
    var id: String { identity ?? title + detail }
    var isBindable: Bool { identity?.contains(".") == true }
}

final class PaletteState: ObservableObject {
    @Published var query = ""
    @Published var selected = 0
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
        let terms = state.query.split(whereSeparator: \.isWhitespace)
        return commands.filter { command in
            terms.allSatisfy { (command.title + " " + command.detail).localizedCaseInsensitiveContains($0) }
        }
    }

    var body: some View {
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
                .onChange(of: state.query) { state.selected = 0 }
                .onSubmit { if matches.indices.contains(state.selected) { choose(matches[state.selected]) } }
                .onKeyPress(.downArrow) { move(1); return .handled }
                .onKeyPress(.upArrow) { move(-1); return .handled }
            ScrollViewReader { scroll in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 2) {
                        ForEach(Array(matches.enumerated()), id: \.element.id) { index, command in
                            HStack {
                                Button { choose(command) } label: {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(command.title)
                                        Text(command.detail).font(.caption).foregroundStyle(.secondary)
                                    }.frame(maxWidth: .infinity, alignment: .leading)
                                }.buttonStyle(.plain)
                                if let shortcut = command.shortcut { Text(shortcut).font(.caption.monospaced()) }
                                if command.isBindable { Button("Set Shortcut") { setShortcut(command) }.controlSize(.small) }
                            }.padding(7).background(index == state.selected ? Color.accentColor.opacity(0.15) : .clear,
                                                     in: RoundedRectangle(cornerRadius: 6)).id(index)
                        }
                    }
                }.onChange(of: state.selected) { scroll.scrollTo(state.selected) }
            }
            if matches.isEmpty {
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
        guard !matches.isEmpty else { return }
        state.selected = (state.selected + direction + matches.count) % matches.count
    }
}
