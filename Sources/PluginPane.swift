import AppKit
import SwiftUI

struct PluginPage {
    let provider: PluginManifest
    let command: PluginCommand
    let worktree: String?
    let input: PluginValue
    let reply: PluginReply
}

struct GraphPane {
    enum Mode: Equatable { case following, projects, selected, pinned }
    let provider: PluginManifest
    let command: PluginCommand
    var mode: Mode
    var path: String?
    var watch = UUID()
    var focusOnOpen = true
    var directoryKnown = false
    var activityCaptured: Date?
}

struct PluginPane: View {
    @Environment(\.kajoChrome) private var chrome
    @ObservedObject var model: Workshop
    @FocusState private var rowsFocused: Bool
    @StateObject private var search = ProjectSearch()

    private final class ProjectSearch: ObservableObject {
        @Published var query = ""
    }

    var body: some View {
        let _ = chrome // redraw on theme change
        let page = model.pluginPages.last
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 12) {
                    if model.pluginPages.count > 1 {
                        Button("Back", systemImage: "chevron.left", action: model.backPlugin)
                            .labelStyle(.iconOnly).help("Back to the previous view")
                    }
                    Text(model.graph?.mode == .projects ? "Projects" :
                            page?.reply.title ?? model.graph?.command.label ?? "Workbench")
                        .font(.title3.weight(.semibold))
                        .lineLimit(1).accessibilityAddTraits(.isHeader)
                    Spacer(minLength: 0)
                    // Switches the view's first page, so it shows only there, as on Linux.
                    if let graph = model.graph {
                        if graph.mode != .projects {
                            Button("Projects", action: model.switchRepository)
                                .help("Inspect another repository without moving the shell")
                        }
                    } else if page?.follows == true && model.pluginPages.count == 1 {
                        Button("Repositories", systemImage: "arrow.triangle.branch", action: model.switchRepository)
                            .labelStyle(.iconOnly).help("Show another repository you are working in")
                    }
                    if model.graph?.mode == .projects || page?.command.confirm == false {
                        Button("Refresh", systemImage: "arrow.clockwise", action: model.refreshPlugin)
                            .labelStyle(.iconOnly).help("Refresh this view").disabled(model.pluginTicket != nil)
                    }
                    Button("Back to Terminal", systemImage: "xmark", action: model.closePlugin)
                        .labelStyle(.iconOnly).help("Back to Terminal (Esc)")
                }.buttonStyle(.borderless)
                if let graph = model.graph {
                    HStack {
                        switch graph.mode {
                        case .projects:
                            Text(graph.directoryKnown ? "Choose a repository. Your shell stays where it is." :
                                 "Shell directory unavailable. Choose a repository.")
                        case .following: Text("Following shell")
                        case .selected: Text("From Projects")
                        case .pinned: Text("Pinned repository")
                        }
                        Spacer()
                        if graph.mode == .following || graph.mode == .selected, graph.path != nil {
                            Button("Pin", systemImage: "pin", action: model.pinGraph)
                        }
                        if graph.mode != .following {
                            Button("Follow Shell", systemImage: "location", action: model.resumeGraph)
                        }
                    }.font(.caption).foregroundStyle(.secondary)
                }
                if let page, page.isCompact {
                    let lines = page.reply.text.split(separator: "\n", maxSplits: 1).map(String.init)
                    if let path = lines.first {
                        Text(displayPath(path)).font(.system(.caption, design: .monospaced))
                            .lineLimit(1).truncationMode(.middle).help(path)
                    }
                    if lines.count == 2 { Text(lines[1]).font(.caption).foregroundStyle(.secondary) }
                }
                if let partial = page?.reply.partial {
                    Label(partial, systemImage: "exclamationmark.triangle").font(.caption)
                        .foregroundStyle(Color(nsColor: InstrumentStyle.attention)).textSelection(.enabled)
                }
                if let error = model.pluginError {
                    Text(error).foregroundStyle(Color(nsColor: InstrumentStyle.attention)).textSelection(.enabled)
                }
                if model.pluginTicket != nil { ProgressView("Working…").controlSize(.small) }
            }.padding(.horizontal, 16).padding(.vertical, 12).textSelection(.enabled)
            Rectangle().fill(Color(nsColor: InstrumentStyle.rule)).frame(height: 1)
            if model.graph?.mode == .projects {
                projects
            } else if let page {
                let reply = page.reply
                if !page.isCompact && !reply.text.isEmpty {
                    ScrollView([.vertical, .horizontal]) {
                        Text(reply.text).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
                    }.frame(maxHeight: reply.rows.isEmpty ? .infinity : 105)
                }
                if !reply.rows.isEmpty {
                    // A laid-out graph takes 10 pt a column; ASCII lanes 7 pt a character.
                    let cells = reply.rows.reduce(0) { max($0, ($1.graph?.widest ?? -1) + 1) }
                    let ascii = reply.rows.reduce(0) { max($0, $1.lanes?.map(\.utf8.count).max() ?? 0) }
                    let columns = cells > 0 ? (cells * 10 + 8) / 7 : ascii
                    rows(page, columns: columns, cells: cells)
                    if let row = selectedRow(reply), !row.actions.isEmpty {
                        Divider()
                        HStack(spacing: 8) {
                            ForEach(row.actions.indices, id: \.self) { index in
                                let action = row.actions[index]
                                if index == 0 {
                                    Button(action.label) { model.runPluginAction(action, row: row.label) }
                                        .buttonStyle(.borderedProminent)
                                } else {
                                    Button(action.label) { model.runPluginAction(action, row: row.label) }
                                }
                            }
                        }.padding(.horizontal, 16).padding(.vertical, 9).disabled(model.pluginTicket != nil)
                            .tint(Color(nsColor: InstrumentStyle.machine))
                    }
                }
            }
        }.frame(minWidth: 350, idealWidth: 510, maxHeight: .infinity, alignment: .topLeading)
            .background(Color(nsColor: InstrumentStyle.rail))
            .onChange(of: model.pluginRevision, initial: true) { _, _ in
                let reply = model.pluginPages.last?.reply
                let rows = reply?.rows ?? []
                // The plugin may name the row to start on, such as Git Graph's HEAD.
                model.pluginSelection = rows.isEmpty ? nil : min(max(reply?.focus ?? 0, 0), rows.count - 1)
                if model.pluginWantsFocus { rowsFocused = !rows.isEmpty }
            }
            .task(id: model.graph?.watch) {
                if let watch = model.graph?.watch { await model.followGraph(watch) }
            }
            .onExitCommand(perform: model.closePlugin)
    }

    private var projects: some View {
        Group {
            if let projects = model.graphProjects {
                if let time = model.graph?.activityCaptured {
                    Text("Activity as of \(time.formatted(date: .abbreviated, time: .standard)) · Refresh to update")
                        .font(.caption).foregroundStyle(.secondary).padding(.horizontal, 12).padding(.top, 8)
                }
                if projects.inventory_partial {
                    Text("Some repositories aren’t listed.").font(.caption).padding(12)
                }
                if projects.attention_partial {
                    Text("Saved attention could not be fully read.").font(.caption).padding(12)
                }
                if projects.repositories.isEmpty {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("No known Git repositories here yet.")
                        Text("Open a shell in a checkout, or choose one to inspect.").foregroundStyle(.secondary)
                    }.padding(16)
                } else {
                    TextField("Find a repository", text: $search.query)
                        .textFieldStyle(.roundedBorder).padding(.horizontal, 12).padding(.vertical, 8)
                    let query = search.query.trimmingCharacters(in: .whitespacesAndNewlines)
                    let found = projects.repositories.filter {
                        let repo = $0.repository
                        return query.isEmpty || [repo.name, repo.root, repo.branch ?? ""]
                            .contains { $0.localizedCaseInsensitiveContains(query) }
                    }
                    if found.isEmpty {
                        Text("No matching repositories.").foregroundStyle(.secondary).padding(12)
                    }
                    List(found) { item in
                        let repo = item.repository
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Button(repo.name) { model.pickGraph(repo.root) }
                                    .font(.body.weight(.medium)).buttonStyle(.borderless)
                                    .help("Show Git Graph for \(repo.name)")
                                Spacer()
                                Button("Review") { model.pickGraph(repo.root, review: true) }
                                    .buttonStyle(.borderless)
                                    .help("Review changes in \(repo.name)")
                                    .accessibilityLabel("Review \(repo.name)")
                            }
                            Text([repo.branch ?? "No branch", repo.displayRoot, repo.source.label]
                                .joined(separator: "  ·  "))
                                .font(.caption).foregroundStyle(.secondary).lineLimit(1)
                                .truncationMode(.middle).help(repo.root)
                            if item.attention || item.live_agent {
                                Text([item.attention ? "Needs attention" : nil,
                                      item.live_agent ? "Live agent" : nil].compactMap { $0 }.joined(separator: "  ·  "))
                                    .font(.caption.weight(.medium))
                            }
                        }.padding(.vertical, 5)
                    }.listStyle(.plain).scrollContentBackground(.hidden)
                }
            } else if model.pluginError == nil {
                ProgressView("Finding repositories…").controlSize(.small).padding(16)
            }
            Button("Choose Folder…", action: model.chooseGraphFolder).padding(12)
        }
    }

    private func rows(_ page: PluginPage, columns: Int, cells: Int) -> some View {
        let minimum = CGFloat(columns * 7 + 264)
        return GeometryReader { geometry in
            if columns > 0 && geometry.size.width < minimum {
                ScrollView(.horizontal) {
                    rowList(page, columns: columns, cells: cells).frame(width: minimum, height: geometry.size.height)
                }
            } else {
                rowList(page, columns: columns, cells: cells)
            }
        }
    }

    /// The row's marks, then its label, on one line: marks in their role
    /// colours, the label in the text colour.
    /// The row's label and its marks on one line. Beside a graph the marks
    /// lead, as git prints a commit's names before its subject; elsewhere
    /// they trail, so every label starts at the same left edge.
    private func titled(_ row: PluginReply.Row) -> Text {
        let marks = (row.marks ?? []).map { mark in
            Text(mark.text).font(.system(.caption, design: .monospaced))
                .foregroundColor(Color(nsColor: InstrumentStyle.mark(mark.tone)))
        }
        guard !marks.isEmpty else { return Text(row.label) }
        let joined = marks.dropFirst().reduce(marks[0]) { $0 + Text("  ") + $1 }
        return row.graph != nil ? joined + Text("  ") + Text(row.label) : Text(row.label) + Text("   ") + joined
    }

    private func rowList(_ page: PluginPage, columns: Int, cells: Int) -> some View {
        let reply = page.reply
        return List(selection: $model.pluginSelection) {
            ForEach(reply.rows.indices, id: \.self) { index in
                let row = reply.rows[index]
                HStack(alignment: .top, spacing: 12) {
                    if cells > 0 {
                        PluginGraphCell(graph: row.graph, columns: cells,
                                        roomForMore: reply.rows.contains { ($0.graph?.more ?? 0) > 0 })
                    } else if columns > 0 {
                        PluginGraphLane(lines: row.lanes ?? [], columns: columns,
                                        previous: index > 0 ? reply.rows[index - 1].lanes?.last : nil,
                                        next: index + 1 < reply.rows.count ? reply.rows[index + 1].lanes?.first : nil)
                    }
                    VStack(alignment: .leading, spacing: 3) {
                        if columns == 0, (index == 0 || reply.rows[index - 1].group != row.group), !row.group.isEmpty {
                            Text(row.group).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                                .accessibilityAddTraits(.isHeader).padding(.bottom, 3)
                        }
                        // Rows drawn beside graph lanes read as names, not as code.
                        // A row beside a graph, or with marks, reads as a name;
                        // other labels are paths and code, in monospace.
                        let named = columns > 0 || !(row.marks ?? []).isEmpty
                        titled(row).font(.system(.body, design: named ? .default : .monospaced)
                            .weight(named ? .medium : .regular))
                            .lineLimit(columns > 0 ? 1 : page.isCompact ? 2 : nil).help(row.label)
                        if !row.detail.isEmpty {
                            Text(row.detail).font(.caption).foregroundStyle(.secondary)
                                .lineLimit(columns > 0 || page.isCompact ? 1 : nil).help(row.detail)
                        }
                    }.frame(height: columns > 0 ? 44 : nil, alignment: .center)
                        .padding(.vertical, columns > 0 ? 0 : 7)
                    Spacer(minLength: 0)
                }
                .tag(index)
                .listRowInsets(EdgeInsets(top: 0, leading: 10, bottom: 0, trailing: 12))
            }
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .focused($rowsFocused).onKeyPress(.return) {
            guard let row = selectedRow(reply), let action = row.actions.first, model.pluginTicket == nil else { return .ignored }
            model.runPluginAction(action, row: row.label)
            return .handled
        }.onKeyPress(.escape) {
            model.closePlugin()
            return .handled
        }
    }

    private func selectedRow(_ reply: PluginReply) -> PluginReply.Row? {
        guard let selected = model.pluginSelection, reply.rows.indices.contains(selected) else { return nil }
        return reply.rows[selected]
    }
}

