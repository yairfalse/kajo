// What the terminal screen's composer decides, apart from any screen: when control is
// asked for, what is sent, what is never sent, and what the person is told. Foundation
// only, so ComposingTests.swift runs it on the build machine. `Failure` is the app's
// (client-app/SelfTest.swift); the tests bring their own.
import Foundation

/// One pending view invalidation, independently of the model's frame rate.
final class PaintNotice: @unchecked Sendable {
    private let lock = NSLock()
    private var pending = false
    func schedule() -> Bool {
        lock.withLock {
            defer { pending = true }
            return !pending
        }
    }
    func consume() { lock.withLock { pending = false } }
}

/// One lane per attachment. No lock spans a binding call. Release can follow
/// a request for control but a stalled write must never collect more typing.
final class ActionLane: @unchecked Sendable {
    private let lock = NSLock()
    private let queue = DispatchQueue(label: "kajo.phone.input", qos: .userInitiated)
    private let write: (SessionAction) throws -> Void
    private let close: () -> Void
    private var retired = false
    private var inFlight: [SessionAction] = []
    private var screen, control, receipt, writing: ContinuousClock.Instant?
    private var failure: SessionEvent?
    // At most one draft is outstanding. Until the writer claims it, we
    // can still prove that retiring the lane wrote none of its bytes.
    private var queuedSubmission = false

    init(now: ContinuousClock.Instant = .now, write: @escaping (SessionAction) throws -> Void,
         close: @escaping () -> Void) {
        self.write = write
        self.close = close
        screen = now
    }

    func offer(_ action: SessionAction) throws {
        lock.lock()
        defer { lock.unlock() }
        guard !retired else { throw Failure(why: "Not connected.") }
        // A release is never optional. If it cannot be ordered behind the
        // pending actions, close the route and discard any queued reacquire.
        let full = inFlight.count >= 3
        if case .release = action, full || inFlight.contains(where: {
            switch $0 {
            case .key, .submit: return true
            default: return false
            }
        }) {
            retireLocked()
            return
        }
        if let prior = inFlight.last {
            switch (prior, action) {
            case (_, .release), (.release, .control), (.release, .takeOver): break
            // A confirmed grant can beat the worker's return from write.
            case (.control, .key), (.control, .submit), (.control, .resize), (.control, .scroll),
                (.takeOver, .key), (.takeOver, .submit), (.takeOver, .resize), (.takeOver, .scroll):
                guard control == nil else { throw Failure(why: "Waiting for control.") }
            // Nothing answers a size: what is typed next follows it in order.
            case (.resize, .key), (.resize, .submit), (.resize, .scroll): break
            // Nor a turn of the wheel. The next turn waits, so that turns do not pile up.
            case (.scroll, .key), (.scroll, .submit), (.scroll, .resize), (.key, .scroll): break
            // So can a receipt, and Return or Tab follows it.
            case (.submit, .key), (.submit, .submit):
                guard receipt == nil else { throw Failure(why: "Previous action still pending.") }
            // Nothing says that a key arrived, so a line does not wait for that: it follows
            // in order. One line, whose receipt holds back everything after it.
            case (.key, .submit): break
            default: throw Failure(why: "Previous action still pending.")
            }
        }
        guard !full else { throw Failure(why: "Previous action still pending.") }
        if inFlight.isEmpty { writing = .now }
        switch action {
        case .control, .takeOver: control = .now
        default: break
        }
        if case .submit = action {
            receipt = .now
            queuedSubmission = true
        }
        inFlight.append(action)
        queue.async { [self] in
            let claimed = lock.withLock {
                guard !retired else { return false }
                if case .submit = action { queuedSubmission = false }
                return true
            }
            guard claimed else { return }
            let result = Result { try write(action) }
            lock.withLock {
                inFlight.removeFirst()
                if inFlight.isEmpty { writing = nil }
                // The program that scrolled can end under the finger: nothing was sent, and
                // nothing is lost. A connection that is gone says so itself.
                if case .scroll = action { return }
                if case .failure(let error) = result, failure == nil {
                    let why = (error as? Failure)?.why ?? "The session did not accept the action."
                    // submit throws only before admission. Once admitted the
                    // binding emits exactly one receipt, including uncertainty.
                    if case .submit = action {
                        guard receipt != nil else { return } // already settled on disconnect
                        failure = SessionEvent(["event":"receipt", "state":"refused", "why":why])
                        receipt = nil
                    } else {
                        // Drain the binding's ordered receipts before its disconnect.
                        retireLocked()
                    }
                }
            }
        }
    }

