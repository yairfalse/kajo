import Foundation
import KajoCore

struct KajoError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

private struct CoreCall: Encodable {
    var operation: String
    var request: Request? = nil
    var transport: TransportAction? = nil
    var commands: CommandsAction? = nil
    var deck: DeckModel.Call? = nil
    var side: SideModel.Call? = nil
    var path: String? = nil
    var workspace: Workspace? = nil
    var name: String? = nil
    var project: UUID? = nil
    var root: String? = nil
    var context: AgentContext? = nil
    var tool: String? = nil
    var task: String? = nil
    var reference: String? = nil
    var executable: String? = nil
    var worktrees: [String]? = nil
    var provider: String? = nil
    var command: String? = nil
    var input: PluginValue? = nil
    var confirmed: Bool? = nil
    var ticket: String? = nil
    var bindings: [String: String]? = nil
    var previous_bindings: [String: String]? = nil
    var revision: String? = nil
    var arguments: [String]? = nil
    var plugin_context: PluginCommand.Context? = nil
    var context_action: ContextAction? = nil
    var context_view: ViewData? = nil
    var context_source: ContextSource? = nil
    var reason: String? = nil
    var record_id: UInt64? = nil
    var context_review: ReviewHandoff? = nil
    var context_review_action: ReviewAction? = nil
    var exit_code: UInt8? = nil
    var preferences: TerminalPreferences? = nil
    var navigation_tabs: [NavigationTab]? = nil
    var live: [String]? = nil
    var agents: [String]? = nil
}

enum PluginValue: Codable {
    case null, boolean(Bool), signed(Int64), unsigned(UInt64), number(Double), string(String)
    case array([Self]), object([String: Self])

    init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer()
        if value.decodeNil() { self = .null }
        else if let item = try? value.decode(Bool.self) { self = .boolean(item) }
        else if let item = try? value.decode(Int64.self) { self = .signed(item) }
        else if let item = try? value.decode(UInt64.self) { self = .unsigned(item) }
        else if let item = try? value.decode(Double.self) { self = .number(item) }
        else if let item = try? value.decode(String.self) { self = .string(item) }
        else if let item = try? value.decode([Self].self) { self = .array(item) }
        else { self = .object(try value.decode([String: Self].self)) }
    }

    func encode(to encoder: Encoder) throws {
        var out = encoder.singleValueContainer()
        switch self {
        case .null: try out.encodeNil()
        case let .boolean(value): try out.encode(value)
        case let .signed(value): try out.encode(value)
        case let .unsigned(value): try out.encode(value)
        case let .number(value): try out.encode(value)
        case let .string(value): try out.encode(value)
        case let .array(value): try out.encode(value)
        case let .object(value): try out.encode(value)
        }
    }
}

/// A plugin as the core offers it. The desktop shows it and runs its
/// commands by `id` and `revision`; the core holds the rest of the manifest.
struct PluginManifest: Codable {
    let id: String
    let label: String
    let executable: String
    let commands: [PluginCommand]
    /// The core's stamp of this registration; a changed plugin is not run.
    let revision: String
    let bundled: Bool
    /// Host metadata, added by the core only for the shipped Graph command.
    let graph_commands: [String]?
    var graphCommand: String? { bundled ? graph_commands?.first : nil }
    var graphReview: String? { bundled ? graph_commands?.last : nil }

    private enum CodingKeys: String, CodingKey {
        case id, label, executable, commands, revision, bundled, graph_commands
    }

    // The strict registry request takes the registration, not display metadata.
    func encode(to encoder: Encoder) throws {
        var fields = encoder.container(keyedBy: CodingKeys.self)
        try fields.encode(id, forKey: .id)
        try fields.encode(label, forKey: .label)
        try fields.encode(executable, forKey: .executable)
        try fields.encode(commands, forKey: .commands)
        try fields.encode(revision, forKey: .revision)
        try fields.encode(bundled, forKey: .bundled)
    }
}

struct PluginList: Decodable {
    let plugins: [PluginManifest]
    /// Manifests in the plugins folder the core could not read.
    let problems: [String]
}

struct PluginCommand: Codable {
    enum Context: String, Codable, CaseIterable {
        case none, worktree, selection, worktreeSelection = "worktree_selection"
        var needsWorktree: Bool { self == .worktree || self == .worktreeSelection }
        var needsSelection: Bool { self == .selection || self == .worktreeSelection }
        var title: String {
            switch self {
            case .none: return "No selected input or worktree"
            case .worktree: return "Active worktree"
            case .selection: return "Terminal selection"
            case .worktreeSelection: return "Worktree and selection"
            }
        }
    }
    let id: String
    let label: String
    let context: Context
    let hidden: Bool
    let confirm: Bool
    /// Seconds before Kajo stops the command; the core applies 8 when absent.
    let timeout_seconds: UInt64?
    let pinned: Bool?
    /// A button in the title bar too.
    var isPinned: Bool { pinned ?? false }
}