extension PluginPage {
    var isCompact: Bool { reply.compact ?? false }
    /// A worktree view without a selection follows the focused shell and
    /// can switch repository in place.
    var follows: Bool { command.follows }
}

extension PluginCommand {
    var follows: Bool { context.needsWorktree && !context.needsSelection }
}

/// One row's laid-out graph cell: lines that pass by in their column, lines
/// that come down into the node and leave it for the parents, and the node,
/// each in its lane's colour. A graph too wide to draw says how many lanes
/// it left out.
private struct PluginGraphCell: View {
    let graph: PluginReply.Row.Graph?
    let columns: Int
    /// Some row left lanes out: keep room for its "+N".
    let roomForMore: Bool

    var body: some View {
        // Colours are resolved here, on the main actor; the canvas draws off it.
        let lanes = (0..<6).map { Color(nsColor: InstrumentStyle.lane($0)) }
        let rail = Color(nsColor: InstrumentStyle.rail)
        let detail = Color(nsColor: InstrumentStyle.detail)
        return Canvas { context, size in
            guard let graph else { return }
            let width: CGFloat = 10
            let middle = size.height / 2
            func x(_ column: Int) -> CGFloat { CGFloat(column) * width + 8 }
            func stroke(_ path: Path, _ tone: Int) {
                context.stroke(path, with: .color(lanes[tone % lanes.count]),
                               style: StrokeStyle(lineWidth: 2, lineCap: .round))
            }
            for lane in graph.pass ?? [] {
                var path = Path()
                path.move(to: CGPoint(x: x(lane.col), y: 0))
                path.addLine(to: CGPoint(x: x(lane.col), y: size.height))
                stroke(path, lane.tone)
            }
            if let node = graph.node {
                let at = CGPoint(x: x(node.col), y: middle)
                for lane in graph.up ?? [] {
                    var path = Path()
                    path.move(to: CGPoint(x: x(lane.col), y: 0))
                    path.addCurve(to: at, control1: CGPoint(x: x(lane.col), y: middle / 2),
                                  control2: CGPoint(x: at.x, y: middle / 2))
                    stroke(path, lane.tone)
                }
                for lane in graph.down ?? [] {
                    let below = middle + (size.height - middle) / 2
                    var path = Path()
                    path.move(to: at)
                    path.addCurve(to: CGPoint(x: x(lane.col), y: size.height),
                                  control1: CGPoint(x: at.x, y: below), control2: CGPoint(x: x(lane.col), y: below))
                    stroke(path, lane.tone)
                }
                context.fill(Path(ellipseIn: CGRect(x: at.x - 4.5, y: middle - 4.5, width: 9, height: 9)),
                             with: .color(lanes[node.tone % lanes.count]))
                context.stroke(Path(ellipseIn: CGRect(x: at.x - 4.5, y: middle - 4.5, width: 9, height: 9)),
                               with: .color(rail), lineWidth: 1.5)
            }
            if let more = graph.more, more > 0 {
                context.draw(Text("+\(more)").font(.system(size: 9, design: .monospaced))
                    .foregroundColor(detail),
                             at: CGPoint(x: x(columns) + 2, y: 8), anchor: .leading)
            }
        }.frame(width: CGFloat(columns) * 10 + (roomForMore ? 34 : 12), height: 44)
            .accessibilityHidden(true)
    }
}

