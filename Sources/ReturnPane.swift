import SwiftUI

struct ReturnTarget: Equatable {
    /// Tells one opening of Return from the next.
    let id: UInt64
    let workspace: String
    /// The pane it was opened from.
    let pane: UInt64?
}

struct ReturnPane: View {
    @Environment(\.kajoChrome) private var chrome
    struct LiveShell: Identifiable {
        let id: UUID
        let sourceID: String
        let title: String
    }

    let target: ReturnTarget
    let close: () -> Void
    let showEvidence: (ViewData) -> Void
    let liveShells: () -> [LiveShell]
    let jumpToShell: (UUID) -> Void
    let dismissed: (ContextSource) -> Void

    @StateObject private var state = PaneState()

    private final class PaneState: ObservableObject {
        @Published var snapshot: ContextSnapshot?
        @Published var working = false
        @Published var error: String?
        @Published var draft: Draft?
        @Published var confirmClear = false
        @Published var shells: [LiveShell] = []
    }

    private struct Draft: Identifiable {
        let id = UUID()
        var record: UInt64?
        var kind: ContextKind = .note
        var text = ""
    }

    private final class NoteFields: ObservableObject {
        @Published var kind: ContextKind = .note
        @Published var text = ""
    }

    var body: some View {
        let _ = chrome // redraw on theme change
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text("Return").font(.headline).accessibilityAddTraits(.isHeader)
                    Spacer()
                    if state.working { ProgressView().controlSize(.small) }
                    Button("Refresh", systemImage: "arrow.clockwise") { load() }.disabled(state.working)
                        .labelStyle(.iconOnly).help("Refresh Return")
                    Button("Close Return", systemImage: "xmark", action: close)
                        .labelStyle(.iconOnly).help("Close Return")
                }.buttonStyle(.borderless)
                Text(target.workspace).font(.caption.monospaced()).foregroundStyle(.secondary)
                    .lineLimit(2).truncationMode(.middle).help(target.workspace).textSelection(.enabled)
            }.padding(12)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if let error = state.error {
                        Text(error).foregroundStyle(.secondary).textSelection(.enabled)
                    }
                    if let snapshot = state.snapshot { content(snapshot) }
                    else if state.working { Text("Reading this workspace…").foregroundStyle(.secondary) }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(12)
            }
            Divider()
            HStack {
                Button("Add Note…") { state.error = nil; state.draft = Draft() }
                Spacer()
                Button("Mark Seen") {
                    if let snapshot = state.snapshot { change(snapshot.markReviewed) }
                }.help("Set a checkpoint at the entries and Git state shown here. Attention requests stay until you dismiss them.")
                Menu("More") {
                    Button("Clear Return History…", role: .destructive) { state.confirmClear = true }
                }.fixedSize()
            }.disabled(state.working || state.snapshot == nil).padding(12)
        }
        .frame(minWidth: 350, idealWidth: 415)
        .background(Color(nsColor: InstrumentStyle.rail))
        .onExitCommand(perform: close)
        .task { load() }
        .confirmationDialog("Clear Return History?", isPresented: $state.confirmClear, titleVisibility: .visible) {
            Button("Clear Return History", role: .destructive) { change(.clear) }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("This removes this workspace’s saved notes, attention requests, tool publications, observed exits and checkpoint. It does not change worktree files or terminal history.")
        }
        .sheet(item: $state.draft) { seed in
            NoteEditor(seed: seed, progress: state) { kind, text in
                change(.saveNote(id: seed.record, kind: kind, text: text)) { state.draft = nil }
            }
        }
    }

    private func content(_ snapshot: ContextSnapshot) -> some View {
        // The core decides the sections, so both desktops group alike.
        let records = Dictionary(snapshot.records.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let attention = snapshot.groups.first { $0.kind == "attention" }
        let others = snapshot.groups.filter { $0.kind != "attention" }
        return VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 4) {
                if let checkpoint = snapshot.checkpoint {
                    Text("Last seen \(Date(timeIntervalSince1970: TimeInterval(checkpoint.timestamp)).formatted(date: .abbreviated, time: .shortened))")
                } else {
                    Text("No checkpoint yet")
                }
                if let revision = snapshot.revision {
                    if let previous = snapshot.checkpoint?.revision, previous != revision {
                        Text("Git revision changed: \(previous.prefix(12)) → \(revision.prefix(12))")
                    } else {
                        Text("Git revision: \(revision.prefix(12))")
                    }
                } else {
                    Text(snapshot.revisionStatus)
                }
                if let changes = snapshot.changes {
                    Text("Working tree: \(changes.summary)")
                    if let before = snapshot.checkpoint?.changes, before != changes {
                        Text("At checkpoint: \(before.summary)")
                    } else if snapshot.checkpoint?.changes != nil {
                        Text("Counts unchanged; file contents may differ.")
                    } else {
                        Text("No working-tree counts at the checkpoint.")
                    }
                } else if snapshot.revision != nil || snapshot.checkpoint?.changes != nil {
                    Text("Working-tree counts unavailable.")
                }
                if snapshot.historyTrimmed {
                    Text("Older entries were removed to keep Return within its storage limit. This history is incomplete.")
                }
            }.font(.caption).foregroundStyle(.secondary)
            if snapshot.groups.isEmpty {
                Text("Nothing to return to yet")
                    .font(.headline)
                Text("Add a note here, or publish to Kajo from a shell in this workspace.")
                    .foregroundStyle(.secondary)
            }
            if let attention { group(attention, records) }
            VStack(alignment: .leading, spacing: 5) {
                Text("Live terminals at last refresh").font(.headline).accessibilityAddTraits(.isHeader)
                if state.shells.isEmpty {
                    Text("No live terminals in this workspace at last refresh.").foregroundStyle(.secondary)
                }
                ForEach(state.shells) { shell in
                    Button(shell.title) { jumpToShell(shell.id) }
                        .help("Focus this live terminal")
                }
            }
            ForEach(others, id: \.kind) { group($0, records) }
        }
    }

    private func group(_ group: ContextSnapshot.Group, _ records: [UInt64: ContextSnapshot.Record]) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(group.title).font(.headline).accessibilityAddTraits(.isHeader)
            ForEach(group.records.compactMap { records[$0] }) { item in
                row(item)
                Divider()
            }
        }
    }

    private func row(_ item: ContextSnapshot.Record) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(recordLabel(item))
                Spacer()
                Text(Date(timeIntervalSince1970: TimeInterval(item.timestamp)),
                     format: .dateTime.month().day().hour().minute())
            }.font(.caption).foregroundStyle(.secondary)
            Text(item.text).textSelection(.enabled)
            if let review = item.review {
                Text(review.worktree).font(.caption.monospaced()).foregroundStyle(.secondary)
                    .lineLimit(2).truncationMode(.middle).help(review.worktree).textSelection(.enabled)
                HStack {
                    Button("Open Live Diff") { openReview(item.id, .diff) }
                    if state.snapshot?.reviewDiagnostics?.contains(item.id) == true {
                        Button("Open Saved Diagnostic") { openReview(item.id, .diagnostic) }
                    }
                }.controlSize(.small).disabled(state.working)
                if review.diagnostic != nil && state.snapshot?.reviewDiagnostics?.contains(item.id) != true {
                    Text("Saved diagnostic no longer available.").font(.caption).foregroundStyle(.secondary)
                }
            }
            HStack {
                switch item.kind {
                case .attention:
                    if item.outstanding {
                        Button("Dismiss Request") {
                            change(.dismissAttention(id: item.id)) {
                                if let source = item.source { dismissed(source) }
                            }
                        }
                    }
                case .publication:
                    if item.hasEvidence { Button("Open Saved Result") { openEvidence(item.id) } }
                case .terminalExit: EmptyView()
                case .note, .question, .decision, .bookmark:
                    Button("Edit…") {
                        state.error = nil
                        state.draft = Draft(record: item.id, kind: item.kind, text: item.text)
                    }
                    Button("Remove Note", role: .destructive) { change(.removeNote(id: item.id)) }
                }
                if let source = item.source,
                   let shell = state.shells.first(where: { $0.sourceID == source.terminal }) {
                    Button("Go to Terminal") { jumpToShell(shell.id) }
                }
            }.controlSize(.small).disabled(state.working)
            if let source = item.source, !state.shells.contains(where: { $0.sourceID == source.terminal }) {
                Text("Origin terminal unavailable.").font(.caption).foregroundStyle(.secondary)
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func recordLabel(_ item: ContextSnapshot.Record) -> String {
        if item.review != nil {
            return item.outstanding ? "Review requested · tool report" : "Dismissed review · tool report"
        }
        return item.kind == .attention && !item.outstanding ? "Dismissed attention request" : label(item.kind)
    }

    private func label(_ kind: ContextKind) -> String {
        switch kind {
        case .publication: "Tool publication"
        case .attention: "Attention request"
        case .terminalExit: "Observed by Kajo"
        case .note: "Note"
        case .question: "Question"
        case .decision: "Decision"
        case .bookmark: "Bookmark"
        }
    }

    private func load() {
        perform { try ContextSnapshot.load(workspace: target.workspace) } receive: {
            state.shells = liveShells()
            state.snapshot = $0
        }
    }

    private func change(_ action: ContextAction, onSuccess: @escaping () -> Void = {}) {
        perform { try ContextSnapshot.change(workspace: target.workspace, action: action) } receive: { _ in
            onSuccess()
            state.snapshot = nil
            load()
        }
    }

    private func openEvidence(_ id: UInt64) {
        perform { try ContextSnapshot.evidence(workspace: target.workspace, id: id) } receive: { showEvidence($0) }
    }

    private func openReview(_ id: UInt64, _ action: ReviewAction) {
        perform { try ContextSnapshot.reviewView(workspace: target.workspace, id: id, action: action) } receive: { showEvidence($0) }
    }

    private func perform<Value>(_ operation: @escaping () throws -> Value, receive: @escaping (Value) -> Void) {
        guard !state.working else { return }
        state.working = true
        state.error = nil
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try operation() }
            DispatchQueue.main.async {
                state.working = false
                switch result {
                case let .success(value): receive(value)
                case let .failure(failure): state.error = failure.localizedDescription
                }
            }
        }
    }

    private struct NoteEditor: View {
        let seed: Draft
        @ObservedObject var progress: PaneState
        let save: (ContextKind, String) -> Void
        @Environment(\.dismiss) private var dismiss
        @StateObject private var fields = NoteFields()
        @FocusState private var focused: Bool

        var body: some View {
            VStack(alignment: .leading, spacing: 10) {
                Text(seed.record == nil ? "Add Note" : "Edit Note").font(.headline)
                Picker("Kind", selection: $fields.kind) {
                    Text("Note").tag(ContextKind.note)
                    Text("Question").tag(ContextKind.question)
                    Text("Decision").tag(ContextKind.decision)
                    Text("Bookmark").tag(ContextKind.bookmark)
                }.disabled(progress.working)
                TextEditor(text: $fields.text).frame(minHeight: 120)
                    .focused($focused).accessibilityLabel("Note text").disabled(progress.working)
                if let error = progress.error { Text(error).foregroundStyle(.secondary).textSelection(.enabled) }
                HStack {
                    Text("\(fields.text.utf8.count) / 1000 bytes").font(.caption)
                    Spacer()
                    Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction).disabled(progress.working)
                    Button("Save") { save(fields.kind, fields.text) }.keyboardShortcut(.defaultAction)
                        .disabled(progress.working || fields.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                  || fields.text.utf8.count > 1000)
                }
            }.padding(16).frame(width: 400)
                .interactiveDismissDisabled(progress.working)
                .onAppear { fields.kind = seed.kind; fields.text = seed.text; focused = true }
        }
    }
}
