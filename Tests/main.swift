import Darwin
import Foundation

func require(_ condition: @autoclosure () -> Bool, _ message: String) throws {
    if !condition() { throw KajoError(message) }
}

func rejects(_ message: String, _ body: () throws -> Void) throws {
    do { try body() } catch { return }
    throw KajoError(message)
}

func withTestDirectory(_ body: (URL) throws -> Void) throws {
    let dir = try LocalTransport.directory(environment: ["KAJO_DATA_DIR": "/tmp/kajo-test-\(UUID().uuidString)"])
    defer { try? FileManager.default.removeItem(at: dir) }
    try body(dir)
}

func gitFixture(in dir: URL, _ arguments: [String]) throws -> String {
    let task = Process()
    let pipe = Pipe()
    task.executableURL = URL(fileURLWithPath: "/usr/bin/git")
    task.arguments = ["-c", "core.hooksPath=/dev/null", "-C", dir.path] + arguments
    task.environment = ProcessInfo.processInfo.environment.filter { !$0.key.hasPrefix("GIT_") }
    task.standardOutput = pipe
    task.standardError = pipe
    try task.run()
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    task.waitUntilExit()
    let text = String(decoding: data, as: UTF8.self)
    try require(task.terminationStatus == 0, "Could not prepare Git fixture: \(text)")
    return text
}

func makeRepository(in dir: URL) throws -> String {
    _ = try gitFixture(in: dir, ["init", "-q"])
    let source = dir.appendingPathComponent("hello.txt")
    try Data("Hello from a real worktree.\n".utf8).write(to: source)
    _ = try gitFixture(in: dir, ["add", "--", source.lastPathComponent])
    _ = try gitFixture(in: dir, ["-c", "user.name=Workshop", "-c", "user.email=workshop@example.invalid",
                                    "-c", "commit.gpgsign=false", "commit", "-m", "Test the instrument"])
    return try gitFixture(in: dir, ["rev-parse", "HEAD"]).trimmingCharacters(in: .newlines)
}

