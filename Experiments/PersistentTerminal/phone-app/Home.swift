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
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        askAll()
    }

    /// Back in front, the page asks again; under another screen it waits to be seen.
    @objc private func cameBack() {
        if navigationController?.topViewController ?? self === self { askAll() }
    }

    /// Asks every machine at the same time. What is known stays on the page meanwhile.
    @objc private func askAll() {
        scroll.refreshControl?.endRefreshing()
        do {
            work.know(try store.catalog().machines, remembered: store.seen)
            storageError = nil
        } catch {
            // An unreadable store is an error, not an empty list, and no stale row stays.
            work = Work()
            storageError = machineStoreMessage(error)
        }
        for host in work.hosts {
            let (machine, route, question) = (host.machine, self.route, work.ask(host.machine))
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                let reply: [String: Any]
                do {
                    reply = askSSH(["ask": "terminals", "ssh": try route(machine)])
                } catch {
                    reply = ["error": (error as? Failure)?.why ?? "\(error)"]
                }
                DispatchQueue.main.async { [weak self] in
                    guard let self else { return }
                    if let answer = work.answer(reply, to: question, at: Date()) {
                        // Only a copy, to show when the machine is out of reach.
                        try? store.keepSeen(answer.seen, of: answer.machine)
                    }
                    fill()
                }
            }
        }
        fill()
    }

    /// Draws the page again from what is known.
    private func fill() {
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        var conflicts: [String] = []
        if storageError == nil {
            do {
                conflicts = try store.catalog().conflicts
                whereYouWere()
            } catch {
                storageError = machineStoreMessage(error)
            }
        }
        let none = work.hosts.isEmpty && conflicts.isEmpty && storageError == nil
        show(art, none)
        for address in conflicts {
            list.addArrangedSubview(Note(
                "Saved keys disagree for \(Listing.plain(address, most: 260)). Add this machine again and compare its key before opening it.",
                edge: Look.signal))
        }
        for (at, host) in work.hosts.enumerated() { section(host, at) }
        if let storageError {
            list.addArrangedSubview(Note(storageError, edge: Look.signal))
        } else {
            if none {
                list.addArrangedSubview(Note("No machines yet. Add one by its address to see and use its terminals."))
            }
            list.addArrangedSubview(Look.rule())
            let new = Press("Add a machine", none ? .sun : .outline)
            new.addTarget(self, action: #selector(addMachine), for: .touchUpInside)
            let again = Press("Ask again", .outline)
            again.addTarget(self, action: #selector(askAll), for: .touchUpInside)
            list.addArrangedSubview(none ? new : Page.pair([new, again]))
        }
        summary(conflicts: !conflicts.isEmpty)
    }

    private func summary(conflicts: Bool) {
        let (shown, whole) = work.count
        let machines = "\(work.hosts.count) machine\(work.hosts.count == 1 ? "" : "s")"
        let silent = work.hosts.filter { $0.stale && $0.asked == nil }.count
        index.set("Kajo / Work", right: storageError == nil ? machines : "storage unavailable")
        let terminals = "\(shown) terminal\(shown == 1 ? "" : "s")"
        let said = storageError != nil ? "Storage unavailable"
            : work.hosts.isEmpty ? "no machines yet"
            : silent > 0 ? "\(silent) of \(machines) out of reach"
            : whole ? "\(terminals) on \(machines)"
            : work.hosts.contains { $0.asked != nil } ? "asking \(machines)" : "\(terminals), not the whole list"
        bar.set("Work", firstOf: silent > 0 && storageError == nil ? [said, "\(silent) out of reach"] : [said],
                attention: storageError != nil || conflicts || silent > 0)
    }

    /// The last terminal, to open again in one tap, unless its machine says it is gone.
    private func whereYouWere() {
        do {
            guard let (last, machine) = try store.last(), !work.isGone(last.handle, on: machine) else { return }
            let line = Line()
            line.set("Where you were", right: Look.time(last.at))
            list.addArrangedSubview(line)
            let open = Press(last.name, .sun)
            open.said = "Open \(last.name) on \(Listing.machine(last.address)), where you were"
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
        let silent = host.stale && host.asked == nil
        let head = Head(Listing.machine(host.machine.address), right: host.age(Look.time), attention: silent)
        head.tag = at
        head.addTarget(self, action: #selector(openMachine(_:)), for: .touchUpInside)
        list.addArrangedSubview(head)
        if !host.note.isEmpty {
            list.addArrangedSubview(Note(host.note, edge: silent ? Look.signal : Look.quiet))
        }
        for terminal in host.seen?.rows ?? [] {
            // Out of reach, a terminal has no state, only the time it was last seen. The
            // lit cursor says that one runs; anything else is said in a word too.
            let line = Row(
                terminal.name, under: terminal.place(for: host.machine.user),
                state: host.stale || terminal.state == "running" ? "" : terminal.word,
                mark: host.stale ? .faint : terminal.state == "running" ? .lit : .hollow)
            line.accessibilityLabel = [
                terminal.name, terminal.place(for: host.machine.user), host.stale ? host.age(Look.time) : terminal.word,
            ].joined(separator: ", ")
            line.addAction(UIAction { [weak self] _ in
                self?.open(Work.Stop(machine: host.machine, handle: terminal.handle, name: terminal.name))
            }, for: .touchUpInside)
            list.addArrangedSubview(line)
        }
    }

    private func open(_ stop: Work.Stop) {
        navigationController?.pushViewController(terminal(stop), animated: true)
    }

    /// A terminal's screen, which finds its way to the others through this page.
    private func terminal(_ stop: Work.Stop) -> WatchController {
        let route = self.route
        let page = WatchController(
            machine: stop.machine, handle: stop.handle, name: stop.name, store: store, route: { try route(stop.machine) })
        page.place = { [weak self] in self?.work.place(of: stop.handle) }
        page.beside = { [weak self] step in
            guard let self, let next = work.stop(step, from: stop.handle) else { return nil }
            return terminal(next)
        }
        return page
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
        open(Work.Stop(machine: machine, handle: last.handle, name: last.name))
    }

    @objc private func openMachine(_ head: UIControl) {
        guard work.hosts.indices.contains(head.tag) else { return }
        navigationController?.pushViewController(TerminalsController(machine: work.hosts[head.tag].machine), animated: true)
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
        let page = HomeController(store: store) { machine in
            guard let route = routes.first(where: { $0["address"] == machine.address }) else {
                throw Failure(why: "no route to \(machine.address)")
            }
            return route
        }
        let navigation = Stack(rootViewController: page)
        navigation.setNavigationBarHidden(true, animated: false)
        Task { @MainActor in
            defer { defaults.removePersistentDomain(forName: suite) }
            do {
                for route in routes {
                    try store.pin(Machine(address: route["address"]!, user: route["user"]!, hostKey: route["host_key"]!))
                }
                window.rootViewController = navigation
                try await page.check(navigation, answers: a[3])
                fputs("work: passed\n", stderr)
                exit(0)
            } catch {
                fputs("work: failed \(error)\n", stderr)
                exit(1)
            }
        }
    }

    private func check(_ navigation: UINavigationController, answers: String) async throws {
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
                ["stale": host.stale, "note": host.note, "handles": (host.seen?.rows ?? []).map(\.handle)] as [String: Any]
            }
            fputs("work: \(word) \(json(["hosts": hosts, "drawn": drawn]))\n", stderr)
        }
        try await wait("both machines") { work.hosts.count == 2 && work.hosts.allSatisfy { !$0.stale } }
        tell("both")
        try await answer("cut")
        askAll()
        try await wait("the one that is out of reach") { work.hosts.allSatisfy { $0.asked == nil } }
        tell("cut")
        try await answer("back")
        askAll()
        try await wait("both again") { work.hosts.allSatisfy { !$0.stale && $0.asked == nil } }
        tell("back")

        // From the first to the last, on both machines, and no further.
        guard let first = list.arrangedSubviews.compactMap({ $0 as? Row }).first else { throw Failure(why: "no row") }
        first.sendActions(for: .touchUpInside)
        var visited: [String] = []
        while true {
            try await wait("a terminal's screen") {
                (navigation.topViewController as? WatchController)?.isLive == true && navigation.transitionCoordinator == nil
            }
            guard let page = navigation.topViewController as? WatchController else { throw Failure(why: "left the terminals") }
            visited.append(page.opened)
            guard navigation.viewControllers.count == 2 else { throw Failure(why: "\(navigation.viewControllers.count) screens deep") }
            if visited.count == 1 {
                page.draftForCheck = "not sent"
                guard !page.turn(to: 1), navigation.topViewController === page else {
                    throw Failure(why: "a swipe left a draft behind")
                }
                page.draftForCheck = ""
                guard !page.turn(to: -1) else { throw Failure(why: "went before the first") }
            }
            guard page.turn(to: 1) else { break }
        }
        fputs("work: visited \(json(["handles": visited]))\n", stderr)
        navigation.popViewController(animated: false)
        guard navigation.topViewController === self else { throw Failure(why: "the way back is not the page") }
    }
}
#endif
