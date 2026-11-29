import SwiftUI

struct WorkSessionsView: View {
    @ObservedObject var model: Workshop
    @ObservedObject var deck: TerminalDeck
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Agent Sessions").font(.headline)
                Spacer()
                Button("Refresh", action: model.refreshSessions).disabled(model.loadingSessions)
                Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            Text("Toimija · open and registered worktrees").foregroundStyle(.secondary)
            if model.loadingSessions { ProgressView("Looking up sessions…").controlSize(.small) }
            if let error = model.sessionError { Text(error).textSelection(.enabled) }
            if let report = model.sessionReport {
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        if report.partial { Text("Some sessions may be missing.").fontWeight(.semibold) }
                        ForEach(Array(report.notices.enumerated()), id: \.offset) { _, notice in
                            Text(notice).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                        }
                        if report.sessions.isEmpty && !report.partial {
                            Text("No Toimija sessions in these worktrees.").foregroundStyle(.secondary)
                        }
                        ForEach(report.sessions) { row in
                            VStack(alignment: .leading, spacing: 4) {
                                HStack {
                                    Text(row.agent.first ?? "Unknown agent").fontWeight(.semibold)
                                    Text(row.state).foregroundStyle(.secondary)
                                    Spacer()
                                    if deck.tab(for: row) != nil {
                                        Button("Jump to Tab") {
                                            if deck.jump(to: row) { dismiss() }
                                            else { model.refreshSessions() }
                                        }
                                    } else {
                                        Text(row.state == "Live" ? "Outside Kajo" : "Not jumpable").foregroundStyle(.secondary)
                                    }
                                }
                                Text(row.intent ?? "No intent declared").textSelection(.enabled)
                                Text("\(row.branch ?? "No branch") · \(row.worktree)")
                                    .textSelection(.enabled).foregroundStyle(.secondary)
                                if !row.scope.isEmpty {
                                    Text("Scope: \(row.scope.joined(separator: ", "))")
                                        .textSelection(.enabled).foregroundStyle(.secondary)
                                }
                            }.font(.callout).padding(.vertical, 5)
                            Divider()
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            Spacer(minLength: 0)
        }.padding(16).frame(width: 680, height: 425)
    }
}
