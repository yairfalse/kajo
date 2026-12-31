// What this phone knows of the work on its machines: the last list each one gave, how old
// it is, and why there is no newer one. No machine knows of another, and nothing here
// decides that a terminal ended: only its own machine says that.
import Foundation

/// What someone does on a machine: the program in front in a terminal, and what it is for
/// where that was said. All of it is the machine's text, made plain.
struct Doing: Codable, Equatable {
    /// Empty where nobody said it.
    var intent = ""
    /// Empty where the machine may not see it: another user's program.
    var program = ""
    var folder = ""
    /// `nil` where the machine may not see it.
    var since: Date?
    /// What runs in terminals that it opened for itself, as an agent does for its commands.
    var opened: [String] = []
    /// Tells it from other work on the same machine, also from a later one in its place.
    var key = ""
    /// The terminal that opens it, where that one's own line already names other work.
    var handle: String?

    var title: String {
        intent.isEmpty ? (program.isEmpty ? "A program of another user" : program) : intent
    }

    /// Which program where it is not the title, where, for how long, and what it opened.
    func facts(for user: String, now: Date) -> String {
        [intent.isEmpty ? "" : program, short(folder, for: user), age(now),
         opened.isEmpty ? "" : "opened \(opened.joined(separator: ", "))"]
            .filter { !$0.isEmpty }.joined(separator: " · ")
    }

    func age(_ now: Date) -> String {
        guard let since else { return "" }
        let seconds = Int(max(0, min(now.timeIntervalSince(since), 1e9)))
        return seconds < 60 ? "just now" : seconds < 3600 ? "\(seconds / 60)m"
            : seconds < 86400 ? "\(seconds / 3600)h" : "\(seconds / 86400)d"
    }
}

/// A folder from the user's home, where it is in there.
private func short(_ folder: String, for user: String) -> String {
    for home in ["/home/\(user)", "/Users/\(user)"] where folder == home || folder.hasPrefix(home + "/") {
        return "~" + folder.dropFirst(home.count)
    }
    return folder
}

/// One terminal as its machine listed it. All of it is the machine's text, made plain.
struct Listed: Codable, Equatable {
    var handle: String
    var name: String
    var state: String
    /// The folder it was started in, and the project it was given, if any.
    var folder = ""
    var project = ""
    /// The work in it, unless it is at its prompt or its machine did not say.
    var doing: Doing?
    /// When that started. Long ago where there is none or nobody knows.
    var began: Date { doing?.since ?? .distantPast }

    /// Whether its machine said that nobody can open it again.
    var isGone: Bool { state == "gone" }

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
        let short = short(folder, for: user)
        if project.isEmpty || short.split(separator: "/").last.map(String.init) == project { return short }
        return short.isEmpty ? project : "\(short) · \(project)"
    }

    /// Work comes first, the newest on top, and what needs a person least comes last; equal
    /// names stay apart and in one order.
    static func before(_ a: Listed, _ b: Listed) -> Bool {
        func rank(_ row: Listed) -> Int {
            ["running": 0, "child-exited": 1, "unknown": 2, "stopped": 4, "gone": 5][row.state] ?? 3
        }
        if rank(a) != rank(b) { return rank(a) < rank(b) }
        if a.began != b.began { return a.began > b.began }
        return (a.name.lowercased(), a.folder, a.handle) < (b.name.lowercased(), b.folder, b.handle)
    }
}

/// A list a machine gave, and when.
struct Seen: Codable, Equatable {
    var rows: [Listed]
    /// Whether these were all of its terminals.
    var whole: Bool
    var at: Date
    /// The work that no terminal in `rows` names. Most of it runs in a window of its own
    /// there, and only that window can show it. `nil` where the machine did not say what is
    /// open.
    var windows: [Doing]?
    /// What the machine calls itself, where it said so.
    var called: String?
    /// Every terminal that this machine ever said is gone, also those that a later list
    /// leaves out. `Work` keeps it, and an answer never says all of it.
    var lost: Set<String>?

    /// Whether something runs in this terminal. Where the machine says what is open, that
    /// takes work in it.
    func runs(_ row: Listed) -> Bool {
        row.state == "running" && (windows == nil || row.doing != nil)
    }

