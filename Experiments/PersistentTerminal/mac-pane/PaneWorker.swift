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
    /// How far the last action in the queue scrolls, if that is what it does.
    private var scrolling: Int?
    struct Delivery {
        let frame: ScreenFrame
        var event: [String: Any]
        let returned: UInt64
        let decoded: UInt64

        mutating func replace(_ prior: Delivery) -> Bool {
            guard prior.event["alternate"] as? Bool == event["alternate"] as? Bool,
                  prior.event["mouse"] as? Int == event["mouse"] as? Int else { return false }
            // Each patch was applied to the worker's previous screen,
            // not the view's. Repaint in full if we skip dirty rows.
            // Two pointer-only changes must not clear a selection or
            // consume an echo draw by inventing content damage.
            if (prior.event["changed"] as? [NSNumber])?.isEmpty != true {
                // A pointer-only update doesn't make the older damage
                // an echo. Keep its draw hints until new rows arrive.
                if (event["changed"] as? [NSNumber])?.isEmpty == true {
                    if prior.event["coalesce"] as? Bool == true { event["coalesce"] = true }
                    if event["reserve_draw"] == nil { event["reserve_draw"] = prior.event["reserve_draw"] }
                }
                event.removeValue(forKey: "changed")
            }
            return true
        }
    }
    // Non-nil iff one main-queue callback is waiting to take this slot.
    private var pending: Delivery?
    @MainActor private weak var target: GhostPane?
    private var stopped = false
    private var done = false
    // Native probe only. Measure time on the worker, including the
    // return from the handoff, not just entry on the main queue.
    struct ProbeStats {
        let start = DispatchTime.now().uptimeNanoseconds
        var handoffs = 0
        var replaced = 0
        var total: UInt64 = 0
        var longest: UInt64 = 0
    }
    private var stats = ProbeStats()
    var probeStats: ProbeStats { lock.withLock { stats } }
    func beginProbe() { lock.withLock { stats = ProbeStats() } }
    /// The program is gone. Its output may still be here.
    var finished: Bool { lock.withLock { done } }
    var closed: Bool { lock.withLock { stopped } }
    var hasQueuedText: Bool { lock.withLock { queue.contains(where: \.isText) } }

    func close() {
        lock.withLock {
            guard !stopped else { return }
            stopped = true
            pending = nil
            queue.removeAll()
            wake.fileHandleForWriting.closeFile()
        }
    }

    func enqueue(_ action: [String: Any]) -> Bool {
        guard var bytes = try? JSONSerialization.data(withJSONObject: action) else { return false }
        bytes.append(0)
        return lock.withLock {
            guard !stopped else { return false }
            let by = action["scroll"] as? Int
            if let by, let waiting = scrolling, !queue.isEmpty {
                // Turns of the wheel add up while the worker is busy.
                let sum = min(max(by + waiting, Int(Int32.min)), Int(Int32.max))
                queue[queue.count - 1].bytes = Data("{\"scroll\":\(sum)}\0".utf8)
                scrolling = sum
                return true
            }
            guard queue.count < 128 else { return false }
            if queue.isEmpty {
                var byte: UInt8 = 1
                guard Darwin.write(wake.fileHandleForWriting.fileDescriptor, &byte, 1) == 1 else { return false }
            }
            let typed = (action["press"] as? [String: Any])?["input"] as? String ?? ""
            let text = action["input"] != nil || action["paste"] != nil || !typed.isEmpty
            // The worker can dequeue this key before AppKit takes the
            // older frame. Don't spend this key's fast draw on that frame.
            if text { pending?.event["coalesce"] = true }
            queue.append((bytes, text))
            scrolling = by
            return true
        }
    }

    // Only ordinary direct output may replace a waiting frame. A state
    // transition instead follows it on the same serial queue via sync.
    private func post(_ item: Delivery, writing: Bool, replaced: inout Bool) -> Bool {
        lock.withLock {
            guard !stopped else { return false }
            var next = item
            if writing || queue.contains(where: \.isText) { next.event["coalesce"] = true }
            if let prior = pending {
                guard next.replace(prior) else { return false }
                replaced = true
            } else {
                DispatchQueue.main.async { self.deliver() }
            }
            pending = next
            return true
        }
    }

    @MainActor
    private func deliver() {
        let item = lock.withLock {
            defer { pending = nil }
            return pending
        }
        guard let view = target, let item else { return }
        if item.decoded != 0 {
            view.traceReply = (item.returned, item.decoded, DispatchTime.now().uptimeNanoseconds)
        }
        view.accept(item.frame, event: item.event)
    }

    @MainActor
    func start(_ launch: [String: Any], view: GhostPane) {
        guard let data = try? JSONSerialization.data(withJSONObject: launch) else {
            view.finish("Invalid shell settings.")
            return
        }
        let config = String(decoding: data, as: UTF8.self)
        let tracing = Probe.current == .native
        target = view
        let direct = launch["attach"] == nil
        Self.exits.enter()
        Thread.detachNewThread { [self, weak view] in
            let fd = wake.fileHandleForReading.fileDescriptor
            let handle = kajo_pane_open(config)
            var over = false
            // The app waits for programs when it quits, not for what they left.
            func ended() {
                guard !over else { return }
                over = true
                lock.withLock { done = true }
                Self.exits.leave()
            }
            defer {
                kajo_pane_close(handle)
                ended()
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
                    let initial = last == nil
                    let frame = ScreenFrame(event, over: last)
                    last = frame
                    let decoded = tracing ? DispatchTime.now().uptimeNanoseconds : 0
                    var replaced = false
                    defer {
                        if tracing {
                            let elapsed = DispatchTime.now().uptimeNanoseconds - decoded
                            lock.withLock {
                                guard decoded >= stats.start else { return }
                                stats.handoffs += 1
                                if replaced { stats.replaced += 1 }
                                stats.total += elapsed
                                stats.longest = max(stats.longest, elapsed)
                            }
                        }
                    }
                    // A direct shell may publish an empty initial grid before
                    // its prompt. Let the next patch replace that grid while
                    // AppKit is still building the window. Later full frames
                    // are geometry changes: keep them, hosted frames, titles, bells, history,
                    // errors and final rows ordered behind any pending screen.
                    if direct, let frame, frame.screen.live, initial || event["changed"] != nil,
                       event["title"] == nil, event["bell"] == nil, event["history"] == nil, event["finds"] == nil,
                       event["marked_text"] == nil,
                       post(Delivery(frame: frame, event: event, returned: returned, decoded: decoded),
                            writing: kajo_pane_pending(handle), replaced: &replaced) {
                        return true
                    }
                    // The engine let go of the program before it said so.
                    if direct, frame?.screen.live == false { ended() }
                    return DispatchQueue.main.sync {
                        guard let view, !self.lock.withLock({ stopped }) else { return false }
                        guard let frame else {
                            view.finish(event["error"] as? String ?? "Invalid terminal frame.")
                            return false
                        }
                        if tracing { view.traceReply = (returned, decoded, DispatchTime.now().uptimeNanoseconds) }
                        view.accept(frame, event: event)
                        if let page = event["history"] as? [String: Any] { view.receiveHistory(page) }
                        // What a program here left can be scrolled, searched and copied until
                        // the pane closes.
                        return direct || frame.screen.live
                    }
                }
                if !keep { break }
            }
        }
    }
}