struct PluginReply: Decodable {
    struct Row: Decodable {
        struct Action: Decodable {
            let command: String
            let label: String
            let input: PluginValue
        }
        /// One line of a laid-out graph cell.
        struct Lane: Decodable {
            let col: Int
            let tone: Int
        }
        /// The graph beside a row, laid out by the plugin (the core's `graph::layout`).
        struct Graph: Decodable {
            let node: Lane?
            let up: [Lane]?
            let down: [Lane]?
            let pass: [Lane]?
            let more: Int?

            /// The rightmost column any of its lines uses.
            var widest: Int {
                ([node].compactMap { $0 } + (up ?? []) + (down ?? []) + (pass ?? [])).map(\.col).max() ?? -1
            }
        }
        /// A few words beside the label, drawn in a role colour.
        struct Mark: Decodable {
            enum Tone: String, Decodable { case plain, quiet, good, warn, bad, accent }
            let text: String
            let tone: Tone
        }
        let group: String
        let label: String
        let detail: String
        let lanes: [String]?
        let graph: Graph?
        let marks: [Mark]?
        let actions: [Action]
    }
    let title: String
    let text: String
    let rows: [Row]
    /// Why the view may be incomplete, shown above it.
    let partial: String?
    /// The text is a one-line summary above rows of one or two lines.
    let compact: Bool?
    /// The row selected when the view opens; the first when absent.
    let focus: Int?
}

struct PluginImport: Decodable {
    struct Named: Decodable { let label: String }
    let manifest: Named
    let summary: String
    /// The stamp of the manifest reviewed, so a changed file is not registered.
    let revision: String
}

enum Plugins {
    static func load() throws -> PluginList { try call(CoreCall(operation: "plugins")) }
    static func bindings() throws -> [String: String] { try call(CoreCall(operation: "load_bindings")) }
    static func save(_ bindings: [String: String], replacing previous: [String: String]? = nil) throws {
        let _: Bool = try call(CoreCall(operation: "save_bindings", bindings: bindings, previous_bindings: previous))
    }
    static func run(_ plugin: PluginManifest, _ command: String, path: String?, input: PluginValue, confirmed: Bool, ticket: String) throws -> PluginReply {
        try call(CoreCall(operation: "plugin_invoke", path: path, provider: plugin.id, command: command,
                          input: input, confirmed: confirmed, ticket: ticket, revision: plugin.revision))
    }
    static func cancel(_ ticket: String) {
        let _: Bool? = try? call(CoreCall(operation: "plugin_cancel", ticket: ticket))
    }
    static func preview(_ path: String) throws -> PluginImport {
        try call(CoreCall(operation: "plugin_preview", path: path))
    }
    static func register(path: String, revision: String) throws {
        let _: Bool = try call(CoreCall(operation: "plugin_register", path: path, revision: revision))
    }
    static func add(id: String, name: String, executable: String, arguments: [String],
                    context: PluginCommand.Context, confirm: Bool) throws {
        let _: Bool = try call(CoreCall(operation: "plugin_add", name: name, executable: executable,
                                       provider: id, confirmed: confirm, arguments: arguments, plugin_context: context))
    }
    static func remove(_ id: String) throws {
        let _: Bool = try call(CoreCall(operation: "plugin_remove", provider: id))
    }
}

private struct CoreReply<Value: Decodable>: Decodable {
    let value: Value?
    let error: String?
}

private func call<Value: Decodable>(_ request: CoreCall) throws -> Value {
    let input = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
    guard let output = input.withCString({ kajo_call($0) }) else {
        throw KajoError("Kajo core returned no reply.")
    }
    defer { kajo_free(output) }
    let reply = try JSONDecoder().decode(CoreReply<Value>.self, from: Data(bytes: output, count: strlen(output)))
    if let error = reply.error { throw KajoError(error) }
    guard let value = reply.value else { throw KajoError("Kajo core returned an invalid reply.") }
    return value
}

private struct CommandsAction: Encodable {
    let action: String
    var available: [String]? = nil
    var manifests: [PluginManifest]? = nil
    var bindings: [String: String]? = nil
    var loaded: CommandRegistry.Inputs? = nil
    var rows: [CommandRegistry.SearchRow]? = nil
    var query: String? = nil
    var id: String? = nil
    var choice: CommandRegistry.Choice? = nil

