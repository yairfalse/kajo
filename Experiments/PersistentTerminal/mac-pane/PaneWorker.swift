import Foundation
import Darwin

/// A PTY and its engine stay on one thread. The queue is bounded and the
/// pipe only carries an edge, not the input. No frame backlog on the main queue.
final class PaneWorker: @unchecked Sendable {
    // AppKit must keep serving the main queue while workers finish.
    static let exits = DispatchGroup()
    private let lock = NSLock()
    private let wake = Pipe()
    private var queue: [(bytes: Data, isText: Bool)] = []
    private var stopped = false
    private var done = false
    var finished: Bool { lock.withLock { done } }
    var hasQueuedText: Bool { lock.withLock { queue.contains(where: \.isText) } }

    func close() {
        lock.withLock {
            guard !stopped else { return }
            stopped = true
            queue.removeAll()
            wake.fileHandleForWriting.closeFile()
        }
    }

    func enqueue(_ action: [String: Any]) -> Bool {
        guard var bytes = try? JSONSerialization.data(withJSONObject: action) else { return false }
        bytes.append(0)
        return lock.withLock {
            guard !stopped, queue.count < 128 else { return false }
            if queue.isEmpty {
                var byte: UInt8 = 1
                guard Darwin.write(wake.fileHandleForWriting.fileDescriptor, &byte, 1) == 1 else { return false }
            }
            queue.append((bytes, action["input"] != nil || action["paste"] != nil))
            return true
        }
    }

    @MainActor
    func start(_ launch: [String: Any], view: GhostPane) {
        guard let data = try? JSONSerialization.data(withJSONObject: launch) else {
            view.finish("Invalid shell settings.")
            return
        }
        let config = String(decoding: data, as: UTF8.self)
        let tracing = Probe.current == .native
        Self.exits.enter()
        Thread.detachNewThread { [self, weak view] in
            let fd = wake.fileHandleForReading.fileDescriptor
            let handle = kajo_pane_open(config)
            defer {
                kajo_pane_close(handle)
                lock.withLock { done = true }
                Self.exits.leave()
            }
            var last: ScreenFrame?
            while true {
                let action: Data? = lock.withLock {
                    guard !queue.isEmpty, !kajo_pane_pending(handle) else { return nil }
                    let data = queue.removeFirst().bytes
                    if queue.isEmpty {
                        var byte: UInt8 = 0
                        _ = Darwin.read(fd, &byte, 1)
                    }
                    return data
                }
                if lock.withLock({ stopped }) { break }
                let keep = autoreleasepool {
                    let reply = action.map { data in
                        data.withUnsafeBytes { kajo_pane_step(handle, fd, $0.bindMemory(to: CChar.self).baseAddress) }
                    } ?? kajo_pane_step(handle, fd, nil)
                    guard let reply else { return true }
                    let returned = tracing ? DispatchTime.now().uptimeNanoseconds : 0
                    let bytes = Data(bytes: reply, count: strlen(reply))
                    let event = (try? JSONSerialization.jsonObject(with: bytes)) as? [String: Any] ?? [:]
                    if let page = event["history"] as? [String: Any], event["frame"] == nil {
                        DispatchQueue.main.sync { view?.receiveHistory(page) }
                        if event["notice"] as? String == nil { return true }
                    }
                    if let notice = event["notice"] as? String {
                        DispatchQueue.main.sync { view?.hostNotice(notice) }
                        if event["frame"] == nil { return true }
                    }
                    let frame = ScreenFrame(event, over: last)
                    last = frame
                    let decoded = tracing ? DispatchTime.now().uptimeNanoseconds : 0
                    return DispatchQueue.main.sync {
                        guard let view, !self.lock.withLock({ stopped }) else { return false }
                        guard let frame else {
                            view.finish(event["error"] as? String ?? "Invalid terminal frame.")
                            return false
                        }
                        if tracing { view.traceReply = (returned, decoded, DispatchTime.now().uptimeNanoseconds) }
                        view.accept(frame, event: event)
                        if let page = event["history"] as? [String: Any] { view.receiveHistory(page) }
                        return frame.screen.live
                    }
                }
                if !keep { break }
            }
        }
    }
}
