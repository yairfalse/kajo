import Foundation

/// At most one pending main-thread callback for consecutive visual updates.
/// A control, receipt or status transition always starts a new group.
final class RefreshGroup: @unchecked Sendable {
    let status: SessionEvent.ScreenState
    private let lock = NSLock()
    private var latest: (@MainActor () -> Void)?

    init(_ status: SessionEvent.ScreenState) { self.status = status }

    func replace(_ paint: @escaping @MainActor () -> Void) {
        let schedule = lock.withLock {
            defer { latest = paint }
            return latest == nil
        }
        if schedule {
            DispatchQueue.main.async { [self] in
                let update = lock.withLock {
                    defer { latest = nil }
                    return latest
                }
                update?()
            }
        }
    }
}

/// What the session thread and the screen share: the open session, and whether the
/// screen has gone.
final class Shared: @unchecked Sendable {
    private let lock = NSLock()
    private var lane: ActionLane?
    /// Whether and when the session thread attaches again.
    let turn = Turn()

    var isGone: Bool { turn.isGone }

    func leave() {
        turn.leave()
        open(nil)
    }

    func open(_ next: ActionLane?) {
        lock.lock()
        let old = lane
        lane = isGone ? nil : next
        lock.unlock()
        old?.retire()
        if isGone { next?.retire() }
    }

    /// Only admission happens on the UI thread.
    func act(_ intent: SessionAction) throws {
        guard let lane = lock.withLock({ self.lane }) else { throw Failure(why: "Not connected.") }
        try lane.offer(intent)
    }
}
