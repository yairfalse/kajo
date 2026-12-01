import SwiftUI

// Keep the shared store off the UI thread, and order local reads and writes.
enum WorkspaceNavigationIO {
    private static let queue = DispatchQueue(label: "app.kajo.workspace-navigation", qos: .userInitiated)

    static func run<Value: Sendable>(_ operation: @escaping @Sendable () throws -> Value) async throws -> Value {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { continuation.resume(with: Result(catching: operation)) }
        }
    }
}

struct WorkspaceNavigator: View {
    @Environment(\.kajoChrome) private var chrome
    private final class NavigatorState: ObservableObject {
        @Published var entries: [NavigationEntry] = []
        @Published var query = ""
        @Published var selection: String?
        @Published var busy = true
        @Published var loaded = false
        @Published var error: String?
        @Published var attentionRoots: Set<String> = []
        @Published var attentionUnavailable = false
    }

    let liveRoots: [String]
    let open: (NavigationEntry) async throws -> Void
    /// The picker floats over the terminal like the palette; closing returns focus to the shell.
    let dismiss: () -> Void
    @FocusState private var searchFocused: Bool
    @StateObject private var state = NavigatorState()

    private var entries: [NavigationEntry] {
        var known = Set(state.entries.map(\.root))
        return state.entries + liveRoots.filter { known.insert($0).inserted }.map {
            NavigationEntry(root: $0, name: nil, tabs: [])
        }
    }

    private var matches: [NavigationEntry] {
        let words = state.query.split(whereSeparator: \.isWhitespace)
        return entries.filter { entry in
            words.allSatisfy { ((entry.name ?? "") + " " + entry.root).localizedStandardContains($0) }
        }
    }

    private var selected: NavigationEntry? { matches.first { $0.root == state.selection } }
    private var canForget: Bool { state.entries.contains { $0.root == state.selection } }

    private var ink: Color { Color(nsColor: InstrumentStyle.paper) }
    private var detail: Color { Color(nsColor: InstrumentStyle.detail) }
    private var rule: some View { Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1) }

    var body: some View {
        let _ = chrome // redraw on theme change
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 10) {
                Rectangle().fill(Color(nsColor: InstrumentStyle.focus)).frame(width: 8, height: 18)
                    .accessibilityHidden(true)
                TextField("Workspaces · search by name or folder", text: $state.query)
                    .textFieldStyle(.plain).font(.system(size: 15)).foregroundStyle(ink).focused($searchFocused)
                    .onChange(of: state.query) { state.selection = matches.first?.root }
                    .onKeyPress(.downArrow, phases: [.down, .repeat]) { _ in move(1); return .handled }
                    .onKeyPress(.upArrow, phases: [.down, .repeat]) { _ in move(-1); return .handled }
                    .onKeyPress(.escape) { close(); return .handled }
                    .onSubmit(openSelected)
                    .accessibilityLabel("Search workspaces")
            }.padding(.horizontal, 14).frame(height: 46)
            rule
            ScrollViewReader { scroll in
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 0) {
                        ForEach(matches) { entry in row(entry) }
                    }.padding(.vertical, 4)
                }.frame(height: 300)
                    .onChange(of: state.selection) {
                        if let selection = state.selection { scroll.scrollTo(selection) }
                    }
                    .overlay {
                        if state.busy && !state.loaded { ProgressView().controlSize(.small) }
                        else if state.loaded && matches.isEmpty {
                            Text(entries.isEmpty ? "Open a local folder or save a workspace to see it here."
                                 : "No matching workspaces.").font(.system(size: 12)).foregroundStyle(detail).padding()
                        }
                    }
            }
            if let error = state.error {
                Text(error).font(.system(size: 12)).foregroundStyle(Color(nsColor: InstrumentStyle.attention))
                    .textSelection(.enabled).padding(.horizontal, 14).padding(.bottom, 6)
            }
            if state.attentionUnavailable {
                Text("Attention status is unavailable.").font(.system(size: 11)).foregroundStyle(detail)
                    .padding(.horizontal, 14).padding(.bottom, 6)
            }
            rule
            HStack(spacing: 16) {
                Text("↑↓  select     ↵  open     esc  close").font(.system(size: 11, design: .monospaced))
                Spacer()
                Button("Forget", action: forgetSelected)
                    .help("Remove this entry and its saved layout. Open terminals and Return history stay.")
                    .disabled(state.busy || !canForget)
            }.buttonStyle(.plain).font(.system(size: 11)).foregroundStyle(detail)
                .padding(.horizontal, 14).frame(height: 28)
        }
        .frame(width: 560)
        .background(Color(nsColor: InstrumentStyle.rail))
        .overlay(Rectangle().stroke(Color(nsColor: InstrumentStyle.rule), lineWidth: 1))
        .shadow(color: .black.opacity(0.28), radius: 18, y: 8)
        .task {
            searchFocused = true
            defer { state.busy = false }
            do {
                let (entries, attention) = try await WorkspaceNavigationIO.run {
                    (try WorkspaceNavigation.load(), try? WorkspaceNavigation.attentionRoots())
                }
                state.entries = entries
                state.attentionRoots = Set(attention ?? [])
                state.attentionUnavailable = attention == nil
                state.selection = matches.first?.root
                state.loaded = true
            } catch { state.error = "Could not load workspaces: \(error.localizedDescription)" }
        }
    }

    private func row(_ entry: NavigationEntry) -> some View {
        let isSelected = entry.root == state.selection
        let live = liveRoots.contains(entry.root)
        let attention = state.attentionRoots.contains(entry.root)
        return HStack(spacing: 10) {
            Rectangle().fill(isSelected ? Color(nsColor: InstrumentStyle.focus) : .clear).frame(width: 2)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 8) {
                    Text(entry.name ?? URL(fileURLWithPath: entry.root).lastPathComponent)
                        .font(.system(size: 13, weight: isSelected ? .medium : .regular)).foregroundStyle(ink)
                    if attention {
                        HStack(spacing: 5) {
                            Rectangle().fill(Color(nsColor: InstrumentStyle.attention)).frame(width: 6, height: 6)
                            Text("Needs attention")
                        }.font(.system(size: 11, weight: .medium))
                            .foregroundStyle(Color(nsColor: InstrumentStyle.attention))
                    }
                    if live { Text("Open terminal").font(.system(size: 11)).foregroundStyle(detail) }
                }
                Text(entry.root).font(.system(size: 11, design: .monospaced)).foregroundStyle(detail)
                    .lineLimit(1).truncationMode(.middle).help(entry.root)
            }
            Spacer(minLength: 0)
        }
        .padding(.trailing, 14).padding(.vertical, 6).frame(minHeight: 40)
        .background(isSelected ? Color(nsColor: InstrumentStyle.field).opacity(0.55) : .clear)
        .contentShape(Rectangle())
        .onTapGesture { state.selection = entry.root; openSelected() }
        .id(entry.root)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(isSelected ? [.isSelected, .isButton] : .isButton)
    }

    private func close() {
        guard !(state.busy && state.loaded) else { return }
        dismiss()
    }

    private func move(_ offset: Int) {
        let rows = matches
        guard !rows.isEmpty else { return }
        let index = rows.firstIndex { $0.root == state.selection } ?? 0
        state.selection = rows[min(max(index + offset, 0), rows.count - 1)].root
    }

    private func openSelected() {
        guard !state.busy, let entry = selected else { return }
        state.busy = true
        state.error = nil
        Task {
            defer { state.busy = false }
            do {
                try await open(entry)
                dismiss()
            } catch { state.error = "Could not open workspace: \(error.localizedDescription)" }
        }
    }

    private func forgetSelected() {
        guard !state.busy, canForget, let root = selected?.root else { return }
        state.busy = true
        state.error = nil
        Task {
            defer { state.busy = false }
            do {
                try await WorkspaceNavigationIO.run { try WorkspaceNavigation.forget(root: root) }
                state.entries.removeAll { $0.root == root }
                state.selection = matches.first?.root
            } catch { state.error = "Could not forget workspace: \(error.localizedDescription)" }
        }
    }
}