    /// The state in a word. Only a whole list says that a terminal without work is at its
    /// prompt: in any other, its work may be what is missing.
    func word(_ row: Listed) -> String {
        row.state != "running" || runs(row) ? row.word : whole ? "prompt" : "open"
    }

    /// One line of the page: a terminal, or work in a window.
    enum Item: Equatable { case terminal(Listed), window(Doing) }

    /// These terminals are gone, and so is the way to all work in them. The rows are in
    /// order after this.
    mutating func lose(_ handles: Set<String>) {
        lost = handles.isEmpty ? nil : handles
        for at in rows.indices where handles.contains(rows[at].handle) { rows[at].state = "gone" }
        windows?.removeAll { $0.handle.map(handles.contains) == true }
        rows.sort(by: Listed.before)
    }

    /// How many are gone. They are no work, and the machine's own page names them.
    var gone: Int { rows.filter(\.isGone).count }

    /// The terminal that a tap on this opens, which two pieces of work can share.
    func opens(_ item: Item) -> Listed? {
        switch item {
        case .terminal(let row): return row
        case .window(let doing): return doing.handle.flatMap { handle in rows.first { $0.handle == handle } }
        }
    }

    /// The line under what is open. For work in a terminal it starts with that one's name: two
    /// of one program are told apart.
    func facts(_ item: Item, for user: String, now: Date) -> String {
        let doing: Doing
        switch item {
        case .terminal(let row):
            guard let work = row.doing else { return row.place(for: user) }
            doing = work
        case .window(let work): doing = work
        }
        return [opens(item)?.name ?? "", doing.facts(for: user, now: now)].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    /// Everything open there. What can be opened comes first: the work, the newest on top,
    /// then the other terminals, which keep the order of `rows`. What only its own window
    /// there can show comes last.
    var items: [Item] {
        let elsewhere = (windows ?? []).filter { $0.handle == nil }
        var (items, windows) = ([Item](), (windows ?? []).filter { $0.handle != nil })
        for row in rows where !row.isGone {
            // Asked with "<": ">=" of two dates brings in code that can load a library, which
            // this app may not have (docs/platform-boundary.md).
            while let next = windows.first, row.doing == nil || !((next.since ?? .distantPast) < row.began) {
                items.append(.window(next))
                windows.removeFirst()
            }
            items.append(.terminal(row))
        }
        return items + (windows + elsewhere).map(Item.window)
    }
}

/// A terminal that can be opened, with the machine it is on.
struct Stop: Equatable {
    var machine: Machine
    /// What its machine is called where it was chosen.
    var on: String
    var handle: String
    var name: String

    /// Whether both are one terminal. Its machine is known by its key: one machine may be
    /// saved under two addresses, and another cannot claim a terminal by naming its handle.
    func isSame(as other: Stop) -> Bool {
        handle == other.handle && machine.hostKey == other.machine.hostKey
    }
}

/// Terminals to go through one after another, each of them once.
struct Round {
    private(set) var stops: [Stop] = []

    /// Every terminal but the ones that were stopped or are gone, in the order given.
    init(_ terminals: [(stop: Stop, state: String)] = []) {
        for (stop, state) in terminals where !["stopped", "gone"].contains(state) && !stops.contains(where: stop.isSame) {
            stops.append(stop)
        }
    }

    /// The terminal `step` places on, or none past either end. From one that is not among
    /// them, the first is next.
    func next(_ step: Int, from stop: Stop) -> Stop? {
        let at = (stops.firstIndex(where: stop.isSame) ?? -1) + step
        return stops.indices.contains(at) ? stops[at] : nil
    }

    /// Which of them this one is, as "2/7".
    func place(of stop: Stop) -> String? {
        guard stops.count > 1, let at = stops.firstIndex(where: stop.isSame) else { return nil }
        return "\(at + 1)/\(stops.count)"
    }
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
        fileprivate var said = ""
        /// That, and what an older list lacks: nobody says it again while no newer one comes.
        var note: String {
            [said, stale && seen?.whole == false ? "What was last seen was not the whole list." : "",
             current && seen?.windows == nil ? "Only lasting terminals are listed. Update Kajo there to see all its open work." : ""]
                .filter { !$0.isEmpty }.joined(separator: "\n")
        }
        /// The question that is out, if one is. Only its answer counts.
        fileprivate(set) var asked: Int?
        /// The page asked by itself. It shows what it showed until the answer is there.
        fileprivate var quietly = false
        /// Whether to say that a question is out.
        var asking: Bool { asked != nil && !quietly }
        /// It did not answer the last time.
        var silent: Bool { stale && !asking }

