import Foundation

struct KajoError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

func readBounded(_ handle: FileHandle, limit: Int) throws -> Data {
    var output = Data()
    while output.count <= limit {
        guard let chunk = try handle.read(upToCount: min(8192, limit + 1 - output.count)), !chunk.isEmpty else { break }
        output.append(chunk)
    }
    return output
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
        do {
            let workspace = try JSONDecoder().decode(Self.self, from: Data(contentsOf: file))
            guard workspace.version == 1 else { throw KajoError("Unsupported workspace version.") }
            return workspace
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return Workspace()
        }
    }

    func save(to file: URL) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        try encoder.encode(self).write(to: file, options: .atomic)
    }
}

enum Selection: String, Codable { case commit, path, json }

struct Request: Codable {
    var version = 1
    var kind: Selection
    var value: String
    var directory: String?
}

struct ViewData {
    let title: String
    let text: String
    var tree: JSONNode? = nil
}

final class JSONNode {
    let id = UUID()
    let key: String
    let value: String
    let children: [JSONNode]

    init(_ key: String, _ object: Any, budget: inout Int, depth: Int = 0) throws {
        guard budget > 0, depth <= 64 else { throw KajoError("JSON exceeds the inspector's size or depth limit.") }
        budget -= 1
        self.key = key
        switch object {
        case let dictionary as [String: Any]:
            value = "Object (\(dictionary.count))"
            children = try dictionary.sorted { $0.key < $1.key }.map {
                try JSONNode($0.key, $0.value, budget: &budget, depth: depth + 1)
            }
        case let array as [Any]:
            value = "Array (\(array.count))"
            children = try array.enumerated().map {
                try JSONNode(String($0.offset), $0.element, budget: &budget, depth: depth + 1)
            }
        case let string as String:
            value = string
            children = []
        default:
            value = (try? JSONSerialization.data(withJSONObject: object, options: .fragmentsAllowed))
                .map { String(decoding: $0, as: UTF8.self) } ?? "Unrepresentable value"
            children = []
        }
    }
}

enum Inspector {
    static let outputLimit = 512 * 1024

    static func inspect(_ request: Request) throws -> ViewData {
        guard request.version == 1 else { throw KajoError("Unsupported protocol version.") }
        guard request.value.utf8.count <= outputLimit else { throw KajoError("Selection is too large.") }
        switch request.kind {
        case .json:
            let data = Data(request.value.utf8)
            let value = try JSONSerialization.jsonObject(with: data, options: .fragmentsAllowed)
            var budget = 10_000
            return ViewData(title: "JSON", text: "", tree: try JSONNode("$", value, budget: &budget))
        case .commit:
            guard let directory = request.directory, directory.hasPrefix("/") else {
                throw KajoError("Choose the repository containing the commit.")
            }
            let hash = request.value.trimmingCharacters(in: .whitespacesAndNewlines)
            guard (7...64).contains(hash.utf8.count), isHex(hash) else {
                throw KajoError("Select a hexadecimal commit ID (at least seven digits).")
            }
            // --disambiguate searches object IDs, not branch names that happen to look hexadecimal.
            let result = try Git.read(in: directory, ["rev-parse", "--disambiguate=\(hash.lowercased())"])
            let oid = result.text.trimmingCharacters(in: .newlines)
            guard [40, 64].contains(oid.utf8.count), isHex(oid) else {
                throw KajoError("No unique Git object matches this ID in the selected repository.")
            }
            let type = try Git.read(in: directory, ["cat-file", "-t", oid])
            guard type.text == "commit\n" else { throw KajoError("The selected object is not a Git commit.") }
            let show = try Git.read(in: directory, ["show", "--no-color", "--no-ext-diff", "--no-textconv",
                "--no-notes", "--decorate=short", "--format=%H%d%nAuthor: %an <%ae>%nDate: %aI%nParents: %P%n%n%s%n%b",
                "--diff-merges=first-parent", "--stat", "--patch", oid, "--"])
            return ViewData(title: "Commit \(oid)", text: "Repository context: \(directory)\n\n" + show.text)
        case .path:
            let path = request.value.trimmingCharacters(in: .newlines)
            guard !path.isEmpty, !path.contains("\0") else { throw KajoError("Select a valid path.") }
            let url: URL
            if path.hasPrefix("/") {
                url = URL(fileURLWithPath: path)
            } else {
                guard let directory = request.directory, directory.hasPrefix("/") else {
                    throw KajoError("Relative paths need an explicit local directory.")
                }
                url = URL(fileURLWithPath: directory, isDirectory: true).appendingPathComponent(path)
            }
            let resolved = url.resolvingSymlinksInPath().standardizedFileURL
            let attributes = try FileManager.default.attributesOfItem(atPath: resolved.path)
            let type = (attributes[.type] as? FileAttributeType)?.rawValue ?? "Unknown"
            let size = (attributes[.size] as? NSNumber)?.stringValue ?? "Unknown"
            return ViewData(title: "Path", text: "\(resolved.path)\n\nType: \(type)\nSize in bytes: \(size)")
        }
    }

    private static func isHex(_ text: String) -> Bool {
        text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) || (65...70).contains($0) }
    }
}

enum Git {
    static func read(in directory: String, _ arguments: [String]) throws -> (text: String, truncated: Bool) {
        let task = Process()
        let pipe = Pipe()
        task.executableURL = URL(fileURLWithPath: "/usr/bin/git")
        task.arguments = ["--no-pager", "--no-replace-objects", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-C", directory] + arguments
        var environment = ProcessInfo.processInfo.environment.filter { !$0.key.hasPrefix("GIT_") }
        environment["GIT_TERMINAL_PROMPT"] = "0"
        environment["GIT_NO_LAZY_FETCH"] = "1"
        environment["GIT_OPTIONAL_LOCKS"] = "0"
        environment["GIT_CONFIG_GLOBAL"] = "/dev/null"
        environment["GIT_CONFIG_NOSYSTEM"] = "1"
        task.environment = environment
        task.standardInput = FileHandle.nullDevice
        task.standardOutput = pipe
        task.standardError = pipe
        try task.run()
        defer {
            try? pipe.fileHandleForReading.close()
            if task.isRunning { task.terminate() }
            task.waitUntilExit()
        }
        // Read one byte beyond the limit to distinguish exact-size output from truncation.
        let output = try readBounded(pipe.fileHandleForReading, limit: Inspector.outputLimit)
        let truncated = output.count > Inspector.outputLimit
        if truncated, task.isRunning { task.terminate() }
        try pipe.fileHandleForReading.close()
        task.waitUntilExit()
        let text = String(decoding: output.prefix(Inspector.outputLimit), as: UTF8.self)
        guard truncated || task.terminationStatus == 0 else {
            throw KajoError(text.isEmpty ? "Git could not resolve the selection." : text)
        }
        return (text + (truncated ? "\n\n[Output truncated]\n" : ""), truncated)
    }
}
