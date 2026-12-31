// Screen decoding and the composer's decisions, run by `make phone-logic-test`: no
// simulator, no host. Each test's name says the behaviour; `acts` is what would have
// gone to the session.
import Foundation
import CoreText

private final class MemoryMachineStorage {
    var values: [String: Data] = [:]
    var shortcutWrites = 0
    var failWrites = false
    var failingKey: String?
}

private func memoryMachineStore(
    _ storage: MemoryMachineStorage,
    canonicalize: @escaping (String) throws -> String = { $0 }
) -> MachineStore {
    MachineStore(
        read: { storage.values[$0] },
        store: { key, data in
            if key == MachineStore.lastTerminalKey { storage.shortcutWrites += 1 }
            if storage.failWrites || storage.failingKey == key { throw MachineStoreError.saveFailed(key) }
            if let data {
                storage.values[key] = data
            } else {
                storage.values.removeValue(forKey: key)
            }
        },
        canonicalize: canonicalize
    )
}

private func canonicalTestAddress(_ typed: String) throws -> String {
    switch typed {
    case "::1", "0:0:0:0:0:0:0:1", "[::1]:22", "[0:0:0:0:0:0:0:1]:22":
        return "[::1]:22"
    case "BOXI.EXAMPLE", "boxi.example", "BOXI.EXAMPLE.", "boxi.example:22":
        return "boxi.example:22"
    default:
        return typed
    }
}

struct Failure: Error {
    let why: String
}

var failures = 0
func check(_ ok: @autoclosure () -> Bool, _ what: String, line: Int = #line) {
    if !ok() {
        failures += 1
        print("FAILED line \(line): \(what)")
    }
}

/// A composer with what it sent, and whether the session takes acts.
final class Bench {
    var composing = Composing()
    var acts: [String] = []
    var refuses: String?
    var draft = ""

    func act(_ action: SessionAction) throws {
        let intent = action.request
        if let refuses { throw Failure(why: refuses) }
        let what = intent["act"] as? String ?? "?"
        acts.append(
            what == "submit" ? "submit \(String(reflecting: intent["text"] as? String ?? ""))"
                : what == "key" ? "key \(intent["key"] ?? "?")"
                : what == "scroll" ? "scroll \(intent["rows"] ?? "?") at \(intent["column"] ?? "?"),\(intent["row"] ?? "?")"
                : what)
    }
    func ask(_ intent: Composing.Intent, then next: Composing.Intent? = nil) {
        composing.ask(intent, then: next, id: 7, act: act)
    }
    func take(_ event: [String: Any], inFront: Bool = true) {
        if let left = composing.take(SessionEvent(event), draft: draft, inFront: inFront, id: 9, act: act) { draft = left }
    }
    /// Attached and live, as an observer.
    static func live() -> Bench {
        let bench = Bench()
        bench.take(["event": "screen", "status": "live"])
        bench.take(["event": "role", "role": "observer"])
        return bench
    }
    func granted(inFront: Bool = true) {
        take(["event": "role", "role": "controller"], inFront: inFront)
    }
}

func test(_ name: String, _ body: () -> Void) {
    let before = failures
    body()
    print("\(failures == before ? "PASS" : "FAIL") \(name)")
}

/// What one screen costs a native viewer, from the binding's JSON to painted pixels.
/// `make screen-costs` runs it with the events `native_bridge_stages` wrote.
enum ScreenCosts {
    nonisolated(unsafe) static var count = 0
    nonisolated(unsafe) static var bytes = 0
    /// Kept here, so the optimiser cannot remove the blocks that check the counting.
    nonisolated(unsafe) static var held: UnsafeMutableRawPointer?

    /// The hook malloc offers to profilers, so blocks made by Foundation and Core Text count too.
    typealias Logger = @convention(c) (UInt32, UInt, UInt, UInt, UInt, UInt32) -> Void
    static func counting(_ on: Bool) {
        guard let hook = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "malloc_logger") else {
            print("screen costs: malloc has no hook here")
            exit(1)
        }
        hook.assumingMemoryBound(to: Logger?.self).pointee = !on ? nil : { type, _, size, resized, _, _ in
            // Everything measured runs on the main thread; other threads' blocks are not its cost.
            guard type & 2 != 0, pthread_main_np() == 1 else { return }
            ScreenCosts.count += 1
            // A block that is resized reports its old address first, then its new size.
            ScreenCosts.bytes += Int(type & 4 != 0 ? resized : size)
        }
    }

    static func run(_ path: String) {
        // The first round also counts what Swift sets up once.
        for _ in 0..<2 {
            (count, bytes) = (0, 0)
            counting(true)
            held = malloc(100)
            held = realloc(held, 5000)
            counting(false)
            free(held)
        }
        guard count == 2, bytes == 5100 else {
            print("screen costs: counted \(count) blocks and \(bytes) bytes, not 2 and 5100")
            exit(1)
        }
        guard let all = try? String(contentsOfFile: path, encoding: .utf8) else {
            print("screen costs: no events at \(path)")
            exit(1)
        }
        // An app decodes and paints on the reader's thread and shows on the main one. Here
        // all three take turns on one thread, so none of them waits for another.
        print("style,work,sent,decode_us,paint_us,show_us,decode_allocations,decode_bytes,paint_allocations,paint_bytes")
        let events = all.split(separator: "\n").map { $0.split(separator: "\t", maxSplits: 1) }
        let font = CTFontCreateWithName("Menlo" as CFString, 13, nil)
        var start = 0
        while start < events.count {
            let name = events[start][0]
            let end = events[start...].firstIndex { $0[0] != name } ?? events.count
            let painter = Painter(font: font, scale: 2)
            let size = CGSize(width: 120 * painter.cell.width, height: 40 * painter.cell.height)
            guard painter.warm(), let canvas = painter.bitmap(size), let view = painter.bitmap(size) else { exit(1) }
            // As ScreenModel sets its canvas up.
            canvas.translateBy(x: 0, y: size.height)
            canvas.scaleBy(x: 1, y: -1)
            var frame: ScreenFrame?
            var samples = [[Double]](repeating: [], count: 7)
            for (i, event) in events[start..<end].enumerated() {
                autoreleasepool {
                    let json = Data(event[1].utf8)
                    func measured(_ work: () -> Void) -> [Double] {
                        (count, bytes) = (0, 0)
                        let began = DispatchTime.now().uptimeNanoseconds
                        work()
                        return [Double(DispatchTime.now().uptimeNanoseconds - began) / 1e3, Double(count), Double(bytes)]
                    }
                    var next: ScreenFrame?
                    // Every other sample counts, so counting never slows the timed ones.
                    counting(i % 2 == 1)
                    let decode = measured {
                        let object = try? JSONSerialization.jsonObject(with: json) as? [String: Any]
                        next = object.flatMap { SessionEvent(reading: $0, over: frame).frame }
                    }
                    var painted = false
                    let paint = measured {
                        painted = next.map { painter.paint($0.screen, role: .controller, in: canvas, over: frame?.screen) } ?? false
                    }
                    // As ScreenModel draws it into a view.
                    let show = measured {
                        guard let image = canvas.makeImage() else { return painted = false }
                        view.setFillColor(painter.theme.ground.cg)
                        view.fill(CGRect(origin: .zero, size: size))
                        view.draw(image, in: CGRect(origin: .zero, size: size))
                    }
                    counting(false)
                    guard painted else {
                        print("screen costs: \(name) stopped at event \(i)")
                        exit(1)
                    }
                    frame = next
                    guard i >= 20 else { return }
                    let values = i % 2 == 1 ? [(3, decode[1]), (4, decode[2]), (5, paint[1]), (6, paint[2])]
                        : [(0, decode[0]), (1, paint[0]), (2, show[0])]
                    for (column, value) in values { samples[column].append(value) }
                }
            }
            let middle = samples.map { $0.sorted()[$0.count / 2] }
            print(name, String(format: "%.1f,%.1f,%.1f,%.0f,%.0f,%.0f,%.0f", middle[0], middle[1], middle[2], middle[3], middle[4], middle[5], middle[6]), separator: ",")
            start = end
        }
    }
}

@main
enum PhoneLogicTests {
    static func main() {
        if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--costs" {
            return ScreenCosts.run(CommandLine.arguments[2])
        }
        test("leaving twice cannot strand a second grant behind a stalled control write") {
            let started = DispatchSemaphore(value: 0), resume = DispatchSemaphore(value: 0)
            let closed = DispatchSemaphore(value: 0)
            var actions: [String] = []
            let lane = ActionLane(write: { action in
                actions.append(action.request["act"] as! String)
                if actions.count == 1 {
                    started.signal()
                    _ = resume.wait(timeout: .now()+3)
                }
            }, close: { closed.signal() })
            var composer = Bench.live().composing
            composer.ask(.text("first"), id: 1, act: lane.offer)
            check(started.wait(timeout: .now()+1) == .success, "writer started")
            composer.left(act: lane.offer)
            let grant = SessionEvent(["event":"role", "role":"controller"])
            lane.observed(grant)
            _ = composer.take(grant, draft: "first", inFront: true, id: 1, act: lane.offer)
            check(composer.free, "cancelled grant settled")
            composer.ask(.text("second"), id: 2, act: lane.offer)
            composer.left(act: lane.offer)
            check(closed.wait(timeout: .now()+1) == .success, "full lane must retire on release")
            resume.signal()
            lane.drainForTest()
            check(actions == ["control"], "no reacquire after leaving: \(actions)")
        }
        test("a claimed draft rejected before admission is refused even after retirement") {
            let started = DispatchSemaphore(value: 0), cancelled = DispatchSemaphore(value: 0)
            let lane = ActionLane(write: { _ in
                started.signal()
                _ = cancelled.wait(timeout: .now()+2)
                throw Failure(why: "not admitted")
            }, close: { cancelled.signal() })
            try! lane.offer(.submit(42, "draft"))
            check(started.wait(timeout: .now()+1) == .success, "writer started")
            try! lane.offer(.release)
            lane.drainForTest()
            let refusal = lane.takeFailure()
            check(refusal?.receipt == .refused && refusal?.why == "not admitted", "lost refusal")
            check(lane.takeFailure() == nil, "only one refusal")
        }
        test("a drained disconnect settles a claimed but unadmitted draft before writer return") {
            let started = DispatchSemaphore(value: 0), resume = DispatchSemaphore(value: 0)
            let lane = ActionLane(write: { _ in
                started.signal()
                _ = resume.wait(timeout: .now()+12)
                throw Failure(why: "session ended")
            }, close: {})
            try! lane.offer(.submit(43, "draft"))
            check(started.wait(timeout: .now()+1) == .success, "writer started")
            let start = ContinuousClock.now
            let disconnect = SessionEvent(reading: ["event":"disconnected"], over: nil)
            let event = lane.finish(after: disconnect)
            resume.signal()
            lane.drainForTest()
            check(ContinuousClock.now - start < .seconds(1), "reader waited for the writer")
            check(event?.receipt == .refused && lane.takeFailure() == nil, "exactly one refusal")
        }
        test("release before the granted submission starts is definitely not sent") {
            let started = DispatchSemaphore(value: 0), resume = DispatchSemaphore(value: 0)
            let lane = ActionLane(write: { action in
                guard case .control = action else { fatalError("retired draft reached the binding") }
                started.signal()
                _ = resume.wait(timeout: .now()+2)
            }, close: {})
            try! lane.offer(.control)
            check(started.wait(timeout: .now()+1) == .success, "writer started")
            lane.observed(SessionEvent(["event":"role","role":"controller"]))
            try! lane.offer(.submit(1,"once"))
            try! lane.offer(.release)
            let answer = lane.takeFailure()
            check(answer?.kind == .receipt && answer?.receipt == .refused, "cancelled before admission")
            resume.signal()
            lane.drainForTest()
            check(lane.takeFailure() == nil, "one outcome")
        }
        test("only a drained binding can settle a missing admission, never a local display error") {
            for written in [false, true] {
                let lane = ActionLane(write: { _ in }, close: {})
                try! lane.offer(.submit(1,"draft"))
                lane.drainForTest()
                let bad = SessionEvent(reading: ["event":"screen","changed":[0]], over: nil)
                check(bad.rejectedFrame && !bad.drained, "drain after local decode failure")
                lane.retire()
                if written {
                    lane.observed(SessionEvent(["event":"receipt","state":"written"]))
                }
                let end = written ? SessionEvent(reading: ["event":"disconnected"], over: nil) : bad
                check(lane.finish(after: end) == nil, "do not invent a refusal")
            }
        }
        test("a burst queues one view invalidation until the main thread draws") {
            let notice = PaintNotice()
            check(notice.schedule(), "first paint schedules")
            for _ in 0..<1000 { check(!notice.schedule(), "coalesce outstanding paints") }
            notice.consume()
            check(notice.schedule(), "paint during draw schedules the next draw")
        }
        test("a grant may arrive before the control write returns") {
            let started = DispatchSemaphore(value: 0), grant = DispatchSemaphore(value: 0)
            let sent = DispatchSemaphore(value: 0)
            let lane = ActionLane(write: { action in
                if case .control = action {
                    started.signal()
                    _ = grant.wait(timeout: .now()+2)
                } else { sent.signal() }
            }, close: {})
            try! lane.offer(.control)
            check(started.wait(timeout: .now()+1) == .success, "writer started")
            lane.observed(SessionEvent(["event":"role","role":"controller"]))
            check((try? lane.offer(.submit(1,"once"))) != nil, "admit granted follow-up")
            grant.signal()
            lane.drainForTest()
            check(sent.wait(timeout: .now()) == .success, "follow-up sent")
        }
        test("a Return held behind a line that ends in Tab follows the Tab, also while that is on its way") {
            let started = DispatchSemaphore(value: 0), resume = DispatchSemaphore(value: 0)
            var written: [String] = []
            let lane = ActionLane(write: { action in
                written.append(action.request["act"] as! String)
                if case .key = action {
                    started.signal()
                    _ = resume.wait(timeout: .now()+3)
                }
            }, close: {})
            var composer = Bench.live().composing
            _ = composer.take(SessionEvent(["event":"role","role":"controller"]), draft: "", inFront: true, id: 1, act: lane.offer)
            composer.ask(.text("cd pro"), then: Composing.tab, id: 1, act: lane.offer)
            composer.hold()
            lane.drainForTest()
            let receipt = SessionEvent(["event":"receipt","state":"written"])
            lane.observed(receipt)
            _ = composer.take(receipt, draft: "cd pro", inFront: true, id: 2, act: lane.offer)
            check(started.wait(timeout: .now()+1) == .success, "Tab started")
            check(composer.takeHeld(), "the held Return is due")
            composer.ask(.enter, id: 3, act: lane.offer)
            check(composer.sending?.isReturn == true, "Return was lost: \(composer.outcome)")
            // Behind that line nothing more is taken while the writer stalls.
            for more in [SessionAction.key("tab"), .submit(4, "x")] {
                check((try? lane.offer(more)) == nil, "a stalled writer took more")
            }
            resume.signal()
            lane.drainForTest()
            check(written == ["submit", "key", "submit"], "\(written)")
        }
        test("a line behind a stalled key is not sent once the terminal is left") {
            let started = DispatchSemaphore(value: 0), resume = DispatchSemaphore(value: 0)
            var written: [String] = []
            let lane = ActionLane(write: { action in
                written.append(action.request["act"] as! String)
                started.signal()
                _ = resume.wait(timeout: .now()+3)
            }, close: {})
            try! lane.offer(.key("tab"))
            check(started.wait(timeout: .now()+1) == .success, "Tab started")
            check((try? lane.offer(.submit(1, "\r"))) != nil, "the line follows")
            try! lane.offer(.release)
            check(lane.takeFailure()?.receipt == .refused, "it is known that it was not sent")
            resume.signal()
            lane.drainForTest()
            check(written == ["key"], "\(written)")
        }
        test("a failed release cannot skip a receipt already queued by the binding") {
            let lane = ActionLane(write: { action in
                if case .release = action { throw Failure(why: "relay closed") }
            }, close: {})
            try! lane.offer(.submit(1,"once"))
            lane.drainForTest()
            try! lane.offer(.release)
            lane.drainForTest()
            check(lane.takeFailure() == nil, "drain the binding, no synthetic disconnect")
        }
        test("release cancels a stuck submission instead of waiting behind it") {
            let started = DispatchSemaphore(value: 0), unblock = DispatchSemaphore(value: 0)
            let cancelled = DispatchSemaphore(value: 0)
            let lane = ActionLane(write: { _ in
                started.signal()
                _ = unblock.wait(timeout: .now() + 2)
            }, close: { cancelled.signal() })
            try! lane.offer(.submit(42, "first"))
            check(started.wait(timeout: .now() + 1) == .success, "writer started")
            try! lane.offer(.release)
            check(cancelled.wait(timeout: .now() + 1) == .success, "release retired route")
            check(lane.takeFailure() == nil, "a started write must not be reported as unsent")
            unblock.signal()
            check((try? lane.offer(.control)) == nil, "retired route cannot reacquire")
        }
        test("a new size follows a grant, goes before what is typed next and never past an unanswered line") {
            let hold = DispatchSemaphore(value: 0), lock = NSLock()
            var written: [String] = []
            let lane = ActionLane(write: { action in
                lock.withLock { written.append(action.request["act"] as? String ?? "?") }
                if case .control = action { hold.wait() }
            }, close: {})
            try! lane.offer(.control)
            check((try? lane.offer(.resize(50, 24))) == nil, "a size went out before control was granted")
            lane.observed(SessionEvent(["event": "role", "role": "controller"]))
            check((try? lane.offer(.resize(50, 24))) != nil, "the grant did not make way for the size")
            check((try? lane.offer(.submit(1, "ls"))) != nil, "the size stands in the way of a line")
            hold.signal()
            lane.drainForTest()
            check((try? lane.offer(.resize(50, 40))) != nil, "no new size after a line was written")
            lane.drainForTest()
            check(lock.withLock { written } == ["control", "resize", "submit", "resize"], "\(written)")
            let request = SessionAction.resize(50, 24).request
            check(request["cols"] as? Int == 50 && request["rows"] as? Int == 24, "\(request)")
        }

        test("opening the keyboard asks for control, sends nothing and says only a refusal") {
            let b = Bench.live()
            b.composing.takeControl(act: b.act)
            check(b.acts == ["control"] && b.composing.goesWell, "\(b.acts) \(b.composing.outcome)")
            b.composing.takeControl(act: b.act)
            b.draft = "ls"
            b.composing.hold()
            b.granted()
            check(b.acts == ["control"] && b.composing.controller && b.composing.free, "\(b.acts)")
            check(b.composing.outcome.isEmpty, b.composing.outcome)
            check(b.composing.takeHeld(), "the Return pressed meanwhile was lost")
            b.composing.takeControl(act: b.act)
            check(b.acts == ["control"], "asked again with control: \(b.acts)")

            let busy = Bench.live()
            busy.composing.takeControl(act: busy.act)
            busy.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(busy.composing.outcome == "Another device has control. You can look, but not type.",
                  busy.composing.outcome)
            check(!busy.composing.goesWell && busy.composing.free, "the refusal is not said")

            // Nothing was to be sent, so nothing is said not to have been.
            for event in [["event": "screen", "status": "last-seen"], ["event": "disconnected", "why": "gone"]] {
                let cut = Bench.live()
                cut.composing.takeControl(act: cut.act)
                cut.take(event)
                check(cut.composing.waiting == nil && !cut.composing.outcome.contains("Not sent"), cut.composing.outcome)
            }
            let left = Bench.live()
            left.composing.takeControl(act: left.act)
            left.composing.left(act: left.act)
            check(!left.composing.outcome.contains("Not sent"), left.composing.outcome)
        }