    var call: CoreCall { CoreCall(operation: "commands", commands: self) }
}

/// The core's command registry as this desktop sees it: which commands
/// exist, what they are called, and which keys run them. The app keeps a
/// snapshot until plugins or bindings change, so no keypress waits on disk.
struct CommandRegistry: Decodable {
    struct Row: Decodable, Equatable {
        let id: String
        let title: String
        let detail: String
        let shortcut: String?
        let bindable: Bool
    }

    /// A chord as an `NSMenuItem` key equivalent with its modifiers.
    struct Key: Decodable, Hashable {
        let key_equivalent: String
        let command: Bool
        let shift: Bool
        let option: Bool
        let control: Bool
    }

    struct Chord: Decodable, Equatable {
        let stored: String
        let label: String
        /// `nil` when macOS cannot express the chord.
        let mac: Key?
    }

    /// What the palette shows about one command; `text` is shown as is.
    struct Help: Decodable {
        let id: String
        let title: String
        let text: String
    }

    struct Assignment: Decodable {
        let bindings: [String: String]
        /// Names or IDs of the commands that lose the chord, for the user to confirm.
        let replaces: String?
    }

    enum Choice: Encodable {
        case set(String), clear, reset

        private enum Field: String, CodingKey { case choice, chord }
        func encode(to encoder: Encoder) throws {
            var container = encoder.container(keyedBy: Field.self)
            switch self {
            case .set(let chord):
                try container.encode("set", forKey: .choice)
                try container.encode(chord, forKey: .chord)
            case .clear: try container.encode("clear", forKey: .choice)
            case .reset: try container.encode("default", forKey: .choice)
            }
        }
    }

    let entries: [Row]
    /// Every chord that runs each command, first chord first.
    let keys: [String: [Chord]]
    /// What to tell the user before recording a chord.
    let hint: String
    /// The reserved chord that opens the palette; `nil` until the first resolve.
    let palette: Chord?

    static let empty = CommandRegistry(entries: [], keys: [:], hint: "", palette: nil)

    struct Inputs: Encodable {
        let manifests: [PluginManifest]
        let bindings: [String: String]
    }

    struct SearchRow: Encodable {
        let index: Int
        let title: String
        let detail: String
    }

    static func resolve(available: [String], manifests: [PluginManifest], bindings: [String: String]) throws -> Self {
        try call(CommandsAction(action: "resolve", available: available, manifests: manifests, bindings: bindings).call)
    }

    static func rank(_ rows: [(title: String, detail: String)], query: String) throws -> [Int] {
        let search = rows.enumerated().map { SearchRow(index: $0.offset, title: $0.element.title, detail: $0.element.detail) }
        return try call(CommandsAction(action: "rank", rows: search, query: query).call)
    }

    static func assign(available: [String], manifests: [PluginManifest], bindings: [String: String],
                       id: String, choice: Choice) throws -> Assignment {
        let loaded = Inputs(manifests: manifests, bindings: bindings)
        return try call(CommandsAction(action: "assign", available: available, loaded: loaded, id: id, choice: choice).call)
    }

    static func describe(available: [String], manifests: [PluginManifest], bindings: [String: String],
                         id: String) throws -> Help {
        let loaded = Inputs(manifests: manifests, bindings: bindings)
        return try call(CommandsAction(action: "describe", available: available, loaded: loaded, id: id).call)
    }
}

enum Repositories {
    /// Repositories from live shells, workspaces and Workshop, most relevant first.
    static func gather(live: [String]) throws -> [RepositoryEntry] {
        try call(CoreCall(operation: "repositories", live: live))
    }

    struct Projects: Decodable, Sendable {
        let repositories: [ProjectRepository]
        let attention_partial: Bool
        let inventory_partial: Bool
    }

    struct ProjectRepository: Decodable, Sendable, Identifiable {
        let repository: RepositoryEntry
        let live_agent: Bool
        let attention: Bool
        var id: String { repository.id }

        init(from decoder: Decoder) throws {
            enum Key: String, CodingKey { case live_agent, attention }
            let values = try decoder.container(keyedBy: Key.self)
            repository = try RepositoryEntry(from: decoder)
            live_agent = try values.decode(Bool.self, forKey: .live_agent)
            attention = try values.decode(Bool.self, forKey: .attention)
        }
    }

    static func projects(path: String?, live: [String], agents: [String]) throws -> Projects {
        try call(CoreCall(operation: "projects", path: path, live: live, agents: agents))
    }
}

struct Project: Codable, Equatable, Identifiable {
    var id = UUID()
    var name: String
    var repositories: [String] = []
}

struct Workspace: Codable, Equatable {
    var version = 1
    var projects: [Project] = []