    func takeFailure() -> SessionEvent? {
        lock.withLock {
            defer { failure = nil }
            return failure
        }
    }

    /// The binding queues even an uncertain receipt before disconnect for
    /// every admitted submission. Once drained, no further admission is
    /// possible. Settle a late rejection without waiting on the writer.
    func finish(after event: SessionEvent) -> SessionEvent? {
        lock.withLock {
            retireLocked()
            defer { failure = nil }
            if event.drained && receipt != nil {
                receipt = nil
                return SessionEvent(["event":"receipt", "state":"refused",
                                     "why":"Disconnected before sending."])
            }
            return failure
        }
    }

    func observed(_ event: SessionEvent) {
        lock.withLock {
            switch event.kind {
            case .screen where event.screen == .live || event.screen == .ended: screen = nil
            case .role where event.controller: control = nil
            case .refused where event.reason != .previous && event.reason != .lost: control = nil
            case .receipt: receipt = nil
            default: break
            }
        }
    }

    func expired(at now: ContinuousClock.Instant = .now) -> Bool {
        lock.withLock {
            [screen, control, receipt, writing].compactMap { $0 }.contains { now - $0 >= .seconds(10) }
        }
    }

    func retire() {
        lock.lock()
        defer { lock.unlock() }
        retireLocked()
    }

    private func retireLocked() {
        guard !retired else { return }
        retired = true
        if queuedSubmission {
            queuedSubmission = false
            receipt = nil
            failure = SessionEvent(["event":"receipt", "state":"refused",
                                    "why":"Cancelled before sending."])
        }
        // Closing the route wakes the binding even during a blocked write.
        DispatchQueue.global(qos: .userInitiated).async { [self] in close() }
    }

    func drainForTest() { queue.sync {} }
}

/// How far a finger turned a program that scrolls by itself, in whole rows. They are owed
/// until they are sent, so on a slow connection many go at once, a finger that turns back
/// takes back its own, and nothing goes on moving long after it.
struct Turning {
    /// As many as one send takes (the binding's limit).
    static let most = 60
    /// Rows not sent yet, negative for what came earlier.
    private(set) var owed = 0
    private var part = 0.0
    /// Control is asked for once for each touch, not again for each row after a refusal.
    fileprivate var asks = false

    /// A finger came down, or a key was pressed: what was owed before is not wanted now.
    mutating func touched() {
        self = Turning()
        asks = true
    }

    mutating func turned(_ rows: Double) {
        guard rows.isFinite else { return }
        part += rows
        let whole = part.rounded(.towardZero)
        part -= whole
        owed = min(Turning.most, max(-Turning.most, owed + Int(max(-1e6, min(1e6, whole)))))
    }

    fileprivate mutating func paid() { owed = 0 }
}

struct Composing {
    /// Something the person asked to send.
    enum Intent: Equatable {
        case text(String)
        case enter
        /// A key by the binding's name, and how it is said.
        case key(name: String, said: String)
        /// Only control: the person is about to type.
        case control
    }

    /// The keys a phone keyboard lacks: what the button shows, the binding's name, how
    /// VoiceOver and the outcome line say it.
    static let keys: [(shows: String, name: String, said: String)] = [
        ("esc", "escape", "Escape"), ("tab", "tab", "Tab"), ("⇧tab", "backtab", "Shift Tab"), ("^C", "interrupt", "Interrupt"),
        ("←", "left", "Left"), ("↓", "down", "Down"), ("↑", "up", "Up"), ("→", "right", "Right"),
    ]
    static let tab = Intent.key(name: "tab", said: "Tab")
    static let backspace = Intent.key(name: "backspace", said: "Backspace")

    /// An act for the session; throws with the reason when it was not sent.
    typealias Act = (SessionAction) throws -> Void

