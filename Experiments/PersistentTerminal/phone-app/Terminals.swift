import UIKit

/// A machine's terminals, as the machine lists them.
final class TerminalsController: Page {
    private let machine: Machine
    /// What the page before this one calls the machine.
    private let called: String
    private let store: MachineStore
    private let route: @Sendable (Machine) throws -> [String: Any]
    /// Told when the machine is asked; what it gives back hears the answer, a failure as
    /// well, also when this page was left meanwhile.
    var asks: () -> ([String: Any]) -> Void = { { _ in } }
    /// Told when a terminal that was opened from here turns out to be gone.
    var lost: (Stop) -> Void = { _ in }
    /// Those, for a list that was asked for before and comes after.
    private var gone: Set<String> = []
    private var rows: [Listed] = []
    private let list = UIStackView()
    private let count = Line()
    private let note = Note("", edge: Look.quiet)
    private let storageWarning = Note("", edge: Look.signal)
    private var currentRequest: UUID?
    private let again = Press("Ask again", .outline)
    private let forget = Press("Forget this machine", .outline)
    private let sure = Note("", edge: Look.signal, color: Look.text)
    private let yes = Press("Yes, forget it", .outline)
    private var asked: Date?
    /// Whether the rows are all of the machine's terminals.
    private var whole = false

    override var name: String { "Terminals" }

    init(
        machine: Machine, called: String, store: MachineStore = machineStore(),
        route: @escaping @Sendable (Machine) throws -> [String: Any] = { try $0.route() }
    ) {
        (self.machine, self.called, self.store, self.route) = (machine, called, store, route)
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        index.set("Kajo / Machine", right: "\(Listing.plain(machine.user, most: 24)) / 01")
        let title = Look.heading(machine.address, size: 30)
        add(title)
        add(Look.rule(Look.text))
        add(count)
        add(storageWarning)
        show(storageWarning, false)
        add(note)
        list.axis = .vertical
        list.spacing = 6
        add(list)
        again.addTarget(self, action: #selector(load), for: .touchUpInside)
        forget.addTarget(self, action: #selector(forgetMachine), for: .touchUpInside)
        yes.addTarget(self, action: #selector(forgetForGood), for: .touchUpInside)
        addAction(sure)
        addAction(yes)
        asking(false)
        addAction(Page.pair([forget, again]))
        say("")
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        load()
    }

    @objc private func load() {
        // A question left open is not left armed behind other work.
        asking(false)
        again.isEnabled = false
        bar.set("Asking", machine.address)
        // Returning from a terminal starts a new request even if Ask again
        // is still in flight. Only the newest answer belongs to this page.
        let request = UUID()
        currentRequest = request
        let (machine, route, answered) = (self.machine, self.route, asks())
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let reply: [String: Any]
            do {
                reply = askSSH(["ask": "terminals", "ssh": try route(machine)])
            } catch {
                reply = ["error": (error as? Failure)?.why ?? "\(error)"]
            }
            DispatchQueue.main.async { [weak self] in
                answered(reply)
                guard let self, self.currentRequest == request else { return }
                self.currentRequest = nil
                self.fill(reply)
            }
        }
    }

    private func fill(_ reply: [String: Any]) {
        again.isEnabled = true
        asked = Date()
        let read = Listing.read(reply)
        rows = read.rows
        mark()
        rows.sort(by: Listed.before)
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for (at, row) in rows.enumerated() {
            let line = Row(
                row.doing?.title ?? row.name,
                under: [row.word, row.doing?.facts(for: machine.user, now: Date()) ?? row.place(for: machine.user)]
                    .filter { !$0.isEmpty }.joined(separator: " · "),
                lines: row.doing == nil ? 0 : 3)
            line.tag = at
            line.addTarget(self, action: #selector(open(_:)), for: .touchUpInside)
            list.addArrangedSubview(line)
        }
        // An error, a partial list or a missing entry is said even when rows are shown.
        whole = read.whole
        say(read.note)
    }

    private func mark() {
        for at in rows.indices where gone.contains(rows[at].handle) { rows[at].state = "gone" }
    }

    /// Two taps on two buttons: the first asks, and the answer is a button of its own
    /// above it, so tapping the same place twice asks and then keeps the machine.
    /// Forgetting drops the machine and its pinned key from this phone only.
    @objc private func forgetMachine() {
        asking(sure.isHidden)
    }

    private func asking(_ on: Bool) {
        sure.text = "Forget \(Listing.plain(machine.address, most: 80)) and every saved login for it? Its terminals keep running; "
            + "to come back you add it and compare its key again."
        sure.isHidden = !on
        yes.isHidden = !on
        forget.text = on ? "Keep it" : "Forget this machine"
    }

    @objc private func forgetForGood() {
        guard !sure.isHidden else { return }
        do {
            try store.forget(machine)
            currentRequest = nil
            navigationController?.popViewController(animated: true)
        } catch {
            asking(false)
            storageWarning.text = machineStoreMessage(error)
            show(storageWarning, true)
            // A failed write is not proof the old login is still saved.
            guard (try? store.catalog().machines.contains(machine)) == true else {
                currentRequest = nil
                fill(["error": "Go back to check the saved machines."])
                again.isEnabled = false
                forget.isEnabled = false
                return
            }
        }
    }

    /// The machine's note, above the rows and as tall as its text.
    private func say(_ text: String) {
        note.text = text
        show(note, !text.isEmpty)
        // A count is a whole list's. Where the machine was not reached, or its list is
        // partial or has entries that cannot be shown, only what is shown is said.
        count.set("Terminals", number: "01", right: asked == nil ? "" : whole ? "\(rows.count)" : "\(rows.count) shown")
        if let asked {
            bar.set(
                "List",
                (whole ? "\(rows.count) terminal\(rows.count == 1 ? "" : "s")" : "\(rows.count) shown, not the whole list")
                    + " · asked \(Look.time(asked))",
                attention: !whole)
        }
    }

    @objc private func open(_ row: UIControl) {
        guard rows.indices.contains(row.tag) else { return }
        let page = WatchController(stop(rows[row.tag]), store: store, route: route, round: { [weak self] in
            guard let self else { return Round() }
            return Round(rows.map { (self.stop($0), $0.state) })
        }, lost: { [weak self, lost] stop in
            self?.gone.insert(stop.handle)
            self?.mark()
            lost(stop)
        })
        navigationController?.pushViewController(page, animated: true)
    }

#if targetEnvironment(simulator)
    /// For the check of the page of all work (Home.swift).
    func openFirst() -> Bool {
        guard currentRequest == nil, let first = list.arrangedSubviews.first as? Row else { return false }
        first.sendActions(for: .touchUpInside)
        return true
    }
#endif

#if targetEnvironment(simulator)
    func askForCheck() { load() }

    /// Opens the first terminal that is not gone, also while the machine has a question.
    func openOneLeft() -> Stop? {
        guard let at = rows.firstIndex(where: { !$0.isGone }), let line = list.arrangedSubviews[at] as? Row else { return nil }
        line.sendActions(for: .touchUpInside)
        return stop(rows[at])
    }

    func offers(_ stop: Stop) -> Bool { rows.contains { $0.handle == stop.handle && !$0.isGone } }
#endif

    private func stop(_ row: Listed) -> Stop {
        Stop(machine: machine, on: called, handle: row.handle, name: row.name)
    }
}