private struct PluginGraphLane: View {
    let lines: [String]
    let columns: Int
    let previous: String?
    let next: String?

    var body: some View {
        Canvas { context, _ in
            let width: CGFloat = 7
            for (row, line) in lines.enumerated() {
                let height: CGFloat = row == 0 ? 44 : 15
                let top: CGFloat = row == 0 ? 0 : 44 + CGFloat(row - 1) * 15
                let before = row == 0 ? previous : lines[row - 1]
                let after = row + 1 < lines.count ? lines[row + 1] : next
                let bytes = Array(line.utf8)
                for (column, glyph) in bytes.enumerated() where glyph != 32 {
                    let x = CGFloat(column) * width + 8
                    let middle = top + height / 2
                    var path = Path()
                    switch glyph {
                    case 42:
                        path.move(to: CGPoint(x: x, y: connects(before, column, previous: true) ? top : middle))
                        path.addLine(to: CGPoint(x: x, y: connects(after, column, previous: false) ? top + height : middle))
                        if column + 1 < bytes.count && bytes[column + 1] == 45 {
                            path.move(to: CGPoint(x: x, y: middle)); path.addLine(to: CGPoint(x: x + width / 2, y: middle))
                        }
                    case 124: path.move(to: CGPoint(x: x, y: top)); path.addLine(to: CGPoint(x: x, y: top + height))
                    case 47: path.move(to: CGPoint(x: x - width, y: top + height)); path.addLine(to: CGPoint(x: x + width, y: top))
                    case 92: path.move(to: CGPoint(x: x - width, y: top)); path.addLine(to: CGPoint(x: x + width, y: top + height))
                    case 45:
                        if connects(after, column, previous: false) {
                            path.move(to: CGPoint(x: x, y: middle))
                            path.addLine(to: CGPoint(x: x, y: top + height))
                        }
                        path.move(to: CGPoint(x: x - width / 2, y: middle))
                        path.addLine(to: CGPoint(x: x + width / 2, y: middle))
                    case 95: path.move(to: CGPoint(x: x - width, y: top + height)); path.addLine(to: CGPoint(x: x + width, y: top + height))
                    case 46:
                        path.move(to: CGPoint(x: x - width / 2, y: middle))
                        path.addLine(to: CGPoint(x: x, y: middle))
                        path.addLine(to: CGPoint(x: x, y: top + height))
                    default: continue
                    }
                    context.stroke(path, with: .color(.primary.opacity(0.50)), lineWidth: 1.5)
                    if glyph == 42 {
                        context.fill(Path(ellipseIn: CGRect(x: x - 4, y: middle - 4, width: 8, height: 8)), with: .color(.primary))
                    }
                }
            }
        }.frame(width: CGFloat(columns * 7 + 16), height: CGFloat(44 + max(0, lines.count - 1) * 15))
            .accessibilityHidden(true)
    }

