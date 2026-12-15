// The composer's decisions, run on the build machine by `make phone-logic-test`: no
// simulator, no host. Each test's name says the behaviour; `acts` is what would have
// gone to the session.
import Foundation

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

    func act(_ intent: [String: Any]) throws {
        if let refuses { throw Failure(why: refuses) }
        let what = intent["act"] as? String ?? "?"
        acts.append(
            what == "submit" ? "submit \(String(reflecting: intent["text"] as? String ?? ""))"
                : what == "key" ? "key \(intent["key"] ?? "?")" : what)
    }
    func ask(_ intent: Composing.Intent) {
        composing.ask(intent, id: 7, act: act)
    }
    func take(_ event: [String: Any], inFront: Bool = true) {
        if composing.take(event, draft: draft, inFront: inFront, id: 9, act: act) { draft = "" }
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

@main
enum PhoneLogicTests {
    static func main() {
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

        test("a draft changed while it was on its way is not cleared") {
            let b = Bench.live()
            b.granted()
            b.draft = "ls"
            b.ask(.text("ls"))
            b.draft = "ls -la"
            b.take(["event": "receipt", "state": "written"])
            check(b.draft == "ls -la", b.draft)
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
            check(b.composing.outcome == "Interrupt key sent. Look at the terminal.", b.composing.outcome)
            check(b.composing.free, "a key has no receipt to wait for")
        }

        test("leaving while control is asked for sends nothing, even when the grant comes later") {
            for intent in [Composing.Intent.text("rm -r build"), .enter, .key(name: "interrupt", said: "Interrupt")] {
                let b = Bench.live()
                b.ask(intent)
                b.composing.left(act: b.act)
                check(b.acts == ["control", "release"], "\(intent): \(b.acts)")
                check(
                    b.composing.outcome == "Not sent: you left Kajo before control was granted.", b.composing.outcome)
                // The grant was already on its way and comes once the person is back.
                b.granted()
                check(!b.acts.contains { $0.hasPrefix("submit") || $0.hasPrefix("key") }, "\(intent): \(b.acts)")
            }
        }

        test("control granted while the app is not in front is given straight back") {
            let b = Bench.live()
            b.ask(.text("ls"))
            b.granted(inFront: false)
            check(b.acts == ["control", "release"], "\(b.acts)")
            check(b.composing.outcome == "Not sent: you left Kajo before control was granted.", b.composing.outcome)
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
            b.take(["event": "refused", "why": "controller busy"])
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

        test("line breaks in a draft are counted, since each presses Return") {
            check(Composing.lineBreaks(in: "ls") == 0, "none")
            check(Composing.lineBreaks(in: "rm x\n") == 1, "one")
            check(Composing.lineBreaks(in: "a\r\nb\nc") == 3, "three")
        }

        print(failures == 0 ? "phone logic: all passed" : "phone logic: \(failures) failed")
        exit(failures == 0 ? 0 : 1)
    }
}
