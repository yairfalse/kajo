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
    var manifest: PluginManifest? = nil
    var arguments: [String]? = nil
    var plugin_context: PluginCommand.Context? = nil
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

struct PluginManifest: Codable {
    let version: UInt32
    let id: String
    let label: String
    let executable: String
    let arguments: [String]?
    let output: String?
    let commands: [PluginCommand]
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
}

struct PluginReply: Decodable {
    struct Row: Decodable {
        struct Action: Decodable {
            let command: String
            let label: String
            let input: PluginValue
        }
        let group: String
        let label: String
        let detail: String
        let lanes: [String]?
        let actions: [Action]
    }
    let title: String
    let text: String
    let rows: [Row]
}

struct PluginImport: Decodable {
    let manifest: PluginManifest
    let summary: String
}

enum Plugins {
    static func load() throws -> [PluginManifest] { try call(CoreCall(operation: "plugins")) }
    static func bindings() throws -> [String: String] { try call(CoreCall(operation: "load_bindings")) }
    static func save(_ bindings: [String: String]) throws {
        let _: Bool = try call(CoreCall(operation: "save_bindings", bindings: bindings))
    }
    static func run(_ manifest: PluginManifest, _ command: String, path: String?, input: PluginValue, confirmed: Bool, ticket: String) throws -> PluginReply {
        try call(CoreCall(operation: "plugin_invoke", path: path, command: command,
                          input: input, confirmed: confirmed, ticket: ticket, manifest: manifest))
    }
    static func cancel(_ ticket: String) {
        let _: Bool? = try? call(CoreCall(operation: "plugin_cancel", ticket: ticket))
    }
    static func preview(_ path: String) throws -> PluginImport {
        try call(CoreCall(operation: "plugin_preview", path: path))
    }
    static func register(_ manifest: PluginManifest) throws {
        let _: Bool = try call(CoreCall(operation: "plugin_register", manifest: manifest))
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

enum Selection: String, Codable { case commit, path, json, attention }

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

    static func issue() throws -> String { try call(CoreCall(operation: "attention_token")) }
    static func read(_ request: Request) throws -> Self {
        try call(CoreCall(operation: "attention_signal", request: request))
    }
}

struct Request: Codable {
    var version = 1
    var kind: Selection
    var value: String
    var directory: String?
    var pane: String? = nil
}

struct ViewData: Decodable {
    let title: String
    let text: String
    let tree: JSONNode?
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

final class JSONNode: Decodable {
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

    static func tool(_ name: String, executable: String, directory: String) throws -> ViewData {
        try call(CoreCall(operation: "tool_view", path: directory, tool: name, executable: executable))
    }
    static func inspect(_ request: Request) throws -> ViewData {
        try call(CoreCall(operation: "inspect", request: request))
    }

    static func changes(_ path: String) throws -> ViewData {
        try call(CoreCall(operation: "worktree_changes", path: path))
    }
}