    private func connects(_ line: String?, _ column: Int, previous: Bool) -> Bool {
        let bytes = Array((line ?? "").utf8)
        func at(_ index: Int) -> UInt8? { bytes.indices.contains(index) ? bytes[index] : nil }
        return at(column) == 42 || at(column) == 124
            || at(column - 1) == (previous ? 92 : 47) || at(column + 1) == (previous ? 47 : 92)
    }
}

extension Workshop {
    func loadPlugins(tracking startup: DispatchGroup? = nil) {
        pluginLoadQueue.async(group: startup) { [weak self] in
            let manifests = Result { try Plugins.load() }
            let bindings = Result { try Plugins.bindings() }
            DispatchQueue.main.async(group: startup) {
                guard let self else { return }
                var failures: [String] = []
                do {
                    let list = try manifests.get()
                    self.pluginManifests = list.plugins
                    // A broken manifest is skipped; say so rather than hide it.
                    failures += list.problems.map { "Plugins: \($0)" }
                } catch {
                    self.pluginManifests = []
                    failures.append("Plugins: \(error.localizedDescription)")
                }
                do { self.shortcutBindings = try bindings.get() }
                catch { failures.append("Shortcuts: \(error.localizedDescription)") }
                self.reloadCommands()
                if !failures.isEmpty { self.status = failures.joined(separator: " · ") }
            }
        }
    }