    /// Whether the screen shown is the host's live one. Only then may anything be sent:
    /// an ended, lost or not yet whole screen is not what a command would meet.
    private(set) var connected = false
    // Until the next deliberate send, a command error cannot replace a warning
    // about bytes that may already have reached the terminal.
    private var unresolved: String?
    var needsDeliveryReview: Bool { unresolved != nil }
    // A grant can precede the first screen or outlive the last. Remember it
    // for release, but only offer control on a live screen.
    private var granted = false
    var controller: Bool { connected && granted }
    /// Another device has control, as far as this one was last told: it can be taken over.
    private var elsewhere = false
    /// Control was asked for by taking it over.
    private var takingOver = false
    /// Why that failed, as it was said. With control it is no longer true.
    private var refusal: String?
    var canTakeOver: Bool { elsewhere && free }
    // The relay answers requests in order but does not tag grants with an
    // intent. Consume the cancelled request's answer before accepting another.
    private var cancelledRequest = false
    /// The submission whose receipt has not come.
    private(set) var sending: (id: UInt64, text: String, isReturn: Bool)?
    /// What waits for control to be granted.
    private(set) var waiting: Intent?
    /// What follows the text just asked for, once the host has written all of it: a
    /// Return, or a Tab. Two sends, so that a command cut short is never run, and a
    /// program that takes a burst for a paste still sees the key.
    private var next: Intent?
    /// Return was pressed again while a line was still on its way.
    private var held = false
    /// The last thing sent only turned the wheel.
    private var turnedLast = false
    /// The draft was changed within the text that was asked for: what it starts with now
    /// is not that text, even where it reads the same.
    private var replaced = false
    private(set) var status = "Connecting…"
    /// After the connection was lost or could not be made: how many seconds to wait
    /// before attaching again, or nil once the terminal has ended; `.infinity` waits for
    /// the person to come back to the app or to ask for it. Attaching again only observes:
    /// nothing waits and nothing is ever sent again.
    private(set) var again: TimeInterval?
    /// The connection failed for a reason that trying again does not change by itself, such
    /// as another key than the pinned one, or no Kajo there. The person has to read it.
    private(set) var gaveUp = false
    /// Tries since the last live screen.
    private var tries = 0
    /// The screen's state in the host's word, "Live" for the live one; nil until a
    /// screen has come, when the status line still says it is connecting.
    private var shown: SessionEvent.ScreenState?
    var ended: Bool { shown == .ended }
    /// Its machine said that nobody can open this terminal again. How its program ended is
    /// not known, and what is shown is the last that was seen, not a final screen.
    private(set) var gone = false

    private mutating func sayRole() {
        guard let shown else { return }
        status = "\(shown == .live ? "Live" : shown.rawValue) · \(controller ? "You have control" : "Read only")"
    }
    private var message = ""
    /// The last thing said that only tells what the terminal shows anyway.
    private var progress = ""
    /// Whether all goes as asked, so that nothing need be read. Anything else is news.
    var goesWell: Bool { outcome == progress || outcome.isEmpty }
    private mutating func going(_ line: String) {
        message = line
        progress = line
    }
    private var offlineDraft = false
    /// What was said after a warning that stays.
    private var since: String?
    /// Whether the newest words in `outcome` come after a warning that stays.
    var addsToWarning: Bool { unresolved != nil && since != nil }
    var outcome: String {
        if offlineDraft && unresolved == nil { return "Offline · Draft not sent." }
        guard let unresolved else { return message }
        return unresolved + (since.map { " " + $0 } ?? "")
    }

    /// Whether anything may be sent now. The host types nothing while a submission is
    /// outstanding, so neither do the keys.
    var free: Bool { ready && waiting == nil }
    /// Whether something may be asked for: also while the keyboard still waits for control,
    /// which then brings it along.
    var ready: Bool {
        connected && sending == nil && (waiting == nil || waiting == .control) && !cancelledRequest
    }

    /// The line breaks in a draft: each is a Return in the terminal, said before sending.
    static func lineBreaks(in draft: String) -> Int {
        draft.unicodeScalars.filter { $0 == "\n" || $0 == "\r" }.count
    }

    mutating func say(_ line: String) {
        offlineDraft = false
        since = line
        message = line
    }

    // A role repaint can fail on the main thread while next() is waiting.
    // Stop input immediately. Still accept an in-flight receipt before the
    // session thread reports disconnection and decides any uncertain send.
    private var displayLost = false
    mutating func lostDisplay() {
        displayLost = true
        connected = false
        granted = false
        waiting = nil
        status = "Could not update the terminal screen."
    }

    /// A new attachment is being made.
    mutating func trying() {
        displayLost = false
        again = nil
        gaveUp = false
        status = "Reconnecting…"
    }

    /// The wait before the next try: a second, doubling to a quarter of a minute.
    private mutating func tryAgain() {
        again = [1, 2, 4, 8][safe: tries] ?? 15
        tries += 1
    }