        test("control is taken from another device only after that device was named, and by a tap") {
            let b = Bench.live()
            check(!b.composing.canTakeOver, "offered though nobody has it")
            b.composing.takeOver(act: b.act)
            check(b.acts.isEmpty, "\(b.acts)")
            b.ask(.text("ls"))
            b.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(b.composing.canTakeOver && b.acts == ["control"], "\(b.acts)")
            b.composing.takeOver(act: b.act)
            check(b.acts == ["control", "take-over"] && !b.composing.canTakeOver, "\(b.acts)")
            b.composing.takeOver(act: b.act)
            b.granted()
            // The line that was refused is not sent by it; the person looks and runs it.
            check(b.acts == ["control", "take-over"] && b.composing.controller, "\(b.acts)")
            check(b.composing.goesWell && !b.composing.canTakeOver, b.composing.outcome)

            // Taken back at the other device: said, and it can be taken again.
            b.take(["event": "role", "role": "observer"])
            b.take(["event": "refused", "reason": "lease-lost", "why": "gone"])
            check(!b.composing.controller && b.composing.canTakeOver, "\(b.composing.outcome)")
            check(b.composing.outcome.contains("Another device may have taken it"), b.composing.outcome)
            // The answer to a key from before that comes late changes none of it.
            b.take(["event": "refused", "reason": "previous-control", "why": "no longer yours"])
            check(b.composing.canTakeOver && b.composing.outcome.contains("may have taken it"), b.composing.outcome)

            // A host that cannot do it says why, and it is not offered again.
            b.composing.takeOver(act: b.act)
            b.take(["event": "refused", "why": "this terminal was started by an older Kajo"])
            check(b.composing.outcome.contains("older Kajo") && !b.composing.canTakeOver, b.composing.outcome)

            // Nor by a helper from before it, which hears only that control is asked for.
            let old = Bench.live()
            old.composing.takeControl(act: old.act)
            old.take(["event": "refused", "reason": "control-busy", "why": "held"])
            old.composing.takeOver(act: old.act)
            old.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(old.composing.outcome.contains("too old") && !old.composing.canTakeOver, old.composing.outcome)
            // Asked for in the ordinary way again, it is as before.
            old.composing.takeControl(act: old.act)
            old.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(!old.composing.outcome.contains("too old") && old.composing.canTakeOver, old.composing.outcome)

            // One that was given up does not colour the next refusal.
            let gone = Bench.live()
            gone.composing.takeControl(act: gone.act)
            gone.take(["event": "refused", "reason": "control-busy", "why": "held"])
            gone.composing.takeOver(act: gone.act)
            gone.composing.left(act: gone.act)
            gone.take(["event": "refused", "why": "no"])
            gone.composing.takeControl(act: gone.act)
            gone.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(!gone.composing.outcome.contains("too old") && gone.composing.canTakeOver, gone.composing.outcome)

            // A warning that a line may have arrived outlives it, granted or not.
            let warned = Bench.live()
            warned.ask(.text("ls"))
            warned.granted()
            warned.take(["event": "receipt", "state": "partly-written", "written": 1, "of": 2])
            let warning = warned.composing.outcome
            check(warned.composing.needsDeliveryReview, warning)
            for refused in [true, false] {
                warned.take(["event": "role", "role": "observer"])
                warned.take(["event": "refused", "reason": "lease-lost", "why": "gone"])
                check(warned.composing.outcome.hasPrefix(warning)
                    && warned.composing.outcome.contains("may have taken it"), warned.composing.outcome)
                warned.composing.takeOver(act: warned.act)
                if refused { warned.take(["event": "refused", "why": "no"]) } else { warned.granted() }
                check(warned.composing.needsDeliveryReview && warned.composing.outcome.hasPrefix(warning),
                      warned.composing.outcome)
                check(warned.composing.outcome.contains("The host refused: no.") == refused, warned.composing.outcome)
            }

            // Why it was refused is not said any more once control came in the ordinary way.
            let later = Bench.live()
            later.ask(.text("ls"))
            later.granted()
            later.take(["event": "receipt", "state": "partly-written", "written": 1, "of": 2])
            let kept = later.composing.outcome
            later.take(["event": "role", "role": "observer"])
            later.take(["event": "refused", "reason": "lease-lost", "why": "gone"])
            later.composing.takeOver(act: later.act)
            later.take(["event": "refused", "why": "no"])
            check(later.composing.outcome != kept, "the refusal is not said")
            later.composing.takeControl(act: later.act)
            later.granted()
            check(later.composing.outcome == kept, later.composing.outcome)

            // Nor on a connection that is gone.
            let cut = Bench.live()
            cut.composing.takeControl(act: cut.act)
            cut.take(["event": "refused", "reason": "control-busy", "why": "held"])
            cut.take(["event": "disconnected", "why": "gone"])
            check(!cut.composing.canTakeOver, "offered without a connection")
        }

        func page(_ start: Int, _ lines: [String], fresh: Bool = false, newest: Bool = true, at sequence: Int = 1) -> [String: Any] {
            ["status": "ready", "sequence": sequence, "start": start, "lines": lines, "wraps": lines.map { _ in false },
             "fresh": fresh, "newest": newest]
        }

        test("rows above the screen join what is known, and only a fresh page replaces it") {
            var above = Above()
            above.reads(true)
            above.take(page(4, ["e", "f"], fresh: true), columns: 9)
            above.take(page(2, ["c", "d"]), columns: 9)
            above.take(page(6, ["g"]), columns: 9)
            check(above.start == 2 && above.rows.compactMap(\.first?.text) == ["c", "d", "e", "f", "g"], "\(above)")
            check(above.row(1) == nil && above.row(7) == nil && above.row(6)?.first?.text == "g", "\(above)")
            // An answer that came too late, or one with a gap, changes nothing.
            above.take(["status": "expired"], columns: 9)
            above.take(page(0, ["x"]), columns: 9)
            above.take(page(9, ["x"]), columns: 9)
            check(above.start == 2 && above.end == 7, "\(above)")
            // The text page has them where nothing is missing before the screen.
            var screen = Screen()
            (screen.columns, screen.rows, screen.lines, screen.above) = (9, 1, [[Run(x: 0, text: "now")]], 7)
            screen.sequence = 1
            func text(_ row: Int?, of total: Int = 7) -> String {
                let whole = above.over(screen, pressed: row, of: total)
                let word = Reading(whole.screen, at: whole.row.map { .init(row: $0, column: 0) })
                return word.text + "|" + (word.word.map { (word.text as NSString).substring(with: $0) } ?? "")
            }
            check(text(nil) == "c\nd\ne\nf\ng\nnow|" && text(0) == "c\nd\ne\nf\ng\nnow|now", text(0))
            check(text(-4) == "c\nd\ne\nf\ng\nnow|d", text(-4))
            // With a gap, a press takes the part it was in. Its row was counted on an older screen.
            screen.above = 8
            check(text(0) == "now|now" && text(-4) == "c\nd\ne\nf\ng|d" && text(-7) == "c\nd\ne\nf\ng|", text(-4))
            check(text(-5, of: 8) == "c\nd\ne\nf\ng|d", text(-5, of: 8))
            above.take(page(0, ["new"], fresh: true), columns: 9)
            check(above.start == 0 && above.end == 1, "\(above)")
        }

        test("rows above a wide and low screen do not take all the memory") {
            func pixels(_ size: CGSize) -> CGFloat { size.width * size.height * pow(Above.scale(3, for: size), 2) }
            check(Above.scale(3, for: CGSize(width: 1344, height: 800)) == 3, "a usual one is painted as finely as its screen")
            // 512 columns and as many rows as fit on a phone when all of them are in view.
            for rows in [400, 1000] {
                let size = CGSize(width: 512 * 8.4, height: CGFloat(rows) * 18)
                check(pixels(size) <= 16_000_000 && pixels(size) > 4_000_000, "\(rows) rows: \(pixels(size))")
            }
            check(Above.scale(3, for: .zero) == 3, "no rows")
        }

        test("rows above the screen are kept only while they are read") {
            var above = Above()
            above.saw(sequence: 5)
            above.take(page(0, ["a"], fresh: true, at: 5), columns: 9)
            check(above.rows.isEmpty, "nobody reads")
            above.reads(true)
            above.take(page(0, ["a"], fresh: true, at: 4), columns: 9)
            check(above.rows.isEmpty, "an answer from before the reading")
            above.take(page(0, ["a"], at: 5), columns: 9)
            check(above.rows.isEmpty, "an answer that goes on with rows of the reading before")
            above.take(page(0, ["a"], fresh: true, at: 5), columns: 9)
            check(above.row(0) != nil, "\(above)")
            // More output does not take them away, but they are not put before its screen
            // until they were found to fit.
            above.saw(sequence: 6)
            check(above.row(0) != nil, "\(above)")
            func text(_ sequence: Int, pressed: Int? = nil) -> String {
                var screen = Screen()
                (screen.columns, screen.rows, screen.lines) = (9, 1, [[Run(x: 0, text: "now")]])
                (screen.above, screen.sequence) = (1, sequence)
                return Reading(above.over(screen, pressed: pressed, of: 1).screen).text
            }
            check(text(5) == "a\nnow" && text(6) == "now" && text(6, pressed: -1) == "a", text(6))
            above.take(page(1, [], newest: false, at: 6), columns: 9)
            check(text(6) == "now", "older rows say nothing about the newest")
            above.take(page(1, [], at: 6), columns: 9)
            check(text(6) == "a\nnow", "\(above)")
            above.reads(false)
            check(above.rows.isEmpty && text(6, pressed: -1) == "now", "\(above)")
            above.take(page(0, ["a"], fresh: true, at: 7), columns: 9)
            check(above.rows.isEmpty, "an answer after the reading")
        }

        test("the host is asked for rows that are missing or may have moved, and no others") {
            var above = Above()
            above.saw(sequence: 1)
            above.reads(true)
            check(above.asks(from: 60, of: 60) && !above.asks(from: 0, of: 0), "none known")
            above.take(page(28, (28..<60).map { "\($0)" }, fresh: true), columns: 9)
            above.moved()
            check(!above.asks(from: 44, of: 60), "all there")
            check(above.asks(from: 43, of: 60) && above.asks(from: 44, of: 61), "missing")
            // Another screen costs nothing until the person goes on. Then older rows that are
            // as they were do not settle it, only the newest do, also if another came since.
            above.saw(sequence: 2)
            check(!above.asks(from: 44, of: 60), "nobody went on")
            above.moved()
            check(above.asks(from: 44, of: 60), "moved")
            above.take(page(0, (0..<28).map { "\($0)" }, newest: false, at: 2), columns: 9)
            check(above.asks(from: 44, of: 60), "the older rows settled it")
            above.saw(sequence: 3)
            above.take(page(60, [], at: 2), columns: 9)
            check(!above.asks(from: 0, of: 60), "asked without end")
        }

        test("a row of plain text takes the cells it took in the terminal") {
            func at(_ line: String, columns: Int = 20, wraps: Bool = false) -> [String] {
                Above.runs(line, wraps: wraps, columns: columns).map { "\($0.x) \($0.text) \($0.span ?? 0) \($0.flags >> 15)" }
            }
            check(at("ls -la") == ["0 ls -la 0 0"], "\(at("ls -la"))")
            check(at("a日本b") == ["0 a 0 0", "1 日 2 0", "3 本 2 0", "5 b 0 0"], "\(at("a日本b"))")
            check(at("ok ✅ e\u{301}x") == ["0 ok  0 0", "3 ✅ 2 0", "5   0 0", "6 e\u{301} 1 0", "7 x 0 0"],
                  "\(at("ok ✅ e\u{301}x"))")
            check(at("│ ✓ →") == ["0 │ ✓ → 0 0"], "\(at("│ ✓ →"))")
            check(at("abc日", columns: 4) == ["0 abc 0 0"], "a row runs over the edge")
            check(at("", wraps: true) == ["0   0 1"] && at("ab", wraps: true) == ["0 ab 0 1"], "a line that runs on is cut")
        }

        test("a finger's rows go as whole rows, in one send, and turning back takes them back") {
            var turning = Turning()
            turning.touched()
            for _ in 0..<5 { turning.turned(-0.5) }
            check(turning.owed == -2, "half rows: \(turning.owed)")
            turning.turned(-0.5)
            check(turning.owed == -3, "the parts were lost: \(turning.owed)")
            turning.turned(5)
            check(turning.owed == 2, "turned back: \(turning.owed)")
            turning.turned(1e300)
            turning.turned(.nan)
            check(turning.owed == Turning.most, "more than one send takes: \(turning.owed)")
            turning.turned(-1e300)
            check(turning.owed == -Turning.most, "\(turning.owed)")
            turning.touched()
            check(turning.owed == 0, "a new touch goes on with the old rows")
        }

        test("a turn asks for control once for each touch and keeps its rows for the grant") {
            let b = Bench.live()
            var turning = Turning()
            func turn(_ rows: Double, on bench: Bench) {
                turning.turned(rows)
                bench.composing.turn(&turning, column: 3, row: 4, act: bench.act)
            }
            turning.touched()
            for _ in 0..<3 { turn(-1, on: b) }
            check(b.acts == ["control"] && turning.owed == -3, "\(b.acts) \(turning.owed)")
            check(b.composing.goesWell, b.composing.outcome)
            b.granted()
            turn(-1, on: b)
            check(b.acts == ["control", "scroll -4 at 3,4"] && turning.owed == 0, "\(b.acts) \(turning.owed)")
            check(b.composing.outcome.isEmpty, b.composing.outcome)
            // The turn before is still on its way: the rows wait and go together.
            b.refuses = "Previous action still pending."
            turn(-2, on: b)
            turn(-3, on: b)
            check(turning.owed == -5 && b.composing.outcome.isEmpty, "\(turning.owed) \(b.composing.outcome)")
            b.refuses = nil
            turn(0, on: b)
            check(b.acts.last == "scroll -5 at 3,4" && turning.owed == 0, "\(b.acts)")
            // Nothing is typed into a line on its way, and then the rows go.
            b.ask(.text("ls"))
            turn(2, on: b)
            check(b.acts.last == "submit \"ls\"" && turning.owed == 2, "\(b.acts)")
            b.take(["event": "receipt", "state": "written", "written": 2])
            turn(0, on: b)
            check(b.acts.last == "scroll 2 at 3,4", "\(b.acts)")

            // Somebody else has control: said once, and not asked again under the same finger.
            let busy = Bench.live()
            turning.touched()
            turn(-1, on: busy)
            busy.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(busy.composing.outcome == "Another device has control. You can look, but not type.",
                  busy.composing.outcome)
            for _ in 0..<3 { turn(-1, on: busy) }
            check(busy.acts == ["control"] && turning.owed == 0, "\(busy.acts) \(turning.owed)")
            turning.touched()
            turn(-1, on: busy)
            check(busy.acts == ["control", "control"], "a new touch does not ask: \(busy.acts)")

            // Left before the grant: control goes straight back and nothing turns.
            let left = Bench.live()
            turning.touched()
            turn(-1, on: left)
            left.composing.left(act: left.act)
            left.granted()
            turn(-1, on: left)
            check(left.acts == ["control", "release"], "\(left.acts)")

            // Not live: forgotten, not kept for the next connection.
            let gone = Bench.live()
            gone.granted()
            gone.take(["event": "screen", "status": "last-seen"])
            turning.touched()
            turn(-1, on: gone)
            check(gone.acts.isEmpty && turning.owed == 0, "\(gone.acts) \(turning.owed)")
        }

        test("a program that ends under the finger is said in plain words and keeps the connection") {
            let b = Bench.live()
            b.granted()
            var turning = Turning()
            turning.touched()
            turning.turned(-1)
            b.composing.turn(&turning, column: 1, row: 1, act: b.act)
            // As the binding labels every refusal of a controller that is not about control.
            b.take(["event": "refused", "why": "pointer outside enabled terminal", "reason": "previous-control"])
            check(b.composing.outcome == "The program did not take the scroll." && b.composing.controller,
                  b.composing.outcome)
            // The refusal of anything else is told as the host has it.
            b.ask(.key(name: "tab", said: "Tab"))
            b.take(["event": "refused", "why": "child ended"])
            check(b.composing.outcome.contains("child ended"), b.composing.outcome)

            let closed = NSLock()
            var closes = 0
            let lane = ActionLane(write: { action in
                if case .scroll = action { throw Failure(why: "this program does not scroll by itself") }
            }, close: { closed.withLock { closes += 1 } })
            try! lane.offer(.scroll(-1, column: 1, row: 1))
            lane.drainForTest()
            check(lane.takeFailure() == nil, "a turn that was not sent is reported")
            check((try? lane.offer(.key("tab"))) != nil, "the connection was given up for a turn")
            lane.drainForTest()
            check(closed.withLock { closes } == 0, "the connection was closed")
        }

        test("turns do not pile up, and what is typed next follows them") {
            let hold = DispatchSemaphore(value: 0), lock = NSLock()
            var written: [String] = []
            let lane = ActionLane(write: { action in
                lock.withLock { written.append(action.request["act"] as? String ?? "?") }
                if written.count == 1 { hold.wait() }
            }, close: {})
            try! lane.offer(.scroll(-1, column: 1, row: 1))
            check((try? lane.offer(.scroll(-1, column: 1, row: 1))) == nil, "a turn overtook the one before")
            check((try? lane.offer(.key("escape"))) != nil, "a key waits for a turn")
            hold.signal()
            lane.drainForTest()
            check(lock.withLock { written.prefix(2) } == ["scroll", "key"], "\(written)")
            let request = SessionAction.scroll(-3, column: 7, row: 9).request
            check(request["rows"] as? Int == -3 && request["column"] as? Int == 7 && request["row"] as? Int == 9, "\(request)")
            // Leaving in the middle of a turn gives control back on the same connection.
            let calm = DispatchSemaphore(value: 0)
            var shut = false
            let leaving = ActionLane(write: { _ in calm.wait() }, close: { lock.withLock { shut = true } })
            try! leaving.offer(.scroll(-1, column: 1, row: 1))
            try! leaving.offer(.release)
            calm.signal()
            calm.signal()
            leaving.drainForTest()
            check(!lock.withLock { shut }, "leaving in the middle of a turn closed the connection")
        }

        test("what is pressed while the keyboard asks for control goes with the grant, once") {
            let b = Bench.live()
            b.composing.takeControl(act: b.act)
            check(b.composing.ready && !b.composing.free, "a key does nothing until control is there")
            b.ask(.key(name: "tab", said: "Tab"))
            check(b.acts == ["control"], "asked for control twice: \(b.acts)")
            check(!b.composing.ready, "a second key would replace the first")
            b.ask(.key(name: "escape", said: "Escape"))
            b.granted()
            check(b.acts == ["control", "key tab"], "\(b.acts)")

            // Refused, it is said not to have gone, as if control had been asked for with it.
            let busy = Bench.live()
            busy.composing.takeControl(act: busy.act)
            busy.ask(.key(name: "tab", said: "Tab"))
            busy.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(busy.composing.outcome == "Another device has control. The key was not sent.", busy.composing.outcome)
            check(busy.acts == ["control"], "\(busy.acts)")

            // Leaving still takes it back before the grant.
            let left = Bench.live()
            left.composing.takeControl(act: left.act)
            left.ask(.key(name: "tab", said: "Tab"))
            left.composing.left(act: left.act)
            left.granted()
            check(!left.acts.contains("key tab"), "sent after leaving: \(left.acts)")
            check(left.composing.outcome.contains("Not sent"), left.composing.outcome)
        }

