import SwiftUI

struct TerminalFind: View {
    @Environment(\.kajoChrome) private var chrome
    @ObservedObject var deck: TerminalDeck
    @FocusState private var entryFocused: Bool

    var body: some View {
        let _ = chrome // redraw on theme change
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").accessibilityHidden(true)
            TextField("Find in Terminal", text: $deck.findQuery)
                .textFieldStyle(.plain)
                .focused($entryFocused)
                .frame(minWidth: 100, idealWidth: 162)
                .onKeyPress(.return, phases: .down) { key in
                    deck.find(forward: !key.modifiers.contains(.shift))
                    return .handled
                }
            if !deck.findStatus.isEmpty {
                Text(deck.findStatus).font(.caption).lineLimit(2)
            }
            action("Previous Match", icon: "chevron.up") { deck.find(forward: false) }
                .disabled(deck.findQuery.isEmpty)
            action("Next Match", icon: "chevron.down") { deck.find(forward: true) }
                .disabled(deck.findQuery.isEmpty)
            action("Close Find", icon: "xmark") { deck.dismissFind() }
        }
        .padding(7)
        .background(Color(nsColor: InstrumentStyle.rail), in: RoundedRectangle(cornerRadius: 8))
        .foregroundStyle(Color(nsColor: InstrumentStyle.paper))
        .frame(maxWidth: 375)
        .padding(.top, 9).padding(.trailing, 14)
        .onAppear { entryFocused = true }
        .onChange(of: deck.findFocus) { entryFocused = true }
        .onChange(of: entryFocused) { deck.findHasKeyboard = entryFocused }
        .onDisappear { deck.findHasKeyboard = false }
        .onExitCommand { deck.dismissFind() }
    }

    private func action(_ name: String, icon: String, perform: @escaping () -> Void) -> some View {
        Button(name, systemImage: icon, action: perform)
            .labelStyle(.iconOnly).buttonStyle(.borderless).help(name)
    }
}