        /// Its terminals are what they were, not what they are.
        var stale: Bool { !current }

        /// How old the list is, or what is happening, in a few words.
        func age(_ time: (Date) -> String) -> String {
            guard let seen else { return asking ? "asking" : "not reached" }
            if current { return "asked \(time(seen.at))" }
            return "\(asking ? "asking · " : "")last seen \(time(seen.at))"
        }
    }

    private(set) var hosts: [Host] = []
    /// Addresses whose saved keys disagree. They are not asked, and not left out either.
    private(set) var unsettled: [String] = []
    private var questions = 0
    /// The terminals that a machine, known by its key, ever said are gone: in a list, or when
    /// one was opened. Gone is final, so this only grows while the machine is saved. Nothing
    /// else knows it: every list is read with this, whichever address it came from and
    /// whenever it was asked for.
    private var lost: [String: Set<String>] = [:]

    /// The saved machines, with what is remembered of each. A machine that was already
    /// here keeps what it said; one that is gone, or has another key, is forgotten.
    mutating func know(_ machines: [Machine], unsettled: [String] = [], remembered: (Machine) -> Seen?) {
        self.unsettled = unsettled
        hosts = machines.map { machine in
            hosts.first { $0.machine == machine } ?? Host(machine: machine, seen: remembered(machine))
        }
        // What was known of a machine goes with it.
        lost = lost.filter { key, _ in machines.contains { $0.hostKey == key } }
        for host in hosts { if let seen = host.seen { learn(from: seen, of: host.machine.hostKey) } }
    }

    private mutating func learn(from seen: Seen, of key: String) {
        lose(Set(seen.rows.filter(\.isGone).map(\.handle)).union(seen.lost ?? []), of: key)
    }

    private mutating func lose(_ handles: Set<String>, of key: String) {
        let all = lost[key, default: []].union(handles)
        lost[key] = all
        for at in hosts.indices where hosts[at].machine.hostKey == key { hosts[at].seen?.lose(all) }
    }

    /// What to remember of a machine, under each of its addresses.
    private func known(of key: String) -> [(machine: Machine, seen: Seen)] {
        hosts.filter { $0.machine.hostKey == key }.compactMap { host in host.seen.map { (host.machine, $0) } }
    }

    /// The terminals of this machine that are gone, for a page that has a list of its own.
    func gone(on machine: Machine) -> Set<String> { lost[machine.hostKey] ?? [] }

    /// A new question to this machine, from the page itself where `quietly`. Its number goes
    /// with the answer.
    mutating func ask(_ machine: Machine, quietly: Bool = false) -> Int {
        questions += 1
        if let at = hosts.firstIndex(where: { $0.machine == machine }) {
            (hosts[at].asked, hosts[at].quietly) = (questions, quietly)
        }
        return questions
    }

    /// Takes the answer to `question`. An answer to an older question, or from a machine
    /// that was forgotten meanwhile, is dropped. Returns what to remember, if anything.
    mutating func answer(_ reply: [String: Any], to question: Int, at now: Date) -> [(machine: Machine, seen: Seen)] {
        guard let at = hosts.firstIndex(where: { $0.asked == question }) else { return [] }
        hosts[at].asked = nil
        let read = Listing.read(reply)
        hosts[at].said = read.note
        hosts[at].current = read.listed
        // No list is not an empty list: what was seen last stays, as that.
        guard read.listed else { return [] }
        let seen = Seen(
            rows: read.rows, whole: read.whole, at: now,
            windows: read.windows?.sorted { a, b in
                let (one, other) = (a.since ?? .distantPast, b.since ?? .distantPast)
                return one == other ? a.key < b.key : one > other
            },
            called: read.called)
        let key = hosts[at].machine.hostKey
        hosts[at].seen = seen
        learn(from: seen, of: key)
        return known(of: key)
    }

    /// Whoever opened this terminal was told that it is gone. Returns what to remember.
    mutating func lose(_ stop: Stop) -> [(machine: Machine, seen: Seen)] {
        lose([stop.handle], of: stop.machine.hostKey)
        return known(of: stop.machine.hostKey)
    }