    /// The person asked for `intent`, and for `next` once all of it is written: sent at
    /// once as the controller, otherwise control is asked for first. `id` is a fresh
    /// random number for a submission.
    mutating func ask(_ intent: Intent, then next: Intent? = nil, id: UInt64, act: Act) {
        if case .text(let text) = intent, text.isEmpty { return }
        guard ready else { return }
        let asking = waiting == .control
        unresolved = nil
        since = nil
        held = false
        replaced = false
        self.next = next
        if controller {
            send(intent, id: id, act: act)
            return
        }
        waiting = intent
        going("Asking for control…")
        if asking { return }
        takingOver = false
        do {
            try act(.control)
        } catch {
            waiting = nil
            message = "Not sent: \(Composing.why(error))"
        }
    }

    /// The keyboard opened: control is asked for now, so that a refusal is not first heard
    /// after a line was typed, and the terminal can take this phone's shape.
    mutating func takeControl(act: Act) {
        guard free, !controller else { return }
        waiting = .control
        takingOver = false
        held = false
        going("Asking for control…")
        do {
            try act(.control)
        } catch {
            waiting = nil
            message = Composing.why(error)
        }
    }

    /// The person asked for control though another device has it. That one can then only
    /// watch, and nothing it still sends is typed. What this device was refused before is not
    /// sent with it: the terminal may have changed meanwhile.
    mutating func takeOver(act: Act) {
        guard canTakeOver else { return }
        // Nothing is sent by it, so a warning about what was sent before stays.
        since = nil
        takingOver = true
        waiting = .control
        held = false
        going("Taking control…")
        do {
            try act(.takeOver)
        } catch {
            (waiting, takingOver) = (nil, false)
            say(Composing.why(error))
        }
    }

    /// Sends what a finger turned. It is typing to the program, so it needs control, and a
    /// touch asks for that as a tap does. The rows stay owed while the answer or the turn
    /// before is on its way, and are forgotten where they cannot be sent. Never a warning:
    /// the person sees whether the screen moves.
    mutating func turn(_ turning: inout Turning, column: Int, row: Int, act: Act) {
        guard turning.owed != 0 else { return }
        guard controller else {
            if waiting != nil || cancelledRequest { return }
            guard turning.asks, free else { return turning.paid() }
            turning.asks = false
            takeControl(act: act)
            if waiting == nil { turning.paid() }
            return
        }
        // The host types nothing while a line is on its way.
        guard free, (try? act(.scroll(turning.owed, column: column, row: row))) != nil else { return }
        turning.paid()
        turnedLast = true
    }

    /// What waited for control will not be sent. Where that was nothing, nothing is said.
    private mutating func drop(_ why: String) {
        if waiting == .control { answered() } else if waiting != nil { message = why }
        waiting = nil
    }

    /// Asking for control needs no words any more. What was said since, as why there is no
    /// microphone, stays.
    private mutating func answered() {
        if message == progress { going("") }
    }

    /// Return was pressed where nothing can be sent. While a line is on its way the next
    /// one runs after it (`takeHeld`); a Return without effect would look like a lost one.
    mutating func hold() {
        if sending != nil || waiting != nil { held = true }
        else if !connected { message = "Not sent: the terminal is not live." }
    }

    /// The draft was edited after a Return that is held: it is no longer what was meant.
    mutating func edited() { held = false }

    /// The draft changed from this UTF-16 offset on, by whatever means.
    mutating func changed(from offset: Int) {
        var asked = sending?.text
        if case .text(let text)? = waiting { asked = text }
        if let asked, offset < asked.utf16.count { replaced = true }
    }

    /// Whether to run the draft now, for a Return that was held. Once, and not after news
    /// about the line before.
    mutating func takeHeld() -> Bool {
        guard held, free else { return false }
        held = false
        return goesWell
    }

    @discardableResult
    private mutating func send(_ intent: Intent, id: UInt64, act: Act) -> Bool {
        turnedLast = false
        do {
            switch intent {
            case .key(let name, let said):
                try act(.key(name))
                // A key has no receipt: it was sent, nothing says it arrived.
                going("\(said) key requested. Look at the terminal.")
            case .control: break
            case .text, .enter:
                let text: String
                if case .text(let draft) = intent { text = draft } else { text = "\r" }
                // An error here means it was not sent; after this only its receipt speaks.
                try act(.submit(id, text))
                sending = (id, text, intent == .enter)
                going("Sending…")
            }
            return true
        } catch {
            message = "Not sent: \(Composing.why(error))"
            return false
        }
    }

    /// The app went to the background, or the person left the screen. Whatever waits for control is dropped, since a
    /// grant that comes later must not send it, and control is given back, also when it
    /// was only asked for: the grant may be on its way. From here the app counts itself
    /// an observer, so the next send asks again whatever the host has answered by then.
    mutating func left(act: Act) {
        let waited = waiting != nil
        held = false
        drop("Not sent: you left before control was granted.")
        guard granted || waited else { return }
        cancelledRequest = waited
        try? act(.release)
        granted = false
        sayRole()
    }

