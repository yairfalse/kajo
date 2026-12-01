import Darwin
import Foundation

struct Reply: Codable {
    var version = 1
    var error: String?
}

enum LocalTransport {
    static let frameLimit = 1024 * 1024
    /// Seconds a publisher waits for a reply; matches `transport::REPLY_TIMEOUT`
    /// in the Rust core: the longest inspection plus time to show the result.
    static let replyTimeout: Double = 20

    /// Raise the soft open-file limit toward the hard limit, up to 4096.
    /// GUI apps start at 256 descriptors, and every terminal pane holds some.
    @discardableResult
    static func raiseOpenFileLimit() -> rlim_t {
        var limit = rlimit()
        guard getrlimit(RLIMIT_NOFILE, &limit) == 0 else { return 0 }
        let target = min(4096, limit.rlim_max)
        guard target > limit.rlim_cur else { return limit.rlim_cur }
        var raised = limit
        raised.rlim_cur = target
        return setrlimit(RLIMIT_NOFILE, &raised) == 0 ? target : limit.rlim_cur
    }

    static func directory(environment: [String: String] = ProcessInfo.processInfo.environment) throws -> URL {
        let dir: URL
        if let path = environment["KAJO_DATA_DIR"] {
            guard path.hasPrefix("/"), !path.contains("\0") else {
                throw KajoError("KAJO_DATA_DIR must be an absolute path.")
            }
            dir = URL(fileURLWithPath: path, isDirectory: true)
        } else {
            let parent = try FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                                     appropriateFor: nil, create: true)
            dir = parent.appendingPathComponent("Kajo", isDirectory: true)
        }
        if mkdir(dir.path, 0o700) != 0 && errno != EEXIST { throw failure("Create Kajo directory") }
        var info = stat()
        guard lstat(dir.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              info.st_uid == geteuid(), info.st_mode & 0o077 == 0 else {
            throw KajoError("Kajo needs an owner-only data directory: \(dir.path)")
        }
        return dir
    }

    static func call(_ request: Request, directory: URL) throws -> Reply {
        let fd = try makeSocket()
        defer { close(fd) }
        try configure(fd)
        let status = try withAddress(directory) { connect(fd, $0, $1) }
        guard status == 0 else { throw failure("Connect to Kajo (is Kajo running?)") }
        try checkPeer(fd)
        try writeFrame(fd, request)
        return try readFrame(fd, Reply.self, seconds: replyTimeout)
    }

    static func makeSocket() throws -> Int32 {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw failure("Create local socket") }
        guard fcntl(fd, F_SETFD, FD_CLOEXEC) != -1 else {
            let error = failure("Protect local socket descriptor")
            close(fd)
            throw error
        }
        return fd
    }

    static func configure(_ fd: Int32) throws {
        var yes: Int32 = 1
        var timeout = timeval(tv_sec: 5, tv_usec: 0)
        guard setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &yes, socklen_t(MemoryLayout.size(ofValue: yes))) == 0,
              setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout))) == 0,
              setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout))) == 0 else {
            throw failure("Configure local socket")
        }
    }

    private static func limit(_ fd: Int32, option: Int32, deadline: Double) throws {
        let remaining = deadline - ProcessInfo.processInfo.systemUptime
        guard remaining > 0 else { throw KajoError("Protocol frame timed out.") }
        let micros = max(1, Int(remaining * 1_000_000))
        var timeout = timeval(tv_sec: micros / 1_000_000, tv_usec: Int32(micros % 1_000_000))
        guard setsockopt(fd, SOL_SOCKET, option, &timeout, socklen_t(MemoryLayout.size(ofValue: timeout))) == 0 else {
            throw failure("Configure protocol deadline")
        }
    }

    static func checkPeer(_ fd: Int32) throws {
        var user: uid_t = 0
        var group: gid_t = 0
        guard getpeereid(fd, &user, &group) == 0, user == geteuid() else {
            throw KajoError("Kajo only accepts connections from the current macOS user.")
        }
    }

    static func withAddress<T>(_ directory: URL, _ body: (UnsafePointer<sockaddr>, socklen_t) -> T) throws -> T {
        var address = sockaddr_un()
        let path = Array(directory.appendingPathComponent("socket").path.utf8CString)
        guard path.count <= MemoryLayout.size(ofValue: address.sun_path) else {
            throw KajoError("Kajo's runtime socket path is too long.")
        }
        let length = MemoryLayout<sockaddr_un>.size
        address.sun_len = UInt8(length)
        address.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of: &address.sun_path) { dest in
            path.withUnsafeBytes { dest.copyBytes(from: $0) }
        }
        return withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { body($0, socklen_t(length)) }
        }
    }

    // One newline-delimited JSON request and reply per connection. Encoders escape embedded newlines.
    static func readFrame<T: Decodable>(_ fd: Int32, _ type: T.Type, seconds: Double = 5) throws -> T {
        var frame = Data()
        var buffer = [UInt8](repeating: 0, count: 8192)
        let deadline = ProcessInfo.processInfo.systemUptime + seconds
        while true {
            try limit(fd, option: SO_RCVTIMEO, deadline: deadline)
            let count = recv(fd, &buffer, buffer.count, 0)
            if count < 0 && errno == EINTR { continue }
            guard count > 0 else { throw KajoError("Incomplete or timed-out protocol frame.") }
            let chunk = buffer.prefix(count)
            let end = chunk.firstIndex(of: 10)
            let payload = chunk.prefix(end ?? count)
            guard frame.count + payload.count <= frameLimit else { throw KajoError("Protocol frame is too large.") }
            frame.append(contentsOf: payload)
            if end != nil { return try JSONDecoder().decode(type, from: frame) }
        }
    }

    static func writeFrame<T: Encodable>(_ fd: Int32, _ value: T) throws {
        var data = try JSONEncoder().encode(value)
        guard data.count <= frameLimit else { throw KajoError("Protocol frame is too large.") }
        data.append(10)
        let deadline = ProcessInfo.processInfo.systemUptime + 5
        try data.withUnsafeBytes { bytes in
            guard let base = bytes.baseAddress else { return }
            var offset = 0
            while offset < bytes.count {
                try limit(fd, option: SO_SNDTIMEO, deadline: deadline)
                let count = send(fd, base.advanced(by: offset), bytes.count - offset, 0)
                if count < 0 && errno == EINTR { continue }
                guard count > 0 else { throw failure("Write protocol frame") }
                offset += count
            }
        }
    }

    static func failure(_ action: String) -> KajoError { KajoError("\(action): \(String(cString: strerror(errno)))") }
}