func verifyPluginBridge(in dir: URL, commit: String) throws {
    let previous = ProcessInfo.processInfo.environment["KAJO_DATA_DIR"]
    setenv("KAJO_DATA_DIR", dir.path, 1)
    defer {
        if let previous { setenv("KAJO_DATA_DIR", previous, 1) }
        else { unsetenv("KAJO_DATA_DIR") }
    }
    let providers = try Plugins.load()
    guard let git = providers.first(where: { $0.id == "kajo.git" }) else {
        throw KajoError("Could not load the bundled Git provider")
    }
    let history = try Plugins.run(git, "history", path: dir.path, input: .null, confirmed: false, ticket: "mac-history")
    try require(history.rows.first?.lanes?.first?.contains("*") == true, "Git history lost its graph lanes across the Swift bridge")
    guard let action = history.rows.first?.actions.first else { throw KajoError("Git history did not produce a commit action") }
    let view = try Plugins.run(git, action.command, path: dir.path, input: action.input, confirmed: false, ticket: "mac-commit")
    try require(view.title.contains(commit) && view.text.contains("+Hello from a real worktree."), "Git plugin bridge lost the commit or patch")
    try Plugins.save(["kajo.git.history": "⌘J"])
    let restored = try Plugins.bindings()
    try require(restored["kajo.git.history"] == "⌘J", "The Git shortcut was not restored")
    print("PASS Swift-to-Rust plugin bridge, real Git history and diff, and shortcut persistence")

    let source = dir.appendingPathComponent("provider.json")
    try Data(#"{"version":1,"id":"preview-test","label":"Preview Test","executable":"/bin/echo","arguments":["reviewed argument"],"output":"text","commands":[{"id":"show","label":"Show Preview"}]}"#.utf8).write(to: source)
    let preview = try Plugins.preview(source.path)
    try require(preview.summary.contains("reviewed argument") &&
                !FileManager.default.fileExists(atPath: dir.appendingPathComponent("plugins.json").path),
                "Preview omitted the arguments or saved before confirmation")
    try Data("{".utf8).write(to: source)
    try Plugins.register(preview.manifest)
    let output = try Plugins.run(preview.manifest, "show", path: nil, input: .null,
                                 confirmed: false, ticket: "mac-preview")
    try require(output.text == "reviewed argument\n", "Registration did not use the reviewed manifest")
    try Plugins.remove("preview-test")
    try rejects("A removed plugin still ran from its old registration") {
        _ = try Plugins.run(preview.manifest, "show", path: nil, input: .null,
                            confirmed: true, ticket: "mac-removed")
    }
    let marker = dir.appendingPathComponent("replacement-ran")
    let reviewed = preview.manifest
    let replacement = PluginManifest(version: reviewed.version, id: reviewed.id, label: reviewed.label,
                                     executable: "/usr/bin/touch", arguments: [marker.path],
                                     output: reviewed.output, commands: reviewed.commands)
    try Plugins.register(replacement)
    try rejects("A replacement plugin ran under a stale registration") {
        _ = try Plugins.run(preview.manifest, "show", path: nil, input: .null,
                            confirmed: true, ticket: "mac-replaced")
    }
    try require(!FileManager.default.fileExists(atPath: marker.path), "Checking a stale command ran its replacement")
    try Plugins.remove("preview-test")
    print("PASS Swift import registered the reviewed snapshot, not the edited file")
    print("PASS Removed or replaced plugin registrations cannot run from a stale action")
}

func verify(in dir: URL, coreOnly: Bool) throws {
    try rejects("A relative data directory was accepted") {
        _ = try LocalTransport.directory(environment: ["KAJO_DATA_DIR": "relative"])
    }
    let unsafe = dir.appendingPathComponent("unsafe", isDirectory: true)
    try FileManager.default.createDirectory(at: unsafe, withIntermediateDirectories: false)
    try require(chmod(unsafe.path, 0o755) == 0, "Could not prepare unsafe directory test")
    try rejects("A data directory accessible by others was accepted") {
        _ = try LocalTransport.directory(environment: ["KAJO_DATA_DIR": unsafe.path])
    }
    let linked = dir.appendingPathComponent("link", isDirectory: true)
    try FileManager.default.createSymbolicLink(at: linked, withDestinationURL: dir)
    try rejects("A symlink was accepted as the data directory") {
        _ = try LocalTransport.directory(environment: ["KAJO_DATA_DIR": linked.path])
    }
    print("PASS explicit, owner-only data directory")

    let storage = dir.appendingPathComponent("workspace.json")
    var workspace = try Workspace.load(from: storage)
    try require(workspace.projects.isEmpty, "Missing workspace should start empty")
    workspace.projects = [Project(name: "workshop", repositories: [dir.path])]
    try workspace.save(to: storage)
    let reread = try Workspace.load(from: storage)
    try require(reread == workspace, "Workspace identities and paths were not restored")
    try Data("{bad json".utf8).write(to: storage)
    try rejects("A corrupt workspace must not become empty") { _ = try Workspace.load(from: storage) }
    print("PASS workspace round-trip and corruption")

    let oid = try makeRepository(in: dir)
    let request = Request(kind: .commit, value: String(oid.prefix(8)), directory: dir.path)
    let commit = try Inspector.inspect(request)
    try require(commit.title.contains(oid) && commit.text.contains("Workshop") &&
                commit.text.contains("+Hello from a real worktree."), "Commit inspector lost identity, author or diff")
    try rejects("Untrusted Git option was accepted") {
        _ = try Inspector.inspect(Request(kind: .commit, value: "--help", directory: dir.path))
    }
    try rejects("A commit without a repository was accepted") {
        _ = try Inspector.inspect(Request(kind: .commit, value: oid))
    }
    _ = try gitFixture(in: dir, ["branch", "deadbee"])
    try rejects("A hexadecimal branch name was mistaken for a commit ID") {
        _ = try Inspector.inspect(Request(kind: .commit, value: "deadbee", directory: dir.path))
    }
    let file = try Inspector.inspect(Request(kind: .path, value: "hello.txt", directory: dir.path))
    try require(file.text.contains("hello.txt") && file.text.contains("Size in bytes: 28"), "Path inspector missed file metadata")
    print("PASS real Git commit, context, and file inspection")
    try verifyPluginBridge(in: dir, commit: oid)

    let tree = try Inspector.inspect(Request(kind: .json, value: #"{"payload":[42,true,null]}"#))
    try require(tree.tree?.children.first?.children.map(\.value) == ["42", "true", "null"], "Structured view lost JSON types")
    try rejects("Invalid JSON was accepted") { _ = try Inspector.inspect(Request(kind: .json, value: "{")) }
    try rejects("Unbounded JSON tree was accepted") {
        _ = try Inspector.inspect(Request(kind: .json, value: "[" + String(repeating: "0,", count: 10_000) + "0]"))
    }
    try rejects("Unsupported protocol version was accepted") {
        _ = try Inspector.inspect(Request(version: 2, kind: .json, value: "null"))
    }
    print("PASS JSON tree and validation")

    var pair = [Int32](repeating: -1, count: 2)
    try require(socketpair(AF_UNIX, SOCK_STREAM, 0, &pair) == 0, "Could not create socket pair")
    defer { pair.forEach { close($0) } }
    try LocalTransport.configure(pair[0])
    try LocalTransport.configure(pair[1])
    try LocalTransport.checkPeer(pair[1])
    try LocalTransport.writeFrame(pair[0], Request(kind: .json, value: "[\n1\n]"))
    let decoded = try LocalTransport.readFrame(pair[1], Request.self)
    try require(decoded.value == "[\n1\n]", "Embedded newlines broke frame decoding")
    try rejects("Oversized frame was sent") {
        try LocalTransport.writeFrame(pair[0], Request(kind: .json, value: String(repeating: "x", count: LocalTransport.frameLimit + 1)))
    }
    print("PASS same-user credentials, framing, and frame bound")

    try LocalTransport.writeFrame(pair[0], request)
    try LocalServer.handle(pair[1]) { _ = try Inspector.inspect($0) }
    let valid = try LocalTransport.readFrame(pair[0], Reply.self)
    try require(valid.error == nil && valid.version == 1, "Server did not acknowledge a valid inspection")
    try LocalTransport.writeFrame(pair[0], Request(kind: .json, value: "bad json"))
    try LocalServer.handle(pair[1]) { _ = try Inspector.inspect($0) }
    let invalid = try LocalTransport.readFrame(pair[0], Reply.self)
    try require(invalid.error != nil, "Server accepted invalid publisher data")
    print("PASS handler validates and acknowledges real requests")

    if coreOnly { return }

    let server = try LocalServer(directory: dir)
    server.serve { _ = try Inspector.inspect($0) }
    let reply = try LocalTransport.call(request, directory: dir)
    try require(reply.error == nil && reply.version == 1, "Real server did not acknowledge valid Git inspection")
    let badReply = try LocalTransport.call(Request(kind: .json, value: "bad json"), directory: dir)
    try require(badReply.error != nil, "Real server acknowledged invalid publisher data")
    try rejects("Two servers acquired the same socket") { _ = try LocalServer(directory: dir) }
    print("PASS real Unix socket publication, invalid data, and instance exclusion")
}

func verifyDesktop(appExecutable: URL, cliExecutable: URL, in dir: URL) throws {
    let oid = try makeRepository(in: dir)
    var environment = ProcessInfo.processInfo.environment
    environment["KAJO_DATA_DIR"] = dir.path
    environment["KAJO_ATTENTION_TOKEN"] = String(repeating: "0", count: 32)
    environment["ZDOTDIR"] = dir.path
    environment["SHELL"] = "/bin/zsh"
    let shellMarker = dir.appendingPathComponent("shell-ready")
    environment["KAJO_DESKTOP_TEST_SHELL_MARKER"] = shellMarker.path
    let startup = #"[[ -t 0 && -t 1 ]] && print -r -- "$PWD" > "$KAJO_DESKTOP_TEST_SHELL_MARKER""#
    try Data((startup + "\n").utf8).write(to: dir.appendingPathComponent(".zshrc"))

    func launch(_ executable: URL, _ args: [String], input: FileHandle = .nullDevice) throws -> Process {
        let process = Process()
        process.executableURL = executable
        process.arguments = args
        process.environment = environment
        process.standardInput = input
        try process.run()
        return process
    }

    func wait(upTo seconds: Double, for predicate: () -> Bool) -> Bool {
        let deadline = ProcessInfo.processInfo.systemUptime + seconds
        while !predicate() {
            if ProcessInfo.processInfo.systemUptime >= deadline { return false }
            Thread.sleep(forTimeInterval: 0.02)
        }
        return true
    }

    func stop(_ process: Process) {
        if process.isRunning { process.terminate() }
        if !wait(upTo: 2, for: { !process.isRunning }) { kill(process.processIdentifier, SIGKILL) }
        process.waitUntilExit()
    }

    environment["KAJO_GIT_PROBE_ROOT"] = dir.path
    let gitProbe = try launch(appExecutable, ["--git-review-probe"])
    environment.removeValue(forKey: "KAJO_GIT_PROBE_ROOT")
    defer { stop(gitProbe) }
    try require(wait(upTo: 25, for: { !gitProbe.isRunning }), "Git review probe timed out")
    try require(gitProbe.terminationReason == .exit && gitProbe.terminationStatus == 0, "Git review probe failed")

    let app = try launch(appExecutable, [])
    defer { stop(app) }
    let socket = dir.appendingPathComponent("socket").path
    let ready = wait(upTo: 10) {
        if !app.isRunning { return true }
        guard FileManager.default.fileExists(atPath: socket),
              let reply = try? LocalTransport.call(Request(kind: .json, value: "null"), directory: dir) else {
            return false
        }
        return reply.version == 1 && reply.error == nil
    }
    guard app.isRunning else {
        let kind = app.terminationReason == .uncaughtSignal ? "signal" : "status"
        throw KajoError("Kajo exited before opening its socket (\(kind) \(app.terminationStatus)). Run this check from a macOS desktop terminal.")
    }
    try require(ready, "Kajo did not acknowledge a request on the isolated socket")
    try require(wait(upTo: 8) {
        guard let text = try? String(contentsOf: shellMarker, encoding: .utf8) else { return false }
        return text.trimmingCharacters(in: .newlines) == NSHomeDirectory()
    }, "Normal Kajo launch did not open an interactive shell in the home directory")

    func publish(_ args: [String], input: String = "", expectedStatus: Int32 = 0) throws {
        let file = dir.appendingPathComponent("stdin")
        try Data(input.utf8).write(to: file)
        let stdin = try FileHandle(forReadingFrom: file)
        defer { try? stdin.close() }
        let publisher = try launch(cliExecutable, args, input: stdin)
        defer { stop(publisher) }
        try require(wait(upTo: 8, for: { !publisher.isRunning }), "CLI timed out: \(args.joined(separator: " "))")
        try require(publisher.terminationReason == .exit && publisher.terminationStatus == expectedStatus,
                    "CLI did not return exit \(expectedStatus): \(args.joined(separator: " "))")
    }

    try publish(["view", "json"], input: #"{"source":"desktop-smoke","runs":[1,2]}"#)
    try publish(["view", "json"], input: "{", expectedStatus: 1)
    try publish(["inspect", "commit", String(oid.prefix(8)), dir.path])
    try publish(["attention", "Synthetic forged attention"], expectedStatus: 1)
    print("PASS built app acknowledged JSON and Git and rejected malformed JSON and forged attention")
}

do {
    let args = Array(CommandLine.arguments.dropFirst())
    switch args.first {
    case nil: try withTestDirectory { try verify(in: $0, coreOnly: false) }
    case "--core-only" where args.count == 1: try withTestDirectory { try verify(in: $0, coreOnly: true) }
    case "--desktop" where args.count == 3:
        try withTestDirectory { try verifyDesktop(appExecutable: URL(fileURLWithPath: args[1]),
                                                  cliExecutable: URL(fileURLWithPath: args[2]), in: $0) }
    default: throw KajoError("Usage: kajo-tests [--core-only | --desktop APP_EXECUTABLE CLI_EXECUTABLE]")
    }
}
catch {
    FileHandle.standardError.write(Data("FAIL: \(error.localizedDescription)\n".utf8))
    exit(1)
}