    /// The commands pinned to the title bar, as many as the core allows.
    var pinnedCommands: [(PluginManifest, PluginCommand)] {
        pluginManifests.flatMap { provider in
            provider.commands.filter { $0.isPinned && !$0.hidden }.map { (provider, $0) }
        }
    }

    /// Whether the plugin pane shows this pinned command's view.
    func pinnedVisible(_ provider: PluginManifest, _ command: PluginCommand) -> Bool {
        guard pluginVisible else { return false }
        if let graph { return graph.provider.id == provider.id && graph.command.id == command.id }
        guard let page = pluginPages.first else { return false }
        return page.provider.id == provider.id && page.command.id == command.id
    }

    var anyPinnedVisible: Bool { pinnedCommands.contains { pinnedVisible($0.0, $0.1) } }

    /// A pinned command's button: show its view, or close it when it shows.
    func togglePinned(_ provider: PluginManifest, _ command: PluginCommand) {
        if pinnedVisible(provider, command) { closePlugin() } else { openPlugin(provider, command: command) }
    }

    /// Show the open worktree view for another repository you are working in.
    func switchRepository() {
        if graph != nil { showGraphProjects(); return }
        guard pluginVisible, let page = pluginPages.first, page.follows else {
            status = "Open a view of a Git worktree first."
            return
        }
        chooseRepository(origin: terminals.active) { [weak self] path in
            self?.openPlugin(page.provider, command: page.command, at: path)
        }
    }

