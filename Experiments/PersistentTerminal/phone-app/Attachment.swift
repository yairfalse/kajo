// One screen's way to its session: the thread that attaches, reads and attaches again, and
// what that thread and the screen share. What may be sent, and when to try again, is
// decided in Composing.swift.
import Foundation
import KajoClient

/// At most one pending main-thread callback for consecutive visual updates.
/// A control, receipt or status transition always starts a new group.
private final class RefreshGroup: @unchecked Sendable {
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
    private var session: UInt64?
    /// Reads rows above the screen, off the main thread and past the lane: that carries
    /// what is typed, and reading is not to hold it up.
    private var read: (@Sendable (Int, Bool) -> Void)?
    private let reader = DispatchQueue(label: "kajo.earlier")
    /// Whether and when the session thread attaches again.
    let turn = Turn()

    var isGone: Bool { turn.isGone }

    func leave() {
        turn.leave()
        open(nil)
    }

    /// The person is back: a wait before the next try ends now, and a connection that looks
    /// alive has to show that it is.
    func hurry() {
        turn.hurry()
        check()
    }

    /// The phone is on another network: the same, but nothing that waits for the person.
    func move() {
        turn.move()
        check()
    }

    private func check() {
        if let session = lock.withLock({ self.session }) { kajo_client_check(session) }
    }

    func readAbove(from row: Int, anew: Bool) {
        guard let read = lock.withLock({ self.read }) else { return }
        reader.async { read(row, anew) }
    }

    func open(_ next: ActionLane?, session: UInt64? = nil, read: (@Sendable (Int, Bool) -> Void)? = nil) {
        lock.lock()
        let old = lane
        lane = isGone ? nil : next
        self.session = session
        self.read = isGone ? nil : read
        lock.unlock()
        old?.retire()
        if isGone { next?.retire() }
    }

    /// Only admission happens on the UI thread.
    func act(_ intent: SessionAction) throws {
        guard let lane = lock.withLock({ self.lane }) else { throw Failure(why: "Not connected.") }
        try lane.offer(intent)
    }

    /// Attaches on a thread of its own, paints each screen into `model` as it arrives and
    /// hands every event to `take`. `drawing` keeps this thread's paints and the screen's
    /// own apart. The thread ends when the screen is left, or when an attachment is over
    /// and `turn` says not to try again.
    func watch(
        _ handle: String, route: @escaping @Sendable () throws -> [String: Any], model: ScreenModel, drawing: NSLock,
        take: @escaping @MainActor (SessionEvent) -> Void, saw: @escaping @MainActor (Screen, [String]) -> Void,
        trying: @escaping @MainActor () -> Void
    ) {
        Thread.detachNewThread { [self] in
            let tell = { (event: SessionEvent) in
                DispatchQueue.main.async { take(event) }
            }
            // One attachment after another until the screen is left or it says to stop.
            // Each is new: it observes, and nothing from the one before is sent again.
            repeat {
                autoreleasepool {
                    let session: Session
                    do {
                        session = try Session(handle: handle, route: ["ssh": try route()])
                    } catch {
                        let failure = error as? Failure
                        return tell(SessionEvent(["event": "failed", "why": failure?.why ?? "\(error)",
                                                  "retry": (failure?.retry ?? .stop).rawValue]))
                    }
                    let lane = ActionLane(write: session.act, close: { kajo_client_cancel(session.id) })
                    let id = session.id
                    open(lane, session: id, read: { row, anew in
                        // Nothing to do about an answer: a session that is over says so itself.
                        _ = json(SessionAction.earlier(row, anew: anew).request).withCString { answer(kajo_client_act(id, $0)) }
                    })
                    defer { open(nil) }
                    var refresh: RefreshGroup?
                    var lostDisplay = false
                    func disconnected(_ event: SessionEvent) {
                        // The reader can be inside next() as cancellation
                        // discards a queued draft. Deliver its refusal first.
                        if let failure = lane.finish(after: event) { tell(failure) }
                        drawing.withLock { model.retire() }
                        tell(lostDisplay ? .displayLost : event)
                    }
                    while !isGone {
                        if !lostDisplay && drawing.withLock({ model.paintFailed }) {
                            lostDisplay = true
                            lane.retire()
                        }
                        let event = lane.takeFailure() ?? session.next(250)
                        let kind = event.kind
                        if event.rejectedFrame {
                            lostDisplay = true
                            lane.retire()
                            continue
                        }
                        if kind == .disconnected || kind == .failed {
                            return disconnected(event)
                        }
                        if lostDisplay && kind != .receipt { continue }
                        // Cancel the transport, not its event queue. A written
                        // receipt may already be ahead of the disconnect.
                        if kind != .receipt && lane.expired() { lane.retire() }
                        lane.observed(event)
                        if kind == .screen {
                            guard drawing.withLock({ model.show(event, decoded: session.decoded) }) else {
                                lostDisplay = true
                                lane.retire()
                                continue
                            }
                            let (screen, lines) = (model.screen, model.rows)
                            let status = event.screen
                            let group = refresh.flatMap { $0.status == status ? $0 : nil } ?? RefreshGroup(status)
                            refresh = group
                            group.replace {
                                saw(screen, lines)
                                take(SessionEvent(["event": "screen", "status": status.rawValue]))
                            }
                        } else if kind != .none {
                            refresh = nil
                            tell(event)
                        }
                    }
                }
                guard turn.waitToTryAgain() else { return }
                DispatchQueue.main.async { trying() }
            } while !isGone
        }
    }
}
