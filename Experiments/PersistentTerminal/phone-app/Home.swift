// Kajo's phone app starts here: the work on every machine this phone knows, on one page
// (research/distributed-workbench).
//
// A machine is added by its address (AddMachine.swift). Before it is saved, the app asks
// it for its key and the person confirms the fingerprint; from then on only that key is
// accepted. Every saved machine is asked for its terminals at the same time, each by
// itself. What the page may say about them is decided in Work.swift; this draws it. One
// of them is watched, and written to from a draft (Watch.swift). The screens are made of
// the parts in Look.swift; what they reach a machine with is in SSH.swift. Text from a
// host is shown as text and nothing else.
import UIKit

/// The first screen: where you were, and the terminals on every machine.
final class HomeController: Page {
    private let store: MachineStore
    /// The way to a machine. A check gives its own.
    private let route: @Sendable (Machine) throws -> [String: Any]
    private var work = Work()
    #if targetEnvironment(simulator)
    /// How many answers came, also late ones.
    private var taken = 0
    #endif
    /// Asks again while the page is in sight.
    private var clock: Timer?
    private var every: TimeInterval = 15
    /// An answer waits to be drawn until no finger is on the page.
    private var waits = false
    private let art = Plate()
    private let list = UIStackView()
    private var storageError: String?

    override var name: String { "Work" }

    /// The work is on Ink, as a terminal is.
    override var onPaper: Bool { false }