struct WorkspaceSaveRequest: Identifiable {
    let root: String
    let tabs: [NavigationTab]
    var id: String { root }
}

struct SaveWorkspaceSheet: View {
    private final class SaveState: ObservableObject {
        @Published var name = ""
        @Published var busy = true
        @Published var saving = false
        @Published var error: String?
    }

    let request: WorkspaceSaveRequest
    let saved: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @FocusState private var nameFocused: Bool
    @StateObject private var state = SaveState()

    private var root: String { request.root }
    private var trimmedName: String { state.name.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Save Workspace").font(.headline)
            Text(root).font(.caption.monospaced()).textSelection(.enabled)
            Text("Save these tabs, splits, and local directories. Running processes and terminal output are not saved.")
                .foregroundStyle(.secondary)
            TextField("Workspace Name", text: $state.name)
                .textFieldStyle(.roundedBorder).focused($nameFocused).disabled(state.busy)
                .onSubmit(save)
            if let error = state.error { Text(error).font(.callout).foregroundStyle(.secondary).textSelection(.enabled) }
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction).disabled(state.saving)
                Button("Save", action: save).keyboardShortcut(.defaultAction)
                    .disabled(state.busy || trimmedName.isEmpty)
            }
        }
        .padding(16).frame(width: 440)
        .interactiveDismissDisabled(state.saving)
        .task {
            let root = self.root
            do {
                let entries = try await WorkspaceNavigationIO.run { try WorkspaceNavigation.load() }
                state.name = entries.first { $0.root == root }?.name ?? URL(fileURLWithPath: root).lastPathComponent
            } catch { state.error = "Could not load the workspace name: \(error.localizedDescription)" }
            state.busy = false
            nameFocused = true
        }
    }

    private func save() {
        let name = trimmedName
        guard !state.busy, !name.isEmpty else { return }
        let root = self.root
        let tabs = request.tabs
        state.busy = true
        state.saving = true
        state.error = nil
        Task {
            defer { state.busy = false; state.saving = false }
            do {
                try await WorkspaceNavigationIO.run { try WorkspaceNavigation.save(root: root, name: name, tabs: tabs) }
                saved(name)
                dismiss()
            } catch { state.error = "Could not save workspace: \(error.localizedDescription)" }
        }
    }
}
