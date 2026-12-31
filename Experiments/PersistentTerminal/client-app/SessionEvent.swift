// The only interpretation of the binding's JSON for the app and its live probe.
// The raw screen is for the painter; diagnostics are for display, never decisions.
import Foundation

enum SessionAction {
    /// `takeOver` asks for control also while another device has it.
    case control, takeOver, release, key(String), submit(UInt64, String), resize(Int, Int)
    /// Rows of the wheel, negative for what came earlier, at a cell counted from one.
    case scroll(Int, column: Int, row: Int)
    /// Reads the rows above the screen, from this one on, `anew` if none are held. It needs
    /// no control.
    case earlier(Int, anew: Bool)

    var request: [String: Any] {
        switch self {
        case .control: return ["act": "control"]
        case .takeOver: return ["act": "take-over"]
        case .release: return ["act": "release"]
        case .key(let name): return ["act": "key", "key": name]
        case .submit(let id, let text): return ["act": "submit", "id": id, "text": text]
        case .resize(let columns, let rows): return ["act": "resize", "cols": columns, "rows": rows]
        case .scroll(let rows, let column, let row):
            return ["act": "scroll", "rows": rows, "column": column, "row": row]
        case .earlier(let from, let anew): return ["act": "earlier", "from": from, "anew": anew]
        }
    }
}

enum Retry: String { case foreground, backoff, stop }

struct SessionEvent {
    enum Kind: String { case screen, role, receipt, refused, earlier, disconnected, failed, none }
    enum ScreenState: String {
        case live, ended, lastSeen = "last-seen", synchronizing, unavailable, disconnected
    }
    enum Outcome: String {
        case written, partly = "partly-written", uncertain = "may-have-been-sent"
        case refused, busy, duplicate
    }
    enum Refusal: String {
        case busy = "control-busy", lost = "lease-lost", previous = "previous-control"
        /// Not a refusal of control: its machine has no such terminal any more.
        case gone = "terminal-gone"
    }
    let raw: [String: Any]
    private(set) var frame: ScreenFrame?
    // A local display failure also looks like a disconnect to a view, but
    // only a real disconnect from next() proves the receipt queue drained.
    private(set) var rejectedFrame = false
    private(set) var drained = false
    let kind: Kind
    let screen: ScreenState
    let controller: Bool
    let receipt: Outcome
    let repeated: Bool
    let written: Int?
    let total: Int?
    let reason: Refusal?
    let why: String?
    let retry: Retry

    /// A broken display ends an existing attachment, not an attempt to open it.
    static var displayLost: SessionEvent {
        SessionEvent(["event": "disconnected", "retry": "backoff", "why": "Could not update the terminal screen."])
    }

    init(reading raw: [String: Any], over previous: ScreenFrame?) {
        self.init(raw)
        drained = kind == .disconnected
        if kind == .failed {
            self = .displayLost
        } else if kind == .screen {
            guard let next = ScreenFrame(raw, over: previous) else {
                self = .displayLost
                rejectedFrame = true
                return
            }
            frame = next
        }
    }

    init(_ raw: [String: Any]) {
        self.raw = raw
        kind = Kind(rawValue: raw["event"] as? String ?? "") ?? .failed
        screen = ScreenState(rawValue: raw["status"] as? String ?? "") ?? .unavailable
        controller = raw["role"] as? String == "controller"
        receipt = Outcome(rawValue: raw["state"] as? String ?? "") ?? .uncertain
        repeated = raw["repeat"] as? Bool ?? false
        written = raw["written"] as? Int
        total = raw["of"] as? Int
        reason = Refusal(rawValue: raw["reason"] as? String ?? "")
        why = raw["why"] as? String ?? raw["error"] as? String
        retry = Retry(rawValue: raw["retry"] as? String ?? "") ?? (kind == .disconnected ? .backoff : .stop)
    }
}