    /// Whether its own machine has said that this one is gone, which stays so, or has just
    /// given all of its terminals, and this one is not among them.
    func isGone(_ handle: String, on machine: Machine) -> Bool {
        if gone(on: machine).contains(handle) { return true }
        guard let host = hosts.first(where: { $0.machine == machine }), let seen = host.seen else { return false }
        return host.current && seen.whole && !seen.rows.contains { $0.handle == handle }
    }

    /// What a machine is called: what it calls itself, or its address where it did not say, or
    /// where another one on this page is called that. The login goes before it where another
    /// one is saved for the same address.
    func name(of machine: Machine) -> String {
        let shared = hosts.contains { $0.machine.address == machine.address && $0.machine.user != machine.user }
        let address = Listing.machine(machine.address)
        let own = hosts.first { $0.machine == machine }?.seen?.called ?? ""
        let taken = own.isEmpty || hosts.contains { other in
            other.machine.address != machine.address
                && [other.seen?.called ?? "", Listing.machine(other.machine.address)].contains { $0.lowercased() == own.lowercased() }
        }
        return (shared ? Listing.plain(machine.user, most: 260) + "@" : "") + (taken ? address : own)
    }

    /// The terminals of every machine that answered, in the order of the page. A machine
    /// saved under two addresses has the place of the first, and one order for what either of
    /// them listed: a late answer must not move a terminal, or it would come round again.
    var round: Round {
        var keys: [String] = []
        for host in hosts where !keys.contains(host.machine.hostKey) { keys.append(host.machine.hostKey) }
        let listed = keys.flatMap { key in
            hosts.filter { $0.current && $0.machine.hostKey == key }
                .flatMap { host in (host.seen?.rows ?? []).map { (machine: host.machine, row: $0) } }
                .sorted { Listed.before($0.row, $1.row) }
        }
        return Round(listed.map { machine, row in
            (Stop(machine: machine, on: name(of: machine), handle: row.handle, name: row.name), row.state)
        })
    }

    /// How many machines are saved. Two logins, or two addresses, with one key are one machine.
    var machines: Int { Set(hosts.map(\.machine.hostKey)).count + unsettled.count }

    /// The page in a line, from the fullest way to say it to the shortest, and whether it
    /// asks for a look.
    var summary: (words: [String], attention: Bool) {
        func many(_ count: Int, _ what: String) -> String { "\(count) \(what)\(count == 1 ? "" : "s")" }
        guard machines > 0 else { return (["no machines yet"], false) }
        let silent = hosts.filter(\.silent)
        let keys = unsettled.isEmpty ? [] : ["\(many(unsettled.count, "key")) to check"]
        if !silent.isEmpty {
            // One is named where there is room for its name. More are counted as they stand on
            // the page: each did not answer, whoever else may have on the same machine.
            let one = silent.count == 1 ? ["\(name(of: silent[0].machine)) out of reach"] : []
            return ((one + ["\(silent.count) did not answer"]).map { (keys + [$0]).joined(separator: ", ") }, true)
        }
        if !keys.isEmpty { return (keys, true) }
        let (at, running) = (many(machines, "machine"), running)
        if count.whole { return (["\(running == 0 ? "nothing is" : "\(running)") running on \(at)"], false) }
        if hosts.contains(where: \.asking) { return (["asking \(many(machines, "machine"))"], false) }
        return (["\(running) running, not the whole list"], false)
    }

    /// How many pieces of work run, each counted once.
    private var running: Int {
        Set(hosts.flatMap { host -> [[String]] in
            guard let seen = host.seen else { return [] }
            return seen.rows.filter(seen.runs).map { [host.machine.hostKey, $0.handle] }
                + (seen.windows ?? []).map { [host.machine.hostKey, "", $0.key] }
        }).count
    }

    /// How many terminals and other pieces of work there are, each counted once, and whether
    /// that is all of them.
    var count: (shown: Int, whole: Bool) {
        let each = Set(hosts.flatMap { host in
            (host.seen?.rows ?? []).map { [host.machine.hostKey, $0.handle] }
                + (host.seen?.windows ?? []).map { [host.machine.hostKey, "", $0.key] }
        })
        return (each.count, unsettled.isEmpty && hosts.allSatisfy {
            $0.current && $0.seen?.whole == true && $0.seen?.windows != nil
        })
    }
}
