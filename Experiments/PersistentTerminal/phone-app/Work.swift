// What this phone knows of the work on its machines: the last list each one gave, how old
// it is, and why there is no newer one. No machine knows of another, and nothing here
// decides that a terminal ended: only its own machine says that.
import Foundation

/// One terminal as its machine listed it. All of it is the machine's text, made plain.
struct Listed: Codable, Equatable {
    var handle: String
    var name: String
    var state: String
    /// The folder it was started in, and the project it was given, if any.
    var folder = ""
    var project = ""

    /// The state in a word for a person. A word this app does not know is shown as it is.
    var word: String {
        switch state {
        case "child-exited": return "ended"
        // Its machine could not ask it. It may well be running.
        case "unknown": return "no answer"
        default: return state
        }
    }

    /// Where it works, short: the folder from the user's home, and the project where the
    /// folder does not already say it.
    func place(for user: String) -> String {
        var short = folder
        for home in ["/home/\(user)", "/Users/\(user)"] where folder == home || folder.hasPrefix(home + "/") {
            short = "~" + folder.dropFirst(home.count)
        }
        if project.isEmpty || short.split(separator: "/").last.map(String.init) == project { return short }
        return short.isEmpty ? project : "\(short) · \(project)"
    }

    /// What needs a person least comes last; equal names stay apart and in one order.
    static func before(_ a: Listed, _ b: Listed) -> Bool {
        func rank(_ row: Listed) -> Int {
            ["running": 0, "child-exited": 1, "unknown": 2, "stopped": 4][row.state] ?? 3
        }
        if rank(a) != rank(b) { return rank(a) < rank(b) }
        return (a.name.lowercased(), a.folder, a.handle) < (b.name.lowercased(), b.folder, b.handle)
    }
}

/// A list a machine gave, and when.
struct Seen: Codable, Equatable {
    var rows: [Listed]
    /// Whether these were all of its terminals.
    var whole: Bool
    var at: Date
}

/// Every machine's terminals on one page. Each machine is asked by itself, so one that
/// does not answer changes nothing for the others.
struct Work {
    struct Host: Equatable {
        let machine: Machine
        fileprivate(set) var seen: Seen?
        /// The list is from an answer to this page, not from an earlier day.
        fileprivate(set) var current = false
        /// What the machine said about its list, or why it gave none.
        fileprivate(set) var note = ""
        /// The question that is out, if one is. Only its answer counts.
        fileprivate(set) var asked: Int?

        /// Its terminals are what they were, not what they are.
        var stale: Bool { !current }

        /// How old the list is, or what is happening, in a few words.
        func age(_ time: (Date) -> String) -> String {
            guard let seen else { return asked != nil ? "asking" : "not reached" }
            if current { return "asked \(time(seen.at))" }
            return "\(asked != nil ? "asking · " : "")last seen \(time(seen.at))"
        }
    }

    private(set) var hosts: [Host] = []
    private var questions = 0

    /// The saved machines, with what is remembered of each. A machine that was already
    /// here keeps what it said; one that is gone, or has another key, is forgotten.
    mutating func know(_ machines: [Machine], remembered: (Machine) -> Seen?) {
        hosts = machines.map { machine in
            hosts.first { $0.machine == machine } ?? Host(machine: machine, seen: remembered(machine))
        }
    }

    /// A new question to this machine. Its number goes with the answer.
    mutating func ask(_ machine: Machine) -> Int {
        questions += 1
        if let at = hosts.firstIndex(where: { $0.machine == machine }) { hosts[at].asked = questions }
        return questions
    }

    /// Takes the answer to `question`. An answer to an older question, or from a machine
    /// that was forgotten meanwhile, is dropped. Returns what to remember, if anything.
    mutating func answer(_ reply: [String: Any], to question: Int, at now: Date) -> (machine: Machine, seen: Seen)? {
        guard let at = hosts.firstIndex(where: { $0.asked == question }) else { return nil }
        hosts[at].asked = nil
        let read = Listing.read(reply)
        hosts[at].note = read.note
        hosts[at].current = read.listed
        // No list is not an empty list: what was seen last stays, as that.
        guard read.listed else { return nil }
        let seen = Seen(rows: read.rows.sorted(by: Listed.before), whole: read.whole, at: now)
        hosts[at].seen = seen
        return (hosts[at].machine, seen)
    }

    /// Whether its own machine has just given all of its terminals, and this one is not
    /// among them.
    func isGone(_ handle: String, on machine: Machine) -> Bool {
        guard let host = hosts.first(where: { $0.machine == machine }), host.current, let seen = host.seen else {
            return false
        }
        return seen.whole && !seen.rows.contains { $0.handle == handle }
    }

    /// A terminal that can be opened, with the machine it is on.
    struct Stop: Equatable {
        var machine: Machine
        var handle: String
        var name: String
    }

    /// The terminals to go through one after another, in the order of the page: those of
    /// machines that answered, but not the ones that were stopped.
    var stops: [Stop] {
        hosts.filter(\.current).flatMap { host in
            (host.seen?.rows ?? []).filter { $0.state != "stopped" }.map {
                Stop(machine: host.machine, handle: $0.handle, name: $0.name)
            }
        }
    }

    /// The terminal `step` places on, or none past either end. From one that is not among
    /// them, the first is next.
    func stop(_ step: Int, from handle: String) -> Stop? {
        let stops = self.stops
        let at = (stops.firstIndex { $0.handle == handle } ?? -1) + step
        return stops.indices.contains(at) ? stops[at] : nil
    }

    /// Which of them this one is, as "2/7".
    func place(of handle: String) -> String? {
        let stops = self.stops
        guard stops.count > 1, let at = stops.firstIndex(where: { $0.handle == handle }) else { return nil }
        return "\(at + 1)/\(stops.count)"
    }

    /// How many terminals there are, and whether that is all of them.
    var count: (shown: Int, whole: Bool) {
        (hosts.reduce(0) { $0 + ($1.seen?.rows.count ?? 0) }, hosts.allSatisfy { $0.current && $0.seen?.whole == true })
    }
}