    static func load(from file: URL) throws -> Self {
        try call(CoreCall(operation: "load", path: file.path))
    }

    func save(to file: URL) throws {
        let _: Bool = try call(CoreCall(operation: "save", path: file.path, workspace: self))
    }

    func addingProject(_ name: String) throws -> Self {
        try call(CoreCall(operation: "add_project", workspace: self, name: name))
    }

    func registering(_ root: String, in project: UUID) throws -> Self {
        try call(CoreCall(operation: "register_worktree", workspace: self, project: project, root: root))
    }

    static func resolveWorktree(_ directory: URL) throws -> String {
        try call(CoreCall(operation: "resolve_worktree", path: directory.path))
    }

}

struct NavigationTab: Codable, Sendable {
    let title: String?
    let directory: String
    let splitDirectory: String?
    var stacked: Bool? = nil

    private enum CodingKeys: String, CodingKey {
        case title, directory, stacked, splitDirectory = "split_directory"
    }
}

struct NavigationEntry: Codable, Sendable, Identifiable {
    let root: String
    let name: String?
    let tabs: [NavigationTab]
    var id: String { root }
}

enum WorkspaceNavigation {
    static func attentionRoots() throws -> [String] {
        try call(CoreCall(operation: "context_attention_roots"))
    }
    static func load() throws -> [NavigationEntry] {
        try call(CoreCall(operation: "navigation_load"))
    }
    static func remember(root: String) throws {
        let _: Bool = try call(CoreCall(operation: "navigation_remember", root: root))
    }
    static func save(root: String, name: String, tabs: [NavigationTab]) throws {
        let _: Bool = try call(CoreCall(operation: "navigation_save", name: name, root: root, navigation_tabs: tabs))
    }
    static func forget(root: String) throws {
        let _: Bool = try call(CoreCall(operation: "navigation_forget", root: root))
    }
}

enum Selection: String, Codable { case commit, path, json, log, attention, review, saved }

struct AgentContext: Codable, Equatable {
    let worktree: String
    let branch: String

    static func load(_ path: String) throws -> Self {
        try call(CoreCall(operation: "agent_context", path: path))
    }

    func arguments(tool: String, task: String) throws -> [String] {
        try call(CoreCall(operation: "agent_args", context: self, tool: tool, task: task))
    }
}

struct AttentionSignal: Decodable {
    let token: String
    let reason: String
    let review: ReviewHandoff?

    static func issue() throws -> String { try call(CoreCall(operation: "attention_token")) }
    static func read(_ request: Request) throws -> Self {
        try call(CoreCall(operation: "attention_signal", request: request))
    }
}

struct ReviewHandoff: Codable, Sendable {
    let worktree: String
    let diagnostic: String?
}

enum ReviewAction: String, Encodable { case diff, diagnostic }

/// The tab and pane model in the core, which both desktops draw. Every
/// reply carries the whole view to draw afterwards.
enum DeckModel {
    struct View: Decodable, Equatable {
        struct Tab: Decodable, Equatable {
            let owner: UInt64
            let split: UInt64?
            let stacked: Bool
            let title: String
            let name: String?
            let preferred: UInt64
            let attention: Bool
        }
        struct Pane: Decodable, Equatable {
            struct Pending: Decodable, Equatable {
                let reason: String
                /// None for a terminal bell, which is not saved in Return.
                let receipt: String?
            }
            let id: UInt64
            let attention_token: String
            let pane_token: String
            let source_id: String
            let directory: String
            let worktree: String?
            let workspace: String
            let agent: String?
            let finished: Bool
            let pending: Pending?
            /// The pane's own title, without the tab's name.
            let title: String
            /// What Return calls this pane, naming its place in a split.
            let return_title: String
            let attention: String?
        }
        let tabs: [Tab]
        let active: UInt64?
        let panes: [Pane]
        /// Workspaces with a live shell, most recently used first.
        let live_roots: [String]

        static let empty = View(tabs: [], active: nil, panes: [], live_roots: [])
    }

    struct Reply<Result: Decodable>: Decodable {
        let result: Result
        let view: View
    }

    /// A `null` result.
    struct Nothing: Decodable {}

    struct Open: Encodable {
        enum Side: String, Encodable { case beside, stacked }
        var directory: String
        var worktree: String? = nil
        var workspace: String? = nil
        var agent: String? = nil
        var split: Side? = nil
    }

    struct Inherited: Decodable {
        let directory: String?
        let worktree: String?
        let workspace: String?
    }

    struct Layout: Decodable {
        struct Tab: Decodable {
            let title: String?
            let directory: String
            let split: String?
            let stacked: Bool
        }
        let tabs: [Tab]
        let skipped: Int
    }