    /// An event from the session. `inFront` is whether the app is on screen, not in the background;
    /// `id` is for a submission that was waiting for control or for the text before it.
    /// Answers what is left of the draft (`draft`, as it is now), or nil to leave it alone.
    mutating func take(_ event: SessionEvent, draft: String, inFront: Bool, id: UInt64, act: Act) -> String? {
        if displayLost && (event.kind == .role || event.kind == .screen) { return nil }
        var left: String?
        switch event.kind {
        case .screen:
            connected = event.screen == .live
            shown = event.screen
            if connected { tries = 0 }
            if connected || ended { offlineDraft = false }
            sayRole()
            if !connected {
                drop(ended ? "Not sent: the terminal is no longer live."
                    : "Not sent: the terminal went offline before control was granted.")
            }
        case .role:
            if cancelledRequest, event.controller {
                cancelledRequest = false
                break // left() already sent the release
            }
            granted = event.controller
            sayRole()
            guard granted else { break }
            (elsewhere, takingOver) = (false, false)
            if since == refusal { since = nil }
            refusal = nil
            if !inFront {
                // Granted while the app is not in front: given straight back, nothing sent.
                drop("Not sent: you left before control was granted.")
                try? act(.release)
                granted = false
                sayRole()
            } else if controller, let next = waiting {
                waiting = nil
                if next == .control { answered() } else { send(next, id: id, act: act) }
            }
        case .refused:
            // About what was typed under control that is gone by now.
            if event.reason == .previous && (waiting != nil || cancelledRequest || elsewhere) { break }
            if event.reason == .lost {
                // This reports the previous grant. A newer control request
                // (even a cancelled one) still needs its own answer.
                granted = false
                // Another device took it, or it ran out: the host does not say which.
                elsewhere = true
                sayRole()
                if waiting == nil && !cancelledRequest && sending == nil {
                    say("You no longer have control. Another device may have taken it.")
                }
                break
            }
            if cancelledRequest {
                cancelledRequest = false
                break
            }
            // It has just ended, or wants no wheel, or its host is older than the phone.
            if turnedLast, waiting == nil, event.reason == nil || event.reason == .previous {
                say("The program did not take the scroll.")
                break
            }
            let why = Listing.said(event.why, or: "no reason given")
            // Only a helper that does not know the request says so to it.
            let tooOld = takingOver && event.reason == .busy
            elsewhere = event.reason == .busy && !tooOld
            let reason =
                tooOld ? "Another device has control, and the Kajo on this machine is too old to take it over."
                : event.reason == .busy ? "Another device has control." : "The host refused: \(why)."
            switch waiting {
            case .key: message = "\(reason) The key was not sent."
            case .control:
                // What was said meanwhile, as why there is no microphone, stays beside it.
                message = "\(message == progress ? "" : message + " ")\(reason) You can look, but not type."
            case .text, .enter: message = "\(reason) Your draft was not sent."
            case nil: message = reason
            }
            if takingOver {
                say(message)
                refusal = message
            }
            (waiting, takingOver) = (nil, false)
        case .receipt:
            guard let sent = sending else { break }
            sending = nil
            let next = self.next
            self.next = nil
            let what = sent.isReturn ? "The Return key" : "Your text"
            if event.repeated {
                let earlier = "Not sent again. The earlier submission"
                switch event.receipt {
                case .written:
                    message = "\(earlier) wrote \(Listing.said(event.written, or: "all")) bytes."
                case .partly:
                    unresolved = "\(earlier) wrote only \(Listing.said(event.written, or: "part")) of \(Listing.said(event.total, or: "it")) bytes. Check the command line."
                case .uncertain:
                    unresolved = "\(earlier) may have been sent. Look at the terminal."
                case .busy:
                    message = "\(earlier) was not written: terminal busy."
                case .refused:
                    message = "\(earlier) was refused: \(Listing.said(event.why, or: "no reason given"))."
                case .duplicate:
                    message = "Not sent again. The earlier outcome is no longer available. Look at the terminal."
                }
                return nil
            }
            // Swift String equality folds canonically equivalent spellings.
            // A terminal receipt accounts for the exact UTF-8 bytes we sent.
            let behind = !sent.isReturn && !replaced
            let sameDraft = behind && draft.utf8.elementsEqual(sent.text.utf8)
            switch event.receipt {
            case .written:
                going("\(what) reached the terminal.")
                // What was typed behind it meanwhile stays, and so does a draft that
                // replaced it: cut short, that would be a command nobody wrote.
                if behind, draft.hasPrefix(sent.text), draft.utf8.starts(with: sent.text.utf8) {
                    left = String(draft.dropFirst(sent.text.count))
                }
                if let next, !(controller && inFront && send(next, id: id, act: act)) {
                    var key = "Return"
                    if case .key(_, let said) = next { key = said }
                    message = "\(what) reached the terminal. \(key) was not pressed."
                }
            case .partly:
                unresolved =
                    "Only \(Listing.said(event.written, or: "part")) of \(Listing.said(event.total, or: "it")) bytes were written. "
                    + "Look at the command line; the rest is not sent again."
            case .uncertain:
                unresolved =
                    "May have been sent: \(sent.isReturn ? "Return" : "“\(Listing.quoted(sent.text))”"). "
                    + "Look at the terminal; it is not sent again."
                if sameDraft { left = "" }
            case .busy:
                message = "Not sent: another submission to this terminal is still outstanding."
            case .duplicate:
                message = "Not sent again. Look at the terminal."
            default:
                message = "Not sent: \(Listing.said(event.why, or: "the host refused it"))."
            }
        case .disconnected:
            connected = false
            cancelledRequest = false
            granted = false
            (elsewhere, takingOver) = (false, false)
            held = false
            drop("Not sent: disconnected before control was granted.")
            if ended {
                sayRole()
                again = nil
            } else if event.reason == .gone {
                gone = true
                again = nil
                status = "This terminal is gone: \(Listing.said(event.why, or: "its machine does not have it any more"))"
            } else {
                status = "Disconnected: \(Listing.said(event.why, or: "the connection ended"))"
                if event.retry == .backoff { tryAgain() } else { again = .infinity }
                gaveUp = event.retry == .stop
            }
            if let sent = sending {
                sending = nil
                unresolved =
                    "May have been sent: \(sent.isReturn ? "Return" : "“\(Listing.quoted(sent.text))”"). It is not sent again."
            } else if !ended, !draft.isEmpty, unresolved == nil {
                // Never over an uncertain outcome: that one is the news.
                offlineDraft = true
            }
        case .failed:
            let why = Listing.said(event.why, or: "Could not connect.")
            status = why
            switch event.retry {
            case .backoff: tryAgain()
            // Trying again by itself would not help. When the person comes back, or asks for
            // it, something may have changed: a key added there, or Kajo installed.
            case .foreground, .stop: again = .infinity
            }
            gaveUp = event.retry == .stop
        case .earlier, .none:
            break
        }
        return left
    }