    init(store: MachineStore = machineStore(), route: @escaping @Sendable (Machine) throws -> [String: Any] = { try $0.route() }) {
        (self.store, self.route) = (store, route)
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        let title = Look.heading("", size: 32)
        let words = NSMutableAttributedString(string: "Pick up ", attributes: [.foregroundColor: Look.text])
        words.append(NSAttributedString(string: "the thread.", attributes: [.foregroundColor: Look.signal]))
        words.addAttributes([.font: Look.sans(32, .semibold), .kern: -0.05 * 32], range: NSRange(location: 0, length: words.length))
        title.attributedText = words
        title.numberOfLines = 1
        title.adjustsFontSizeToFitWidth = true
        title.minimumScaleFactor = 0.6
        add(title)
        add(art)
        list.axis = .vertical
        list.spacing = 11
        add(list)
        let pull = UIRefreshControl()
        pull.tintColor = Look.quiet
        pull.addTarget(self, action: #selector(askAll), for: .valueChanged)
        scroll.refreshControl = pull
        NotificationCenter.default.addObserver(
            self, selector: #selector(cameBack), name: UIApplication.willEnterForegroundNotification, object: nil)
        // With it the page stops asking by itself, and has a button for that instead.
        NotificationCenter.default.addObserver(
            self, selector: #selector(voiceOverChanged), name: UIAccessibility.voiceOverStatusDidChangeNotification, object: nil)
    }

    @objc private func voiceOverChanged() { fill() }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        askAll()
        runClock()
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        clock?.invalidate()
        clock = nil
    }

    private func runClock() {
        clock?.invalidate()
        // A closed app gets no ticks, and `cameBack` asks when it is open again.
        clock = Timer.scheduledTimer(withTimeInterval: every, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
    }

    /// The page is drawn anew with each answer, and VoiceOver would lose its place in it:
    /// there, "Ask again" stays the way.
    private func tick() {
        guard view.window != nil, storageError == nil, !UIAccessibility.isVoiceOverRunning,
              UIApplication.shared.applicationState == .active
        else { return }
        // One that still has a question has not answered it, and a second would not help.
        for host in work.hosts where host.asked == nil { ask(host.machine, quietly: true) }
    }

    /// Back in front, the page asks again; under another screen it waits to be seen.
    @objc private func cameBack() {
        if navigationController?.topViewController ?? self === self { askAll() }
    }

    /// Asks every machine at the same time. What is known stays on the page meanwhile.
    @objc private func askAll() {
        scroll.refreshControl?.endRefreshing()
        do {
            let saved = try store.catalog()
            work.know(saved.machines, unsettled: saved.conflicts, remembered: store.seen)
            storageError = nil
        } catch {
            // An unreadable store is an error, not an empty list, and no stale row stays. The
            // questions keep their numbers: one that is still out must not answer a new one.
            work.know([], remembered: { _ in nil })
            storageError = machineStoreMessage(error)
        }
        for host in work.hosts { ask(host.machine) }
        fill()
    }

    private func ask(_ machine: Machine, quietly: Bool = false) {
        let (route, question) = (self.route, work.ask(machine, quietly: quietly))
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let reply: [String: Any]
            do {
                reply = askSSH(["ask": "terminals", "ssh": try route(machine)])
            } catch {
                reply = ["error": (error as? Failure)?.why ?? "\(error)"]
            }
            DispatchQueue.main.async { [weak self] in
                self?.take(reply, to: question)
            }
        }
    }

    private func take(_ reply: [String: Any], to question: Int) {
        // Only a copy, to show when the machine is out of reach.
        for (machine, seen) in work.answer(reply, to: question, at: Date()) { try? store.keepSeen(seen, of: machine) }
        fillWhenFree()
        (navigationController?.topViewController as? WatchController)?.roundChanged()
        #if targetEnvironment(simulator)
        taken += 1
        #endif
    }

    /// A finger that is down keeps what is under it: drawn anew, its tap would be lost.
    private func fillWhenFree() {
        guard scroll.isTracking || touched(in: list) else { return fill() }
        guard !waits else { return }
        waits = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { [weak self] in
            // Drawn meanwhile, it has nothing left to wait for, and what the bar says stays.
            guard let self, waits else { return }
            waits = false
            fillWhenFree()
        }
    }

    private func touched(in part: UIView) -> Bool {
        (part as? UIControl)?.isTracking == true || part.subviews.contains(where: touched)
    }

    /// Draws the page again from what is known.
    private func fill() {
        waits = false
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        if storageError == nil { whereYouWere() }
        let none = work.machines == 0 && storageError == nil
        show(art, none)
        for address in work.unsettled {
            list.addArrangedSubview(Note(
                "Saved keys disagree for \(Listing.plain(address, most: 260)). Add this machine again and compare its key before opening it.",
                edge: Look.signal))
        }
        for (at, host) in work.hosts.enumerated() { section(host, at) }
        if let storageError {
            list.addArrangedSubview(Note(storageError, edge: Look.signal))
        } else {
            if none {
                list.addArrangedSubview(Note("No machines yet. Add one by its address to see the work on it."))
            }
            list.addArrangedSubview(Look.rule())
            let new = Press("Add a machine", none ? .sun : .outline)
            new.addTarget(self, action: #selector(addMachine), for: .touchUpInside)
            // The page asks by itself. A person has a reason to where a machine is silent.
            if work.hosts.contains(where: \.silent) || (UIAccessibility.isVoiceOverRunning && !none) {
                let again = Press("Ask again", .outline)
                again.addTarget(self, action: #selector(askAll), for: .touchUpInside)
                list.addArrangedSubview(Page.pair([new, again]))
            } else {
                list.addArrangedSubview(new)
            }
        }
        index.set("Kajo / Work", right: storageError != nil ? "storage unavailable"
            : "\(work.machines) machine\(work.machines == 1 ? "" : "s")")
        let (words, attention) = storageError != nil ? (["Storage unavailable"], true) : work.summary
        bar.set("Work", firstOf: words, attention: attention)
    }

    /// The last terminal, to open again in one tap, unless its machine says it is gone.
    private func whereYouWere() {
        do {
            guard let (last, machine) = try store.last(), !work.isGone(last.handle, on: machine) else { return }
            let line = Line()
            line.set("Where you were", right: Look.time(last.at))
            list.addArrangedSubview(line)
            let open = Press("\(last.name) on \(work.name(of: machine))", .sun)
            open.said = "Open \(last.name) on \(work.name(of: machine)), where you were"
            open.addTarget(self, action: #selector(openLast), for: .touchUpInside)
            list.addArrangedSubview(open)
        } catch {
            list.addArrangedSubview(Note("The last terminal shortcut is unreadable. Your machines are still available."))
            let clear = Press("Clear broken shortcut", .outline)
            clear.addTarget(self, action: #selector(clearShortcut), for: .touchUpInside)
            list.addArrangedSubview(clear)
        }
    }

    /// One machine: its name, how old its list is, what it said, and its terminals.
    private func section(_ host: Work.Host, _ at: Int) {
        list.addArrangedSubview(Look.rule())
        let silent = host.silent
        let name = work.name(of: host.machine)
        let head = Head(name, right: host.age(Look.time), attention: silent)
        head.tag = at
        head.addTarget(self, action: #selector(openMachine(_:)), for: .touchUpInside)
        list.addArrangedSubview(head)
        if !host.note.isEmpty {
            list.addArrangedSubview(Note(host.note, edge: silent ? Look.signal : Look.quiet))
        }
        // An age is from when the machine said it: out of reach, nobody knows it to be longer.
        let now = host.seen?.at ?? Date()
        let items = host.seen?.items ?? []
        let windows = items.filter { if case .window(let doing) = $0 { return doing.handle == nil } else { return false } }
        func gone() {
            guard let gone = host.seen?.gone, gone > 0 else { return }
            list.addArrangedSubview(Note("\(gone) terminal\(gone == 1 ? " is" : "s are") gone. Tap \(name) to see \(gone == 1 ? "it" : "them")."))
        }
        for (at, item) in items.enumerated() {
            if at == items.count - windows.count {
                gone()
                if let last = list.arrangedSubviews.last { list.setCustomSpacing(24, after: last) }
                let line = Line()
                line.set("In windows there", right: "\(windows.count)")
                list.addArrangedSubview(line)
            }
            let line: Row
            let under = host.seen?.facts(item, for: host.machine.user, now: now) ?? ""
            switch item {
            case .terminal(let terminal):
                let title = terminal.doing?.title ?? terminal.name
                // Out of reach, a terminal has no state, only the time it was last seen. The
                // lit cursor says that something runs; anything else is said in a word too.
                let runs = host.seen?.runs(terminal) == true
                let word = host.seen?.word(terminal) ?? terminal.word
                line = Row(
                    title, under: under, state: host.stale ? "" : runs ? "→" : word,
                    mark: host.stale ? .faint : runs ? .lit : .hollow, lines: terminal.doing == nil ? 0 : 3)
                line.accessibilityLabel = [title, under, host.stale ? host.age(Look.time) : word].joined(separator: ", ")
            case .window(let doing):
                let (inWindow, there) = (doing.handle == nil, doing.handle == nil ? "in a window there" : "running")
                line = Row(doing.title, under: under, state: inWindow || host.stale ? "" : "→",
                           mark: host.stale ? .faint : inWindow ? .quiet : .lit, lines: 3)
                line.accessibilityLabel = [doing.title, under, host.stale ? host.age(Look.time) : there].joined(separator: ", ")
            }
            line.addAction(UIAction { [weak self] _ in
                if let terminal = host.seen?.opens(item) {
                    self?.open(Stop(machine: host.machine, on: name, handle: terminal.handle, name: terminal.name))
                } else {
                    self?.bar.set("Work", firstOf: ["Only its own window on \(name) shows this", "Only its own window shows this"])
                }
            }, for: .touchUpInside)
            list.addArrangedSubview(line)
        }
        if windows.isEmpty { gone() }
    }

    private func open(_ stop: Stop) {
        // What a finger is on is not drawn anew, so it can be older than what is known.
        guard !work.isGone(stop.handle, on: stop.machine) else {
            fill()
            bar.set("Work", firstOf: ["\(stop.name) on \(stop.on) is gone", "It is gone"], attention: true)
            return
        }
        let page = WatchController(
            stop, store: store, route: route, round: { [weak self] in self?.work.round ?? Round() },
            lost: { [weak self] in self?.lose($0) })
        navigationController?.pushViewController(page, animated: true)
    }

    /// The machine said it when the terminal was opened. No list and no shortcut leads there
    /// again, also not while the machine is out of reach or after the app was closed.
    private func lose(_ stop: Stop) {
        for (machine, seen) in work.lose(stop) { try? store.keepSeen(seen, of: machine) }
        if let (last, machine) = try? store.last(), last.handle == stop.handle, machine.hostKey == stop.machine.hostKey {
            try? store.clearLast()
        }
        fill()
    }

    @objc private func clearShortcut() {
        do {
            try store.clearLast()
            fill()
        } catch {
            bar.set("Kajo", "Could not clear the shortcut.", attention: true)
        }
    }

    @objc private func addMachine() {
        navigationController?.pushViewController(AddMachineController(), animated: true)
    }

    @objc private func openLast() {
        guard let (last, machine) = try? store.last() else { return fill() }
        open(Stop(machine: machine, on: work.name(of: machine), handle: last.handle, name: last.name))
    }

    @objc private func openMachine(_ head: UIControl) {
        guard work.hosts.indices.contains(head.tag) else { return }
        let machine = work.hosts[head.tag].machine
        let page = TerminalsController(machine: machine, called: work.name(of: machine), store: store, route: route)
        // What the machine says on its own page is the newest there is, here too. Its place
        // among the questions is from when it was asked, not from when the answer came.
        page.asks = { [weak self] in
            guard let question = self?.work.ask(machine) else { return { _ in } }
            return { [weak self] reply in self?.take(reply, to: question) }
        }
        page.lost = { [weak self] in self?.lose($0) }
        page.gone = { [weak self] in self?.work.gone(on: machine) ?? [] }
        navigationController?.pushViewController(page, animated: true)
    }
}

#if targetEnvironment(simulator)
// The live check of this page: two real hosts, one of which goes out of reach and comes
// back. The test reads what is said here and answers with a file (tests/lifecycle.rs).
extension HomeController {
    /// `--work-probe MACHINES FOLDER`: a file with the route to each machine, and where the
    /// test's answers appear.
    static func probe(in window: UIWindow, arguments a: [String]) {
        guard a.count == 4, let data = FileManager.default.contents(atPath: a[2]),
              let routes = try? JSONDecoder().decode([[String: String]].self, from: data)
        else { exit(2) }
        let suite = "kajo.work.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else { exit(2) }
        let store = machineStore(defaults: defaults)
        let hold = Hold()
        let page = HomeController(store: store) { machine in
            hold.pass()
            guard let route = routes.first(where: { $0["address"] == machine.address }) else {
                throw Failure(why: "no route to \(machine.address)")
            }
            return route
        }
        // Only the part of the check that is about it lets the page ask by itself.
        page.every = 3600
        let navigation = Stack(rootViewController: page)
        navigation.setNavigationBarHidden(true, animated: false)
        Task { @MainActor in
            defer { defaults.removePersistentDomain(forName: suite) }
            do {
                for route in routes {
                    try store.pin(Machine(address: route["address"]!, user: route["user"]!, hostKey: route["host_key"]!))
                }
                window.rootViewController = navigation
                try await page.check(navigation, answers: a[3], hold)
                fputs("work: passed\n", stderr)
                exit(0)
            } catch {
                fputs("work: failed \(error)\n", stderr)
                exit(1)
            }
        }
    }

    /// Keeps the next question from leaving until it is let go.
    private final class Hold: @unchecked Sendable {
        private let (lock, gate) = (NSLock(), DispatchSemaphore(value: 0))
        private var (next, held) = (false, false)
        var holding: Bool { lock.withLock { held } }
        func theNext() { lock.withLock { (next, held) = (true, false) } }
        func letGo() { gate.signal() }
        func pass() {
            let mine = lock.withLock {
                defer { next = false }
                held = held || next
                return next
            }
            if mine { gate.wait() }
        }
    }

    private func check(_ navigation: UINavigationController, answers: String, _ hold: Hold) async throws {
        func wait(_ what: String, _ ready: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(25))
            while !ready() {
                guard ContinuousClock.now < deadline else { throw Failure(why: "Waiting for \(what): \(work.hosts)") }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        func answer(_ word: String) async throws {
            try await wait("the test's \(word)") { FileManager.default.fileExists(atPath: "\(answers)/\(word)") }
        }
        /// What the page draws of each terminal, and what is known of its machine.
        func tell(_ word: String) {
            let drawn = list.arrangedSubviews.compactMap { ($0 as? Row)?.accessibilityLabel }
            let hosts = work.hosts.map { host in
                ["stale": host.stale, "note": host.note, "handles": (host.seen?.rows ?? []).map(\.handle),
                 "seen": host.seen.map { Look.time($0.at) } ?? ""] as [String: Any]
            }
            fputs("work: \(word) \(json(["hosts": hosts, "drawn": drawn]))\n", stderr)
        }
        try await wait("the machines") { !work.hosts.isEmpty && work.hosts.allSatisfy { !$0.stale } }
        tell("both")
        try await answer("cut")
        askAll()
        try await wait("the one that is out of reach") { work.hosts.allSatisfy { $0.asked == nil } }
        try await checkClock(wait)
        guard work.hosts.contains(where: \.stale) else { throw Failure(why: "none was out of reach") }
        tell("cut")
        try await answer("back")
        askAll()
        try await wait("both again") { work.hosts.allSatisfy { !$0.stale && $0.asked == nil } }
        tell("back")
        try await checkClock(wait)
        try await checkHeld(navigation, wait)

        // From the first to the last, on both machines, and no further.
        let rows = list.arrangedSubviews.compactMap { $0 as? Row }
        let inWindow = { (row: Row) in row.accessibilityLabel?.hasSuffix("in a window there") == true }
        // Work in a window opens nothing, and the page says why.
        guard let window = rows.first(where: inWindow), let first = rows.first(where: { !inWindow($0) }) else {
            throw Failure(why: "no work in a window, or no terminal")
        }
        window.sendActions(for: .touchUpInside)
        guard navigation.topViewController === self, bar.accessibilityLabel?.contains("own window") == true else {
            throw Failure(why: "work in a window: \(bar.accessibilityLabel ?? "")")
        }
        first.sendActions(for: .touchUpInside)
        try await goThrough(navigation, "visited", depth: 2, wait)
        let left = Date()
        navigation.popViewController(animated: false)
        guard navigation.topViewController === self else { throw Failure(why: "the way back is not the page") }
        // Coming back asks every machine again. Only when those answers are in can a newer
        // one be from a machine's own page.
        try await wait("this page's own answers") {
            work.hosts.allSatisfy { !$0.stale && $0.asked == nil && ($0.seen?.at ?? .distantPast) > left }
        }

        // On a machine's own page, through that machine's.
        guard let head = list.arrangedSubviews.compactMap({ $0 as? Head }).first else { throw Failure(why: "no machine") }
        let machine = work.hosts[head.tag].machine
        let before = store.seen(machine)
        head.sendActions(for: .touchUpInside)
        try await wait("the machine's list") {
            navigation.transitionCoordinator == nil && (navigation.topViewController as? TerminalsController)?.openFirst() == true
        }
        guard let before, let after = store.seen(machine), after.at > before.at, work.hosts[head.tag].seen == after else {
            throw Failure(why: "what the machine said on its own page is not remembered")
        }
        try await goThrough(navigation, "alone", depth: 3, wait)
        navigation.popViewController(animated: false)
        guard navigation.topViewController is TerminalsController else { throw Failure(why: "the way back is not the machine") }

        // An answer that was asked for on a machine's page, and comes after a newer one here.
        navigation.popViewController(animated: false)
        let back = Date()
        func answered(after time: Date) -> Bool {
            work.hosts.allSatisfy { !$0.stale && $0.asked == nil && ($0.seen?.at ?? .distantPast) > time }
        }
        try await wait("this page's answers again") { answered(after: back) }
        guard let last = list.arrangedSubviews.compactMap({ $0 as? Head }).first else { throw Failure(why: "no machine") }
        hold.theNext()
        last.sendActions(for: .touchUpInside)
        try await wait("a question to wait") { hold.holding }
        let gone = Date()
        navigation.popViewController(animated: false)
        try await wait("the newer answers") { answered(after: gone) }
        let newest = store.seen(machine)
        let already = taken
        hold.letGo()
        try await wait("the late answer") { taken > already }
        guard store.seen(machine) == newest, work.hosts[last.tag].seen == newest else {
            throw Failure(why: "an older answer took the place of a newer one")
        }

        // What a terminal's own page learned reaches this one, the lists that are kept and the
        // shortcut to it.
        guard let (last, on) = try store.last(), let stop = work.round.stops.first(where: { $0.handle == last.handle }) else {
            throw Failure(why: "no last terminal")
        }
        open(stop)
        guard let opened = navigation.viewControllers.last as? WatchController else { throw Failure(why: "not opened") }
        opened.goneForCheck()
        guard !work.round.stops.contains(where: stop.isSame), try store.last() == nil,
              store.seen(on)?.rows.first(where: { $0.handle == stop.handle })?.isGone == true
        else { throw Failure(why: "a terminal that is gone is still offered: \(work.round.stops)") }

        // The same from a machine's own page, with a list that was asked for before.
        navigation.popViewController(animated: false)
        let home = Date()
        try await wait("this page's answers once more") { answered(after: home) }
        guard let once = list.arrangedSubviews.compactMap({ $0 as? Head }).last else { throw Failure(why: "no machine") }
        once.sendActions(for: .touchUpInside)
        guard let page = navigation.viewControllers.last as? TerminalsController else { throw Failure(why: "not the machine") }
        let shown = taken
        try await wait("the machine's own list") { taken > shown && navigation.transitionCoordinator == nil }
        hold.theNext()
        page.askForCheck()
        // Before one is opened, which asks for the way there as well.
        try await wait("its question to wait") { hold.holding }
        guard let left = page.openOneLeft(), let watched = navigation.viewControllers.last as? WatchController else {
            throw Failure(why: "nothing to open there")
        }
        watched.goneForCheck()
        let heard = taken
        hold.letGo()
        try await wait("its late answer") { taken > heard }
        guard !page.offers(left), !work.round.stops.contains(where: left.isSame) else {
            throw Failure(why: "a late list brought \(left.name) back")
        }
    }

    private final class Held: UIControl { override var isTracking: Bool { true } }

    /// A row that a finger is on while its terminal turns out to be gone opens nothing, and
    /// the page says so for longer than an answer waits to be drawn.
    private func checkHeld(_ navigation: UINavigationController, _ wait: (String, () -> Bool) async throws -> Void) async throws {
        guard let stop = work.round.stops.first,
              let row = list.arrangedSubviews.compactMap({ $0 as? Row }).first(where: { $0.accessibilityLabel?.contains(stop.name) == true })
        else { throw Failure(why: "nothing to hold") }
        _ = work.lose(stop)
        list.addArrangedSubview(Held())
        fillWhenFree()
        guard waits else { throw Failure(why: "drawn anew under a finger") }
        row.sendActions(for: .touchUpInside)
        guard navigation.topViewController === self else { throw Failure(why: "\(stop.name) is gone, and its row opened it") }
        try await Task.sleep(for: .milliseconds(500))
        guard bar.accessibilityLabel?.contains("gone") == true else {
            throw Failure(why: "why it did not open was gone at once: \(bar.accessibilityLabel ?? "")")
        }
        // It was not, so all is asked for once more.
        work = Work()
        askAll()
        try await wait("all of them, after the held row") { work.hosts.allSatisfy { !$0.stale && $0.asked == nil } }
    }

    /// In sight, the page asks every machine by itself and says nothing of it, also one that is
    /// out of reach. What a finger is on stays until it lets go.
    private func checkClock(_ wait: (String, () -> Bool) async throws -> Void) async throws {
        let finger = Held()
        // The questions to each of them: a third one says that two had their answers.
        var questions = [[Int]](repeating: [], count: work.hosts.count)
        list.addArrangedSubview(finger)
        every = 0.3
        runClock()
        defer {
            every = 3600
            runClock()
        }
        var said = Set<String>()
        try await wait("answers nobody asked for") {
            said.formUnion(work.hosts.map { $0.age(Look.time) } + work.summary.words)
            for (at, host) in work.hosts.enumerated() {
                if let asked = host.asked, questions[at].last != asked { questions[at].append(asked) }
            }
            return questions.allSatisfy { $0.count > 2 }
        }
        guard !said.contains(where: { $0.contains("asking") }) else { throw Failure(why: "asked by itself, and said so: \(said)") }
        guard finger.superview === list, waits else { throw Failure(why: "drawn anew under a finger") }
        finger.removeFromSuperview()
        let drawn = list.arrangedSubviews.first
        try await wait("the page to be drawn") { list.arrangedSubviews.first !== drawn }
        clock?.invalidate()
        try await wait("the last answers") { work.hosts.allSatisfy { $0.asked == nil } }
    }

    /// From the terminal that opens to the last one, by the same step a swipe takes.
    private func goThrough(
        _ navigation: UINavigationController, _ word: String, depth: Int, _ wait: (String, () -> Bool) async throws -> Void
    ) async throws {
        var visited: [String] = []
        while true {
            try await wait("a terminal's screen") {
                (navigation.topViewController as? WatchController)?.isLive == true && navigation.transitionCoordinator == nil
            }
            guard let page = navigation.topViewController as? WatchController else { throw Failure(why: "left the terminals") }
            visited.append(page.opened)
            guard navigation.viewControllers.count == depth else { throw Failure(why: "\(navigation.viewControllers.count) screens deep") }
            if visited.count == 1, depth == 2 {
                // As if the machines answered only now, with this terminal already open.
                work = Work()
                page.roundChanged()
                guard page.waysOffered == [] else { throw Failure(why: "a way to nowhere: \(page.waysOffered)") }
                askAll()
                try await wait("the way to machines that answered later") { page.waysOffered == ["Next terminal"] }
                try await wait("all of them") { work.hosts.allSatisfy { !$0.stale } }
            }
            if visited.count == 1 {
                if depth == 2 { try await page.checkText(wait) }
                page.draftForCheck = "not sent"
                guard !page.turn(to: 1), navigation.topViewController === page else {
                    throw Failure(why: "a swipe left a draft behind")
                }
                page.draftForCheck = ""
                guard !page.turn(to: -1) else { throw Failure(why: "went before the first") }
            }
            // The first one is left while this phone types in it, the others while it looks.
            if visited.count == 1, depth == 2 {
                page.writeForCheck()
                try await wait("control") { page.hasControl }
            }
            guard page.turn(to: 1) else { break }
            guard let next = navigation.topViewController as? WatchController, !next.hasControl else {
                throw Failure(why: "control went along with a swipe")
            }
        }
        fputs("work: \(word) \(json(["handles": visited]))\n", stderr)
    }
}
#endif