    struct Attention: Decodable {
        let workspace: String
        let source: ContextSource
    }

    struct Next: Decodable {
        let pane: UInt64
        let reason: String
    }

    fileprivate struct PaneDirectory: Encodable {
        let pane: UInt64
        let directory: String
    }

    fileprivate struct Call: Encodable {
        var action: String
        var open: Open? = nil
        var pane: UInt64? = nil
        var forward: Bool? = nil
        var offset: Int? = nil
        var title: String? = nil
        var name: String? = nil
        var pane_token: String? = nil
        var request: Request? = nil
        var receipt: String? = nil
        var workspace: String? = nil
        var context_source: ContextSource? = nil
        var root: String? = nil
        var directories: [PaneDirectory]? = nil
        var entry: NavigationEntry? = nil
        var child_directory: String? = nil
        var away: Bool? = nil
        var code: UInt8? = nil
        var ran_ms: UInt64? = nil
    }

    private static func send<Result: Decodable>(_ request: Call) throws -> Reply<Result> {
        try call(CoreCall(operation: "deck", deck: request))
    }

    static func view() throws -> View { try (send(Call(action: "view")) as Reply<Nothing?>).view }
    static func open(_ open: Open) throws -> Reply<UInt64> { try send(Call(action: "open", open: open)) }
    static func activate(_ pane: UInt64) throws -> View {
        try (send(Call(action: "activate", pane: pane)) as Reply<Bool>).view
    }
    static func close(_ pane: UInt64) throws -> Reply<UInt64?> { try send(Call(action: "close", pane: pane)) }
    static func closeAll() throws -> View { try (send(Call(action: "close_all")) as Reply<Nothing?>).view }
    /// The pane's program is gone; `code` is nil after a signal. The result says whether to close the pane.
    static func ended(_ pane: UInt64, code: UInt8?, ran: TimeInterval) throws -> Reply<Bool> {
        try send(Call(action: "ended", pane: pane, code: code, ran_ms: UInt64(max(0, ran) * 1000)))
    }
    static func cycle(forward: Bool) throws -> UInt64? {
        try (send(Call(action: "cycle", forward: forward)) as Reply<UInt64?>).result
    }
    static func moveTab(_ offset: Int) throws -> Reply<Bool> { try send(Call(action: "move_tab", offset: offset)) }
    static func otherPane() throws -> UInt64? { try (send(Call(action: "other_pane")) as Reply<UInt64?>).result }
    static func setProgramTitle(_ pane: UInt64, _ title: String) throws -> View {
        try (send(Call(action: "set_program_title", pane: pane, title: title)) as Reply<Bool>).view
    }
    static func setTabName(_ pane: UInt64, _ name: String) throws -> View {
        try (send(Call(action: "set_tab_name", pane: pane, name: name)) as Reply<Bool>).view
    }
    static func noteAttention(_ request: Request, receipt: String) throws -> Reply<Attention> {
        try send(Call(action: "note_attention", request: request, receipt: receipt))
    }
    static func dismissAttention(workspace: String, source: ContextSource) throws -> View {
        try (send(Call(action: "dismiss_attention", workspace: workspace, context_source: source))
             as Reply<Nothing?>).view
    }
    static func bell(_ pane: UInt64) throws -> View {
        try (send(Call(action: "bell", pane: pane)) as Reply<Bool>).view
    }
    static func setAway(_ away: Bool) throws -> View {
        try (send(Call(action: "set_away", away: away)) as Reply<Nothing?>).view
    }
    static func nextAttention() throws -> Reply<Next?> { try send(Call(action: "next_attention")) }
    static func workspacePane(_ root: String) throws -> UInt64? {
        try (send(Call(action: "workspace_pane", root: root)) as Reply<UInt64?>).result
    }
    static func previousWorkspacePane() throws -> UInt64? {
        try (send(Call(action: "previous_workspace_pane")) as Reply<UInt64?>).result
    }
    /// The tabs of `root` as a saved layout; `directories` holds each live shell's current directory.
    static func layout(_ root: String, directories: [UInt64: String]) throws -> [NavigationTab] {
        let listed = directories.map { PaneDirectory(pane: $0.key, directory: $0.value) }
        return try (send(Call(action: "layout", root: root, directories: listed)) as Reply<[NavigationTab]>).result
    }
    /// A saved workspace resolved against the file system, refused if it does not fit.
    static func prepareLayout(_ entry: NavigationEntry) throws -> Layout {
        try (send(Call(action: "prepare_layout", entry: entry)) as Reply<Layout>).result
    }
    static func inherit(childDirectory: String?) throws -> Inherited {
        try (send(Call(action: "inherit", child_directory: childDirectory)) as Reply<Inherited>).result
    }
}