    private static func why(_ error: Error) -> String {
        (error as? Failure)?.why ?? "\(error)"
    }
}

/// Between a session thread and its screen: after a session ended, the thread waits here
/// for the screen's word on whether to attach again, and for the time it named. Any
/// thread may call any of it.
final class Turn: @unchecked Sendable {
    private let lock = NSCondition()
    private var gone = false
    /// `.some(nil)` is "do not try again", `.some(seconds)` the wait before the next
    /// try, `.infinity` until the person is back; nil until the screen has decided.
    private var decided: TimeInterval??
    private var hurried = false
    private var moved = false

    var isGone: Bool {
        lock.lock()
        defer { lock.unlock() }
        return gone
    }

    /// The screen is gone: every wait ends and nothing is tried again.
    func leave() {
        lock.lock()
        gone = true
        lock.broadcast()
        lock.unlock()
    }

    /// The screen's word on whether to attach again, and after how long.
    func decide(_ wait: TimeInterval?) {
        lock.lock()
        decided = .some(wait)
        lock.broadcast()
        lock.unlock()
    }

    /// The person is back: a wait under way, or the next one, ends at once.
    func hurry() {
        lock.lock()
        hurried = true
        lock.broadcast()
        lock.unlock()
    }

    /// The phone is on another network: a wait for a time ends at once, now or the next
    /// one. A wait for the person does not; what it waits for has nothing to do with it.
    func move() {
        lock.lock()
        moved = true
        lock.broadcast()
        lock.unlock()
    }

    /// Called by the session thread once its session has ended: waits for the screen's
    /// word, then for the time it named, and answers whether to attach again.
    func waitToTryAgain() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        while decided == nil, !gone { lock.wait() }
        guard !gone, let wait = decided ?? nil else {
            decided = nil
            return false
        }
        decided = nil
        // A return to the front that came while the screen was still deciding counts.
        let until = wait.isFinite ? Date().addingTimeInterval(wait) : Date.distantFuture
        while !gone, !hurried, !(moved && wait.isFinite), lock.wait(until: until) {}
        (hurried, moved) = (false, false)
        return !gone
    }
}