    /// Offer the repositories from live shells, workspaces and Workshop in the
    /// palette. A folder browser is the last entry, and the fallback when Kajo
    /// knows of no repository yet.
    func chooseRepository(origin: TerminalSession?, _ completion: @escaping (String) -> Void) {
        let others = terminals.sessions.filter { $0 !== origin }
        let live = ([origin].compactMap { $0 } + others).filter { !$0.hosted }
            .map { $0.childDirectory ?? $0.startingDirectory }
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let found = Result { try Repositories.gather(live: live) }
            DispatchQueue.main.async {
                guard let self, self.terminals.active === origin else { return }
                let repositories: [RepositoryEntry]
                switch found {
                case let .success(list): repositories = list
                case let .failure(error):
                    repositories = []
                    self.status = "Could not list repositories: \(error.localizedDescription)"
                }
                guard !repositories.isEmpty else { self.chooseWorktree(completion); return }
                let choices = repositories.map { repository in
                    KajoCommand(title: repository.name,
                                detail: [repository.branch ?? "No branch", repository.displayRoot,
                                         repository.source.label].joined(separator: "  ·  "),
                                identity: "repository:" + repository.root) { completion(repository.root) }
                } + [KajoCommand(title: "Choose Folder…", detail: "Browse for another Git worktree",
                                 identity: "repository:choose") { [weak self] in self?.chooseWorktree(completion) }]
                self.showChoices(.repositories, choices)
            }
        }
    }

    func openPlugin(_ provider: PluginManifest, command: PluginCommand, at explicitPath: String? = nil) {
        if provider.graphCommand == command.id && !command.confirm {
            discardPlugin()
            graph = GraphPane(provider: provider, command: command, mode: .following)
            pluginOrigin = terminals.active?.id
            pluginWantsFocus = false
            pluginVisible = true
            resultVisible = false
            visible = false
            if let explicitPath { pickGraph(explicitPath, pinned: true) }
            return
        }
        let session = terminals.active
        let follows = command.follows
        let input: PluginValue
        if command.context.needsSelection {
            guard session?.hosted != true else {
                status = "This command needs a selection in a local terminal."
                terminals.focus()
                return
            }
            guard let text = session?.selection(), !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                status = "Select text in the active terminal first."; terminals.focus(); return
            }
            input = .string(text)
        } else { input = .null }
        let open: (String?) -> Void = { [weak self] path in
            guard let self else { return }
            guard !follows || self.terminals.active === session else { return }
            if command.confirm && !self.confirmPlugin(command.label, row: nil, path: path) { self.terminals.focus(); return }
            self.discardPlugin()
            self.pluginOrigin = session?.id
            self.pluginPages = []
            self.pluginVisible = true
            self.resultVisible = false
            self.visible = false
            self.invokePlugin(provider, command: command, path: path, input: input, mode: .replace)
        }
        // A worktree view follows the focused shell: the folder its process is
        // in, then its registered worktree or Workshop's selection; outside a
        // checkout, the repositories you are working in.
        if follows, let explicitPath {
            open(explicitPath)
        } else if follows {
            if let directory = session?.childDirectory {
                DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                    let root = Result { try Workspace.resolveWorktree(URL(fileURLWithPath: directory)) }
                    DispatchQueue.main.async {
                        guard let self, self.terminals.active === session else { return }
                        switch root {
                        case let .success(path): open(path)
                        case .failure: self.chooseRepository(origin: session) { open($0) }
                        }
                    }
                }
            } else if session?.hosted == true {
                chooseRepository(origin: session) { open($0) }
            } else if let worktree = session?.worktree ?? repository { open(worktree) }
            else { chooseRepository(origin: session) { open($0) } }
        } else if !command.context.needsWorktree { open(nil) }
        else if let worktree = session?.worktree { open(worktree) }
        else { status = "Open a terminal in the commit’s Git worktree first." }
    }

    func closePlugin() {
        let origin = graph == nil ? terminals.sessions.first(where: { $0.id == pluginOrigin }) : nil
        discardPlugin()
        if let origin { terminals.activate(origin) }
        showDeferredPublication()
        terminals.focus()
    }

    func discardPlugin() {
        stopPlugin()
        pluginVisible = false
        pluginPages = []
        pluginError = nil
        pluginOrigin = nil
        graph = nil
        graphProjects = nil
        graphProjectRequest = nil
        recheckGraph = false
    }

    func backPlugin() {
        stopPlugin()
        if pluginPages.count > 1 { pluginPages.removeLast(); pluginRevision += 1 }
        pluginError = nil
    }

    func refreshPlugin() {
        if graph?.mode == .projects { recheckGraph = true; return }
        guard let page = pluginPages.last, !page.command.confirm else { return }
        invokePlugin(page.provider, command: page.command, path: page.worktree, input: page.input, mode: .refresh)
    }

    func runPluginAction(_ action: PluginReply.Row.Action, row: String) {
        guard let page = pluginPages.last,
              let command = page.provider.commands.first(where: { $0.id == action.command }) else { return }
        let revision = pluginRevision
        if command.confirm {
            guard confirmPlugin(action.label, row: row, path: page.worktree),
                  pluginVisible, pluginRevision == revision, pluginTicket == nil,
                  pluginPages.last?.worktree == page.worktree, !pluginPages.isEmpty else { return }
        }
        invokePlugin(page.provider, command: command, path: page.worktree, input: action.input,
                     mode: command.confirm ? .updated : .push)
    }

    private func confirmPlugin(_ label: String, row: String?, path: String?) -> Bool {
        let confirm = NSAlert()
        confirm.messageText = row.map { "\(label): \($0)?" } ?? "Run \(label)?"
        confirm.informativeText = path.map { "Worktree: \($0)" } ?? "This plugin action requires confirmation."
        confirm.addButton(withTitle: "Cancel")
        confirm.addButton(withTitle: label)
        return confirm.runModal() == .alertSecondButtonReturn
    }

    private enum PluginNavigation { case replace, push, refresh, updated }

    private func stopPlugin() {
        if let ticket = pluginTicket { Plugins.cancel(ticket); pluginTicket = nil }
    }

    private func invokePlugin(_ provider: PluginManifest, command: PluginCommand, path: String?, input: PluginValue,
                              mode: PluginNavigation, focus: Bool = true, checkResponder: Bool = false) {
        stopPlugin()
        let ticket = UUID().uuidString
        pluginTicket = ticket
        pluginError = nil
        let original = pluginPages.first
        let focusPane = graph == nil || !focus ? nil : terminals.active
        let focusWindow = focusPane?.surface.window
        let firstResponder = focusWindow?.firstResponder
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result {
                let root = try path.map { try Workspace.resolveWorktree(URL(fileURLWithPath: $0)) }
                let reply = try Plugins.run(provider, command.id, path: root, input: input, confirmed: command.confirm, ticket: ticket)
                let restore = mode == .updated ? original : nil
                return PluginPage(provider: provider, command: restore?.command ?? command,
                                  worktree: root, input: restore?.input ?? input, reply: reply)
            }
            DispatchQueue.main.async {
                guard let self, self.pluginTicket == ticket else { return }
                self.pluginTicket = nil
                switch result {
                case let .failure(error): self.pluginError = error.localizedDescription
                case let .success(page):
                    // A late reply may still be useful after a same-checkout
                    // tab switch. Explicit navigation can replace its own
                    // control, but a background request cannot reclaim focus.
                    self.pluginWantsFocus = focus && (self.graph == nil ||
                        (focusWindow != nil && self.terminals.active === focusPane &&
                            (!checkResponder || focusWindow?.firstResponder === firstResponder)))
                    switch mode {
                    case .replace, .updated: self.pluginPages = [page]
                    case .push:
                        if self.pluginPages.count == 20 { self.pluginPages.remove(at: 1) }
                        self.pluginPages.append(page)
                    case .refresh:
                        if !self.pluginPages.isEmpty { self.pluginPages.removeLast() }
                        self.pluginPages.append(page)
                    }
                    self.pluginRevision += 1
                }
            }
        }
    }

    func showGraphProjects() {
        guard var graph else { return }
        stopPlugin()
        let directory = terminals.active?.childDirectory
        graph.mode = .projects
        graph.path = nil
        graph.focusOnOpen = false
        graph.directoryKnown = directory != nil
        graph.activityCaptured = Date()
        self.graph = graph
        pluginPages = []
        graphProjects = nil
        pluginError = nil
        let request = UUID()
        graphProjectRequest = request
        let live = terminals.sessions.compactMap { session in
            session.childDirectory.map { (session.isAgent, $0) }
        }
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result {
                try Repositories.projects(path: directory, live: live.map { $0.1 },
                                          agents: live.filter { $0.0 }.map { $0.1 })
            }
            DispatchQueue.main.async {
                guard let self, self.graphProjectRequest == request, self.graph?.mode == .projects else { return }
                switch result {
                case let .success(projects): self.graphProjects = projects
                case let .failure(error): self.pluginError = error.localizedDescription
                }
            }
        }
    }

    func chooseGraphFolder() {
        let watch = graph?.watch
        chooseWorktree { [weak self] path in
            guard let self, self.graph?.watch == watch, self.graph?.mode == .projects else { return }
            self.inspectGraphFolder(path)
        }
    }

    func inspectGraphFolder(_ path: String) {
        guard let graph, graph.mode == .projects else { return }
        let watch = graph.watch
        let request = graphProjectRequest
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Result { try Workspace.resolveWorktree(URL(fileURLWithPath: path)) }
            DispatchQueue.main.async {
                guard let self, self.graph?.watch == watch, self.graph?.mode == .projects,
                      self.graphProjectRequest == request else { return }
                switch result {
                case let .success(root): self.pickGraph(root)
                case let .failure(error): self.pluginError = error.localizedDescription
                }
            }
        }
    }

    func pickGraph(_ path: String, review: Bool = false, pinned: Bool = false) {
        guard var graph else { return }
        let command = review ? graph.provider.commands.first { $0.id == graph.provider.graphReview } : graph.command
        guard let command, !command.confirm else { return }
        graph.path = path
        graph.mode = pinned ? .pinned : .selected
        graph.focusOnOpen = false
        self.graph = graph
        pluginPages = []
        invokePlugin(graph.provider, command: command, path: path, input: .null, mode: .replace, focus: !pinned)
    }

    func pinGraph() {
        guard graph?.path != nil else { return }
        graph?.mode = .pinned
    }

    func resumeGraph() {
        guard graph != nil else { return }
        stopPlugin()
        pluginPages = []
        pluginError = nil
        graph?.path = nil
        graph?.mode = .following
        graph?.watch = UUID()
    }

    /// Sample only while this pane is mounted. A cwd change inside the same
    /// checkout leaves the graph (including an open detail page) alone.
    func followGraph(_ watch: UUID) async {
        var pane: UUID?
        var directory: String?
        var previousRoot: String?
        var sampled = false
        var retryAt = ContinuousClock.now
        while !Task.isCancelled, graph?.watch == watch {
            let active = terminals.active
            let cwd = active?.childDirectory
            let directoryChanged = active?.id != pane || cwd != directory
            let requested = recheckGraph
            let retry = previousRoot == nil && cwd != nil && ContinuousClock.now >= retryAt
            if graph?.mode != .pinned && (!sampled || directoryChanged || requested || retry) {
                recheckGraph = false
                let root: String? = await withCheckedContinuation { continuation in
                    DispatchQueue.global(qos: .userInitiated).async {
                        continuation.resume(returning: cwd.flatMap {
                            try? Workspace.resolveWorktree(URL(fileURLWithPath: $0))
                        })
                    }
                }
                guard !Task.isCancelled, var graph, graph.watch == watch else { return }
                if graph.mode != .pinned, terminals.active === active, active?.childDirectory == cwd {
                    let changedRoot = !sampled || root != previousRoot
                    sampled = true
                    retryAt = ContinuousClock.now.advanced(by: .seconds(2))
                    previousRoot = root
                    pane = active?.id
                    directory = cwd
                    if changedRoot, let root {
                        if graph.mode != .following || graph.path != root {
                            let focus = graph.focusOnOpen && active?.id == pluginOrigin
                            graph.focusOnOpen = false
                            graph.mode = .following
                            graph.path = root
                            self.graph = graph
                            pluginPages = []
                            invokePlugin(graph.provider, command: graph.command, path: root,
                                         input: .null, mode: .replace, focus: focus, checkResponder: true)
                        }
                    } else if (root == nil && changedRoot) ||
                                (graph.mode == .projects && (directoryChanged || requested)) {
                        showGraphProjects()
                    }
                }
            }
            try? await Task.sleep(for: .milliseconds(300))
        }
    }
}