/// What is open beside the terminals. The core decides it for both desktops;
/// every reply carries what to draw. `result` is this app's number for a view.
enum SideModel {
    struct Open: Decodable, Equatable {
        enum Kind: String, Decodable { case workshop, plugin, `return`, result }
        let kind: Kind
        let origin: UInt64?
        /// The workspace a Return view is about.
        let workspace: String?
        let result: UInt64?
    }

    struct State: Decodable, Equatable {
        let open: Open?
        /// Changes with every view that opens, also from one to another of its kind.
        let opening: UInt64
        /// A published result that appears when nothing else is open.
        let waiting: UInt64?
        /// The pane to go back to after closing a view.
        let back: UInt64?
        let message: String?

        static let closed = State(open: nil, opening: 0, waiting: nil, back: nil, message: nil)
    }

    fileprivate struct Call: Encodable {
        var action: String
        var result: UInt64? = nil
        var title: String? = nil
        var pane_token: String? = nil
        var pane: UInt64? = nil
    }

    private static func send(_ request: Call) throws -> State {
        try call(CoreCall(operation: "side", side: request))
    }

    /// A tool published a result, from the pane `paneToken` names.
    static func publish(_ result: UInt64, title: String, paneToken: String?) throws -> State {
        try send(Call(action: "publish", result: result, title: title, pane_token: paneToken))
    }
    /// The person asked for a result.
    static func show(_ result: UInt64, title: String, from pane: UInt64?) throws -> State {
        try send(Call(action: "show", result: result, title: title, pane: pane))
    }
    static func openWorkshop() throws -> State { try send(Call(action: "open_workshop")) }
    static func openPlugin(from pane: UInt64?) throws -> State { try send(Call(action: "open_plugin", pane: pane)) }
    static func openReturn() throws -> State { try send(Call(action: "open_return")) }
    static func close() throws -> State { try send(Call(action: "close")) }
    static func workspaceChanged() throws -> State { try send(Call(action: "workspace_changed")) }
}

struct Request: Codable {
    var version = 1
    var kind: Selection
    var value: String
    var directory: String?
    var pane: String? = nil
}

private struct TransportAction: Encodable {
    let action: String
    var ticket: UInt64? = nil
    var error: String? = nil
    var directory: String? = nil
    var request: Request? = nil

    var call: CoreCall { CoreCall(operation: "transport", transport: self) }
}

enum LocalTransport {
    enum Delivery: Decodable {
        case publication(ticket: UInt64, request: Result<Request, Error>)
        case stopped(String)

        private enum Key: String, CodingKey { case ticket, request, stopped }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: Key.self)
            if let reason = try fields.decodeIfPresent(String.self, forKey: .stopped) {
                self = .stopped(reason)
            } else {
                let ticket = try fields.decode(UInt64.self, forKey: .ticket)
                // Keep the ticket even when this version of Swift cannot read the request.
                self = .publication(ticket: ticket, request: Result { try fields.decode(Request.self, forKey: .request) })
            }
        }
    }

    static func checkDesktopLaunch() throws {
        let _: Bool = try call(CoreCall(operation: "check_desktop_launch"))
    }

    static func directory() throws -> URL {
        let path: String = try call(CoreCall(operation: "data_directory"))
        return URL(fileURLWithPath: path, isDirectory: true)
    }

    static func bind() throws -> Int {
        try call(TransportAction(action: "bind").call)
    }

    static func next() throws -> Delivery {
        try call(TransportAction(action: "next").call)
    }

    static func reply(_ ticket: UInt64, error: String?) throws {
        let _: Bool = try call(TransportAction(action: "reply", ticket: ticket, error: error).call)
    }

    static func publish(_ request: Request, directory: URL) throws {
        let _: Bool = try call(TransportAction(action: "publish", directory: directory.path, request: request).call)
    }

    static func raiseOpenFileLimit() throws -> UInt64 {
        try call(TransportAction(action: "raise_open_file_limit").call)
    }
}

struct ViewData: Codable, Sendable {
    let title: String
    let text: String
    let tree: JSONNode?
}

enum ContextKind: String, Codable, Sendable {
    case publication, attention, note, question, decision, bookmark
    case terminalExit = "terminal_exit"
}

struct ContextSource: Codable, Sendable {
    let terminal: String
    let receipt: String?
}

enum ContextAction: Encodable, Sendable {
    case checkpoint(through: UInt64, revision: String?, changes: WorktreeChanges?)
    case saveNote(id: UInt64?, kind: ContextKind, text: String)
    case removeNote(id: UInt64)
    case dismissAttention(id: UInt64)
    case clear