final class LocalServer {
    /// Requests handled at once; further clients wait in the listen backlog.
    static let workers = 8
    private let lock: Int32
    private let fd: Int32
    private let path: String

    init(directory: URL) throws {
        let lock = open(directory.appendingPathComponent("socket.lock").path,
                        O_CREAT | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK | O_RDWR, 0o600)
        guard lock >= 0 else { throw LocalTransport.failure("Open Kajo instance lock") }
        var lockInfo = stat()
        guard fstat(lock, &lockInfo) == 0, lockInfo.st_mode & S_IFMT == S_IFREG,
              lockInfo.st_uid == geteuid(), lockInfo.st_mode & 0o077 == 0 else {
            close(lock)
            throw KajoError("Kajo needs an owner-only instance lock.")
        }
        guard flock(lock, LOCK_EX | LOCK_NB) == 0 else {
            close(lock)
            throw KajoError("Kajo is already running or its instance lock is unavailable.")
        }
        let path = directory.appendingPathComponent("socket").path
        var descriptor: Int32 = -1
        var bound = false
        do {
            descriptor = try LocalTransport.makeSocket()
            var existing = stat()
            if lstat(path, &existing) == 0 {
                guard existing.st_mode & S_IFMT == S_IFSOCK, existing.st_uid == geteuid() else {
                    throw KajoError("Unexpected file at Kajo's socket path; leaving it unchanged.")
                }
                guard unlink(path) == 0 else { throw LocalTransport.failure("Remove stale Kajo socket") }
            } else if errno != ENOENT { throw LocalTransport.failure("Check Kajo socket path") }
            let result = try LocalTransport.withAddress(directory) { bind(descriptor, $0, $1) }
            guard result == 0 else { throw LocalTransport.failure("Bind Kajo socket") }
            bound = true
            guard chmod(path, 0o600) == 0, listen(descriptor, 4) == 0 else {
                throw LocalTransport.failure("Start Kajo listener")
            }
        } catch {
            if bound { unlink(path) }
            if descriptor >= 0 { close(descriptor) }
            close(lock)
            throw error
        }
        self.lock = lock
        self.fd = descriptor
        self.path = path
    }

    deinit {
        unlink(path)
        close(fd)
        close(lock)
    }

    static func handle(_ client: Int32, _ perform: (Request) throws -> Void) throws {
        try LocalTransport.configure(client)
        try LocalTransport.checkPeer(client)
        let reply: Reply
        do {
            try perform(LocalTransport.readFrame(client, Request.self))
            reply = Reply(error: nil)
        } catch { reply = Reply(error: String(error.localizedDescription.prefix(4096))) }
        try LocalTransport.writeFrame(client, reply)
    }

    /// Only a broken listening socket is permanent. Descriptor, buffer or
    /// memory exhaustion and aborted connections clear without a restart.
    static func listenerSurvives(_ code: Int32) -> Bool {
        ![EBADF, EINVAL, ENOTSOCK, EOPNOTSUPP, EFAULT].contains(code)
    }

    /// Accept publications until the listening socket breaks. Up to `workers`
    /// requests run at once, so a slow one does not hold up others.
    func serve(stopped: @escaping (String) -> Void = { _ in }, _ perform: @escaping (Request) throws -> Void) {
        let free = DispatchSemaphore(value: Self.workers)
        let requests = DispatchQueue(label: "kajo.transport.request", qos: .userInitiated, attributes: .concurrent)
        DispatchQueue(label: "kajo.transport", qos: .userInitiated).async { [self] in
            let firstPause: useconds_t = 10_000
            var pause = firstPause
            while true {
                // Accept only with a worker free, so excess clients wait in the backlog.
                free.wait()
                let client = accept(fd, nil, nil)
                if client < 0 {
                    let code = errno
                    free.signal()
                    if code == EINTR { continue }
                    guard Self.listenerSurvives(code) else {
                        stopped("Kajo stopped accepting publications: \(String(cString: strerror(code))). Restart Kajo to publish again.")
                        return
                    }
                    // Clients still waiting in the backlog are accepted after the pause.
                    usleep(pause)
                    pause = min(pause * 2, 1_000_000)
                    continue
                }
                pause = firstPause
                requests.async {
                    defer { close(client); free.signal() }
                    guard fcntl(client, F_SETFD, FD_CLOEXEC) != -1 else { return }
                    // Unauthorized peers and disconnected publishers do not receive a reply.
                    try? Self.handle(client, perform)
                }
            }
        }
    }
}
