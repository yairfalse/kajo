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
    @Environment(\.dismiss) private var dismiss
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

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Workspaces").font(.headline)
            TextField("Search by name or directory", text: $state.query)
                .textFieldStyle(.roundedBorder).focused($searchFocused)
                .onChange(of: state.query) { state.selection = matches.first?.root }
                .onKeyPress(.downArrow, phases: [.down, .repeat]) { _ in move(1); return .handled }
                .onKeyPress(.upArrow, phases: [.down, .repeat]) { _ in move(-1); return .handled }
                .onSubmit(openSelected)
            ScrollViewReader { scroll in
                List(selection: $state.selection) {
                    ForEach(matches) { entry in
                        VStack(alignment: .leading, spacing: 3) {
                            HStack {
                                Text(entry.name ?? URL(fileURLWithPath: entry.root).lastPathComponent)
                                if liveRoots.contains(entry.root) {
                                    Text("Open terminal").font(.caption).foregroundStyle(.secondary)
                                }
                                if state.attentionRoots.contains(entry.root) {
                                    Text("Needs attention").font(.caption.weight(.semibold))
                                }
                            }
                            Text(entry.root).font(.caption.monospaced()).foregroundStyle(.secondary)
                                .lineLimit(1).truncationMode(.middle).help(entry.root)
                        }
                        .tag(entry.root)
                    }
                }
                .listStyle(.bordered)
                .onChange(of: state.selection) {
                    if let selection = state.selection { scroll.scrollTo(selection) }
                }
            }
            .overlay {
                if state.busy && !state.loaded { ProgressView("Loading workspaces…") }
                else if state.loaded && matches.isEmpty {
                    Text(entries.isEmpty ? "Open a local folder or save a workspace to see it here."
                         : "No matching workspaces.").foregroundStyle(.secondary).padding()
                }
            }
            if let error = state.error { Text(error).font(.callout).foregroundStyle(.secondary).textSelection(.enabled) }
            if state.attentionUnavailable {
                Text("Attention status is unavailable.").font(.caption).foregroundStyle(.secondary)
            }
            HStack {
                Button("Forget", action: forgetSelected)
                    .help("Remove this entry and its saved layout. Open terminals and Return history stay.")
                    .disabled(state.busy || !canForget)
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction).disabled(state.busy && state.loaded)
                Button("Open", action: openSelected).keyboardShortcut(.defaultAction)
                    .disabled(state.busy || selected == nil)
            }
        }
        .padding(16).frame(width: 540, height: 390)
        .interactiveDismissDisabled(state.busy && state.loaded)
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