extension Array {
    subscript(safe index: Int) -> Element? {
        indices.contains(index) ? self[index] : nil
    }
}

/// A machine's answer to "which terminals?", read for the list screen. What the machine
/// said is shown as plain bounded text, and what is missing is said: no list is not an
/// empty list, and an entry that cannot be opened is counted, not dropped.
enum Listing {
    /// Text from a machine as a label may show it: no control or direction characters,
    /// and no longer than `most`.
    static func plain(_ text: String, most: Int) -> String {
        let kept = text.unicodeScalars.filter { scalar in
            switch scalar.properties.generalCategory {
            case .control, .format, .lineSeparator, .paragraphSeparator, .surrogate, .privateUse, .unassigned:
                return false
            default:
                return true
            }
        }
        return String(String(String.UnicodeScalarView(kept)).prefix(most))
    }

    /// A machine by its address, without the port every machine has.
    static func machine(_ address: String) -> String {
        plain(address.hasSuffix(":22") ? String(address.dropLast(3)) : address, most: 260)
    }

    /// A login and its machine in `most` letters. Both ends stay: what tells two of them
    /// apart is as often at the end.
    static func ends(_ text: String, most: Int) -> String {
        let whole = plain(text, most: 260)
        return whole.count > most ? "\(whole.prefix((most - 1) / 2))…\(whole.suffix(most / 2))" : whole
    }

    /// How long an offered key is on the screen before it can be pinned. The button that
    /// asks for the key and the one that pins it share a place, so without this a fast
    /// answer between two taps would pin a key nobody read.
    static let compareTime: TimeInterval = 1.5

    static func canPin(shown: Date?, now: Date) -> Bool {
        guard let shown else { return false }
        return now.timeIntervalSince(shown) >= compareTime
    }

    /// What a machine said, to show in a sentence: plain, on one line and of a bounded
    /// length, since the machine chooses these words and the screen has to stay usable.
    static func said(_ word: Any?, or fallback: String) -> String {
        guard let word else { return fallback }
        let text = plain("\(word)", most: 160)
        return text.isEmpty ? fallback : text
    }

    /// A sent draft, repeated in a sentence: its start, and a mark where it was cut.
    static func quoted(_ draft: String) -> String {
        let text = plain(draft, most: 81)
        return text.count > 80 ? String(text.prefix(80)) + "…" : text
    }

    /// The last written rows of a screen, at most `most`, to repeat at reading size
    /// under a screen shown small: plain text, without the space a terminal pads with.
    static func tail(_ rows: [String], most: Int) -> [String] {
        let written = rows.map { plain($0, most: 400) }.map { row -> String in
            var row = row
            while row.last == " " { row.removeLast() }
            return row
        }.filter { !$0.isEmpty }
        return Array(written.suffix(most))
    }

    /// The work a machine named: what runs in terminals that can be opened, by their handle,
    /// and all the rest. Of two in one terminal the first is that terminal's, and the other
    /// keeps the handle. What another piece of work opened for itself, and what
    /// says nothing of its own, is named with that one.
    private static func work(_ listed: [Any]) -> (windows: [Doing], within: [String: Doing]) {
        var named: [(doing: Doing, session: Int?, owner: Int?, handle: String?)] = []
        for case let entry as [String: Any] in listed {
            func text(_ key: String, most: Int) -> String { plain(entry[key] as? String ?? "", most: most) }
            let since = (entry["since"] as? NSNumber).map { max(0, min($0.doubleValue, 1e12)) }
            let (pid, session) = (entry["pid"] as? Int, entry["session"] as? Int)
            named.append((
                Doing(
                    intent: text("intent", most: 200), program: text("program", most: 40),
                    folder: text("directory", most: 300), since: since.map(Date.init(timeIntervalSince1970:)),
                    key: "\(session ?? 0) \(pid ?? 0) \(Int(since ?? 0))", handle: entry["terminal"] as? String),
                session, entry["within"] as? Int, entry["terminal"] as? String))
        }
        func owner(_ at: Int) -> Int? {
            guard let session = named[at].owner, named[at].doing.intent.isEmpty, named[at].handle == nil else { return nil }
            return named.firstIndex { $0.session == session }
        }
        /// The one that is shown: what opened this can itself be named with another.
        func partOf(_ at: Int) -> Int? {
            guard var found = owner(at) else { return nil }
            for _ in named {
                guard let next = owner(found) else { return found }
                found = next
            }
            return nil
        }
        var (windows, within) = ([Doing](), [String: Doing]())
        let shown = named.indices.map(partOf)
        for (at, it) in named.enumerated() where shown[at] == nil {
            var doing = it.doing
            doing.opened = named.indices.filter { shown[$0] == at }.map { named[$0].doing.title }
            if let handle = it.handle, within[handle] == nil { within[handle] = doing } else { windows.append(doing) }
        }
        return (windows, within)
    }