    private enum Key: String, CodingKey { case operation, through, revision, changes, id, kind, text }

    func encode(to encoder: Encoder) throws {
        var output = encoder.container(keyedBy: Key.self)
        switch self {
        case let .checkpoint(through, revision, changes):
            try output.encode("checkpoint", forKey: .operation)
            try output.encode(through, forKey: .through)
            try output.encodeIfPresent(revision, forKey: .revision)
            try output.encodeIfPresent(changes, forKey: .changes)
        case let .saveNote(id, kind, text):
            try output.encode("save_note", forKey: .operation)
            try output.encodeIfPresent(id, forKey: .id)
            try output.encode(kind, forKey: .kind)
            try output.encode(text, forKey: .text)
        case let .removeNote(id):
            try output.encode("remove_note", forKey: .operation)
            try output.encode(id, forKey: .id)
        case let .dismissAttention(id):
            try output.encode("dismiss_attention", forKey: .operation)
            try output.encode(id, forKey: .id)
        case .clear:
            try output.encode("clear", forKey: .operation)
        }
    }
}

struct WorktreeChanges: Codable, Equatable, Sendable {
    let staged: Int
    let unstaged: Int
    let untracked: Int
    let conflicted: Int

    var summary: String {
        "\(staged) staged, \(unstaged) unstaged, \(untracked) untracked, \(conflicted) conflicted"
    }
}

struct ContextSnapshot: Decodable, Sendable {
    struct Group: Decodable, Sendable { let kind: String; let title: String; let records: [UInt64] }
    struct Checkpoint: Decodable, Sendable {
        let through: UInt64
        let timestamp: UInt64
        let revision: String?
        let changes: WorktreeChanges?
    }

    struct Record: Decodable, Sendable, Identifiable {
        let id: UInt64
        let timestamp: UInt64
        let kind: ContextKind
        let text: String
        let outstanding: Bool
        let hasEvidence: Bool
        let source: ContextSource?
        let review: ReviewHandoff?

        private enum CodingKeys: String, CodingKey {
            case id, timestamp, kind, text, outstanding, source, review, hasEvidence = "has_evidence"
        }
    }

    let through: UInt64
    let checkpoint: Checkpoint?
    let revision: String?
    let revisionStatus: String
    let changes: WorktreeChanges?
    let records: [Record]
    let groups: [Group]
    let historyTrimmed: Bool
    let reviewDiagnostics: [UInt64]?

    private enum CodingKeys: String, CodingKey {
        case through, checkpoint, revision, changes, records, groups
        case revisionStatus = "revision_status", historyTrimmed = "history_trimmed"
        case reviewDiagnostics = "review_diagnostics"
    }

    var markReviewed: ContextAction { .checkpoint(through: through, revision: revision, changes: changes) }

    static func load(workspace: String) throws -> Self {
        try call(CoreCall(operation: "context_snapshot", root: workspace))
    }
    static func change(workspace: String, action: ContextAction) throws {
        let _: Bool = try call(CoreCall(operation: "context_change", root: workspace, context_action: action))
    }
    static func recordPublication(workspace: String, view: ViewData, source: ContextSource? = nil) throws {
        let _: Bool = try call(CoreCall(operation: "context_publication", root: workspace, context_view: view, context_source: source))
    }
    static func recordAttention(workspace: String, reason: String, source: ContextSource? = nil,
                                review: ReviewHandoff? = nil) throws {
        let _: Bool = try call(CoreCall(operation: "context_attention", root: workspace, context_source: source,
                                       reason: reason, context_review: review))
    }
    static func recordTerminalExit(workspace: String, code: UInt8?) throws {
        let _: Bool = try call(CoreCall(operation: "context_terminal_exit", root: workspace, exit_code: code))
    }
    static func evidence(workspace: String, id: UInt64) throws -> ViewData {
        try call(CoreCall(operation: "context_evidence", root: workspace, record_id: id))
    }
    static func reviewView(workspace: String, id: UInt64, action: ReviewAction) throws -> ViewData {
        try call(CoreCall(operation: "context_review_view", root: workspace, record_id: id, context_review_action: action))
    }
}

/// Window colours derived by the shared core from the terminal theme.
struct CoreChrome: Decodable, Equatable, Sendable {
    let dark: Bool
    let ground: UInt32
    let raised: UInt32
    let rule: UInt32
    let text: UInt32
    let detail: UInt32
    let focus: UInt32
    let attention: UInt32
    /// Graph lanes by tone, and the mark tones that are not chrome roles.
    let lanes: [UInt32]
    let good: UInt32
    let warn: UInt32
    let accent: UInt32
}