        test("Return may follow a receipt that beat the writer's return, but no unanswered line") {
            let entered = DispatchSemaphore(value: 0), hold = DispatchSemaphore(value: 0)
            let lock = NSLock()
            var written: [String] = []
            let lane = ActionLane(write: { action in
                lock.withLock { written.append(action.request["text"] as? String ?? "?") }
                if case .submit(1, _) = action { entered.signal(); hold.wait() }
            }, close: {})
            try! lane.offer(.submit(1, "make"))
            entered.wait()
            check((try? lane.offer(.submit(2, "\r"))) == nil, "Return overtook an unanswered line")
            lane.observed(SessionEvent(["event": "receipt", "state": "written"]))
            check((try? lane.offer(.submit(2, "\r"))) != nil, "the receipt did not make way for Return")
            hold.signal()
            lane.drainForTest()
            check(lock.withLock { written } == ["make", "\r"], "\(written)")
        }

        test("a stalled writer cannot hold Back or replay a retired action") {
            let started = DispatchSemaphore(value: 0), unblock = DispatchSemaphore(value: 0)
            let cancelled = DispatchSemaphore(value: 0), late = DispatchSemaphore(value: 0)
            let lane = ActionLane(write: { action in
                if case .control = action {
                    started.signal()
                    _ = unblock.wait(timeout: .now() + 2)
                } else { late.signal() }
            }, close: { cancelled.signal() })
            try! lane.offer(.control)
            check(started.wait(timeout: .now() + 1) == .success, "writer started")
            check((try? lane.offer(.key("tab"))) == nil, "no offline input behind a write")
            try! lane.offer(.release)
            lane.retire()
            check(cancelled.wait(timeout: .now() + 1) == .success, "close bypassed the stalled write")
            unblock.signal()
            lane.drainForTest()
            check(late.wait(timeout: .now()) == .timedOut, "retired actions discarded")
            check((try? lane.offer(.control)) == nil, "no more admission")
        }
        test("screen, control and receipt deadlines do not slide on unrelated output") {
            let start = ContinuousClock.now
            let lane = ActionLane(now: start, write: { _ in }, close: {})
            let later = start.advanced(by: .seconds(11))
            check(lane.expired(at: later), "no initial screen")
            let screen = SessionEvent(["event": "screen", "status": "live"])
            lane.observed(screen)
            try! lane.offer(.control)
            lane.drainForTest()
            lane.observed(screen)
            check(lane.expired(at: later), "no control response")
            lane.observed(SessionEvent(["event": "role", "role": "controller"]))
            check(!lane.expired(at: later), "granted")
            try! lane.offer(.submit(42,"once"))
            lane.drainForTest()
            lane.observed(screen)
            check(lane.expired(at: later), "no receipt")
            lane.observed(SessionEvent(["event": "receipt", "state": "written"]))
            check(!lane.expired(at: later), "receipt settles the wait")
        }
        test("native patches replace complete rows or leave the last cut intact") {
            let first: [String: Any] = [
                "frame": 1, "columns": 3, "rows": 2, "cursor": [0, 0],
                "text": ["old", "abc"], "runs": [[2, 0, "old"], [2, 0, "abc"]],
            ]
            var patch: [String: Any] = [
                "frame": 2, "columns": 3, "rows": 2, "cursor": [1, 0], "changed": [0],
                "text": ["界"], "runs": [[6, 0, "界", 2, 0, 0, -1]],
            ]
            let base = ScreenFrame(first, over: nil)
            let next = ScreenFrame(patch, over: base)
            check(next?.text == ["界", "abc"] && next?.screen.lines[0].first?.span == 2, "wide replacement")
            check(next?.screen.lines[1] == base?.screen.lines[1], "the untouched row remains")
            check(ScreenFrame(patch, over: nil) == nil, "no patch at bootstrap")
            patch["text"] = [String]()
            patch["runs"] = [NSArray]()
            patch["changed"] = [Int]()
            patch["cursor"] = [2, 1]
            let moved = ScreenFrame(patch, over: next)
            check(moved?.text == next?.text && moved?.screen.cursorY == 1, "cursor only")
            patch["text"] = ["ok", "bad"]
            patch["runs"] = [[2, 0, "ok"], [2, 0, "bad"]]
            for bad in [[0, 0], [1, 0], [0, 2], [-1, 0]] {
                patch["changed"] = bad
                check(ScreenFrame(patch, over: next) == nil, "invalid positions")
            }
            patch["changed"] = [0, 1]
            patch["runs"] = [[2, 0, "ok"], [2, 2, "bad"]]
            check(ScreenFrame(patch, over: next) == nil && next?.text == ["界", "abc"], "atomic rejection")
        }
        test("a retained canvas always matches a fresh full paint") {
            let font = CTFontCreateWithName("Menlo" as CFString, 14, nil)
            let painter = Painter(font: font, scale: 2)
            let reference = Painter(font: font, scale: 2)
            var screen = Screen(event: [
                "columns": 4, "rows": 4, "cursor": [0, 0], "cursor_visible": true, "status": "live",
                "runs": [[2, 0, "abcd"], [2], [6, 1, "界", 2, 1, 0, -1], [2]],
            ])
            let size = painter.size(of: screen)
            guard let ctx = CGContext(data: nil, width: Int(size.width * 2), height: Int(size.height * 2),
                bitsPerComponent: 8, bytesPerRow: 0, space: Painter.space,
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            else { return check(false, "canvas") }
            ctx.scaleBy(x: 2, y: 2)
            ctx.translateBy(x: 0, y: size.height)
            ctx.scaleBy(x: 1, y: -1)
            var previous: Screen?
            func compare(_ role: Role, _ expected: Int) {
                painter.paint(screen, role: role, in: ctx, over: previous)
                let actual = ctx.makeImage()?.dataProvider?.data
                let full = reference.image(screen, role: role)?.dataProvider?.data
                check(actual != nil && actual as Data? == full as Data?, "pixels match a full paint")
                check(painter.placed == expected, "only damaged rows placed")
                previous = screen
            }
            compare(.controller, 4)
            screen.cursorX = 2
            screen.cursorY = 2
            compare(.controller, 2)
            compare(.observer, 1)
            screen.cursorVisible = false
            compare(.observer, 1)
            screen.lines[3] = [Run(x: 0, text: "e\u{301}", span: 1)]
            compare(.observer, 1)
            screen.cursorVisible = true
            compare(.controller, 1)
            screen.live = false
            compare(.controller, 1)
            compare(.controller, 0)
        }
        test("the same session painted by changed rows and in full gives the same pixels") {
            let font = CTFontCreateWithName("Menlo" as CFString, 13, nil)
            let painter = Painter(font: font, scale: 2)
            let reference = Painter(font: font, scale: 2)
            func canvas(_ size: CGSize) -> CGContext? {
                let ctx = painter.bitmap(size)
                ctx?.translateBy(x: 0, y: size.height)
                ctx?.scaleBy(x: 1, y: -1)
                return ctx
            }
            // The app keeps one canvas for as long as the grid keeps its size.
            var kept: CGContext?
            var painted: Screen?
            var frame: ScreenFrame?
            var number = 0
            /// One event as the binding sends it: every row, or only the changed ones.
            func step(_ name: String, _ columns: Int, _ rows: Int, cursor: [Int],
                      changed: [Int]? = nil, _ runs: [[Any]], placed: Int) {
                number += 1
                var event: [String: Any] = [
                    "frame": number, "columns": columns, "rows": rows, "cursor": cursor,
                    "cursor_visible": true, "status": "live", "runs": runs.map { $0 as NSArray },
                    "text": runs.map { row in row.compactMap { $0 as? String }.joined() },
                ]
                if let changed { event["changed"] = changed }
                guard let next = ScreenFrame(event, over: frame) else { return check(false, "\(name): refused") }
                let size = painter.size(of: next.screen)
                if painted?.columns != columns || painted?.rows != rows { (kept, painted) = (canvas(size), nil) }
                guard let kept, let fresh = canvas(size) else { return check(false, "canvas") }
                check(painter.paint(next.screen, role: .controller, in: kept, over: painted), name)
                check(painter.placed == placed, "\(name): placed \(painter.placed) rows, expected \(placed)")
                reference.forget()
                check(reference.paint(next.screen, role: .controller, in: fresh), "\(name): in full")
                check(kept.height == Int(size.height * 2) && kept.width == Int(size.width * 2), "\(name): canvas")
                let differing = (0..<kept.height).filter {
                    memcmp(kept.data! + $0 * kept.bytesPerRow, fresh.data! + $0 * fresh.bytesPerRow, kept.width * 4) != 0
                }
                check(differing.isEmpty, "\(name): pixel rows \(differing) differ from a full paint")
                painted = next.screen
                frame = next
            }
            let blank: [Any] = [2]
            step("first screen", 6, 4, cursor: [0, 0], [[2, 0, "shell$"], blank, blank, blank], placed: 4)
            step("cursor only", 6, 4, cursor: [3, 2], changed: [], [], placed: 2)
            step("wide characters", 6, 4, cursor: [4, 1], changed: [1], [[6, 0, "界", 2, 0, -1, -1, 2, "ab", 0, 0, -1, -1]], placed: 2)
            step("the cursor on a wide character", 6, 4, cursor: [0, 1], changed: [], [], placed: 1)
            // A full-screen program takes every row, then changes one and leaves.
            step("alternate screen", 6, 4, cursor: [0, 0], changed: [0, 1, 2, 3],
                 [[2, 0, "~vim~~"], [2, 0, "~"], [2, 0, "~"], [2, 0, ":w"]], placed: 4)
            step("inside it", 6, 4, cursor: [2, 3], changed: [3], [[2, 0, ":q"]], placed: 2)
            step("back to the shell", 6, 4, cursor: [0, 2], changed: [0, 1, 2, 3],
                 [[2, 0, "shell$"], [6, 0, "界", 2, 0, -1, -1, 2, "ab", 0, 0, -1, -1], blank, blank], placed: 4)
            step("larger", 8, 5, cursor: [7, 4],
                 [[2, 0, "shell$"], [6, 0, "界", 2, 0, -1, -1, 2, "ab", 0, 0, -1, -1], blank, blank, [2, 0, "12345678"]], placed: 5)
            step("smaller", 4, 3, cursor: [3, 2], [[2, 0, "shel"], [2, 0, "l$"], [6, 0, "界", 2, 0, -1, -1]], placed: 3)
            step("cursor only, after a resize", 4, 3, cursor: [0, 0], changed: [], [], placed: 2)
        }
        test("scrolling reuses matching rows without carrying cursor pixels or stale styles") {
            let font = CTFontCreateWithName("Menlo" as CFString, 13, nil)
            let painter = Painter(font: font, scale: 2)
            let reference = Painter(font: font, scale: 2)
            let a = [Run(x: 0, text: "same")]
            let b = [Run(x: 0, text: "same", flags: 1)]
            let c = [Run(x: 0, text: "界", span: 2), Run(x: 2, text: "e\u{301}", span: 1)]
            let d = [Run(x: 1, text: "x", bg: RGB(80, 48, 120))]
            let e = [Run(x: 0, text: "next")]
            var screen = Screen()
            screen.columns = 4
            screen.rows = 6
            screen.live = true
            screen.cursorVisible = true
            screen.cursorX = 1
            let size = painter.size(of: screen)
            guard let ctx = CGContext(data: nil, width: Int(size.width * 2), height: Int(size.height * 2),
                bitsPerComponent: 8, bytesPerRow: 0, space: Painter.space,
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            else { return check(false, "scroll canvas") }
            ctx.scaleBy(x: 2, y: 2)
            ctx.translateBy(x: 0, y: size.height)
            ctx.scaleBy(x: 1, y: -1)
            var previous: Screen?
            func compare(_ lines: [[Run]], cursor: Int, role: Role, newRows: Int) {
                screen.lines = lines
                screen.cursorY = cursor
                check(painter.paint(screen, role: role, in: ctx, over: previous), "scroll paint succeeded")
                reference.forget()
                let actual = ctx.makeImage()?.dataProvider?.data
                let full = reference.image(screen, role: role)?.dataProvider?.data
                check(actual != nil && actual as Data? == full as Data?, "scroll matches fresh pixels")
                check(painter.painted == newRows, "expected \(newRows) rasterizations, got \(painter.painted)")
                previous = screen
            }
            compare([a, b, c, d, [], a], cursor: 2, role: .controller, newRows: 6)
            compare([b, c, d, [], a, e], cursor: 1, role: .observer, newRows: 1)
            // Reverse, keeping the header and footer fixed. Reuse an image twice.
            compare([b, a, c, d, d, e], cursor: 3, role: .controller, newRows: 0)
            compare([b, e, a, c, d, d], cursor: 0, role: .controller, newRows: 0)
            compare([a, c, d, d, [], b], cursor: 4, role: .observer, newRows: 1)
            painter.forget()
            previous = nil
            compare([a, c, d, d, [], b], cursor: 4, role: .observer, newRows: 6)
            // Equal as Swift strings, but the second row has two scalar cells.
            let composed = [Run(x: 0, text: "é")]
            let separate = [Run(x: 0, text: "e\u{301}")]
            compare([composed, a, c, d, [], b], cursor: 4, role: .observer, newRows: 1)
            compare([a, separate, c, d, [], b], cursor: 4, role: .observer, newRows: 1)
        }
        test("plain runs keep scalar positions, gaps and empty rows") {
            let screen = Screen(event: [
                "columns": 4, "rows": 2, "runs": [[2, 0, "éλ", 3, "x"], [2]],
            ])
            check(screen.lines == [[Run(x: 0, text: "éλ"), Run(x: 3, text: "x")], []],
                "a gap need not be padded with text")
        }
        test("several characters sent as one unit cannot paint neighbouring cells") {
            let painter = Painter(font: CTFontCreateWithName("Menlo" as CFString, 16, nil), scale: 1)
            let screen = Screen(event: [
                "columns": 3, "rows": 1, "runs": [[6, 1, "WWW", 1, 0, -1, -1]],
            ])
            guard let image = painter.image(screen, role: .observer),
                let data = image.dataProvider?.data
            else { return check(false, "render the row") }
            let pixels = data as Data
            let width = image.width / 3
            var ink = Set<Int>()
            for y in 0..<image.height {
                for x in 0..<image.width {
                    let offset = y * image.bytesPerRow + x * 4
                    if pixels[offset..<(offset + 4)] != pixels.prefix(4) { ink.insert(x / width) }
                }
            }
            check(ink == [1], "only the middle cell has ink")
        }
        test("a desktop's screen takes no more memory on a phone than a usual one") {
            let fine = Painter(font: CTFontCreateWithName("Menlo" as CFString, 14, nil), scale: 3)
            func pixels(_ painter: Painter, _ screen: Screen) -> CGFloat {
                let size = painter.size(of: screen)
                return size.width * size.height * painter.scale * painter.scale
            }
            let most: CGFloat = 16_000_000
            var last = fine
            for (columns, rows, scale) in [(80, 24, 3), (160, 60, 3), (251, 58, 2.5), (380, 100, 1.5), (512, 256, 1)] {
                var screen = Screen()
                (screen.columns, screen.rows) = (columns, rows)
                let painter = fine.within(most, for: screen, last: last)
                check(painter.scale == scale, "\(columns) x \(rows) at \(painter.scale), not \(scale)")
                // A letter's box is whole pixels, so it can take a little more than its share.
                check(pixels(painter, screen) < most * 1.2, "\(pixels(painter, screen)) pixels")
                check(fine.within(most, for: screen, last: painter) === painter, "the same one again")
                check(abs(painter.cell.height - fine.cell.height) <= 1, "about as large on the screen")
                last = painter
            }
            let small = Screen(event: ["columns": 2, "rows": 1, "runs": [[0, "A"]]])
            check(fine.within(most, for: small, last: last) === fine, "fine again when it is small again")
        }
        test("compact rows preserve one-cell graphemes and distinguish black from default") {
            let accent = "e\u{301}"
            let runs = Run.row([6, 0, accent, 1, 0, -1, 0, 1, "x", 0, 1, 0, -1], columns: 2)
            check(runs == [
                Run(x: 0, text: accent, span: 1, bg: RGB(0, 0, 0)),
                Run(x: 1, text: "x", flags: 1, fg: RGB(0, 0, 0)),
            ], "combining mark stays on the first cell")
            let screen = Screen(event: [
                "columns": 3, "rows": 1, "runs": [[6, 1, "界", 2, 0, 0x123456, -1]],
            ])
            check(screen.lines == [[Run(x: 1, text: "界", span: 2, fg: RGB(0x12, 0x34, 0x56))]],
                "wide character at the edge preserves RGB channel order")
        }
        test("a malformed compact row cannot paint a partial or truncated run") {
            let invalid: [NSArray] = [
                [], [3, 0, "x", 0], [2, 0, "x", 1], [6, 0, "x", 0, 0, -1],
                [2, false, "x"], [2, 1.5, "x"], [6, 0, "x", 3, 0, -1, -1],
                [6, 0, "x", 0, 0, -2, -1], [6, 0, "x", 0, 0, -1, 0x1000000],
                [2, 0, "ab", 1, "c"], [2, 1, "b", 0, "a"],
                [2, 2, "ab"], [6, 2, "界", 2, 0, -1, -1],
            ]
            for row in invalid {
                let screen = Screen(event: ["columns": 3, "rows": 1, "runs": [row]])
                check(screen.lines == [[]], "reject \(row)")
            }
        }
        test("loss of the previous lease cannot answer a new control request") {
            for reason in ["lease-lost", "previous-control"] {
                for leave in [false, true] {
                    let b = Bench.live()
                    b.granted()
                    b.take(["event": "role", "role": "observer"])
                    b.ask(.text("pwd"))
                    if leave { b.composing.left(act: b.act) }
                    b.take(["event": "refused", "reason": reason, "why": "expired"])
                    if leave { b.ask(.enter) }
                    b.granted()
                    let expected = leave ? ["control", "release"] : ["control", "submit \"pwd\""]
                    check(b.acts == expected, "\(b.acts)")
                    check(b.composing.controller != leave, b.composing.status)
                }
            }
        }

        test("a historical receipt identifies the earlier outcome and keeps the new draft") {
            for (state, words) in [("partly-written", "2 of 6"), ("written", "6 bytes"),
                                   ("refused", "denied"), ("busy", "busy")] {
                let b = Bench.live()
                b.granted()
                b.draft = "later"
                b.ask(.text(b.draft))
                b.take(["event": "receipt", "state": state, "repeat": true,
                        "written": state == "written" ? 6 : 2, "of": 6, "why": "denied"])
                check(b.draft == "later", b.draft)
                check(b.composing.outcome.contains(words), b.composing.outcome)
                check(b.composing.outcome.contains("earlier"), b.composing.outcome)
            }
        }

        test("a repeated success never clears a new draft") {
            let b = Bench.live()
            b.draft = "new"
            b.ask(.text("new"))
            b.granted()
            b.take(["event": "receipt", "state": "written", "repeat": true])
            check(b.draft == "new", "historical receipt cleared new text")
            check(b.composing.outcome.contains("earlier"), b.composing.outcome)
        }

        test("an evicted outcome is not a remembered receipt") {
            let b = Bench.live()
            b.draft = "new"
            b.ask(.text("new"))
            b.granted()
            b.take(["event": "receipt", "state": "duplicate", "repeat": true])
            check(b.draft == "new", "duplicate cleared draft")
            check(b.composing.outcome.contains("no longer available"), b.composing.outcome)
        }

        test("a control refusal cannot hide a partial or uncertain send") {
            for (state, words) in [("partly-written", "Only 1 of 2"), ("may-have-been-sent", "May have been sent")] {
                for early in [true, false] {
                    let b = Bench.live()
                    b.ask(.text("ls"))
                    b.granted()
                    let loss = ["event": "refused", "reason": "lease-lost", "why": "changed"]
                    if early { b.take(loss) }
                    b.take(["event": "receipt", "state": state, "written": 1, "of": 2])
                    if !early { b.take(loss) }
                    check(!b.composing.controller, "lease loss ignored")
                    b.take(["event": "disconnected"])
                    check(b.composing.outcome.contains(words), b.composing.outcome)
                    check(b.composing.needsDeliveryReview, "lost the pinned warning")
                }
            }
        }

        test("retry and contention do not depend on diagnostic words") {
            let b = Bench.live()
            b.ask(.enter)
            b.take(["event":"refused", "reason":"control-busy", "why":"other words"])
            check(b.composing.outcome.contains("Another device"), b.composing.outcome)
            let c = Bench()
            c.take(["event":"failed", "retry":"stop", "why":"open: changed"])
            check(c.composing.again == .infinity && c.composing.gaveUp, "a permanent failure is retried by itself")
        }
        test("nothing is sent before the terminal is shown") {
            let b = Bench()
            b.ask(.text("ls"))
            b.ask(.enter)
            b.ask(.key(name: "interrupt", said: "Interrupt"))
            check(b.acts.isEmpty, "\(b.acts)")
            check(!b.composing.free, "free before a screen")
        }

        test("text asks for control first and is sent once when it is granted") {
            let b = Bench.live()
            b.draft = "ls"
            b.ask(.text("ls"))
            check(b.acts == ["control"], "\(b.acts)")
            check(b.composing.outcome == "Asking for control…", b.composing.outcome)
            check(!b.composing.free, "free while waiting")
            b.granted()
            check(b.acts == ["control", "submit \"ls\""], "\(b.acts)")
            check(b.composing.status == "Live · You have control", b.composing.status)
            // A second grant sends nothing more.
            b.granted()
            check(b.acts.count == 2, "\(b.acts)")
            b.take(["event": "receipt", "state": "written"])
            check(b.composing.outcome == "Your text reached the terminal.", b.composing.outcome)
            check(b.draft.isEmpty, "the sent draft stays")
            check(b.composing.free, "not free after the receipt")
        }

        test("the controller sends at once, and Return is a carriage return that leaves the draft") {
            let b = Bench.live()
            b.granted()
            b.draft = "half a command"
            b.ask(.enter)
            check(b.acts == ["submit \"\\r\""], "\(b.acts)")
            b.take(["event": "receipt", "state": "written"])
            check(b.composing.outcome == "The Return key reached the terminal.", b.composing.outcome)
            check(b.draft == "half a command", "Return cleared the draft")
        }

        test("what is typed while a line is on its way stays, without the line that arrived") {
            for (typed, left) in [("ls", ""), ("lscd x", "cd x"), ("l", "l"), ("sl", "sl"), ("", "")] {
                let b = Bench.live()
                b.granted()
                b.draft = "ls"
                b.ask(.text("ls"))
                b.draft = typed
                b.take(["event": "receipt", "state": "written"])
                check(b.draft == left, "\(typed) left \(b.draft)")
            }
        }

        test("a line replaced while it is on its way stays whole, and Return runs it whole") {
            // Asked for with and without control: the draft can change in both waits.
            for control in [true, false] {
                let b = Bench.live()
                if control { b.granted() }
                b.draft = "echo"
                b.ask(.text("echo"), then: .enter)
                b.draft = "echo rm -rf build"
                b.composing.changed(from: 0)
                // What is typed behind it later does not make the old line part of it again.
                b.composing.changed(from: 17)
                b.composing.hold()
                if !control { b.granted() }
                b.take(["event": "receipt", "state": "written"])
                check(b.draft == "echo rm -rf build", "cut to \(b.draft)")
                b.take(["event": "receipt", "state": "written"])
                check(b.composing.takeHeld() && b.draft == "echo rm -rf build", b.draft)
                // The next line is a new one.
                b.ask(.text(b.draft))
                b.take(["event": "receipt", "state": "written"])
                check(b.draft.isEmpty, "the sent draft stays: \(b.draft)")
            }
            let b = Bench.live()
            b.granted()
            b.draft = "\u{1F600}"
            b.ask(.text(b.draft))
            b.draft += "ls"
            b.composing.changed(from: 2)
            b.take(["event": "receipt", "state": "written"])
            check(b.draft == "ls", "typed behind, by the editor's own count: \(b.draft)")
        }

        test("Return follows a line once all of it is written, and only then") {
            let b = Bench.live()
            b.draft = "make"
            b.ask(.text("make"), then: .enter)
            check(b.acts == ["control"], "\(b.acts)")
            b.granted()
            check(b.acts == ["control", "submit \"make\""], "Return did not wait: \(b.acts)")
            check(!b.composing.free && b.composing.goesWell, b.composing.outcome)
            b.take(["event": "receipt", "state": "written"])
            check(b.acts == ["control", "submit \"make\"", "submit \"\\r\""], "\(b.acts)")
            check(b.draft.isEmpty && !b.composing.free, "the line stays, or Return is not waited for")
            b.take(["event": "receipt", "state": "written"])
            check(b.acts.count == 3 && b.composing.free && b.composing.goesWell, "\(b.acts) \(b.composing.outcome)")
        }

        test("Return never follows a line that did not arrive whole, or arrived after control was given back") {
            for state in ["partly-written", "may-have-been-sent", "busy", "duplicate", "refused"] {
                let b = Bench.live()
                b.granted()
                b.draft = "rm -r build/old"
                b.ask(.text(b.draft), then: .enter)
                b.take(["event": "receipt", "state": state, "written": 11, "of": 15])
                check(b.acts.count == 1 && !b.composing.goesWell, "\(state): \(b.acts) \(b.composing.outcome)")
                // Nor does it come with the next thing that is written.
                b.ask(.text("x"))
                b.take(["event": "receipt", "state": "written"])
                check(b.acts.count == 2, "\(state), then: \(b.acts)")
            }
            let b = Bench.live()
            b.granted()
            b.ask(.text("make"), then: .enter)
            b.composing.left(act: b.act)
            b.take(["event": "receipt", "state": "written"], inFront: false)
            check(b.acts == ["submit \"make\"", "release"], "\(b.acts)")
            check(b.composing.outcome == "Your text reached the terminal. Return was not pressed.", b.composing.outcome)
            check(!b.composing.goesWell, "a Return that was not pressed is not said")

            let refused = Bench.live()
            refused.granted()
            refused.ask(.text("make"), then: .enter)
            refused.refuses = "Not connected."
            refused.take(["event": "receipt", "state": "written"])
            check(refused.composing.outcome == "Your text reached the terminal. Return was not pressed.",
                  refused.composing.outcome)
            check(refused.composing.free, "still waiting for a Return that was not sent")
        }

        test("Tab follows a half-written word, so the shell completes it") {
            let b = Bench.live()
            b.granted()
            b.draft = "cd pro"
            b.ask(.text("cd pro"), then: .key(name: "tab", said: "Tab"))
            check(b.acts == ["submit \"cd pro\""], "\(b.acts)")
            b.take(["event": "receipt", "state": "written"])
            check(b.acts == ["submit \"cd pro\"", "key tab"] && b.draft.isEmpty && b.composing.free, "\(b.acts)")
        }

        test("a Return pressed while a line is on its way runs the next one, unless something came between") {
            func typedAhead() -> Bench {
                let b = Bench.live()
                b.granted()
                b.draft = "ls"
                b.ask(.text("ls"), then: .enter)
                b.draft = "lscd x"
                b.composing.hold()
                check(!b.composing.takeHeld(), "a held Return ran before the line")
                return b
            }
            let b = typedAhead()
            b.take(["event": "receipt", "state": "written"])
            check(!b.composing.takeHeld(), "a held Return overtook the first one")
            b.take(["event": "receipt", "state": "written"])
            check(b.composing.takeHeld() && b.draft == "cd x", b.draft)
            check(!b.composing.takeHeld(), "one Return ran two lines")

            let edited = typedAhead()
            edited.composing.edited()
            let left = typedAhead()
            left.composing.left(act: left.act)
            let broken = typedAhead()
            broken.take(["event": "receipt", "state": "partly-written", "written": 1, "of": 2])
            for (what, b) in [("edited", edited), ("left", left), ("broken", broken)] {
                for _ in 0..<2 { b.take(["event": "receipt", "state": "written"]) }
                b.granted()
                check(!b.composing.takeHeld(), "\(what): a held Return ran")
            }
            let cut = typedAhead()
            cut.take(["event": "disconnected", "why": "gone", "retry": "backoff"])
            cut.take(["event": "screen", "status": "live"])
            check(!cut.composing.takeHeld(), "a held Return ran on a new connection")
        }

        test("Return with nothing on its way is not held, and says why nothing ran") {
            let b = Bench.live()
            b.composing.hold()
            check(!b.composing.takeHeld(), "held with nothing on its way")
            b.take(["event": "screen", "status": "last-seen"])
            b.composing.hold()
            check(b.composing.outcome == "Not sent: the terminal is not live." && !b.composing.goesWell,
                  b.composing.outcome)
        }

        test("only news that asks for a look is not going well") {
            let b = Bench.live()
            check(b.composing.goesWell, "nothing said yet")
            b.ask(.key(name: "tab", said: "Tab"))
            check(b.composing.goesWell, b.composing.outcome)
            b.granted()
            check(b.composing.goesWell, b.composing.outcome)
            b.composing.say("The microphone is off.")
            check(!b.composing.goesWell, b.composing.outcome)
            let refused = Bench.live()
            refused.ask(.enter)
            refused.take(["event": "refused", "reason": "busy", "why": "held"])
            check(!refused.composing.goesWell, refused.composing.outcome)
        }

        test("a receipt cannot clear a byte-different spelling of the same name") {
            for state in ["written", "may-have-been-sent"] {
                let b = Bench.live()
                b.granted()
                b.draft = "cat caf\u{e9}"
                b.ask(.text(b.draft))
                let edited = "cat cafe\u{301}"
                b.draft = edited
                b.take(["event": "receipt", "state": state])
                check(b.draft.utf8.elementsEqual(edited.utf8), "\(state) erased an edited filename")
            }
        }

        test("an empty draft is not sent") {
            let b = Bench.live()
            b.ask(.text(""))
            check(b.acts.isEmpty, "\(b.acts)")
        }

        test("nothing more is sent while a submission is outstanding, keys included") {
            let b = Bench.live()
            b.granted()
            b.ask(.text("make"))
            b.ask(.text("again"))
            b.ask(.enter)
            b.ask(.key(name: "interrupt", said: "Interrupt"))
            check(b.acts == ["submit \"make\""], "\(b.acts)")
        }

        test("a key asks for control, is sent by name and is never said to have arrived") {
            let b = Bench.live()
            b.ask(.key(name: "interrupt", said: "Interrupt"))
            check(b.acts == ["control"], "\(b.acts)")
            b.granted()
            check(b.acts == ["control", "key interrupt"], "\(b.acts)")
            check(b.composing.outcome == "Interrupt key requested. Look at the terminal.", b.composing.outcome)
            check(b.composing.free, "a key has no receipt to wait for")
        }

        test("leaving while control is asked for sends nothing, even when the grant comes later") {
            for intent in [Composing.Intent.text("rm -r build"), .enter, .key(name: "interrupt", said: "Interrupt")] {
                let b = Bench.live()
                b.ask(intent)
                b.composing.left(act: b.act)
                check(b.acts == ["control", "release"], "\(intent): \(b.acts)")
                check(
                    b.composing.outcome == "Not sent: you left before control was granted.", b.composing.outcome)
                // The grant was already on its way and comes once the person is back.
                b.ask(.enter)
                check(b.acts == ["control", "release"], "asked again before cancellation settled")
                b.granted()
                check(!b.composing.controller && b.composing.status == "Live · Read only", b.composing.status)
                check(!b.acts.contains { $0.hasPrefix("submit") || $0.hasPrefix("key") }, "\(intent): \(b.acts)")
                b.take(["event": "role", "role": "observer"])
                b.ask(.enter)
                check(b.acts == ["control", "release", "control"], "new request lost")
            }
        }

        test("a cancelled request that was refused does not block the next one") {
            let b = Bench.live()
            b.ask(.enter)
            b.composing.left(act: b.act)
            b.take(["event": "refused", "reason": "control-busy", "why": "controller busy"])
            check(b.composing.free, "still waiting after cancellation")
            b.ask(.enter)
            b.granted()
            check(b.acts == ["control", "release", "control", "submit \"\\r\""], "\(b.acts)")
        }

        test("control granted while the app is not in front is given straight back") {
            let b = Bench.live()
            b.ask(.text("ls"))
            b.granted(inFront: false)
            check(b.acts == ["control", "release"], "\(b.acts)")
            check(b.composing.outcome == "Not sent: you left before control was granted.", b.composing.outcome)
        }

        test("leaving as the controller gives control back, and as an observer does nothing") {
            let b = Bench.live()
            b.composing.left(act: b.act)
            check(b.acts.isEmpty, "\(b.acts)")
            b.granted()
            b.composing.left(act: b.act)
            check(b.acts == ["release"], "\(b.acts)")
        }

        test("a refusal keeps the host's reason and says what was not sent") {
            let b = Bench.live()
            b.ask(.text("ls"))
            b.take(["event": "refused", "reason": "control-busy", "why": "controller busy"])
            check(b.composing.outcome == "Another device has control. Your draft was not sent.", b.composing.outcome)
            check(b.composing.free, "stuck after a refusal")
            b.ask(.key(name: "tab", said: "Tab"))
            b.take(["event": "refused", "why": "child ended"])
            check(b.composing.outcome == "The host refused: child ended. The key was not sent.", b.composing.outcome)
            b.take(["event": "refused", "why": "operation denied for attachment"])
            check(b.composing.outcome == "The host refused: operation denied for attachment.", b.composing.outcome)
            // A grant after a refusal sends nothing.
            b.granted()
            check(b.acts == ["control", "control"], "\(b.acts)")
        }

        test("an act the session does not take is said as not sent and nothing waits") {
            let b = Bench.live()
            b.refuses = "Not connected."
            b.ask(.text("ls"))
            check(b.composing.outcome == "Not sent: Not connected.", b.composing.outcome)
            check(b.composing.free, "stuck after a failed ask")
            b.refuses = nil
            b.granted()
            b.refuses = "the connection ended"
            b.ask(.text("ls"))
            check(b.composing.outcome == "Not sent: the connection ended", b.composing.outcome)
            check(b.composing.sending == nil, "waiting for a receipt that cannot come")
        }

        test("a failed role repaint stops input immediately but still accepts a receipt") {
            let b = Bench.live()
            b.granted()
            b.draft = "deploy"
            b.ask(.text("deploy"))
            b.composing.lostDisplay()
            b.take(["event": "screen", "status": "live"])
            b.granted()
            b.take(["event": "receipt", "state": "written"])
            b.ask(.enter)
            check(!b.composing.free && !b.composing.controller && b.acts.count == 1, "input suspended")
            check(b.draft.isEmpty && b.composing.sending == nil, "the real receipt still counts")
            b.take(SessionEvent.displayLost.raw)
            b.composing.trying()
            b.take(["event": "screen", "status": "live"])
            check(b.composing.free && !b.composing.controller, "a new attachment starts observing")
        }
        test("a rejected patch retires control and leaves an outstanding send uncertain") {
            let b = Bench.live()
            b.granted()
            b.draft = "deploy"
            b.ask(.text("deploy"))
            let event = SessionEvent(reading: ["event": "screen", "changed": [0]], over: nil)
            check(event.rejectedFrame && !event.drained, "a rejected patch must not end the receipt drain")
            b.take(event.raw)
            check(!b.composing.connected && !b.composing.controller, "no live control after display loss")
            check(b.composing.sending == nil && b.composing.outcome.contains("May have been sent"),
                "pending submission is uncertain")
            check(b.composing.again != nil && b.acts.count == 1, "reattach without replay")
        }
        test("a disconnect with a submission on its way says it may have been sent, once") {
            let b = Bench.live()
            b.granted()
            b.draft = "deploy"
            b.ask(.text("deploy"))
            b.take(["event": "disconnected", "why": "the connection ended"])
            check(
                b.composing.outcome == "May have been sent: “deploy”. It is not sent again.", b.composing.outcome)
            check(b.composing.status == "Disconnected: the connection ended", b.composing.status)
            check(!b.composing.free && !b.composing.controller, "still sending after a disconnect")
            b.ask(.text("deploy"))
            check(b.acts == ["submit \"deploy\""], "\(b.acts)")
        }

        test("a disconnect drops what waited for control and keeps the draft unsent") {
            let b = Bench.live()
            b.draft = "ls"
            b.ask(.text("ls"))
            b.take(["event": "disconnected"])
            check(b.composing.outcome == "Offline · Draft not sent.", b.composing.outcome)
            check(b.composing.waiting == nil, "still waiting")
            check(b.draft == "ls", "the draft was cleared")
        }

        test("each receipt is said in its own words and only a written or uncertain text clears the draft") {
            let said: [(String, [String: Any], String, Bool)] = [
                ("partly-written", ["written": 3, "of": 9],
                    "Only 3 of 9 bytes were written. Look at the command line; the rest is not sent again.", false),
                ("may-have-been-sent", [:],
                    "May have been sent: “ls”. Look at the terminal; it is not sent again.", true),
                ("busy", [:], "Not sent: another submission to this terminal is still outstanding.", false),
                ("duplicate", [:], "Not sent again. Look at the terminal.", false),
                ("refused", ["why": "read-only: take control first"], "Not sent: read-only: take control first.", false),
            ]
            for (state, more, words, clears) in said {
                let b = Bench.live()
                b.granted()
                b.draft = "ls"
                b.ask(.text("ls"))
                b.take(["event": "receipt", "state": state].merging(more) { a, _ in a })
                check(b.composing.outcome == words, "\(state): \(b.composing.outcome)")
                check(b.draft.isEmpty == clears, "\(state): draft \(b.draft)")
            }
        }

        test("being told it is an observer sends nothing that waits") {
            let b = Bench.live()
            b.ask(.text("ls"))
            b.take(["event": "role", "role": "observer"])
            check(b.acts == ["control"], "\(b.acts)")
            check(b.composing.status == "Live · Read only", b.composing.status)
        }

        test("after a grant that came while not in front, nothing waits and a later grant sends nothing") {
            let b = Bench.live()
            b.ask(.text("ls"))
            b.granted(inFront: false)
            check(b.composing.waiting == nil, "still waiting")
            b.take(["event": "role", "role": "observer"])
            check(b.composing.free, "buttons stay off")
            b.granted()
            check(b.acts == ["control", "release"], "\(b.acts)")
        }

        test("after giving control back the next send asks for it again") {
            let b = Bench.live()
            b.granted()
            b.composing.left(act: b.act)
            check(!b.composing.controller, "still the controller in its own eyes")
            check(b.composing.status == "Live · Read only", b.composing.status)
            b.ask(.key(name: "tab", said: "Tab"))
            check(b.acts == ["release", "control"], "\(b.acts)")
        }

        test("a key cannot be pinned in the moment it appears, nor before it is shown") {
            let shown = Date(timeIntervalSince1970: 1000)
            check(!Listing.canPin(shown: nil, now: shown), "never shown")
            check(!Listing.canPin(shown: shown, now: shown.addingTimeInterval(0.3)), "a double tap")
            check(!Listing.canPin(shown: shown, now: shown.addingTimeInterval(-5)), "a clock set back")
            check(Listing.canPin(shown: shown, now: shown.addingTimeInterval(Listing.compareTime)), "after the wait")
        }

        test("what the host says, and a long draft, are said plain and bounded") {
            let long = String(repeating: "x", count: 5000)
            let b = Bench.live()
            b.ask(.key(name: "tab", said: "Tab"))
            b.take(["event": "refused", "why": "no\u{1B}[31m\n" + long])
            check(b.composing.outcome.count < 300, "refusal of \(b.composing.outcome.count)")
            check(!b.composing.outcome.contains("\u{1B}") && !b.composing.outcome.contains("\n"), "refusal not plain")
            b.granted()
            b.draft = long
            b.ask(.text(long))
            b.take(["event": "receipt", "state": "may-have-been-sent"])
            check(b.composing.outcome.count < 300, "uncertain of \(b.composing.outcome.count)")
            check(b.composing.outcome.contains("…"), "a cut draft is marked as cut")
            let c = Bench.live()
            c.granted()
            c.ask(.text(long))
            c.take(["event": "disconnected", "why": long])
            check(c.composing.outcome.count < 300, "lost of \(c.composing.outcome.count)")
            check(c.composing.status.count < 300, "status of \(c.composing.status.count)")
            let d = Bench.live()
            d.take(["event": "failed", "retry": "backoff", "why": "open: " + long])
            check(d.composing.status.count < 300, "failure of \(d.composing.status.count)")
            check(d.composing.status.hasPrefix("open:"), d.composing.status)
        }

        test("an uncertain submission leaves a draft that changed meanwhile") {
            let b = Bench.live()
            b.granted()
            b.draft = "ls"
            b.ask(.text("ls"))
            b.draft = "ls -la"
            b.take(["event": "receipt", "state": "may-have-been-sent"])
            check(b.draft == "ls -la", b.draft)
        }

        test("a receipt for nothing outstanding changes nothing that is said") {
            let b = Bench.live()
            b.granted()
            b.ask(.key(name: "tab", said: "Tab"))
            b.take(["event": "receipt", "state": "written"])
            check(b.composing.outcome == "Tab key requested. Look at the terminal.", b.composing.outcome)
        }

        test("the status line says what the screen is and why a connection failed") {
            let b = Bench()
            check(b.composing.status == "Connecting…", b.composing.status)
            b.take(["event": "screen", "status": "live"])
            check(b.composing.status == "Live · Read only", b.composing.status)
            b.granted()
            b.take(["event": "screen", "status": "last-seen"])
            check(b.composing.status == "last-seen · Read only", b.composing.status)
            check(!b.composing.controller, "a stale screen still shows control")
            // A change of role does not call a past screen live.
            b.take(["event": "role", "role": "observer"])
            check(b.composing.status == "last-seen · Read only", b.composing.status)
            b.take(["event": "screen", "status": "ended"])
            b.granted()
            check(b.composing.status == "ended · Read only", b.composing.status)
            check(!b.composing.controller, "a late grant can no longer allow typing")
            // Nor is a terminal not yet shown: the role can come before the first screen.
            let early = Bench()
            early.take(["event": "role", "role": "observer"])
            check(early.composing.status == "Connecting…", early.composing.status)
            early.take(["event": "screen", "status": "live"])
            check(early.composing.status == "Live · Read only", early.composing.status)
            let c = Bench()
            c.take(["event": "failed", "why": "the host refused the key"])
            check(c.composing.status == "the host refused the key", c.composing.status)
            check(!c.composing.free, "free without a connection")
        }

        test("nothing is sent at a screen that is not live") {
            for status in ["ended", "last-seen", "unavailable", "synchronizing", ""] {
                let b = Bench()
                b.take(["event": "screen", "status": status])
                b.take(["event": "role", "role": "controller"])
                check(!b.composing.free, "\(status): free")
                b.ask(.text("ls"))
                b.ask(.enter)
                b.ask(.key(name: "interrupt", said: "Interrupt"))
                check(b.acts.isEmpty, "\(status): \(b.acts)")
            }
            // A live screen that stops being live stops sending too.
            let b = Bench.live()
            b.granted()
            b.take(["event": "screen", "status": "last-seen"])
            b.ask(.enter)
            check(b.acts.isEmpty, "\(b.acts)")
            b.take(["event": "screen", "status": "live"])
            b.ask(.enter)
            check(b.acts == ["submit \"\\r\""], "\(b.acts)")
        }

        test("what waits for control is dropped when the screen stops being live") {
            let b = Bench.live()
            b.ask(.text("ls"))
            b.take(["event": "screen", "status": "ended"])
            check(b.composing.waiting == nil, "still waiting")
            check(b.composing.outcome == "Not sent: the terminal is no longer live.", b.composing.outcome)
            b.granted()
            check(b.acts == ["control"], "\(b.acts)")
        }

        test("dictation and a previous send warning are both visible") {
            let b = Bench.live()
            b.granted()
            b.ask(.enter)
            b.take(["event": "receipt", "state": "may-have-been-sent"])
            b.composing.say("Microphone unavailable.")
            check(b.composing.outcome.contains("Microphone unavailable."), b.composing.outcome)
            check(b.composing.outcome.contains("May have been sent"), b.composing.outcome)
        }

        test("an uncertain outcome stays said when the connection then ends") {
            for (draft, intent) in [("next command", Composing.Intent.enter), ("ls", .text("ls"))] {
                let b = Bench.live()
                b.granted()
                b.draft = draft
                b.ask(intent)
                b.take(["event": "receipt", "state": "may-have-been-sent"])
                let said = b.composing.outcome
                check(said.hasPrefix("May have been sent"), said)
                b.take(["event": "disconnected", "why": "the connection ended"])
                check(b.composing.outcome == said, b.composing.outcome)
            }
            // A partly written one too.
            let b = Bench.live()
            b.granted()
            b.draft = "make test"
            b.ask(.text("make test"))
            b.take(["event": "receipt", "state": "partly-written", "written": 3, "of": 9])
            b.take(["event": "disconnected"])
            check(b.composing.outcome.hasPrefix("Only 3 of 9 bytes were written."), b.composing.outcome)
        }

        test("leaving the screen drops what waits, like leaving the app") {
            let b = Bench.live()
            b.ask(.enter)
            b.composing.left(act: b.act)
            check(b.composing.outcome == "Not sent: you left before control was granted.", b.composing.outcome)
            b.granted()
            check(b.acts == ["control", "release"], "\(b.acts)")
        }

        test("a machine's list is shown as it is, with what is missing said") {
            let whole = Listing.read(["list": ["terminals": [
                ["handle": "a:b:c", "name": "build", "state": "running"],
                ["handle": "a:b:d"],
            ], "partial": false, "warnings": []]])
            check(whole.rows.map(\.handle) == ["a:b:c", "a:b:d"], "\(whole.rows)")
            check(whole.rows[1].name == "(no name)" && whole.rows[1].state == "unknown", "\(whole.rows[1])")
            check(whole.note.isEmpty, whole.note)

            let none = Listing.read(["list": ["terminals": [], "partial": false]])
            check(none.rows.isEmpty && none.note == "This machine has no terminals.", none.note)

            // No list is not an empty list.
            for reply in [[:], ["list": "x"], ["list": ["partial": false]], ["list": ["terminals": "x"]]] as [[String: Any]] {
                let read = Listing.read(reply)
                check(read.rows.isEmpty, "\(read.rows)")
                check(read.note == "The machine's answer was not a list of terminals.", "\(reply): \(read.note)")
            }
            let failed = Listing.read(["error": "the host refused the key"])
            check(failed.note == "the host refused the key", failed.note)

            // Entries the app cannot open are counted, not dropped quietly.
            let holes = Listing.read(["list": ["terminals": [["handle": "a:b:c"], ["name": "lost"], "x"], "partial": false]])
            check(holes.rows.count == 1, "\(holes.rows)")
            check(holes.note == "2 terminals are not shown: the machine gave them no handle.", holes.note)

            // More work than any machine names is counted, not compared one by one.
            let many = (1...30_000).map { ["program": "make", "session": $0, "within": $0 + 1] as [String: Any] }
            let started = ContinuousClock.now
            let flood = Listing.read(["list": ["terminals": [], "work": many, "partial": false]])
            check(ContinuousClock.now - started < .seconds(2), "took \(ContinuousClock.now - started)")
            check(!flood.whole && flood.note.hasPrefix("29800 more are open there"), flood.note)

            // A partial list says so, with the machine's own warnings.
            let partial = Listing.read(["list": ["terminals": [["handle": "a:b:c"]], "partial": true,
                "warnings": ["store unreadable: /x", "second"]]])
            check(
                partial.note == "The machine could not read all of its terminals.\nstore unreadable: /x\nsecond",
                partial.note)
        }

        test("a machine's words are shown as plain bounded text") {
            let long = String(repeating: "n", count: 500)
            let read = Listing.read(["list": ["terminals": [
                ["handle": "h", "name": "a\u{1b}[2J\nb\u{202e}c\u{7f}", "state": long]
            ], "partial": true, "warnings": [long, "x\ny", 3] + Array(repeating: "w", count: 20)]])
            check(read.rows[0].name == "a[2Jbc", read.rows[0].name)
            check(read.rows[0].state.count == 80, "\(read.rows[0].state.count)")
            let lines = read.note.split(separator: "\n").map(String.init)
            // Every warning is kept, each as one bounded line.
            check(lines.count == 1 + 23, "\(lines.count) lines")
            check(lines[1].count == 200 && lines[2] == "xy" && lines[3] == "3", "\(lines[1].count), \(lines[2])")
            check(lines.last == "w", lines.last ?? "")
            // Past a hundred the rest is counted.
            let many = Listing.read(["list": ["terminals": [], "warnings": Array(repeating: "w", count: 130)]])
            let said = many.note.split(separator: "\n").map(String.init)
            check(said.count == 101 && said.last == "and 30 more warnings", "\(said.count): \(said.last ?? "")")
        }

        test("a lost connection is tried again, slower each time, and a live screen starts the count over") {
            let b = Bench.live()
            check(b.composing.again == nil, "trying again while live")
            var waits: [TimeInterval] = []
            for _ in 0..<6 {
                b.take(["event": "disconnected", "why": "the connection ended"])
                waits.append(b.composing.again ?? -1)
                b.composing.trying()
                check(b.composing.status == "Reconnecting…", b.composing.status)
                check(b.composing.again == nil, "a try under way still waits")
            }
            check(waits == [1, 2, 4, 8, 15, 15], "\(waits)")
            b.take(["event": "screen", "status": "live"])
            b.take(["event": "disconnected"])
            check(b.composing.again == 1, "\(String(describing: b.composing.again))")
        }

        test("a live screen retires offline notes but not outstanding receipt warnings") {
            for kind in ["local", "request", "return", "written-return", "partial", "uncertain"] {
                let b = Bench.live()
                b.draft = kind == "return" ? "" : "demo"
                if kind == "return" { b.ask(.enter) }
                if kind == "written-return" {
                    b.granted()
                    b.ask(.enter)
                    b.take(["event": "receipt", "state": "written"])
                }
                if kind == "request" { b.ask(.text(b.draft)) }
                if kind == "partial" || kind == "uncertain" {
                    b.granted()
                    b.ask(.text(b.draft))
                    b.take(["event": "receipt", "written": 2, "of": 4,
                            "state": kind == "partial" ? "partly-written" : "may-have-been-sent"])
                }
                let outcome = b.composing.outcome
                let actions = b.acts
                if kind != "return" { b.take(["event": "screen", "status": "last-seen"]) }
                b.take(["event": "disconnected"])
                b.composing.trying()
                b.take(["event": "screen", "status": "live"])
                b.take(["event": "role", "role": "observer"])
                check(b.composing.free && !b.composing.controller && b.acts == actions, "unexpected retry")
                if kind == "partial" || kind == "uncertain" || kind == "written-return" {
                    check(!outcome.isEmpty && b.composing.outcome == outcome, "lost \(kind) receipt")
                } else {
                    check(!b.composing.outcome.contains("Offline") && !b.composing.outcome.contains("Asking"),
                          "\(kind): \(b.composing.outcome)")
                    check(kind == "return" || b.draft == "demo", "draft lost")
                }
            }
        }

        test("a connection that could not be made is tried again too") {
            let b = Bench()
            b.take(["event": "failed", "retry": "backoff", "why": "open: could not connect: No route to host"])
            check(b.composing.again == 1, "\(String(describing: b.composing.again))")
            check(b.composing.status == "open: could not connect: No route to host", b.composing.status)
        }

        test("a machine that is not the pinned one, or refuses the key, is tried again only by the person") {
            for why in ["open: the host's key is not the pinned one", "open: the host refused the key", "Kajo is not installed there, or its helper cannot run: not found"] {
                let b = Bench()
                b.take(["event": "failed", "retry": "stop", "why": why])
                check(b.composing.again == .infinity, "\(why): \(String(describing: b.composing.again))")
                check(b.composing.status == why, b.composing.status)
                check(b.composing.gaveUp, "\(why): not said to be final")
                b.composing.trying()
                check(!b.composing.gaveUp, "given up while it tries")
            }
            // A terminal that is gone is not tried again at all, and none of this is a final screen.
            for b in [Bench(), Bench.live()] {
                b.take(["event": "disconnected", "retry": "stop", "reason": "terminal-gone", "why": "it stopped"])
                check(b.composing.gone && b.composing.again == nil && !b.composing.gaveUp && !b.composing.ended, b.composing.status)
                check(b.composing.status == "This terminal is gone: it stopped" && !b.composing.connected, b.composing.status)
            }
            let b = Bench.live()
            b.take(["event": "disconnected", "retry": "stop", "why": "changed"])
            check(!b.composing.gone, "any reason that stays is taken for a terminal that is gone")
            check(b.composing.gaveUp && b.composing.again == .infinity, "a lost connection that is final")
            for (event, retry) in [("disconnected", "backoff"), ("failed", "backoff"), ("failed", "foreground")] {
                let b = Bench()
                b.take(["event": event, "retry": retry, "why": "x"])
                check(!b.composing.gaveUp, "\(event), \(retry): given up")
            }
        }

        test("a grant or a refusal of control does not wipe what was said meanwhile") {
            let mic = "The microphone is off for Kajo. Turn it on in Settings."
            for leaves in [false, true] {
                let b = Bench.live()
                b.composing.takeControl(act: b.act)
                b.composing.say(mic)
                if leaves { b.composing.left(act: b.act) } else { b.granted() }
                check(b.composing.outcome == mic, "leaves \(leaves): “\(b.composing.outcome)”")
            }
            let busy = Bench.live()
            busy.composing.takeControl(act: busy.act)
            busy.composing.say(mic)
            busy.take(["event": "refused", "reason": "control-busy", "why": "held"])
            check(busy.composing.outcome == mic + " Another device has control. You can look, but not type.", busy.composing.outcome)
            let quiet = Bench.live()
            quiet.composing.takeControl(act: quiet.act)
            quiet.granted()
            check(quiet.composing.outcome.isEmpty, quiet.composing.outcome)
        }

        test("a failure on the phone itself waits for the person to come back, then tries again") {
            // The phone's key cannot be read while the phone is locked: no use asking on
            // a timer, and no reason to give up for good.
            let b = Bench.live()
            b.take(["event": "disconnected"])
            b.composing.trying()
            b.take(["event": "failed", "retry": "foreground", "why": "The phone's key could not be read (Keychain status -25308)."])
            check(b.composing.again == .infinity, "\(String(describing: b.composing.again))")
            // It does not count as a try: the next wait is not longer for it.
            b.composing.trying()
            b.take(["event": "failed", "retry": "backoff", "why": "open: could not connect: timed out"])
            check(b.composing.again == 2, "\(String(describing: b.composing.again))")
        }

        test("a terminal that ended is not attached to again") {
            let b = Bench.live()
            b.take(["event": "screen", "status": "ended"])
            b.take(["event": "disconnected", "why": "stopped"])
            check(b.composing.again == nil, "tried again after the end")
            check(b.composing.status == "ended · Read only", b.composing.status)
            let c = Bench.live()
            c.granted()
            c.ask(.enter)
            c.take(["event": "screen", "status": "ended"])
            c.take(["event": "disconnected", "retry": "stop"])
            check(c.composing.status == "ended · Read only", c.composing.status)
            check(c.composing.outcome.contains("May have been sent"), c.composing.outcome)
        }

        test("attaching again sends nothing: it observes, and the next send asks for control") {
            let b = Bench.live()
            b.granted()
            b.draft = "deploy"
            b.ask(.text("deploy"))
            b.take(["event": "disconnected", "why": "the connection ended"])
            let said = b.composing.outcome
            b.composing.trying()
            b.take(["event": "screen", "status": "live"])
            b.take(["event": "role", "role": "observer"])
            check(b.acts == ["submit \"deploy\""], "\(b.acts)")
            check(b.composing.outcome == said, "the uncertain outcome was written over: \(b.composing.outcome)")
            check(b.composing.status == "Live · Read only", b.composing.status)
            check(b.draft == "deploy", "the draft of an uncertain send was cleared")
            b.ask(.enter)
            check(b.acts == ["submit \"deploy\"", "control"], "\(b.acts)")
        }

        /// Runs `waitToTryAgain` on a thread of its own; answers its result and the
        /// seconds it took, or nil if it had not come back after `limit` seconds.
        func waited(_ turn: Turn, limit: TimeInterval, meanwhile: () -> Void) -> (again: Bool, took: TimeInterval)? {
            let done = DispatchSemaphore(value: 0)
            let began = Date()
            var result = false
            // Taken on the waiting thread, when the wait ends: not after `meanwhile`,
            // which would hide a wait that ended too early.
            var took: TimeInterval = 0
            Thread.detachNewThread {
                result = turn.waitToTryAgain()
                took = Date().timeIntervalSince(began)
                done.signal()
            }
            meanwhile()
            guard done.wait(timeout: .now() + limit) == .success else {
                turn.leave()
                return nil
            }
            return (result, took)
        }

        test("the session thread waits for the screen's word, then for the time it named") {
            let turn = Turn()
            let named = waited(turn, limit: 3) {
                Thread.sleep(forTimeInterval: 0.2)
                turn.decide(0.3)
            }
            check(named?.again == true, "\(String(describing: named))")
            check((named?.took ?? 0) >= 0.45 && (named?.took ?? 9) < 2, "\(String(describing: named))")
            let no = waited(turn, limit: 3) { turn.decide(nil) }
            check(no?.again == false, "\(String(describing: no))")
        }

        test("a screen reads as lines: rows that run on are joined, the empty end is dropped") {
            let wrapped = 1 << 15
            var screen = Screen()
            (screen.columns, screen.rows) = (10, 6)
            screen.lines = [
                [Run(x: 0, text: "cargo test", flags: wrapped)], [Run(x: 1, text: "--lib")],
                [], [Run(x: 0, text: "ok"), Run(x: 2, text: "    ", flags: 4)], [], [Run(x: 0, text: "  ", flags: 4)],
            ]
            let reading = Reading(screen)
            check(reading.text == "cargo test --lib\n\nok", "\(reading.text.debugDescription)")
            screen.lines[5] = [Run(x: 0, text: "end")]
            check(Reading(screen).text == "cargo test --lib\n\nok    \n\nend", "\(Reading(screen).text.debugDescription)")
            check(Reading(screen).copied() == "cargo test --lib\n\nok\n\nend", "\(Reading(screen).copied().debugDescription)")
            let part = NSRange(location: 6, length: 16)
            check(Reading(screen).copied(part) == "test --lib\n\nok", "\(Reading(screen).copied(part).debugDescription)")
            // A blank that was chosen between words stays; one at the end of a line does not.
            for (from, length, copied) in [(0, 6, "cargo "), (17, 4, "\nok"), (18, 3, "ok"), (5, 1, " "), (0, 0, "")] {
                let part = NSRange(location: from, length: length)
                check(Reading(screen).copied(part) == copied, "\(Reading(screen).copied(part).debugDescription)")
            }
            check(Reading(Screen()).text.isEmpty, "an empty screen has text")
            check(Reading(Screen()).copied().isEmpty, "an empty screen copies something")
        }

        test("the text of a screen that is not live says so where it cannot be scrolled away") {
            check(Reading.when(ended: false, old: false, time: "14:03") == "14:03", "live")
            check(Reading.when(ended: false, old: true, time: "14:03") == "not live since 14:03", "lost")
            check(Reading.when(ended: false, old: true, time: nil) == "not live", "lost, time unknown")
            check(Reading.when(ended: true, old: false, time: "14:03") == "final screen", "ended")
        }

        test("a long press takes the whole word under it, or none") {
            var screen = Screen()
            (screen.columns, screen.rows) = (24, 3)
            screen.lines = [[Run(x: 0, text: "see src/main.rs now")], [], [Run(x: 0, text: "In a/b.rs, why?... , or.")]]
            func word(_ row: Int, _ column: Int) -> String? {
                let reading = Reading(screen, at: .init(row: row, column: column))
                return reading.word.map { (reading.text as NSString).substring(with: $0) }
            }
            check(word(0, 7) == "src/main.rs", "\(String(describing: word(0, 7)))")
            check(word(0, 18) == "now", "\(String(describing: word(0, 18)))")
            // Without what belongs to the sentence; a mark that stands alone is itself.
            check(word(2, 4) == "a/b.rs", "\(String(describing: word(2, 4)))")
            check(word(2, 12) == "why", "\(String(describing: word(2, 12)))")
            check(word(2, 19) == ",", "\(String(describing: word(2, 19)))")
            check(word(2, 22) == "or", "\(String(describing: word(2, 22)))")
            for (row, column) in [(0, 3), (0, 21), (1, 2), (3, 0), (0, -1), (0, 24), (-1, 0)] {
                check(word(row, column) == nil, "\(row) \(column): \(String(describing: word(row, column)))")
            }
        }

        test("only a web address that is written out can be opened") {
            var screen = Screen()
            (screen.columns, screen.rows) = (40, 5)
            let wrapped = 1 << 15
            screen.lines = [
                [Run(x: 0, text: "Read README.md, main.rs or example.com.")],
                [Run(x: 0, text: "Open https://example.com/login?code=abcd", flags: wrapped)], [Run(x: 0, text: "efgh, then go on")],
                [Run(x: 0, text: "(http://localhost:3000/a) file:///etc/x")], [Run(x: 0, text: "mailto:a@example.com tel:123456789")],
            ]
            let found = Reading(screen).links.map(\.address.absoluteString)
            check(found == ["https://example.com/login?code=abcdefgh", "http://localhost:3000/a"], "\(found)")
            // Pressed anywhere, it is selected whole, over the wrap as well; beside it, not.
            func word(_ row: Int, _ column: Int) -> String? {
                let reading = Reading(screen, at: .init(row: row, column: column))
                return reading.word.map { (reading.text as NSString).substring(with: $0) }
            }
            for (row, column) in [(1, 5), (1, 10), (1, 12), (1, 30), (2, 3)] {
                check(word(row, column) == found.first, "\(row), \(column): \(String(describing: word(row, column)))")
            }
            check(word(3, 17) == found.last, "\(String(describing: word(3, 17)))")
            check(word(1, 1) == "Open", "\(String(describing: word(1, 1)))")
            check(word(2, 7) == "then", "\(String(describing: word(2, 7)))")
        }

        test("coming back ends a wait at once, also one that would never end") {
            let turn = Turn()
            let long = waited(turn, limit: 3) {
                turn.decide(15)
                Thread.sleep(forTimeInterval: 0.2)
                turn.hurry()
            }
            check(long?.again == true && (long?.took ?? 9) < 2, "\(String(describing: long))")
            let forever = waited(turn, limit: 3) {
                turn.decide(.infinity)
                Thread.sleep(forTimeInterval: 0.2)
                turn.hurry()
            }
            check(forever?.again == true && (forever?.took ?? 9) < 2, "\(String(describing: forever))")
            // Without anyone coming back it does wait.
            let still = waited(turn, limit: 0.6) { turn.decide(.infinity) }
            check(still == nil, "an endless wait ended by itself: \(String(describing: still))")
        }

        test("another network ends a wait for a time, never a wait for the person") {
            let turn = Turn()
            let long = waited(turn, limit: 3) {
                turn.decide(15)
                Thread.sleep(forTimeInterval: 0.2)
                turn.move()
            }
            check(long?.again == true && (long?.took ?? 9) < 2, "\(String(describing: long))")
            let early = waited(turn, limit: 3) {
                turn.move()
                turn.decide(15)
            }
            check(early?.again == true && (early?.took ?? 9) < 2, "\(String(describing: early))")
            // The phone may be locked: only the person ends this one.
            let person = Turn()
            let still = waited(person, limit: 3) {
                person.decide(.infinity)
                person.move()
                Thread.sleep(forTimeInterval: 0.5)
                person.hurry()
            }
            check(still?.again == true && (still?.took ?? 0) >= 0.45, "\(String(describing: still))")
        }

        test("coming back while the screen is still deciding is not lost") {
            let turn = Turn()
            let kept = waited(turn, limit: 3) {
                Thread.sleep(forTimeInterval: 0.1)
                turn.hurry()
                Thread.sleep(forTimeInterval: 0.3)
                turn.decide(.infinity)
            }
            check(kept?.again == true && (kept?.took ?? 9) < 2, "\(String(describing: kept))")
            check((kept?.took ?? 0) >= 0.35, "came back before the screen had decided: \(String(describing: kept))")
            // Coming back does not overrule a "no": the screen's word is still waited for.
            let refused = Turn()
            let no = waited(refused, limit: 3) {
                refused.hurry()
                Thread.sleep(forTimeInterval: 0.2)
                refused.decide(nil)
            }
            check(no?.again == false, "\(String(describing: no))")
            check((no?.took ?? 0) >= 0.18, "did not wait for the screen's word: \(String(describing: no))")
        }

        test("leaving the screen ends every wait and nothing is tried again") {
            for wait in [nil, 15, TimeInterval.infinity] as [TimeInterval?] {
                let turn = Turn()
                let left = waited(turn, limit: 3) {
                    if let wait { turn.decide(wait) }
                    Thread.sleep(forTimeInterval: 0.2)
                    turn.leave()
                }
                check(left?.again == false && (left?.took ?? 9) < 2, "\(String(describing: wait)): \(String(describing: left))")
                check(turn.isGone, "not gone")
            }
        }

        test("line breaks in a draft are counted, since each presses Return") {
            check(Composing.lineBreaks(in: "ls") == 0, "none")
            check(Composing.lineBreaks(in: "rm x\n") == 1, "one")
            check(Composing.lineBreaks(in: "a\r\nb\nc") == 3, "three")
        }

        test("only a list the machine read in full, with every entry shown, counts as whole") {
            for (value, whole) in [("false", true), ("true", false), ("0", false), ("1", false), ("null", false)] {
                let json = Data(#"{"list":{"terminals":[],"partial":\#(value),"warnings":[]}}"#.utf8)
                let reply = try! JSONSerialization.jsonObject(with: json) as! [String: Any]
                check(Listing.read(reply).whole == whole, "incorrect list completeness for \(value)")
            }
            let one: [String: Any] = ["handle": "a:b:c"]
            check(Listing.read(["list": ["terminals": [one], "partial": false]]).whole, "a full list")
            check(Listing.read(["list": ["terminals": [], "partial": false]]).whole, "an empty machine is whole too")
            check(!Listing.read(["error": "the host refused the key"]).whole, "an error")
            check(!Listing.read(["nothing": 1]).whole, "not a list")
            check(!Listing.read(["list": ["terminals": [one], "partial": true]]).whole, "partial")
            for list: [String: Any] in [
                ["terminals": []], ["terminals": [], "partial": "unknown"],
                ["terminals": [], "partial": false, "warnings": "missing"],
            ] {
                let result = Listing.read(["list": list])
                check(!result.whole && !result.note.isEmpty, "missing completeness was counted as empty")
            }
            check(!Listing.read(["list": ["terminals": [one, ["name": "lost"]]]]).whole, "an entry not shown")
            check(!Listing.read(["list": ["terminals": [one], "warnings": ["w"]]]).whole, "a warning")
        }

        test("the last lines are the last written rows, in order, without the blank ones after them") {
            let rows = ["$ make", "ok   ", "", "agent> go? (y/n)   ", "", ""]
            check(Listing.tail(rows, most: 2) == ["ok", "agent> go? (y/n)"], "\(Listing.tail(rows, most: 2))")
            check(Listing.tail(rows, most: 9) == ["$ make", "ok", "agent> go? (y/n)"], "all three")
            check(Listing.tail(["", "   "], most: 3).isEmpty, "a blank screen has no last lines")
            check(Listing.tail([], most: 3).isEmpty, "no screen has none")
        }

        test("the last lines are shown as plain text of a bounded length") {
            let rows = ["a\u{1B}[31mb\u{202E}c", String(repeating: "x", count: 900)]
            let tail = Listing.tail(rows, most: 3)
            check(tail.first == "a[31mbc", "\(tail.first ?? "")")
            check(tail.last?.count == 400, "\(tail.last?.count ?? 0)")
        }

        test("machine storage canonicalizes legacy identities for warnings and last terminal") {
            let storage = MemoryMachineStorage()
            storage.values[MachineStore.machinesKey] = try! JSONEncoder().encode([
                Machine(address: "0:0:0:0:0:0:0:1", user: "alice", hostKey: "old"),
                Machine(address: "BOXI.EXAMPLE.", user: "bob", hostKey: "same"),
            ])
            storage.values[MachineStore.lastTerminalKey] = try! JSONEncoder().encode(
                LastTerminal(
                    address: "[0:0:0:0:0:0:0:1]:22", user: "alice", handle: "h", name: "n",
                    at: Date(timeIntervalSince1970: 1)))
            let store = memoryMachineStore(storage, canonicalize: canonicalTestAddress)
            let machines = try! store.all()
            check(
                machines.map { $0.address } == ["[::1]:22", "boxi.example:22"],
                "legacy addresses were not canonicalized: \(machines)")
            check(
                try! store.keyChanged(for: Machine(address: "::1", user: "bob", hostKey: "new")),
                "an equivalent IPv6 spelling hid a changed key")
            check(
                !(try! store.keyChanged(for: Machine(address: "boxi.example", user: "alice", hostKey: "same"))),
                "an equivalent DNS spelling invented a changed key")
            if let last = try! store.last() {
                check(
                    last.last.address == "[::1]:22" && last.machine.address == "[::1]:22",
                    "last terminal did not use the canonical identity")
            } else {
                check(false, "last terminal was lost during canonicalization")
            }
        }

        test("replacing a host key updates every user and forget revokes the machine") {
            let storage = MemoryMachineStorage()
            storage.values[MachineStore.machinesKey] = try! JSONEncoder().encode([
                Machine(address: "0:0:0:0:0:0:0:1", user: "alice", hostKey: "old"),
            ])
            storage.values[MachineStore.lastTerminalKey] = try! JSONEncoder().encode(
                LastTerminal(
                    address: "::1", user: "alice", handle: "h", name: "n",
                    at: Date(timeIntervalSince1970: 1)))
            let store = memoryMachineStore(storage, canonicalize: canonicalTestAddress)
            let offered = Machine(address: "::1", user: "bob", hostKey: "new")
            try! store.pin(offered)
            try! store.pin(offered)
            let machines = try! store.all()
            check(machines.count == 2, "pin duplicated a user: \(machines)")
            check(
                machines.first { $0.user == "alice" }?.hostKey == "new"
                    && machines.first { $0.user == "bob" }?.hostKey == "new",
                "replacement left an old key trusted: \(machines)")
            try! store.forget(Machine(address: "[::1]:22", user: "alice", hostKey: "new"))
            check(try! store.all().isEmpty, "forget left another user's key behind")
            check(storage.values[MachineStore.lastTerminalKey] == nil, "forget left a last-terminal shortcut")
        }

        test("corrupt machine data and failed writes never become an empty store or a silent save") {
            let storage = MemoryMachineStorage()
            let corrupt = Data("not json".utf8)
            storage.values[MachineStore.machinesKey] = corrupt
            let store = memoryMachineStore(storage, canonicalize: canonicalTestAddress)
            do {
                _ = try store.all()
                check(false, "corrupt data was accepted as a machine list")
            } catch {
                check(true, "corrupt data was reported")
            }
            do {
                try store.pin(Machine(address: "::1", user: "bob", hostKey: "new"))
                check(false, "a pin overwrote corrupt data")
            } catch {
                check(true, "a pin was blocked by corrupt data")
            }
            check(storage.values[MachineStore.machinesKey] == corrupt, "failed pin changed the stored bytes")
            storage.values.removeValue(forKey: MachineStore.machinesKey)
            storage.failWrites = true
            do {
                try store.save([Machine(address: "::1", user: "bob", hostKey: "new")])
                check(false, "a failed write was reported as success")
            } catch {
                check(true, "a failed write was reported")
            }
            check(storage.values[MachineStore.machinesKey] == nil, "failed write published data")
        }

        test("the type of a terminal has steps, and is remembered") {
            check(TypeSize(12).points == 12 && TypeSize(12.6).points == 13 && TypeSize(15.4).points == 16, "nearest")
            check(TypeSize(0).points == 8 && TypeSize(400).points == 20, "within the steps")
            check(TypeSize(.nan).points == 12 && TypeSize(-.infinity).points == 12, "not a number")
            check(TypeSize(14).stepped(1) == TypeSize(16) && TypeSize(9).stepped(-1) == TypeSize(8), "stepped")
            check(TypeSize(20).stepped(1) == nil && TypeSize(8).stepped(-1) == nil, "past the last step")

            let storage = MemoryMachineStorage()
            let store = memoryMachineStore(storage, canonicalize: canonicalTestAddress)
            check(store.typeSize(usual: 13) == TypeSize(13), "nothing was set")
            try! store.keep(TypeSize(18))
            check(store.typeSize(usual: 13) == TypeSize(18), "forgotten")
            storage.values[MachineStore.typeKey] = Data("large".utf8)
            check(store.typeSize(usual: 13) == TypeSize(13), "one that cannot be read")
        }

        test("two fingers reach every size, and the whole width where no size makes it fit") {
            func left(_ points: CGFloat, _ whole: CGFloat?, _ fits: CGFloat? = nil) -> CGFloat? {
                TypeSize.left(at: points, whole: whole, fitting: fits.map { TypeSize($0) })?.points
            }
            check(left(8, nil) == 8 && left(12.4, nil) == 12 && left(19.5, nil) == 20, "all columns are in view anyway")
            // A little wider than the phone: some step makes every column fit.
            check(left(8, 11.3, 11) == 8 && left(10.4, 11.3, 11) == 10 && left(11.3, 11.3, 11) == 11, "all columns fit")
            check(left(11.6, 11.3, 11) == 12 && left(15.5, 11.3, 11) == 16, "not all of them")
            // Whole pixels make a step a little narrower or wider than its points say.
            check(left(7.82, 7.82, 8) == 8 && left(7.9, 7.82, 8) == 8, "the smallest step fits after all")
            check(left(8.9, 8.9, 9) == 9 && left(8.4, 8.9, 9) == 8, "the largest step that fits")
            check(left(11.02, 11.02, 10) == 10, "a step that is too wide after all")
            // Much wider: the smallest step does not make it fit.
            check(left(3, 3) == nil && left(5.4, 3) == nil && left(8.02, 8.02) == nil, "the whole width")
            check(left(5.6, 3) == 8 && left(17.8, 3) == 18, "a step again")
        }

        test("only a screen of very many cells is painted smaller than was set") {
            let large = TypeSize(20)
            for (columns, rows) in [(160, 60), (251, 80), (512, 60), (20, 256)] {
                check(large.within(columns: columns, rows: rows) == large, "\(columns) x \(rows)")
            }
            check(TypeSize(9).within(columns: 40, rows: 20) == TypeSize(9), "larger than was set")
            let largest = large.within(columns: 512, rows: 256)
            check(largest == TypeSize(12), "the largest screen there is: \(largest)")
            check(TypeSize(10).within(columns: 512, rows: 256) == TypeSize(10), "smaller than was set")
        }

        test("unexpected defaults types are not missing records") {
            let suite = "kajo.tests.\(UUID().uuidString)"
            let defaults = UserDefaults(suiteName: suite)!
            defer { defaults.removePersistentDomain(forName: suite) }
            defaults.set("wrong type", forKey: MachineStore.machinesKey)
            let store = MachineStore(defaults: defaults) { $0 }
            let machine = Machine(address: "lab", user: "a", hostKey: "one")
            check((try? store.all()) == nil, "invalid type treated as empty")
            check((try? store.pin(machine)) == nil, "invalid type overwritten")
            check(defaults.string(forKey: MachineStore.machinesKey) == "wrong type", "original lost")
        }

        test("equivalent saved addresses cannot select a conflicting record by order") {
            let storage = MemoryMachineStorage()
            let store = memoryMachineStore(storage, canonicalize: canonicalTestAddress)
            let a = Machine(address: "BOXI.EXAMPLE.", user: "a", hostKey: "one")
            let b = Machine(address: "boxi.example:22", user: "a", hostKey: "two")
            let other = Machine(address: "other", user: "b", hostKey: "three")
            try! store.pin(b)
            try! store.keepLast(b, handle: "h", name: "test")
            for rows in [[a, b, other], [b, a, other]] {
                storage.values[MachineStore.machinesKey] = try! JSONEncoder().encode(rows)
                let catalog = try! store.catalog()
                check(catalog.machines == [other] && catalog.conflicts == [b.address], "ambiguous machine exposed")
                check(try! store.last() == nil, "shortcut chose by array order")
                check(try! store.keyChanged(for: b), "replacement warning lost")
                try! store.pin(b)
                check(try! store.last()?.machine == b, "explicit comparison did not resolve conflict")
            }
            try! store.save([b, b, other])
            check(try! store.all() == [b, other], "duplicate login remained")
            var another = a
            another.user = "another"
            try! store.save([b, another, other])
            check(try! store.catalog().machines == [other], "conflict hidden by different login")
            try! store.pin(b)
            check(try! store.catalog().machines.count == 3, "replacement dropped other logins")
        }

        test("a failed shortcut write retries on the next usable screen and succeeds just once") {
            let storage = MemoryMachineStorage()
            let store = memoryMachineStore(storage)
            let machine = Machine(address: "lab", user: "a", hostKey: "one")
            try! store.pin(machine)
            try! store.keepLast(machine, handle: "previous", name: "Previous")
            var visit = ShortcutVisit()
            storage.failingKey = MachineStore.lastTerminalKey
            visit.record(in: store, machine: machine, handle: "current", name: "Current")
            check(visit.error != nil, "failed shortcut write was hidden")
            check(try! store.last()?.last.handle == "previous", "failed write lost the previous shortcut")
            storage.failingKey = nil
            for _ in 0..<10 {
                visit.record(in: store, machine: machine, handle: "current", name: "Current")
            }
            check(visit.error == nil, "recovered shortcut still reports failure")
            check(try! store.last()?.last.handle == "current", "shortcut did not recover")
            check(storage.shortcutWrites == 3, "expected seed, failure and one successful retry")
        }

        test("a persistent shortcut failure is throttled until time passes or the watch reconnects") {
            let storage = MemoryMachineStorage()
            let store = memoryMachineStore(storage)
            let machine = Machine(address: "lab", user: "a", hostKey: "one")
            try! store.pin(machine)
            var visit = ShortcutVisit()
            storage.failingKey = MachineStore.lastTerminalKey
            for _ in 0..<100 {
                visit.record(in: store, machine: machine, handle: "h", name: "Current", now: 0)
            }
            check(storage.shortcutWrites == 2, "retried at frame rate")
            visit.record(in: store, machine: machine, handle: "h", name: "Current", now: 15)
            check(storage.shortcutWrites == 3, "never retried during a long visit")
            storage.failingKey = nil
            visit.reconnecting()
            visit.record(in: store, machine: machine, handle: "h", name: "Current", now: 16)
            check(try! store.last()?.last.handle == "h", "reconnect did not retry")
            visit.reconnecting()
            visit.record(in: store, machine: machine, handle: "h", name: "Current", now: 17)
            check(storage.shortcutWrites == 4, "reconnect rewrote a saved shortcut")
        }

        test("forget during shortcut backoff retires the visit even if the login is pinned again") {
            let storage = MemoryMachineStorage()
            let store = memoryMachineStore(storage)
            let machine = Machine(address: "lab", user: "a", hostKey: "one")
            try! store.pin(machine)
            var visit = ShortcutVisit()
            storage.failingKey = MachineStore.lastTerminalKey
            for _ in 0..<2 {
                visit.record(in: store, machine: machine, handle: "late", name: "Old", now: 0)
            }
            storage.failingKey = nil
            try! store.forget(machine)
            visit.record(in: store, machine: machine, handle: "late", name: "Old", now: 1)
            try! store.pin(machine)
            try! store.keepLast(machine, handle: "new", name: "Current")
            visit.record(in: store, machine: machine, handle: "late", name: "Old", now: 20)
            check(try! store.last()?.last.handle == "new", "retired visit overwrote current shortcut")
        }

        test("a late screen for a removed login cannot replace the last terminal") {
            let store = memoryMachineStore(MemoryMachineStorage())
            let old = Machine(address: "lab", user: "a", hostKey: "one")
            let current = Machine(address: "other", user: "b", hostKey: "two")
            try! store.pin(old)
            try! store.pin(current)
            try! store.keepLast(current, handle: "new", name: "Current")
            try! store.forget(old)
            check((try? store.keepLast(old, handle: "late", name: "Old")) == nil, "saved a removed login")
            var visit = ShortcutVisit()
            visit.record(in: store, machine: old, handle: "late", name: "Old")
            try! store.pin(old)
            visit.reconnecting()
            visit.record(in: store, machine: old, handle: "late", name: "Old")
            check(try! store.last()?.last.handle == "new", "late frame overwrote current shortcut")
        }

        test("forget never strands a shortcut and tolerates a broken recent entry") {
            let storage = MemoryMachineStorage()
            let store = memoryMachineStore(storage)
            let a = Machine(address: "lab", user: "a", hostKey: "one")
            try! store.pin(a)
            try! store.keepLast(a, handle: "h", name: "test")
            for key in [MachineStore.lastTerminalKey, MachineStore.machinesKey] {
                storage.failingKey = key
                check((try? store.forget(a)) == nil, "failure was hidden")
                check(try! store.last()?.machine == a, "failed forget left inconsistent storage")
                storage.failingKey = nil
                try! store.pin(a)
            }
            storage.values[MachineStore.lastTerminalKey] = Data("bad".utf8)
            check((try? store.forget(a)) != nil, "damaged shortcut blocked forget")
            check(try! store.all().isEmpty, "machine still there")
            check(storage.values[MachineStore.lastTerminalKey] == nil, "unreadable shortcut retained")
        }

        // The page of all work.
        let home = Machine(address: "home:22", user: "ada", hostKey: "k1")
        let lab = Machine(address: "lab:22", user: "ada", hostKey: "k2")
        let (noon, later) = (Date(timeIntervalSince1970: 43_200), Date(timeIntervalSince1970: 46_800))
        func clock(_ date: Date) -> String { date == noon ? "12:00" : "13:00" }
        func terminal(_ handle: String, _ name: String, _ state: String = "running", at folder: String = "/tmp") -> [String: Any] {
            ["handle": handle, "name": name, "state": state, "cwd": folder]
        }
        func list(_ rows: [[String: Any]], work: Any = [Any](), partial: Bool = false) -> [String: Any] {
            ["list": ["terminals": rows, "work": work, "partial": partial, "warnings": []]]
        }
        /// Work as its machine tells it, `hours` before noon.
        func open(
            _ program: String, _ hours: Double, for intent: String? = nil, session: Int = 1, within: Int? = nil,
            in handle: String? = nil
        ) -> [String: Any] {
            ["program": program, "intent": intent ?? NSNull(), "directory": "/home/ada/kajo", "since": 43_200 - 3600 * hours,
             "pid": session * 10, "session": session, "within": within ?? NSNull(), "terminal": handle ?? NSNull()]
        }
        /// The lines of a machine's part of the page, in words.
        func lines(_ host: Work.Host) -> [String] {
            (host.seen?.items ?? []).map { item in
                switch item {
                case .terminal(let row): return "\(row.doing?.title ?? row.name) [\(row.handle)]"
                case .window(let doing):
                    return "\(doing.title) (\(doing.facts(for: "ada", now: noon)))" + (doing.handle.map { " [\($0)]" } ?? "")
                }
            }
        }
        func working(remembered: @escaping (Machine) -> Seen? = { _ in nil }) -> Work {
            var work = Work()
            work.know([home, lab], remembered: remembered)
            return work
        }

        test("equal names on two machines stay two terminals") {
            var work = working()
            let (a, b) = (work.ask(home), work.ask(lab))
            _ = work.answer(list([terminal("h:1:1", "build")]), to: a, at: noon)
            _ = work.answer(list([terminal("l:1:1", "build")]), to: b, at: noon)
            check(work.hosts.map { $0.seen!.rows.map(\.handle) } == [["h:1:1"], ["l:1:1"]], "\(work.hosts)")
            check(work.count == (2, true), "\(work.count)")
        }

        test("a machine out of reach keeps its last list, as that, and the others keep theirs") {
            var work = working()
            for (machine, handle) in [(home, "h:1:1"), (lab, "l:1:1")] {
                _ = work.answer(list([terminal(handle, "build")]), to: work.ask(machine), at: noon)
            }
            let question = work.ask(lab)
            check(work.hosts[1].age(clock) == "asked 12:00" && !work.hosts[1].stale, "asking hides what was just said")
            check(work.answer(["error": "the host did not answer in time"], to: question, at: later).isEmpty, "remembered an error")
            let (near, far) = (work.hosts[0], work.hosts[1])
            check(far.seen?.rows.map(\.handle) == ["l:1:1"] && far.stale, "\(far)")
            check(far.age(clock) == "last seen 12:00" && far.note == "the host did not answer in time", "\(far)")
            check(!near.stale && near.age(clock) == "asked 12:00" && near.note.isEmpty, "\(near)")
            check(!work.isGone("l:1:1", on: lab) && !work.isGone("l:9:9", on: lab), "a silent machine proved an end")
            check(work.count == (2, false), "\(work.count)")
            // Back in reach, it is what the machine says now.
            _ = work.answer(list([terminal("l:1:1", "build")]), to: work.ask(lab), at: later)
            check(!work.hosts[1].stale && work.hosts[1].note.isEmpty && work.count == (2, true), "\(work.hosts[1])")
        }

        test("a list from an earlier day is last seen until its machine answers") {
            let old = Seen(rows: [Listed(handle: "h:1:1", name: "build", state: "running")], whole: true, at: noon)
            var work = working { $0 == home ? old : nil }
            check(work.hosts[0].stale && work.hosts[0].age(clock) == "last seen 12:00", "\(work.hosts[0])")
            check(!work.isGone("h:9:9", on: home), "an old list proved an end")
            let question = work.ask(home)
            check(work.hosts[0].age(clock) == "asking · last seen 12:00", work.hosts[0].age(clock))
            check(work.hosts[1].age(clock) == "not reached", work.hosts[1].age(clock))
            _ = work.answer(list([]), to: question, at: later)
            check(!work.hosts[0].stale && work.isGone("h:1:1", on: home), "\(work.hosts[0])")
        }

        test("only a machine's whole list says a terminal is gone") {
            var work = working()
            _ = work.answer(list([terminal("h:1:1", "a")], partial: true), to: work.ask(home), at: noon)
            check(!work.isGone("h:2:2", on: home), "a partial list proved an end")
            check(!work.hosts[0].stale && work.hosts[0].note.contains("could not read everything"), "\(work.hosts[0])")
            _ = work.answer(list([terminal("h:1:1", "a")]), to: work.ask(home), at: noon)
            check(work.isGone("h:2:2", on: home) && !work.isGone("h:1:1", on: home), "whole list")
        }

        test("an answer to an older question changes nothing") {
            var work = working()
            let (first, second) = (work.ask(home), work.ask(home))
            check(!work.answer(list([terminal("h:2:2", "new")]), to: second, at: later).isEmpty, "the newest was dropped")
            check(work.answer(list([terminal("h:1:1", "old")]), to: first, at: later).isEmpty, "an old answer was taken")
            check(work.answer(["error": "late"], to: first, at: later).isEmpty && !work.hosts[0].stale, "a late error")
            check(work.hosts[0].seen?.rows.map(\.name) == ["new"], "\(work.hosts[0])")
        }

        test("a forgotten or replaced machine takes its list with it") {
            var work = working()
            _ = work.answer(list([terminal("h:1:1", "a")]), to: work.ask(home), at: noon)
            let question = work.ask(home)
            var other = home
            other.hostKey = "k9"
            work.know([other, lab], remembered: { _ in nil })
            check(work.answer(list([terminal("h:1:1", "a")]), to: question, at: noon).isEmpty, "an answer from the old key")
            check(work.hosts[0].seen == nil, "\(work.hosts[0])")
        }

        test("a swipe goes through every terminal in reach, in the page's order, and stops at the ends") {
            var work = working()
            _ = work.answer(list([terminal("h:1:1", "a"), terminal("h:2:1", "b", "child-exited"), terminal("h:3:1", "c", "stopped")]),
                            to: work.ask(home), at: noon)
            _ = work.answer(list([terminal("l:1:1", "a"), terminal("l:2:1", "z", "unknown")]), to: work.ask(lab), at: noon)
            func at(_ machine: Machine, _ handle: String) -> Stop { Stop(machine: machine, on: "", handle: handle, name: "") }
            func next(_ step: Int, _ stop: Stop) -> String? { work.round.next(step, from: stop)?.handle }
            check(work.round.stops.map(\.handle) == ["h:1:1", "h:2:1", "l:1:1", "l:2:1"], "\(work.round)")
            check(work.round.next(1, from: at(home, "h:2:1")) == Stop(machine: lab, on: "lab", handle: "l:1:1", name: "a"), "to the next machine")
            check(next(-1, at(lab, "l:1:1")) == "h:2:1", "and back")
            check(next(-1, at(home, "h:1:1")) == nil && next(1, at(lab, "l:2:1")) == nil, "past an end")
            check(work.round.place(of: at(lab, "l:1:1")) == "3/4" && work.round.place(of: at(lab, "x")) == nil, "place")
            // One that is not in the list, as the last terminal before any machine answered.
            check(next(1, at(lab, "x")) == "h:1:1" && next(-1, at(lab, "x")) == nil, "from outside")
            // A machine out of reach is passed over.
            _ = work.answer(["error": "gone"], to: work.ask(home), at: later)
            check(work.round.stops.map(\.handle) == ["l:1:1", "l:2:1"], "\(work.round)")
            check(Round().next(1, from: at(lab, "x")) == nil && Round().place(of: at(lab, "x")) == nil, "nothing known")
        }

        test("a list that was not whole is still not whole when its machine is out of reach") {
            var work = working()
            _ = work.answer(list([terminal("h:1:1", "a")], partial: true), to: work.ask(home), at: noon)
            check(!work.hosts[0].note.contains("last seen"), "of a list that is new: \(work.hosts[0].note)")
            _ = work.answer(["error": "gone"], to: work.ask(home), at: later)
            check(work.hosts[0].note == "gone\nWhat was last seen was not the whole list.", work.hosts[0].note)
            // Also after a start of the app, and only for a list that was not whole.
            for whole in [false, true] {
                let kept = working(remembered: { _ in Seen(rows: [], whole: whole, at: noon) })
                check(kept.hosts[0].note.isEmpty == whole, "whole \(whole): “\(kept.hosts[0].note)”")
            }
        }

        test("a machine saved under two addresses is gone through once, from either of them") {
            var work = Work()
            var away = home
            away.address = "away:22"
            work.know([home, away, lab], remembered: { _ in nil })
            for machine in [home, away] {
                _ = work.answer(
                    list([terminal("h:1:1", "a"), terminal("h:2:1", "b")], work: [open("make", 1, in: "h:1:1"), open("vim", 2, session: 2)]),
                    to: work.ask(machine), at: noon)
            }
            _ = work.answer(list([terminal("l:1:1", "c")]), to: work.ask(lab), at: noon)
            for machine in [home, away] {
                var (stop, seen) = (Stop(machine: machine, on: "", handle: "h:1:1", name: "a"), ["h:1:1"])
                while let next = work.round.next(1, from: stop), seen.count < 9 {
                    stop = next
                    seen.append(next.handle)
                }
                check(seen == ["h:1:1", "h:2:1", "l:1:1"], "\(seen)")
            }
            check(work.count == (4, true) && work.machines == 2, "\(work.count), \(work.machines) machines")
            check(work.summary.words == ["2 running on 2 machines"], "\(work.summary)")
        }

        test("a late answer from a machine's other address does not bring its terminals round again") {
            var away = home
            away.address = "away:22"
            for slow in [home, away] {
                var work = Work()
                work.know([home, lab, away], remembered: { _ in nil })
                let late = work.ask(slow)
                _ = work.answer(list([terminal("l:1:1", "c")]), to: work.ask(lab), at: noon)
                _ = work.answer(list([terminal("h:1:1", "a")]), to: work.ask(slow == home ? away : home), at: noon)
                let before = work.round.stops.map(\.handle)
                _ = work.answer(list([terminal("h:1:1", "a")]), to: late, at: later)
                check(before == ["h:1:1", "l:1:1"], "\(before)")
                check(work.round.stops.map(\.handle) == before, "\(before), then \(work.round.stops.map(\.handle))")
            }
            // Nor does one that lists only some of them.
            var work = Work()
            work.know([home, away], remembered: { _ in nil })
            let late = work.ask(home)
            _ = work.answer(list([terminal("h:1:1", "a"), terminal("h:2:1", "b")]), to: work.ask(away), at: noon)
            _ = work.answer(list([terminal("h:2:1", "b")], partial: true), to: late, at: later)
            check(work.round.stops.map(\.handle) == ["h:1:1", "h:2:1"], "\(work.round.stops.map(\.handle))")
        }

        test("a question that was out when the page was emptied does not answer a later one") {
            var work = working()
            let old = work.ask(home)
            work.know([], remembered: { _ in nil })
            work.know([home, lab], remembered: { _ in nil })
            _ = work.ask(home)
            check(work.answer(list([terminal("h:1:1", "old")]), to: old, at: later).isEmpty, "an old answer was taken")
        }

        test("a machine cannot take the place of another's terminal by naming its handle") {
            var work = working()
            _ = work.answer(list([terminal("h:1:1", "claimed")]), to: work.ask(home), at: noon)
            _ = work.answer(list([terminal("h:1:1", "real"), terminal("l:2:1", "then")]), to: work.ask(lab), at: noon)
            check(work.round.stops.map(\.name) == ["claimed", "real", "then"], "\(work.round)")
            let real = Stop(machine: lab, on: "lab", handle: "h:1:1", name: "real")
            check(work.round.next(1, from: real)?.name == "then" && work.round.place(of: real) == "2/3", "\(work.round)")
        }

        test("two logins on one address have two names, on the page and over their terminals") {
            var work = Work()
            var other = home
            other.user = "bob"
            work.know([home, other, lab], remembered: { _ in nil })
            check([home, other, lab].map(work.name) == ["ada@home", "bob@home", "lab"], "\([home, other, lab].map(work.name))")
            _ = work.answer(list([terminal("b:1:1", "build")]), to: work.ask(other), at: noon)
            check(work.round.stops.map(\.on) == ["bob@home"], "\(work.round)")
            check(work.machines == 2, "\(work.machines) machines")
            // Out of reach, one of them is named with its login.
            _ = work.answer(list([]), to: work.ask(lab), at: noon)
            check(work.summary.words == ["ada@home out of reach", "1 did not answer"], "\(work.summary)")
            _ = work.answer(["error": "gone"], to: work.ask(other), at: later)
            check(work.summary.words == ["2 did not answer"], "\(work.summary)")
            // A third login there answers: nothing says that the machine is out of reach.
            var third = home
            third.user = "cy"
            work.know([home, other, third, lab], remembered: { _ in nil })
            _ = work.answer(list([]), to: work.ask(third), at: later)
            check(work.summary.words == ["2 did not answer"], "\(work.summary)")
            var (long, longer) = (home, home)
            long.user = String(repeating: "a", count: 40) + "1"
            longer.user = String(repeating: "a", count: 40) + "2"
            work.know([long, longer], remembered: { _ in nil })
            check(work.name(of: long) != work.name(of: longer), "two long logins look the same")
            // Also where there is room for less: both ends stay.
            let cut = [long, longer].map { Listing.ends(work.name(of: $0), most: 18) }
            check(cut[0] != cut[1] && cut.allSatisfy { $0.count == 18 }, "\(cut)")
            check(Listing.ends("lab", most: 18) == "lab", "a short one is cut")
        }

        test("a machine whose saved keys disagree is counted, and its list is missing") {
            var work = Work()
            check(work.machines == 0 && work.summary == (["no machines yet"], false), "\(work.summary)")
            work.know([], unsettled: ["odd:22"], remembered: { _ in nil })
            check(work.machines == 1 && work.summary == (["1 key to check"], true), "\(work.summary)")
            work.know([home], unsettled: ["odd:22"], remembered: { _ in nil })
            _ = work.answer(list([terminal("h:1:1", "a")]), to: work.ask(home), at: noon)
            check(work.machines == 2 && work.count == (1, false), "\(work.count)")
            check(work.summary == (["1 key to check"], true), "\(work.summary)")
            _ = work.answer(["error": "gone"], to: work.ask(home), at: later)
            check(work.summary == (["1 key to check, home out of reach", "1 key to check, 1 did not answer"], true), "\(work.summary)")
        }

        test("the page in a line says what is known, and no more") {
            var work = working()
            let (a, b) = (work.ask(home), work.ask(lab))
            check(work.summary == (["asking 2 machines"], false), "\(work.summary)")
            _ = work.answer(list([terminal("h:1:1", "a")], work: [open("make", 1, in: "h:1:1")]), to: a, at: noon)
            check(work.summary == (["asking 2 machines"], false), "\(work.summary)")
            _ = work.answer(list([]), to: b, at: noon)
            check(work.summary == (["1 running on 2 machines"], false), "\(work.summary)")
            // A terminal at its prompt is no work.
            _ = work.answer(list([terminal("h:1:1", "a")]), to: work.ask(home), at: noon)
            check(work.summary == (["nothing is running on 2 machines"], false), "\(work.summary)")
            _ = work.answer(list([], work: [open("make", 1)], partial: true), to: work.ask(lab), at: noon)
            check(work.summary == (["1 running, not the whole list"], false), "\(work.summary)")
        }

        test("a machine is called what it calls itself, unless that would name another") {
            @MainActor func named(_ names: [(Machine, String?)]) -> [String] {
                var work = Work()
                work.know(names.map(\.0), remembered: { _ in nil })
                for (machine, name) in names {
                    var reply = list([])
                    var said = reply["list"] as! [String: Any]
                    said["machine"] = name
                    reply["list"] = said
                    _ = work.answer(reply, to: work.ask(machine), at: noon)
                }
                return names.map { work.name(of: $0.0) }
            }
            check(named([(home, "fedora"), (lab, nil)]) == ["fedora", "lab"], "\(named([(home, "fedora"), (lab, nil)]))")
            check(named([(home, "fedora"), (lab, "Fedora")]) == ["home", "lab"], "two of one name")
            check(named([(home, "lab"), (lab, nil)]) == ["home", "lab"], "one that takes another's address for a name")
            check(named([(home, ""), (lab, "a\u{1b}[2J")]) == ["home", "a[2J"], "no name, and one with a control character")
            var other = home
            other.user = "bo"
            check(named([(home, "fedora"), (other, "fedora")]) == ["ada@fedora", "bo@fedora"], "two logins")
            // Out of reach, and after the app was closed, it keeps its name.
            var work = working(remembered: { $0 == home ? Seen(rows: [], whole: true, at: noon, called: "fedora") : nil })
            _ = work.answer(["error": "x"], to: work.ask(home), at: later)
            check(work.name(of: home) == "fedora" && work.summary.words[0].hasPrefix("2 did not"), "\(work.summary)")
        }

        test("a page that asks by itself shows what it showed until the answer is there") {
            var work = working()
            _ = work.answer(list([]), to: work.ask(home), at: noon)
            _ = work.answer(["error": "x"], to: work.ask(lab), at: noon)
            let before = (work.hosts.map { $0.age(clock) }, work.hosts.map(\.silent), work.summary.words)
            let questions = [home, lab].map { work.ask($0, quietly: true) }
            let during = (work.hosts.map { $0.age(clock) }, work.hosts.map(\.silent), work.summary.words)
            check(before == during && during.1 == [false, true], "\(before), \(during)")
            _ = work.answer(list([], work: [open("make", 1)]), to: questions[0], at: later)
            _ = work.answer(list([]), to: questions[1], at: later)
            check(work.summary == (["1 running on 2 machines"], false), "\(work.summary)")
            // A person who asks meanwhile sees that.
            _ = work.ask(lab, quietly: true)
            _ = work.ask(lab)
            check(work.hosts[1].asking, "a person's question is not said")
        }

        test("all open work is on the page, what can be opened first, then the rest, each the newest first") {
            var work = working()
            let told = [
                open("claude", 11, for: "Fix the redirect", session: 1), open("make", 1, session: 2, in: "h:1:1"),
                open("codex", 5, session: 3), open("vim", 8, for: "Notes", session: 4, in: "h:3:1"),
            ]
            _ = work.answer(
                list([terminal("h:2:1", "idle"), terminal("h:1:1", "build"), terminal("h:3:1", "a")], work: told),
                to: work.ask(home), at: noon)
            check(lines(work.hosts[0]) == [
                "make [h:1:1]", "Notes [h:3:1]", "idle [h:2:1]", "codex (~/kajo · 5h)", "Fix the redirect (claude · ~/kajo · 11h)",
            ], "\(lines(work.hosts[0]))")
            check(work.hosts[0].note.isEmpty && work.count.shown == 5, "\(work.hosts[0].note), \(work.count)")
            // Only what can be opened is swiped through, in the page's order.
            check(work.round.stops.map(\.handle) == ["h:1:1", "h:3:1", "h:2:1"], "\(work.round.stops)")
        }

        test("a terminal that is gone is counted, and neither offered nor swiped to") {
            var work = working()
            @MainActor func row(_ handle: String, _ state: String, lost: Any? = nil) -> [String: Any] {
                var row = terminal(handle, "a", state)
                row["lost"] = lost
                return row
            }
            // Only its machine says so, and only of one whose state it does not know.
            let rows = [row("h:1:1", "unknown", lost: true), row("h:2:2", "unknown"), row("h:3:3", "running", lost: true),
                        row("h:4:4", "unknown", lost: 1), row("h:5:5", "child-exited")]
            _ = work.answer(list(rows, partial: true), to: work.ask(home), at: noon)
            let host = work.hosts[0]
            check(host.seen?.gone == 1 && host.seen?.rows.last?.word == "gone", "\(host)")
            check(lines(host) == ["a [h:3:3]", "a [h:5:5]", "a [h:2:2]", "a [h:4:4]"], "\(lines(host))")
            check(work.round.stops.map(\.handle) == ["h:3:3", "h:5:5", "h:2:2", "h:4:4"], "\(work.round.stops)")
            check(["h:1:1", "h:2:2", "h:9:9"].map { work.isGone($0, on: home) } == [true, false, false], "gone in a partial list")
            // Gone stays gone, out of reach and after the app was closed. Of the others an
            // old list proves nothing.
            _ = work.answer(["error": "x"], to: work.ask(home), at: later)
            let again = working(remembered: { $0 == home ? host.seen : nil })
            for old in [work, again] {
                check(["h:1:1", "h:2:2", "h:9:9"].map { old.isGone($0, on: home) } == [true, false, false], "in an old list")
            }
        }

        test("a terminal that turned out to be gone when it was opened stays gone, whatever list comes") {
            var work = working()
            let told = [open("claude", 1, for: "Fix", in: "h:1:1"), open("claude", 2, for: "Review", in: "h:1:1")]
            let reply = list([terminal("h:1:1", "a"), terminal("h:2:2", "b")], work: told)
            _ = work.answer(reply, to: work.ask(home), at: noon)
            _ = work.answer(reply, to: work.ask(lab), at: noon)
            // Asked for before it was opened, and answered after.
            let late = work.ask(home)
            let kept = work.lose(Stop(machine: home, on: "home", handle: "h:1:1", name: "a"))
            check(kept.map(\.machine) == [home] && kept[0].seen.gone == 1, "\(kept)")
            check(lines(work.hosts[0]) == ["b [h:2:2]"], "\(lines(work.hosts[0]))")
            let answer = work.answer(reply, to: late, at: later)
            check(answer.first?.seen.gone == 1 && work.isGone("h:1:1", on: home), "a late list brought it back")
            check(work.round.stops.map { "\($0.on) \($0.handle)" } == ["home h:2:2", "lab h:1:1", "lab h:2:2"], "\(work.round.stops)")
        }

        test("what one address says is gone, is gone under every address of that machine") {
            // The same key, so the same machine; `lab` has another.
            let twin = Machine(address: "twin:22", user: home.user, hostKey: home.hostKey)
            let old = Seen(rows: [Listed(handle: "h:1:1", name: "a", state: "running")], whole: true, at: noon,
                           windows: [Doing(intent: "Fix", program: "claude", since: noon, key: "1", handle: "h:1:1")])
            var gone = terminal("h:1:1", "a", "unknown")
            gone["lost"] = true
            var work = Work()
            work.know([home, twin, lab], remembered: { _ in old })
            // Asked for before, answered after.
            let late = work.ask(twin)
            let kept = work.answer(list([gone]), to: work.ask(home), at: noon)
            check(kept.map(\.machine) == [home, twin] && kept.allSatisfy { $0.seen.gone == 1 }, "\(kept)")
            check([home, twin, lab].map { work.isGone("h:1:1", on: $0) } == [true, true, false], "not the machine's")
            _ = work.answer(list([terminal("h:1:1", "a")]), to: late, at: later)
            check(work.round.stops.isEmpty && lines(work.hosts[1]).isEmpty, "\(work.round.stops), \(lines(work.hosts[1]))")
            // After a restart, also where only one of them remembers it.
            for one in kept {
                var again = Work()
                again.know([home, twin, lab], remembered: { $0 == one.machine ? one.seen : old })
                check([home, twin, lab].map { again.isGone("h:1:1", on: $0) } == [true, true, false], "forgotten at a restart")
                check(again.hosts.map { $0.seen!.gone } == [1, 1, 0] && lines(again.hosts[0]).isEmpty, "\(again.hosts)")
            }
            // Forgotten under one address it is still known, and under the last it is not.
            work.know([twin, lab], remembered: { _ in nil })
            check(work.gone(on: twin) == ["h:1:1"], "\(work.gone(on: twin))")
            work.know([lab], remembered: { _ in nil })
            work.know([home, lab], remembered: { _ in nil })
            check(work.gone(on: home).isEmpty, "kept after it was forgotten")
        }

        test("a terminal that is gone stays gone when a later list leaves it out") {
            var gone = terminal("h:1:1", "a", "unknown")
            gone["lost"] = true
            for partial in [true, false] {
                var work = working()
                _ = work.answer(list([gone]), to: work.ask(home), at: noon)
                let kept = work.answer(list([terminal("h:2:2", "b")], partial: partial), to: work.ask(home), at: later)
                check(work.isGone("h:1:1", on: home) && !work.isGone("h:2:2", on: home), "a list without it brought it back")
                // Out of reach, only what was said counts, and it is remembered.
                _ = work.answer(["error": "x"], to: work.ask(home), at: later)
                let again = working(remembered: { $0 == home ? kept.first?.seen : nil })
                for old in [work, again] {
                    check(old.isGone("h:1:1", on: home) && !old.isGone("h:2:2", on: home), "forgotten out of reach")
                }
            }
        }

        test("two pieces of work in one terminal are both shown, and both open it") {
            var work = working()
            let told = [open("claude", 1, for: "Fix", in: "h:1:1"), open("claude", 2, for: "Review", in: "h:1:1")]
            _ = work.answer(list([terminal("h:1:1", "a")], work: told), to: work.ask(home), at: noon)
            check(lines(work.hosts[0]) == ["Fix [h:1:1]", "Review (claude · ~/kajo · 2h) [h:1:1]"], "\(lines(work.hosts[0]))")
            check(work.round.stops.map(\.handle) == ["h:1:1"], "one terminal, one stop: \(work.round.stops)")
            // Each says which terminal it is in, and opens it under that name.
            let seen = work.hosts[0].seen!
            let under = seen.items.map { seen.facts($0, for: "ada", now: noon) }
            check(under == ["a · claude · ~/kajo · 1h", "a · claude · ~/kajo · 2h"], "\(under)")
            let opens = seen.items.map { seen.opens($0).map { "\($0.name) \($0.handle)" } }
            check(opens == ["a h:1:1", "a h:1:1"], "\(opens)")
        }

        test("the line under a terminal at its prompt, or under work in a window, is where it is") {
            var work = working()
            _ = work.answer(list([terminal("h:1:1", "a", at: "/home/ada/x")], work: [open("make", 1)]), to: work.ask(home), at: noon)
            let seen = work.hosts[0].seen!
            let under = seen.items.map { seen.facts($0, for: "ada", now: noon) }
            check(under == ["~/x", "~/kajo · 1h"], "\(under)")
            check(seen.items.map { seen.opens($0)?.handle } == ["h:1:1", nil], "a window opens nothing here")
        }

        test("only a whole list says that a terminal is at its prompt") {
            func word(_ row: [String: Any], work told: Any, partial: Bool) -> String {
                let read = Listing.read(["list": ["terminals": [row], "work": told, "partial": partial, "warnings": []]])
                let seen = Seen(rows: read.rows, whole: read.whole, at: noon, windows: read.windows)
                return seen.word(seen.rows[0])
            }
            let row = terminal("h:1:1", "a")
            check(word(row, work: [], partial: false) == "prompt", "whole")
            check(word(row, work: [], partial: true) == "open", "its work may be what is missing")
            check(word(row, work: ["x"], partial: false) == "open", "an entry that cannot be read may be its work")
            check(word(row, work: NSNull(), partial: false) == "running", "the machine does not tell")
            check(word(row, work: [["terminal": "h:1:1"]], partial: true) == "running", "work in it")
        }

        test("work that cannot be read is counted, and the machine is not called idle") {
            var work = working()
            _ = work.answer(list([]), to: work.ask(lab), at: noon)
            for told in [["x"], [NSNull(), 7]] as [[Any]] {
                _ = work.answer(list([], work: told), to: work.ask(home), at: noon)
                let note = work.hosts[0].note
                check(note.hasPrefix("\(told.count) more ") && !note.contains("Nothing is open"), note)
                check(!work.count.whole, "\(work.count)")
            }
        }

        test("work that no terminal in the list has is shown as work in a window") {
            var work = working()
            _ = work.answer(list([], work: [open("make", 1, in: "h:9:9")]), to: work.ask(home), at: noon)
            check(lines(work.hosts[0]) == ["make (~/kajo · 1h)"], "\(lines(work.hosts[0]))")
        }

        test("what work opened for itself is named with the one on the page, and nothing is lost") {
            let shown = { @MainActor (told: [[String: Any]]) -> [String] in
                var work = working()
                _ = work.answer(list([], work: told), to: work.ask(home), at: noon)
                return lines(work.hosts[0])
            }
            let nested = [open("make", 0, session: 3, within: 2), open("nvim", 1, session: 2, within: 1), open("xterm", 2, session: 1)]
            check(shown(nested) == ["xterm (~/kajo · 2h · opened make, nvim)"], "\(shown(nested))")
            let own = shown([open("codex", 1, for: "Review", session: 2, within: 1), open("claude", 2, session: 1)])
            check(own == ["Review (codex · ~/kajo · 1h)", "claude (~/kajo · 2h)"], "\(own)")
            check(shown([open("make", 1, session: 2, within: 7)]) == ["make (~/kajo · 1h)"], "its opener has ended")
            check(shown([open("a", 1, session: 1, within: 2), open("b", 2, session: 2, within: 1)]).count == 2, "a circle")
        }

        test("a machine that does not say what is open is not called idle, and one that does can be") {
            var work = working()
            _ = work.answer(list([]), to: work.ask(lab), at: noon)
            var old = list([terminal("h:1:1", "build")])
            var said = old["list"] as! [String: Any]
            for silent in [nil, NSNull()] as [Any?] {
                said["work"] = silent
                old["list"] = said
                _ = work.answer(old, to: work.ask(home), at: noon)
                let host = work.hosts[0]
                check(host.seen?.windows == nil && host.note.contains("Update Kajo there"), "\(host)")
                check(host.seen?.rows.count == 1 && !work.count.whole, "\(work.count)")
            }
            _ = work.answer(list([]), to: work.ask(home), at: noon)
            check(work.hosts[0].note == "Nothing is open on this machine." && work.count.whole, "\(work.hosts[0])")
            _ = work.answer(list([], work: [open("make", 1)]), to: work.ask(home), at: noon)
            check(work.hosts[0].note.isEmpty, work.hosts[0].note)
        }

        test("work of which its machine knows little is shown with what it knows") {
            var work = working()
            let hidden: [String: Any] = ["program": NSNull(), "intent": NSNull(), "directory": "/srv", "since": NSNull(), "session": 4]
            let odd: [String: Any] = ["program": "a\u{1b}[2J\u{202e}b", "intent": 7, "since": "x", "session": 5]
            _ = work.answer(list([], work: [hidden, odd, "x", open("make", 1)]), to: work.ask(home), at: noon)
            let drawn = lines(work.hosts[0])
            check(drawn == ["make (~/kajo · 1h)", "A program of another user (/srv)", "a[2Jb ()"], "\(drawn)")
            func age(_ seconds: Double) -> String { Doing(since: noon).age(noon.addingTimeInterval(seconds)) }
            check([-5, 59, 60, 7200, 86_400].map(age) == ["just now", "just now", "1m", "2h", "1d"], "ages")
        }

        test("work is remembered with its machine, and a list from before this is still read") {
            let seen = Seen(rows: [], whole: true, at: noon, windows: [Doing(intent: "Fix it", program: "claude", since: noon, key: "1")])
            let back = try! JSONDecoder().decode(Seen.self, from: JSONEncoder().encode(seen))
            check(back == seen, "\(back)")
            let before = #"{"rows":[{"handle":"h:1:1","name":"a","state":"running","folder":"","project":""}],"whole":true,"at":0}"#
            let old = try? JSONDecoder().decode(Seen.self, from: Data(before.utf8))
            check(old?.rows.count == 1 && old?.windows == nil, "\(String(describing: old))")
        }

        test("the running come first and the order does not depend on the machine's") {
            let rows = [
                terminal("h:4:1", "b", "stopped"), terminal("h:3:1", "build", at: "/z"), terminal("h:9:1", "x", "unknown"),
                terminal("h:2:1", "Build", at: "/a"), terminal("h:5:1", "a", "child-exited"), terminal("h:6:1", "build", at: "/a"),
            ]
            let orders = [rows, rows.reversed()].map { rows -> [String] in
                var work = working()
                _ = work.answer(list(rows), to: work.ask(home), at: noon)
                return work.hosts[0].seen!.rows.map(\.handle)
            }
            check(orders[0] == ["h:2:1", "h:6:1", "h:3:1", "h:5:1", "h:9:1", "h:4:1"], "\(orders[0])")
            check(orders[0] == orders[1], "\(orders[1])")
        }

        test("a terminal says where it works in few words, and never more than its state") {
            func row(_ folder: String, _ project: String = "", _ state: String = "running") -> Listed {
                Listed(handle: "h", name: "n", state: state, folder: folder, project: project)
            }
            check(row("/home/ada/kajo").place(for: "ada") == "~/kajo", "Linux home")
            check(row("/Users/ada").place(for: "ada") == "~", "Mac home")
            check(row("/home/adam/kajo").place(for: "ada") == "/home/adam/kajo", "someone else's home")
            check(row("/home/ada/kajo", "kajo").place(for: "ada") == "~/kajo", "said twice")
            check(row("/srv/x", "kajo").place(for: "ada") == "/srv/x · kajo", "project left out")
            check(row("", "kajo").place(for: "ada") == "kajo" && row("").place(for: "ada").isEmpty, "no folder")
            check(row("/", "", "unknown").word == "no answer", "unknown was given a meaning")
            check(row("/", "", "child-exited").word == "ended" && row("/", "", "novel").word == "novel", "other states")
        }

        test("folders and projects are read as plain bounded text") {
            let read = Listing.read(list([["handle": "h", "cwd": "/a\u{1b}[2J" + String(repeating: "x", count: 900), "project": 7]]))
            check(read.rows[0].folder.hasPrefix("/a[2Jx") && read.rows[0].folder.count == 300, read.rows[0].folder)
            check(read.rows[0].project.isEmpty, read.rows[0].project)
        }

        test("remembered lists survive a restart and go with their machine") {
            let storage = MemoryMachineStorage()
            let store = memoryMachineStore(storage)
            let seen = Seen(rows: [Listed(handle: "h:1:1", name: "build", state: "running", folder: "/x")], whole: true, at: noon)
            try! store.keepSeen(seen, of: home)
            check(store.seen(home) == nil, "remembered a machine that is not saved")
            try! store.pin(home)
            try! store.pin(lab)
            try! store.keepSeen(seen, of: home)
            try! store.keepSeen(seen, of: lab)
            check(memoryMachineStore(storage).seen(home) == seen, "lost at a restart")
            // A failure is not hidden, and leaves the machine there to try again.
            storage.failingKey = MachineStore.seenKey
            check((try? store.forget(home)) == nil && (try! store.all()).contains(home), "failure was hidden")
            storage.failingKey = nil
            try! store.forget(home)
            check(!String(decoding: storage.values[MachineStore.seenKey]!, as: UTF8.self).contains("home:22"), "names kept")
            check(store.seen(lab) == seen, "another machine's list went too")
            try! store.forget(lab)
            check(storage.values[MachineStore.seenKey] == nil, "an empty memory kept")
            // It is only a copy: a broken one is no list, not an error.
            storage.values[MachineStore.seenKey] = Data("bad".utf8)
            try! store.pin(home)
            check(store.seen(home) == nil, "broken memory")
            try! store.keepSeen(seen, of: home)
            check(store.seen(home) == seen, "not written over")
        }

        print(failures == 0 ? "phone logic: all passed" : "phone logic: \(failures) failed")
        exit(failures == 0 ? 0 : 1)
    }
}