    /// A JSON Boolean. JSONSerialization also bridges the numbers 0 and 1 to `Bool`.
    private static func flag(_ value: Any?) -> Bool? {
        (value as? NSNumber).flatMap { CFGetTypeID($0) == CFBooleanGetTypeID() ? $0.boolValue : nil }
    }

    /// `whole` only where the machine read all of its terminals, warned of nothing and
    /// every entry is among the rows: only then is the number of rows a count. `listed`
    /// where it gave a list at all.
    /// `windows` is the work that none of the rows shows, or `nil` where the machine did not
    /// say what is open.
    /// `called` is what the machine calls itself.
    static func read(_ reply: [String: Any])
        -> (rows: [Listed], note: String, whole: Bool, listed: Bool, windows: [Doing]?, called: String?) {
        if let why = reply["error"] { return ([], plain("\(why)", most: 300), false, false, nil, nil) }
        guard let list = reply["list"] as? [String: Any], let listed = list["terminals"] as? [Any] else {
            return ([], "The machine's answer was not a list of terminals.", false, false, nil, nil)
        }
        let told = list["work"] is [Any]
        let open = list["work"] as? [Any] ?? []
        // A machine names at most a hundred. Each is compared with the others, so an answer
        // with thousands must not hold the page up.
        let taken = open.prefix(200)
        var (windows, within) = work(Array(taken))
        let rows: [Listed] = listed.compactMap { entry in
            guard let entry = entry as? [String: Any], let handle = entry["handle"] as? String else { return nil }
            func text(_ key: String, most: Int) -> String { plain(entry[key] as? String ?? "", most: most) }
            // Of one whose state is unknown, its machine may know that nobody can open it again.
            let state = entry["state"] is String ? text("state", most: 80) : "unknown"
            return Listed(
                handle: handle, name: entry["name"] is String ? text("name", most: 80) : "(no name)",
                state: state == "unknown" && flag(entry["lost"]) == true ? "gone" : state,
                folder: text("cwd", most: 300), project: text("project", most: 80),
                doing: within.removeValue(forKey: handle))
        }
        // Work in a terminal that is not among them is shown all the same, without a way in.
        windows += within.values
        for at in windows.indices where !rows.contains(where: { $0.handle == windows[at].handle }) {
            windows[at].handle = nil
        }
        var notes: [String] = []
        let unread = open.count - taken.filter { $0 is [String: Any] }.count
        if unread > 0 {
            notes.append("\(unread) more \(unread == 1 ? "is" : "are") open there: the machine did not say what in a way this app reads.")
        }
        let missing = listed.count - rows.count
        if missing > 0 {
            notes.append(
                "\(missing) terminal\(missing == 1 ? " is" : "s are") not shown: the machine gave "
                    + "\(missing == 1 ? "it" : "them") no handle.")
        }
        // Only the JSON Boolean false confirms a complete list.
        let partial = flag(list["partial"])
        if partial == true {
            notes.append(told ? "The machine could not read everything that is open." : "The machine could not read all of its terminals.")
        }
        // The machine's own warnings, with or without the partial mark.
        let warnings = (list["warnings"] as? [Any] ?? []).map { plain("\($0)", most: 200) }
        // All of them, so the reasons for a gap can be read; past a hundred, counted.
        notes += warnings.prefix(100)
        if warnings.count > 100 {
            notes.append("and \(warnings.count - 100) more warning\(warnings.count == 101 ? "" : "s")")
        }
        if notes.isEmpty && (partial != false
            || (list["warnings"] != nil && !(list["warnings"] is [Any]))) {
            notes.append("The machine did not confirm that its list is complete.")
        }
        let whole = notes.isEmpty
        if listed.isEmpty, windows.isEmpty, notes.isEmpty {
            notes.append(told ? "Nothing is open on this machine." : "This machine has no terminals.")
        }
        let called = (list["machine"] as? String).map { plain($0, most: 40) }
        return (rows, notes.joined(separator: "\n"), whole, true, told ? windows : nil, called)
    }
}