/// A resolved terminal theme. The table lives in rust/theme.rs so both desktops agree.
struct CorePalette: Decodable, Equatable, Sendable {
    let foreground: UInt32
    let background: UInt32
    let selection: UInt32
    let cursor: UInt32
    let cursorText: UInt32
    let ansi: [UInt32]
    let chrome: CoreChrome

    private enum CodingKeys: String, CodingKey {
        case foreground, background, selection, cursor, ansi, chrome
        case cursorText = "cursor_text"
    }
}

struct RepositoryEntry: Decodable, Identifiable, Equatable, Sendable {
    enum Source: String, Decodable, Sendable {
        case live, saved, recent, registered, project

        var label: String {
            switch self {
            case .live: "Open in a shell"
            case .saved: "Saved workspace"
            case .recent: "Recent"
            case .registered: "Workshop"
            case .project: "Projects folder"
            }
        }
    }

    let root: String
    let name: String
    let branch: String?
    let source: Source
    var id: String { root }

    /// The path with the home folder shortened, for display only.
    var displayRoot: String { displayPath(root) }
}

/// A path for display only, with the home folder shortened to "~" the way
/// the shell's prompt shows it: `HOME` when it is an absolute path, otherwise
/// the account's home.
func displayPath(_ path: String) -> String {
    let environment = ProcessInfo.processInfo.environment["HOME"].flatMap { $0.hasPrefix("/") ? $0 : nil }
    var home = environment ?? NSHomeDirectory()
    while home.count > 1 && home.hasSuffix("/") { home.removeLast() }
    guard home.count > 1 else { return path }
    if path == home { return "~" }
    return path.hasPrefix(home + "/") ? "~" + path.dropFirst(home.count) : path
}

enum TerminalTheme: String, Codable, CaseIterable, Sendable {
    case kajo, light, dark
}

enum TerminalCursor: String, Codable, CaseIterable, Sendable {
    case system, block, bar, underline
}

struct TerminalColors: Codable, Equatable, Sendable {
    let foreground: String?
    let background: String?
    let selection: String?
    let ansi: [String]?
}

struct TerminalPreferences: Codable, Equatable, Sendable {
    var fontFamily: String?
    var fontSize: Double
    var theme: TerminalTheme
    var scrollbackLines: UInt32
    var shell: String?
    var cursor: TerminalCursor = .system
    var colors: TerminalColors? = nil
    var lineSpacing: Double = 1

    static let defaults = Self(fontFamily: nil, fontSize: 13, theme: .kajo, scrollbackLines: 10_000, shell: nil)

    private enum CodingKeys: String, CodingKey {
        case theme, shell, cursor, colors
        case lineSpacing = "line_spacing"
        case fontFamily = "font_family", fontSize = "font_size", scrollbackLines = "scrollback_lines"
    }

    static func load() throws -> Self { try call(CoreCall(operation: "load_preferences")) }
    /// Terminal and window colours, resolved by the shared core for both desktops.
    func palette() throws -> CorePalette { try call(CoreCall(operation: "resolve_palette", preferences: self)) }
    func save() throws {
        let _: Bool = try call(CoreCall(operation: "save_preferences", preferences: self))
    }
}

struct WorkSessionRow: Decodable, Identifiable {
    let id: String
    let pid: Int32
    let agent: [String]
    let worktree: String
    let branch: String?
    let intent: String?
    let scope: [String]
    let started_at: UInt64
    let liveness: String
    let pid_check: String

    var state: String {
        if liveness == "stale" { return "Stale" }
        if liveness == "active" && pid_check == "alive" { return "Live" }
        return "Unverified"
    }
}

struct WorkSessionReport: Decodable {
    let sessions: [WorkSessionRow]
    let notices: [String]
    let partial: Bool
}

final class JSONNode: Codable, Sendable {
    private enum CodingKeys: String, CodingKey { case key, value, children }
    let id = UUID()
    let key: String
    let value: String
    let children: [JSONNode]
}

enum Inspector {
    static func workSessions(_ executable: String, worktrees: [String]) throws -> WorkSessionReport {
        try call(CoreCall(operation: "work_sessions", executable: executable, worktrees: worktrees))
    }

    static func preview(_ path: String, reference: String? = nil) throws -> ViewData {
        try call(CoreCall(operation: "preview_file", path: path, reference: reference))
    }

    static func inspect(_ request: Request) throws -> ViewData {
        try call(CoreCall(operation: "inspect", request: request))
    }

    static func changes(_ path: String) throws -> ViewData {
        try call(CoreCall(operation: "worktree_changes", path: path))
    }
}
