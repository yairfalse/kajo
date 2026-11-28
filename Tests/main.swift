import Darwin
import Foundation

func require(_ condition: @autoclosure () -> Bool, _ message: String) throws {
    if !condition() { throw KajoError(message) }
}

func rejects(_ message: String, _ body: () throws -> Void) throws {
    do { try body() } catch { return }
    throw KajoError(message)
}

func verify() throws {
    let dir = URL(fileURLWithPath: "/tmp/kajo-test-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false,
                                            attributes: [.posixPermissions: 0o700])
    defer { try? FileManager.default.removeItem(at: dir) }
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

    _ = try Git.read(in: dir.path, ["init", "-q"])
    let source = dir.appendingPathComponent("hello.txt")
    try Data("Hello from a real worktree.\n".utf8).write(to: source)
    _ = try Git.read(in: dir.path, ["add", "--", source.lastPathComponent])
    _ = try Git.read(in: dir.path, ["-c", "user.name=Workshop", "-c", "user.email=workshop@example.invalid",
                                    "-c", "commit.gpgsign=false", "commit", "-m", "Test the instrument"])
    let oid = try Git.read(in: dir.path, ["rev-parse", "HEAD"]).text.trimmingCharacters(in: .newlines)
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
    _ = try Git.read(in: dir.path, ["branch", "deadbee"])
    try rejects("A hexadecimal branch name was mistaken for a commit ID") {
        _ = try Inspector.inspect(Request(kind: .commit, value: "deadbee", directory: dir.path))
    }
    let file = try Inspector.inspect(Request(kind: .path, value: "hello.txt", directory: dir.path))
    try require(file.text.contains("hello.txt") && file.text.contains("Size in bytes: 28"), "Path inspector missed file metadata")
    print("PASS real Git commit, context, and file inspection")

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

    if CommandLine.arguments.contains("--core-only") { return }

    let server = try LocalServer(directory: dir)
    server.serve { _ = try Inspector.inspect($0) }
    let reply = try LocalTransport.call(request, directory: dir)
    try require(reply.error == nil && reply.version == 1, "Real server did not acknowledge valid Git inspection")
    let badReply = try LocalTransport.call(Request(kind: .json, value: "bad json"), directory: dir)
    try require(badReply.error != nil, "Real server acknowledged invalid publisher data")
    try rejects("Two servers acquired the same socket") { _ = try LocalServer(directory: dir) }
    print("PASS real Unix socket publication, invalid data, and instance exclusion")
}

do { try verify() }
catch {
    FileHandle.standardError.write(Data("FAIL: \(error.localizedDescription)\n".utf8))
    exit(1)
}
