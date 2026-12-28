// Kajo's phone app: the machines this phone knows (docs/remote-access.md, slice 1).
//
// A machine is added by its address. The phone has one key of its own, made here and
// kept in the Keychain; a machine lets it in once its public line is in that machine's
// authorized_keys. Before a machine is saved, the app asks it for its key and the
// person confirms the fingerprint; from then on only that key is accepted. A saved
// machine lists its terminals; one of them is watched, and written to from a draft.
// The screens are made of the parts in Look.swift.
//
// The binding owns address and key decisions; MachineStore owns saved identity and pin
// rules. This file draws and asks. Text from a host is shown as text and nothing else.
import KajoClient
import Security
import UIKit

/// One question to the binding about SSH. Network questions may block for seconds, so
/// keep those on background threads. `ask: address` is a pure local parse and is the
/// synchronous exception used by `MachineStore`.
func askSSH(_ question: [String: Any]) -> [String: Any] {
    json(question).withCString { answer(kajo_client_ssh($0)) }
}

/// This phone's key: 32 random bytes in the Keychain, for this device only and only
/// while it is unlocked. It is never exported; the binding derives the SSH key from it
/// for each connection.
enum DeviceKey {
    private static let query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "app.kajo.phone.device-key",
        kSecAttrAccount as String: "ed25519-seed",
    ]

    /// The seed as 64 hexadecimal digits, made on first use.
    static func seed() throws -> String {
        var found: CFTypeRef?
        let read = query.merging([kSecReturnData as String: true]) { _, new in new }
        let status = SecItemCopyMatching(read as CFDictionary, &found)
        if status == errSecSuccess, let data = found as? Data, data.count == 32 {
            return data.map { String(format: "%02x", $0) }.joined()
        }
        guard status == errSecItemNotFound else {
            throw Failure(why: "The phone's key could not be read (Keychain status \(status)).")
        }
        var bytes = [UInt8](repeating: 0, count: 32)
        guard SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) == errSecSuccess else {
            throw Failure(why: "The phone could not make random bytes for its key.")
        }
        let add = query.merging([
            kSecValueData as String: Data(bytes),
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]) { _, new in new }
        let added = SecItemAdd(add as CFDictionary, nil)
        guard added == errSecSuccess else {
            throw Failure(why: "The phone's key could not be kept (Keychain status \(added)).")
        }
        return bytes.map { String(format: "%02x", $0) }.joined()
    }

    /// The line a machine puts in authorized_keys: this phone's key, allowed to run
    /// Kajo's relay and nothing else.
    static func authorizedLine() throws -> String {
        let reply = askSSH(["ask": "public-key", "key_seed": try seed()])
        guard let key = reply["public_key"] as? String else {
            throw Failure(why: "\(reply["error"] ?? "The phone's public key could not be worked out.")")
        }
        return "restrict,command=\"\(Machine.relay)\" \(key) kajo-phone"
    }
}

extension Machine {
    /// What the machine's login shell runs for this phone: Kajo's relay.
    static let relay = "kajo-host rpc"

    /// The route the binding takes, with this phone's key.
    func route() throws -> [String: Any] {
        [
            "address": address, "user": user, "key_seed": try DeviceKey.seed(),
            "host_key": hostKey, "command": Machine.relay,
        ]
    }
}

/// The binding owns address canonicalization. This closure is local and synchronous for
/// `ask: address`; network questions still go through the background controllers.
private func machineStore(defaults: UserDefaults = .standard) -> MachineStore {
    MachineStore(defaults: defaults) { typed in
        let reply = askSSH(["ask": "address", "typed": typed])
        guard let address = reply["address"] as? String else {
            throw MachineStoreError.invalidAddress(
                Listing.plain("\(reply["error"] ?? "The address was rejected.")", most: 300))
        }
        return address
    }
}

private func machineStoreMessage(_ error: Error) -> String {
    Listing.plain("Machine storage: \(error)", most: 300)
}


/// The first screen: where you were, and the machines this phone knows.
final class HomeController: Page {
    private let list = UIStackView()
    private let add = Press("Add a machine", .outline)
    private var machines: [Machine] = []
    private var storageError: String?

    override func viewDidLoad() {
        super.viewDidLoad()
        // "Pick up / the thread.", the second line set in, as the site sets its opening.
        let (first, second) = (Look.heading("Pick up", size: 50), Look.heading("the thread.", size: 50))
        let opening = UIView()
        opening.isAccessibilityElement = true
        opening.accessibilityLabel = "Pick up the thread."
        opening.accessibilityTraits = .header
        for line in [first, second] {
            line.isAccessibilityElement = false
            line.adjustsFontSizeToFitWidth = true
            line.minimumScaleFactor = 0.6
            line.numberOfLines = 1
            line.translatesAutoresizingMaskIntoConstraints = false
            opening.addSubview(line)
        }
        let setIn = UILayoutGuide()
        opening.addLayoutGuide(setIn)
        NSLayoutConstraint.activate([
            setIn.leadingAnchor.constraint(equalTo: opening.leadingAnchor),
            setIn.widthAnchor.constraint(equalTo: opening.widthAnchor, multiplier: 0.165),
            first.topAnchor.constraint(equalTo: opening.topAnchor, constant: 6),
            first.leadingAnchor.constraint(equalTo: opening.leadingAnchor),
            first.trailingAnchor.constraint(lessThanOrEqualTo: opening.trailingAnchor),
            second.topAnchor.constraint(equalTo: first.bottomAnchor, constant: -8),
            second.leadingAnchor.constraint(equalTo: setIn.trailingAnchor),
            second.trailingAnchor.constraint(lessThanOrEqualTo: opening.trailingAnchor),
            second.bottomAnchor.constraint(equalTo: opening.bottomAnchor, constant: -2),
        ])
        add(opening)
        add(Look.rule(Look.text))
        list.axis = .vertical
        list.spacing = 11
        add(list)
        add.addTarget(self, action: #selector(addMachine), for: .touchUpInside)
        addAction(add)
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        fill()
    }

    /// Draws the sections again from what is stored. An unreadable store is an error,
    /// not an empty machine list, and no stale row remains actionable.
    private func fill() {
        var lastTerminal: (last: LastTerminal, machine: Machine)?
        var shortcutFailed = false
        var conflicts: [String] = []
        do {
            let store = machineStore()
            let catalog = try store.catalog()
            machines = catalog.machines
            conflicts = catalog.conflicts
            do {
                lastTerminal = try store.last(in: catalog)
            } catch {
                shortcutFailed = true
            }
            storageError = nil
        } catch {
            machines = []
            lastTerminal = nil
            storageError = machineStoreMessage(error)
        }
        add.isEnabled = storageError == nil
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        var number = 0
        func section(_ name: String, right: String) {
            number += 1
            if number > 1 { list.addArrangedSubview(Look.rule()) }
            let line = Line()
            line.set(name, number: String(format: "%02d", number), right: right)
            list.addArrangedSubview(line)
        }
        if let (last, _) = lastTerminal {
            section("Where you were", right: Look.time(last.at))
            let row = Row(last.name, under: last.address, state: "")
            row.addTarget(self, action: #selector(openLast), for: .touchUpInside)
            list.addArrangedSubview(row)
            let open = Press("Open terminal", .sun)
            open.addTarget(self, action: #selector(openLast), for: .touchUpInside)
            list.addArrangedSubview(open)
        }
        if shortcutFailed {
            list.addArrangedSubview(Note("The last terminal shortcut is unreadable. Your machines are still available."))
            let clear = Press("Clear broken shortcut", .outline)
            clear.addTarget(self, action: #selector(clearShortcut), for: .touchUpInside)
            list.addArrangedSubview(clear)
        }
        let count = storageError != nil ? "unavailable" : conflicts.isEmpty ? "\(machines.count)" : "\(machines.count) shown"
        section("Machines", right: count)
        for address in conflicts {
            list.addArrangedSubview(Note("Saved keys disagree for \(Listing.plain(address, most: 260)). Add this machine again and compare its key before opening it."))
        }
        for (at, machine) in machines.enumerated() {
            let row = Row(machine.address, under: machine.user, machine: true)
            row.tag = at
            row.addTarget(self, action: #selector(openMachine(_:)), for: .touchUpInside)
            list.addArrangedSubview(row)
        }
        if let storageError {
            list.addArrangedSubview(Note(storageError))
        } else if machines.isEmpty && conflicts.isEmpty {
            list.addArrangedSubview(Note("No machines yet. Add one by its address to watch its terminals."))
        }
        let summary = conflicts.isEmpty ? "\(machines.count) machine\(machines.count == 1 ? "" : "s")" : count
        index.set("Kajo / Phone", right: storageError == nil ? "\(summary) / 00" : "storage unavailable")
        bar.set(
            "Kajo",
            storageError ?? (machines.isEmpty && conflicts.isEmpty ? "no machines yet" : summary),
            attention: storageError != nil || shortcutFailed || !conflicts.isEmpty)
    }

    @objc private func clearShortcut() {
        do {
            try machineStore().clearLast()
            fill()
        } catch {
            bar.set("Kajo", "Could not clear the shortcut.", attention: true)
        }
    }

    @objc private func addMachine() {
        guard storageError == nil else { return fill() }
        navigationController?.pushViewController(AddMachineController(), animated: true)
    }

    @objc private func openLast() {
        guard storageError == nil else { return fill() }
        do {
            guard let (last, machine) = try machineStore().last() else { return fill() }
            navigationController?.pushViewController(
                WatchController(machine: machine, handle: last.handle, name: last.name), animated: true)
        } catch {
            storageError = machineStoreMessage(error)
            fill()
        }
    }

    @objc private func openMachine(_ row: UIControl) {
        guard storageError == nil, machines.indices.contains(row.tag) else { return }
        navigationController?.pushViewController(TerminalsController(machine: machines[row.tag]), animated: true)
    }
}

/// Adds a machine: its address and user, this phone's line for its authorized_keys, and
/// the machine's own key, compared by the person before it is pinned. Nothing is saved
/// before "Pin this key"; changing the address or the user drops the key that was offered.
final class AddMachineController: Page, UITextFieldDelegate {
    private let address = AddMachineController.field("[2001:db8::7]:22", .URL)
    private let user = AddMachineController.field("", .asciiCapable)
    private let line = Note("", font: Look.mono(12), color: Look.text, anywhere: true)
    private let fingerprint = Note("", font: Look.mono(15), color: Look.text, anywhere: true)
    private let compare = Note("", edge: Look.quiet)
    private let changed = Note("", edge: Look.signal, color: Look.text)
    private let status = Note("")
    private let ask = Press("Ask the machine for its key", .sun)
    private let pin = Press("Pin this key", .sun)
    private let replace = Press("Replace the pin", .outline)
    private var authorized = ""
    /// The machine as asked, with the key it offered; nil until it has answered, and
    /// again as soon as the address or the user is changed.
    private var offered: Machine?
    /// When the offered key came onto the screen.
    private var shown: Date?

    override var name: String { "Add a machine" }

    private static func field(_ placeholder: String, _ keyboard: UIKeyboardType) -> UITextField {
        let field = UITextField()
        field.attributedPlaceholder = NSAttributedString(
            string: placeholder, attributes: [.foregroundColor: Look.quiet.withAlphaComponent(0.6)])
        field.keyboardType = keyboard
        field.autocapitalizationType = .none
        field.autocorrectionType = .no
        field.spellCheckingType = .no
        field.font = Look.mono(16)
        field.textColor = Look.text
        field.tintColor = Look.signal
        field.borderStyle = .none
        field.heightAnchor.constraint(greaterThanOrEqualToConstant: 44).isActive = true
        return field
    }

    /// A field under its label, with a rule under it.
    private func labelled(_ label: String, _ field: UITextField) -> UIView {
        let title = UILabel()
        title.attributedText = Look.caps(label, color: Look.quiet)
        title.isAccessibilityElement = false
        field.accessibilityLabel = label
        let stack = UIStackView(arrangedSubviews: [title, field, Look.rule(Look.quiet)])
        stack.axis = .vertical
        return stack
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        index.set("Kajo / Add a machine", right: "new / 01")
        add(Look.heading("Add a machine", size: 40))
        add(Look.rule(Look.text))
        for field in [address, user] {
            field.delegate = self
            field.addTarget(self, action: #selector(edited), for: .editingChanged)
        }
        add(labelled("Address", address))
        add(labelled("User on that machine", user))
        let first = Line()
        first.set("This phone’s key", number: "01")
        add(first)
        add(Look.rule(), bleed: true)
        add(line)
        add(Look.rule(), bleed: true)
        add(Note("Add this line to ~/.ssh/authorized_keys on the machine. The key was made on this phone and never leaves it."))
        let copy = Press("Copy the line", .outline)
        copy.addTarget(self, action: #selector(copyLine), for: .touchUpInside)
        add(copy)
        add(Look.rule())
        let second = Line()
        second.set("Is this your machine?", number: "02")
        add(second)
        add(compare)
        ask.addTarget(self, action: #selector(askForKey), for: .touchUpInside)
        pin.addTarget(self, action: #selector(pinKey), for: .touchUpInside)
        replace.addTarget(self, action: #selector(pinKey), for: .touchUpInside)
        addAction(status)
        // The key and a changed key's warning stay beside the button that pins it,
        // whatever is scrolled or covered by the keyboard.
        addAction(changed)
        addAction(fingerprint)
        addAction(ask)
        addAction(pin)
        addAction(replace)
        refresh()
        DispatchQueue.global(qos: .userInitiated).async {
            let made = Result { try DeviceKey.authorizedLine() }
            DispatchQueue.main.async {
                switch made {
                case let .success(text):
                    self.authorized = text
                    self.line.text = text
                case let .failure(error):
                    self.line.text = (error as? Failure)?.why ?? "\(error)"
                }
            }
        }
    }

    /// Whether a machine already pinned at the offered address had another key.
    private var keyChanged = false
    private var storageError: String?

    private func refresh() {
        // Once an error is shown, keep it until the person edits or asks again. A
        // timer must not make a failed save look successful by clearing the warning.
        if let offered, storageError == nil {
            do {
                // Whatever the user name: the key is the machine's.
                keyChanged = try machineStore().keyChanged(for: offered)
            } catch {
                keyChanged = false
                storageError = machineStoreMessage(error)
                self.offered = nil
                shown = nil
            }
        } else if offered == nil {
            keyChanged = false
        }
        let isChanged = keyChanged
        let blocked = storageError != nil
        show(fingerprint, offered != nil)
        show(changed, isChanged && !blocked)
        show(ask, offered == nil)
        show(pin, offered != nil && !isChanged && !blocked)
        show(replace, offered != nil && isChanged && !blocked)
        if let storageError { status.text = storageError }
        show(status, !status.text.isEmpty)
        let ready = Listing.canPin(shown: shown, now: Date()) && !blocked
        pin.isEnabled = ready
        replace.isEnabled = ready
        if let offered {
            // A machine already pinned with another key: said first, never replaced quietly.
            changed.text =
                "This machine's key has changed. You pinned a different key for \(offered.address) before. "
                + "A changed key can mean someone is between you and the machine. Replace the pin only "
                + "if you changed the machine's key yourself. Every saved login for this address will use the replacement key."
            compare.text =
                "\(offered.address) offers this key. On the machine, "
                + "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub prints its own. Pin it only if they are the same."
            bar.set("New", "step 2 of 2 · compare, then pin", attention: isChanged || blocked)
        } else {
            compare.text = "Ask the machine for its key, then compare it with what the machine prints itself."
            bar.set("New", "step 1 of 2 · nothing is saved yet", attention: blocked)
        }
    }

    /// The address or the user was changed: the key that was offered was another machine's.
    @objc private func edited() {
        let wasBlocked = storageError != nil
        storageError = nil
        guard offered != nil || wasBlocked else { return }
        offered = nil
        shown = nil
        status.text = "Changed: ask the machine for its key again."
        refresh()
    }

    func textFieldShouldReturn(_ field: UITextField) -> Bool {
        if field === address { user.becomeFirstResponder() } else { field.resignFirstResponder() }
        return true
    }

    @objc private func copyLine() {
        guard !authorized.isEmpty else { return }
        UIPasteboard.general.string = authorized
        status.text = "Copied. It lets this phone reach Kajo on the machine and nothing else."
        refresh()
    }

    @objc private func askForKey() {
        view.endEditing(true)
        storageError = nil
        let typed = address.text ?? ""
        let user = (self.user.text ?? "").trimmingCharacters(in: .whitespaces)
        guard !user.isEmpty else {
            status.text = "Say which user to log in as."
            return refresh()
        }
        ask.isEnabled = false
        status.text = "Asking the machine for its key…"
        refresh()
        DispatchQueue.global(qos: .userInitiated).async {
            var reply = askSSH(["ask": "address", "typed": typed])
            let address = reply["address"] as? String
            if let address {
                reply = askSSH(["ask": "host-key", "address": address])
            }
            DispatchQueue.main.async {
                self.ask.isEnabled = true
                // The answer is for what was asked: fields changed meanwhile are asked again.
                guard typed == self.address.text ?? "",
                    user == (self.user.text ?? "").trimmingCharacters(in: .whitespaces)
                else {
                    self.status.text = "Changed: ask the machine for its key again."
                    return self.refresh()
                }
                guard let address, let key = reply["host_key"] as? String,
                    let fingerprint = reply["fingerprint"] as? String
                else {
                    self.status.text = Listing.plain("\(reply["error"] ?? "The machine did not answer.")", most: 300)
                    return self.refresh()
                }
                self.status.text = ""
                self.fingerprint.text = Listing.plain(fingerprint, most: 120)
                let machine = Machine(address: address, user: user, hostKey: key)
                self.storageError = nil
                self.offered = machine
                self.shown = Date()
                self.refresh()
                // The buttons wake once there has been time to read: the wait is seen.
                DispatchQueue.main.asyncAfter(deadline: .now() + Listing.compareTime + 0.05) {
                    if self.offered == machine { self.refresh() }
                }
            }
        }
    }

    /// The person has compared the fingerprint: the machine is saved with that key.
    @objc private func pinKey() {
        guard let machine = offered, storageError == nil,
            Listing.canPin(shown: shown, now: Date())
        else { return }
        do {
            try machineStore().pin(machine)
            navigationController?.popViewController(animated: true)
        } catch {
            storageError = machineStoreMessage(error)
            offered = nil
            shown = nil
            refresh()
        }
    }
}

/// A machine's terminals, as the machine lists them.
final class TerminalsController: Page {
    private let machine: Machine
    private var rows: [Listing.Row] = []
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

    init(machine: Machine) {
        self.machine = machine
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
        let machine = self.machine
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let reply: [String: Any]
            do {
                reply = askSSH(["ask": "terminals", "ssh": try machine.route()])
            } catch {
                reply = ["error": (error as? Failure)?.why ?? "\(error)"]
            }
            DispatchQueue.main.async { [weak self] in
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
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for (at, row) in rows.enumerated() {
            let line = Row(row.name, under: row.state)
            line.tag = at
            line.addTarget(self, action: #selector(open(_:)), for: .touchUpInside)
            list.addArrangedSubview(line)
        }
        // An error, a partial list or a missing entry is said even when rows are shown.
        whole = read.whole
        say(read.note)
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
        let store = machineStore()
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
        let chosen = rows[row.tag]
        navigationController?.pushViewController(
            WatchController(machine: machine, handle: chosen.handle, name: chosen.name), animated: true)
    }
}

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
private final class Shared: @unchecked Sendable {
    private let lock = NSLock()
    private var lane: ActionLane?
    /// Whether and when the session thread attaches again.
    let turn = Turn()

    var isGone: Bool { turn.isGone }

    func leave() {
        turn.leave()
        open(nil)
    }

    func open(_ next: ActionLane?) {
        lock.lock()
        let old = lane
        lane = isGone ? nil : next
        lock.unlock()
        old?.retire()
        if isGone { next?.retire() }
    }

    /// Only admission happens on the UI thread.
    func act(_ intent: SessionAction) throws {
        guard let lane = lock.withLock({ self.lane }) else { throw Failure(why: "Not connected.") }
        try lane.offer(intent)
    }
}

/// One terminal: the host's screen as it is, read only until the person writes
/// (docs/mobile-companion.md). The host's columns are never resized for the phone: the
/// whole screen is shown small, a pinch or a double tap brings it to reading size, to be
/// panned, and its last written lines are repeated under it as text.
///
/// "Write a follow-up" turns the lower half into the draft. Writing is a local draft in
/// a native editor, so the keyboard's dictation works as anywhere, and Speak puts what
/// is heard there too; Return in the editor, leaving or locking never sends. "Send text"
/// writes the draft to the terminal's input and "Return" is a tap of its own: never both
/// in one, so a draft with line breaks is not sent until they are taken out. Each is one
/// submission with one receipt (docs/input-receipts.md), one at a time, and none is ever
/// sent again. A lost connection is made again by itself, to observe only.
final class WatchController: Page, UITextViewDelegate, UIScrollViewDelegate {
    private let machine: Machine
    private let store: MachineStore
    private var visit = ShortcutVisit()
    private let handle: String
    private let called: String
    private let heading = Look.heading("", size: 30)
    private let strip = Line()
    private let well = UIScrollView()
    private let terminal = TerminalView(
        frame: CGRect(x: 0, y: 0, width: 10, height: 10), font: Look.terminal as CTFont, scale: UIScreen.main.scale)
    private var wellHeight: NSLayoutConstraint?
    /// The host's screen in points, as last painted.
    private var painted = CGSize.zero
    private var wellWidth: CGFloat = 0
    private let caption = Line()
    private let tailTitle = Line()
    private let tail = Note("", edge: Look.quiet, font: Look.mono(14), color: Look.text, anywhere: true)
    private let stale = Note("", edge: Look.signal, color: Look.text)
    private let looking = Note("Looking does not take the keyboard.")
    private let rules = Note("Speak or type. Stopping speech never sends. Text and Return are two taps, never one.")
    private let draftTitle = Line()
    private let to = Note("", color: Look.text)
    private let draftBox = UIView()
    private let draft = UITextView()
    private var keyRow = UIStackView()
    private var hands = UIStackView()
    private let outcome = Note("", edge: Look.quiet)
    private let write = Press("Write a follow-up", .sun)
    private let send = Press("Send text", .go)
    private let retry = Press("Try now", .outline)
    private let enter = Press("Return ⏎", .outline)
    private let mic = Press("Speak", .outline)
    private let shared = Shared()
    // Screens arrive on the session thread. Local release and role changes
    // run on main. Serialize the two paints, never a network operation.
    private let drawing = NSLock()
    private var announceControl: (String) -> Void = {
        UIAccessibility.post(notification: .announcement, argument: $0)
    }
#if targetEnvironment(simulator)
    private var probeRoute: [String: String]?
#endif
    /// Every decision about sending; this screen only shows what it says.
    private var composing = Composing()
    private var keyButtons: [Press] = []
    private let dictation = Dictation()
    /// The draft as it was when listening began: what is heard is added after it.
    private var spokenAfter = ""
    /// Whether the lower half is the draft.
    private var writing = false
    /// The host's columns and rows, once a screen has come.
    private var grid: (columns: Int, rows: Int)?
    /// The row the host's cursor is on, counted from the top.
    private var cursorRow = 0
    /// When the live screen was last seen.
    private var lastLive: Date?

    override var name: String { "Terminal" }

    /// Over a draft the swipe from the edge does nothing: it would leave the terminal
    /// and lose the draft, where the way back on the screen only closes the draft.
    override var swipesBack: Bool { !writing }

    init(machine: Machine, handle: String, name: String, store: MachineStore = machineStore()) {
        self.machine = machine
        self.store = store
        self.handle = handle
        called = name
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        Look.title(heading, called, size: 30)
        add(heading)
        add(strip)
        well.backgroundColor = Look.ground
        well.indicatorStyle = .white
        well.delegate = self
        well.bouncesZoom = false
        well.addSubview(terminal)
        well.accessibilityLabel = "The terminal's screen"
        let twice = UITapGestureRecognizer(target: self, action: #selector(closer(_:)))
        twice.numberOfTapsRequired = 2
        well.addGestureRecognizer(twice)
        wellHeight = well.heightAnchor.constraint(equalToConstant: 120)
        wellHeight?.isActive = true
        add(Look.rule(), bleed: true)
        add(well, bleed: true)
        add(Look.rule(), bleed: true)
        add(caption)
        tailTitle.set("Last lines, as text", number: "01")
        add(tailTitle)
        add(tail)
        add(stale)
        add(looking)

        draftBox.layer.borderWidth = 1
        draftBox.layer.borderColor = Look.quiet.cgColor
        draftBox.layer.cornerRadius = 2
        let prompt = Look.label("›", font: Look.mono(15), color: Look.quiet)
        prompt.isAccessibilityElement = false
        draft.font = Look.mono(15)
        draft.textColor = Look.text
        draft.tintColor = Look.signal
        draft.backgroundColor = .clear
        draft.textContainerInset = UIEdgeInsets(top: 10, left: 0, bottom: 10, right: 8)
        draft.isScrollEnabled = false
        draft.autocapitalizationType = .none
        draft.autocorrectionType = .no
        draft.smartQuotesType = .no
        draft.smartDashesType = .no
        draft.delegate = self
        draft.accessibilityLabel = "Draft for \(called) on \(machine.address)"
        for part in [prompt, draft] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            draftBox.addSubview(part)
        }
        NSLayoutConstraint.activate([
            prompt.leadingAnchor.constraint(equalTo: draftBox.leadingAnchor, constant: 12),
            prompt.topAnchor.constraint(equalTo: draftBox.topAnchor, constant: 10),
            draft.leadingAnchor.constraint(equalTo: prompt.trailingAnchor, constant: 6),
            draft.trailingAnchor.constraint(equalTo: draftBox.trailingAnchor),
            draft.topAnchor.constraint(equalTo: draftBox.topAnchor),
            draft.bottomAnchor.constraint(equalTo: draftBox.bottomAnchor),
            draft.heightAnchor.constraint(greaterThanOrEqualToConstant: 64),
            draft.heightAnchor.constraint(lessThanOrEqualToConstant: 120),
        ])
        prompt.setContentHuggingPriority(.required, for: .horizontal)
        prompt.setContentCompressionResistancePriority(.required, for: .horizontal)
        to.text = "To \(called) on \(Listing.plain(machine.address, most: 80)). Kept on this screen only: closing the app loses it."
        add(draftTitle)
        add(to)
        add(draftBox)
        keyButtons = Composing.keys.enumerated().map { at, key in
            let button = Press(key.shows, .key)
            button.said = "\(key.said) key"
            button.tag = at
            button.addTarget(self, action: #selector(pressKey(_:)), for: .touchUpInside)
            return button
        }
        // Seven equal keys plus margins and gaps do not fit narrow screens.
        keyRow.axis = .vertical
        keyRow.spacing = 6
        keyRow.addArrangedSubview(Page.pair(Array(keyButtons.prefix(3)), spacing: 6))
        keyRow.addArrangedSubview(Page.pair(Array(keyButtons.dropFirst(3)), spacing: 6))
        for key in keyButtons {
            key.widthAnchor.constraint(greaterThanOrEqualToConstant: 44).isActive = true
        }
        enter.said = "Press Return in the terminal"
        enter.addTarget(self, action: #selector(pressReturn), for: .touchUpInside)
        mic.addTarget(self, action: #selector(toggleMic), for: .touchUpInside)
        // Speak, Return and Send text stay above the keyboard, with the keys over them.
        hands = UIStackView(arrangedSubviews: [mic, enter, send])
        hands.axis = .horizontal
        hands.spacing = 10
        mic.widthAnchor.constraint(equalTo: enter.widthAnchor).isActive = true
        send.widthAnchor.constraint(equalTo: enter.widthAnchor, multiplier: 1.3).isActive = true
        add(rules)

        write.addTarget(self, action: #selector(startWriting), for: .touchUpInside)
        send.addTarget(self, action: #selector(sendText), for: .touchUpInside)
        retry.addTarget(self, action: #selector(cameBack), for: .touchUpInside)
        addAction(outcome)
        addAction(retry)
        addAction(write)
        addAction(keyRow)
        addAction(hands)

        terminal.resized = { [weak self] size in self?.fit(size) }
        NotificationCenter.default.addObserver(
            self, selector: #selector(giveControlBack), name: UIApplication.didEnterBackgroundNotification,
            object: nil)
        NotificationCenter.default.addObserver(
            self, selector: #selector(cameBack), name: UIApplication.willEnterForegroundNotification,
            object: nil)
        NotificationCenter.default.addObserver(
            self, selector: #selector(bringDraftUp), name: UIResponder.keyboardDidShowNotification, object: nil)
        refresh()
        watch(terminal.model)
    }

    /// However the screen goes, its session thread ends with it.
    deinit {
        shared.leave()
    }

    // The host's screen, small or at reading size.

    /// The host painted a screen of another size: the well shows all of it again.
    private func fit(_ size: CGSize) {
        well.zoomScale = 1
        terminal.frame = CGRect(origin: .zero, size: size)
        well.contentSize = size
        painted = size
        wellWidth = 0
        view.setNeedsLayout()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        guard painted.width > 0, well.bounds.width > 0, well.bounds.width != wellWidth else { return }
        wellWidth = well.bounds.width
        let whole = min(1, wellWidth / painted.width)
        well.minimumZoomScale = whole
        well.maximumZoomScale = 1
        well.zoomScale = whole
        settle()
        refresh()
    }

    /// The well is as tall as the screen in it, up to a share of the phone's height.
    private func settle() {
        guard painted.width > 0 else { return }
        let tallest: CGFloat = writing ? 88 : max(160, view.bounds.height * 0.42)
        wellHeight?.constant = min(painted.height * well.zoomScale, tallest)
        view.layoutIfNeeded()
        // Where the well is shorter than the screen, the cursor's row is the one kept in
        // view, with the rows above it: that is where the work is.
        let rows = CGFloat(max(grid?.rows ?? 1, 1))
        let below = (TerminalView.margin + (painted.height - 2 * TerminalView.margin) * CGFloat(cursorRow + 2) / rows) * well.zoomScale
        let most = max(0, well.contentSize.height - well.bounds.height)
        // At reading size the person chose where to look: only kept inside the screen.
        let whole = well.zoomScale <= well.minimumZoomScale + 0.01
        well.contentOffset = CGPoint(
            x: min(well.contentOffset.x, max(0, well.contentSize.width - well.bounds.width)),
            y: whole ? min(max(0, below - well.bounds.height), most) : min(well.contentOffset.y, most))
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? {
        scrollView === well ? terminal : nil
    }

    func scrollViewDidEndZooming(_ scrollView: UIScrollView, with view: UIView?, atScale scale: CGFloat) {
        guard scrollView === well else { return }
        settle()
        refresh()
    }

    /// A double tap: reading size, or the whole screen again.
    @objc private func closer(_ tap: UITapGestureRecognizer) {
        let whole = well.minimumZoomScale
        guard whole < 1 else { return }
        if well.zoomScale > whole + 0.01 {
            well.setZoomScale(whole, animated: false)
        } else {
            let at = tap.location(in: terminal)
            let size = CGSize(width: well.bounds.width, height: well.bounds.height)
            well.zoom(to: CGRect(x: at.x - size.width / 2, y: at.y - size.height / 2, width: size.width, height: size.height), animated: false)
        }
        settle()
        refresh()
    }

    /// A screen from the session thread, on the main thread: its size and last lines.
    private func saw(columns: Int, rows: Int, cursorRow: Int, lines: [String], live: Bool) {
        grid = (columns, rows)
        if cursorRow != self.cursorRow {
            self.cursorRow = cursorRow
            if well.zoomScale <= well.minimumZoomScale + 0.01 { settle() }
        }
        // A last-seen frame need not be the last frame we painted live.
        lastLive = live ? Date() : nil
        tail.text = Listing.tail(lines, most: 3).joined(separator: "\n")
    }

    // Leaving and coming back.

    /// The way back from the draft is the terminal; from the terminal, the screen before.
    override func wayBack() {
        guard writing else { return super.wayBack() }
        // As leaving the screen does: what waits for control is dropped, control goes
        // back and listening stops, so nothing lands in or leaves a draft out of sight.
        giveControlBack()
        writing = false
        view.endEditing(true)
        wellWidth = 0
        view.setNeedsLayout()
        refresh()
    }

    @objc private func startWriting() {
        writing = true
        wellWidth = 0
        view.setNeedsLayout()
        refresh()
        draft.becomeFirstResponder()
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        refresh()
    }

    /// Going back starts here, before the screen slides away: what waits for control is
    /// dropped now, so a grant that lands during the slide sends nothing. A swipe that
    /// is let go again has still dropped it, and says so.
    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        if isMovingFromParent { giveControlBack() }
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        dictation.stop()
        if isMovingFromParent { shared.leave() }
    }

    /// Back in front, or "Try now": a wait before the next try to connect ends now.
    @objc private func cameBack() {
        shared.turn.hurry()
    }

    /// Closing the app or locking the phone: control goes back and listening stops. A
    /// system question over the app, or Control Center, is not leaving.
    @objc private func giveControlBack() {
        if dictation.isListening {
            dictation.stop()
            composing.say("Stopped listening. Read the draft before you send it.")
        }
        composing.left(act: shared.act)
        refresh()
    }

    private func refresh() {
        let role: Role = composing.controller ? .controller : .observer
        let model = terminal.model
        if model.role != role {
            let failed = drawing.withLock {
                model.role = role
                return model.paintFailed
            }
            if failed {
                shared.open(nil)
                composing.lostDisplay()
            }
            announceControl(composing.connected || composing.ended ? composing.status : "Control lost. Read only.")
        }
        let live = composing.connected
        // Seen once and not live now: what is shown is an old screen.
        let old = !live && !composing.ended && grid != nil
        let size = grid.map { "\($0.columns) × \($0.rows)" } ?? ""
        index.set("Kajo / \(writing ? "Write" : "Terminal")", right: "\(Listing.plain(machine.address, most: 28)) / 02")
        back(to: writing ? "Terminal" : backName)
        strip.set(composing.status, right: size, attention: old)
        terminal.alpha = old ? 0.5 : 1
        let whole = well.zoomScale <= well.minimumZoomScale + 0.01
        caption.set(
            grid.map { "\($0.columns) columns, not resized" } ?? "Waiting for the screen",
            right: well.minimumZoomScale < 1 ? (whole ? "pinch to zoom" : "double tap for all") : "")
        if let lastLive, old {
            stale.text = "This is the screen as it was at \(Look.time(lastLive)); the program may have moved on."
        } else {
            stale.text = "This screen is not live; the program may have moved on."
        }
        show(heading, !writing)
        show(caption, !writing)
        show(tailTitle, !writing && !tail.text.isEmpty)
        show(tail, !writing && !tail.text.isEmpty)
        show(stale, old)
        show(looking, !writing && live && !composing.controller)
        for part in [draftTitle, to, draftBox, keyRow, hands, rules] as [UIView] { show(part, writing) }
        show(write, !writing)
        show(retry, composing.again != nil)
        let warning = visit.error.map { "Could not save the last-terminal shortcut. \(machineStoreMessage($0))" }
        let message = composing.outcome
        outcome.text = warning.map { message.isEmpty ? $0 : "\(message)\n\($0)" } ?? message
        show(outcome, !message.isEmpty || warning != nil)
        draftTitle.set("Draft", number: "01", right: (draft.text ?? "").isEmpty ? "" : "unsent")

        send.isEnabled = composing.free && !(draft.text ?? "").isEmpty
        enter.isEnabled = composing.free
        keyButtons.forEach { $0.isEnabled = composing.free }
        // Speaking only fills the draft, so it needs no connection and no control. Not
        // while something is on its way: its text is still in the draft.
        mic.isEnabled = dictation.isListening || (composing.sending == nil && composing.waiting == nil)
        mic.text = dictation.isListening ? "Stop ◼︎" : "Speak"
        mic.said = dictation.isListening ? "Stop listening" : "Speak into the draft"
        // A draft taller than its box scrolls, so all of it can be read before sending.
        let tall = draft.sizeThatFits(CGSize(width: draft.bounds.width, height: .greatestFiniteMagnitude)).height
        draft.isScrollEnabled = draft.bounds.width > 0 && tall > 120

        if live {
            bar.set(
                composing.controller ? "Write" : "Live",
                "\(size) · \(composing.controller ? "you have control" : "read only")")
        } else if composing.ended {
            bar.set("Ended", "Final screen · read only")
        } else if old {
            bar.set("Not live", lastLive.map { "last seen \(Look.time($0))" } ?? composing.status, attention: true)
        } else {
            bar.set("Wait", composing.status)
        }
    }

    /// What the way back calls the screen before this one.
    private var backName: String {
        guard let stack = navigationController?.viewControllers, let at = stack.firstIndex(of: self), at > 0
        else { return "Kajo" }
        return (stack[at - 1] as? Page)?.name ?? "Back"
    }

    private static func freshID() -> UInt64 {
        UInt64.random(in: 1...(1 << 53))
    }

    /// One thing to send. What is heard after it would land in the next draft unasked,
    /// so listening stops.
    private func ask(_ intent: Composing.Intent) {
        guard composing.free else { return }
        dictation.stop()
        composing.ask(intent, id: WatchController.freshID(), act: shared.act)
        refresh()
    }

    /// The keyboard is up, or the draft grew: the draft is brought into what is left of
    /// the screen.
    @objc private func bringDraftUp() {
        guard writing else { return }
        view.layoutIfNeeded()
        scroll.scrollRectToVisible(draftBox.convert(draftBox.bounds, to: scroll).insetBy(dx: 0, dy: -8), animated: false)
    }

    func textViewDidChange(_ textView: UITextView) {
        bringDraftUp()
        // What is heard next would replace what was just typed: typing ends listening.
        if dictation.isListening {
            dictation.stop()
            composing.say("Stopped listening: you typed. Read the draft before you send it.")
        }
        refresh()
    }

    @objc private func sendText() {
        let text = draft.text ?? ""
        let breaks = Composing.lineBreaks(in: text)
        guard breaks > 0 else { return ask(.text(text)) }
        // Not sent as it is: text and Return never go in one (docs/mobile-companion.md).
        let alert = UIAlertController(
            title: "This draft has line breaks",
            message: "It has \(breaks) line break\(breaks == 1 ? "" : "s"), and each would press Return in the "
                + "terminal. Take them out and send it, then press Return yourself.",
            preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Edit the draft", style: .cancel))
        present(alert, animated: true)
    }

    @objc private func pressReturn() {
        ask(.enter)
    }

    /// Speech goes into the draft and stays there: only Send or Return sends anything.
    @objc private func toggleMic() {
        if dictation.isListening {
            dictation.stop()
            composing.say("Stopped listening. Read the draft before you send it.")
            return refresh()
        }
        spokenAfter = draft.text ?? ""
        composing.say(
            Dictation.hearsEnglishInstead
                ? "Listening on this phone only, as English: it cannot recognize your language here…"
                : "Listening on this phone only…")
        dictation.start(
            heard: { [weak self] text in
                guard let self else { return }
                let gap = self.spokenAfter.isEmpty || self.spokenAfter.hasSuffix(" ") ? "" : " "
                self.draft.text = self.spokenAfter + gap + text
                self.refresh()
            },
            ended: { [weak self] refusal in
                guard let self else { return }
                self.composing.say(refusal?.why ?? "Stopped listening. Read the draft before you send it.")
                self.refresh()
            })
        refresh()
    }

    @objc private func pressKey(_ button: UIControl) {
        let key = Composing.keys[button.tag]
        ask(.key(name: key.name, said: key.said))
    }

    /// An event from the session thread, on the main thread.
    private func take(_ event: SessionEvent) {
        let clear = composing.take(
            event, draft: draft.text ?? "", inFront: UIApplication.shared.applicationState != .background,
            id: WatchController.freshID(), act: shared.act)
        if clear { draft.text = "" }
        // Opening a route is only an attempt. Remember the first usable
        // screen, not an unsuccessful visit or each automatic reattachment.
        if event.kind == .screen, composing.connected || composing.ended,
            !shared.isGone, !isMovingFromParent {
            visit.record(in: store, machine: machine, handle: handle, name: called)
        }
        // The session is over: its thread waits to hear whether to attach again.
        if event.kind == .disconnected || event.kind == .failed {
            shared.turn.decide(composing.again)
        }
        refresh()
    }

    /// The session thread is about to attach again.
    private func trying() {
        visit.reconnecting()
        composing.trying()
        refresh()
    }

    /// Attaches on a thread of its own, shows each screen as it arrives and hands every
    /// event to the main thread.
    private func watch(_ model: ScreenModel) {
        let (machine, handle, shared, drawing) = (self.machine, self.handle, self.shared, self.drawing)
#if targetEnvironment(simulator)
        let probeRoute = self.probeRoute
#endif
        @Sendable func route() throws -> [String: Any] {
#if targetEnvironment(simulator)
            if let probeRoute { return probeRoute }
#endif
            return try machine.route()
        }
        Thread.detachNewThread { [weak self] in
            let tell = { (event: SessionEvent) in
                DispatchQueue.main.async { self?.take(event) }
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
                    shared.open(lane)
                    defer { shared.open(nil) }
                    var refresh: RefreshGroup?
                    var lostDisplay = false
                    func disconnected(_ event: SessionEvent) {
                        // The reader can be inside next() as cancellation
                        // discards a queued draft. Deliver its refusal first.
                        if let failure = lane.finish(after: event) { tell(failure) }
                        drawing.withLock { model.retire() }
                        tell(lostDisplay ? .displayLost : event)
                    }
                    while !shared.isGone {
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
                            group.replace { [weak self] in
                                self?.saw(
                                    columns: screen.columns, rows: screen.rows, cursorRow: screen.cursorY, lines: lines,
                                    live: screen.live)
                                self?.take(SessionEvent(["event": "screen", "status": status.rawValue]))
                            }
                        } else if kind != .none {
                            refresh = nil
                            tell(event)
                        }
                    }
                }
                guard shared.turn.waitToTryAgain() else { return }
                DispatchQueue.main.async { self?.trying() }
            } while !shared.isGone
        }
    }
}

#if targetEnvironment(simulator)
// The live regression drives this controller, not the self-test's separate
// event loop. The host presents a blank, non-echoing PTY with one cursor.
extension WatchController {
    static func probe(in window: UIWindow, arguments a: [String]) {
        guard a.count == 8 else { exit(2) }
        let machine = Machine(address: a[3], user: a[4], hostKey: a[6])
        let suite = "kajo.watch.\(UUID().uuidString)"
        guard let defaults = UserDefaults(suiteName: suite) else { exit(2) }
        let store = machineStore(defaults: defaults)
        func terminal() -> WatchController {
            let page = WatchController(machine: machine, handle: a[2], name: "Cursor", store: store)
            page.probeRoute = ["address": a[3], "user": a[4], "key_file": a[5], "host_key": a[6], "command": a[7]]
            return page
        }
        Task { @MainActor in
            do {
                defer { defaults.removePersistentDomain(forName: suite) }
                try store.pin(machine)
                try store.keepLast(machine, handle: "previous", name: "Previous")
                if a[1] == "--stall-probe" {
                    try await checkStalls(in: window, answers: a[5], terminal)
                    exit(0)
                }
                let page = terminal()
                window.rootViewController = page
                page.loadViewIfNeeded()
                // Still in the same main-thread turn: no screen could have been delivered.
                guard try store.last()?.last.handle == "previous" else {
                    throw Failure(why: "Opening a terminal replaced the shortcut before its first screen")
                }
                try await page.checkControl(released: a[5] + ".released")
                fputs("watch: passed\n", stderr)
            } catch {
                fputs("watch: failed \(error)\n", stderr)
                exit(1)
            }
            exit(0)
        }
    }

    /// What iOS counts against the app, in MiB.
    private static func footprint() -> Double {
        var info = task_vm_info_data_t()
        var count = mach_msg_type_number_t(MemoryLayout<task_vm_info_data_t>.size / MemoryLayout<integer_t>.size)
        let read = withUnsafeMutablePointer(to: &info) {
            $0.withMemoryRebound(to: integer_t.self, capacity: Int(count)) {
                task_info(mach_task_self_, task_flavor_t(TASK_VM_INFO), $0, &count)
            }
        }
        return read == KERN_SUCCESS ? Double(info.phys_footprint) / 1_048_576 : .nan
    }

    /// Beside a program that prints without end: the host stops reading, the next connection
    /// hangs before its first screen, and the person goes Back while control is asked for.
    /// The test holds what the app sends when it reads `hold`, and answers each word with a file.
    private static func checkStalls(
        in window: UIWindow, answers: String, _ terminal: () -> WatchController
    ) async throws {
        var page: WatchController! = terminal()
        func wait(_ what: String, _ seconds: Int = 12, _ ready: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(seconds))
            while !ready() {
                guard ContinuousClock.now < deadline else {
                    throw Failure(why: "Waiting for \(what): \(page?.composing.status ?? ""), \(page?.composing.outcome ?? "")")
                }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        func tell(_ word: String) async throws {
            fputs("stall: \(word)\n", stderr)
            try await wait("the test to \(word)") { FileManager.default.fileExists(atPath: "\(answers).\(word)") }
        }
        let navigation = UINavigationController(rootViewController: UIViewController())
        navigation.setNavigationBarHidden(true, animated: false)
        window.rootViewController = navigation
        navigation.pushViewController(page, animated: false)
        try await wait("first screen") { page.composing.connected }
        page.startWriting()
        page.ask(.key(name: "tab", said: "Tab"))
        try await wait("control") { page.composing.controller && page.composing.free }
        let before = footprint()
        // How long the main thread was ever away from a timer that asks for it every 10 ms.
        var last = ContinuousClock.now, longest = Duration.zero
        let pulse = DispatchSource.makeTimerSource(queue: .main)
        pulse.schedule(deadline: .now(), repeating: .milliseconds(10), leeway: .milliseconds(1))
        pulse.setEventHandler {
            longest = max(longest, .now - last)
            last = .now
        }
        pulse.resume()
        defer { pulse.cancel() }

        try await tell("hold")
        page.draft.text = "first"
        page.ask(.text("first"))
        let sent = ContinuousClock.now
        page.draft.text = "first, then edited"
        page.textViewDidChange(page.draft)
        page.ask(.text("second"))
        var outcomes: [String] = []
        func hear() { if outcomes.last != page.composing.outcome { outcomes.append(page.composing.outcome) } }
        try await wait("an outcome", 15) { hear(); return page.composing.sending == nil }
        let settled = ContinuousClock.now - sent
        try await wait("a new connection") { hear(); return page.composing.status == "Reconnecting…" }
        try await wait("it to give up", 15) { hear(); return page.composing.again != nil }
        try await tell("pass")
        try await wait("a live screen", 20) { hear(); return page.composing.connected }
        guard outcomes.count == 2, outcomes[0] == "Sending…", outcomes[1].hasPrefix("May have been sent: “first”.") else {
            throw Failure(why: "One send, but it said \(outcomes)")
        }
        guard page.draft.text == "first, then edited", page.composing.free, !page.composing.controller else {
            throw Failure(why: "After the stall: draft \(page.draft.text ?? ""), \(page.composing.status)")
        }

        try await tell("hold-again")
        page.ask(.text("late"))
        guard page.composing.waiting == .text("late") else { throw Failure(why: page.composing.outcome) }
        let left = ContinuousClock.now
        page.wayBack()
        page.wayBack()
        let isFreed = { [weak page] in page == nil }
        page = nil
        try await wait("the screen to go", 3) { isFreed() && navigation.viewControllers.count == 1 }
        let gone = ContinuousClock.now - left
        let after = footprint()
        try await tell("pass-again")
        guard longest < .milliseconds(500) else { throw Failure(why: "The main thread was away for \(longest)") }
        func ms(_ time: Duration) -> Int { Int(time / .milliseconds(1)) }
        fputs(
            "stall: an answer after \(ms(settled)) ms, Back in \(ms(gone)) ms, main thread away for at most "
                + "\(ms(longest)) ms, \(Int(before)) MiB before and \(Int(after)) after\n", stderr)
        fputs("stall: passed\n", stderr)
    }

    private func checkControl(released: String) async throws {
        var announcements: [String] = []
        let post = announceControl
        announceControl = { announcements.append($0); post($0) }
        func wait(_ what: String, _ ready: () -> Bool) async throws {
            let deadline = ContinuousClock.now.advanced(by: .seconds(12))
            while !ready() {
                guard ContinuousClock.now < deadline else {
                    throw Failure(why: "Waiting for \(what): \(composing.status), \(composing.outcome)")
                }
                try await Task.sleep(for: .milliseconds(20))
            }
        }
        let painter = terminal.model.painter
        let area = Int(painter.cell.width * painter.scale * painter.cell.height * painter.scale)
        // Inspect the view's layer after UIKit has had a chance to draw. A
        // correct model without an invalidation must not pass this check.
        func pixels() -> Int {
            let format = UIGraphicsImageRendererFormat()
            format.scale = painter.scale
            let view = UIGraphicsImageRenderer(bounds: terminal.bounds, format: format).image {
                terminal.layer.render(in: $0.cgContext)
            }
            return ink(view.cgImage)
        }
        func check(_ control: Bool, hidden: Bool = false) async throws {
            let expected = control ? "Live · You have control" : "Live · Read only"
            func says(_ view: UIView) -> Bool {
                view.accessibilityLabel == expected || view.subviews.contains(where: says)
            }
            try await wait("cursor for \(expected), hidden=\(hidden)") {
                let count = pixels()
                return hidden ? count == 0 : (control ? count == area : count > 0 && count < area / 2)
            }
            guard says(strip), composing.controller == control, composing.free else {
                throw Failure(why: "\(expected): \(composing.status)")
            }
        }
        try await wait("first screen") { composing.connected }
        guard let recent = try store.last()?.last, recent.handle == handle else {
            throw Failure(why: "First live screen did not save its shortcut")
        }
        guard terminal.model.paints.isEmpty else { throw Failure(why: "Normal use retained paint timings") }
        startWriting()
        view.layoutIfNeeded()
        guard keyButtons.allSatisfy({ $0.bounds.width >= 44 && $0.bounds.height >= 44 }) else {
            throw Failure(why: "Terminal key target smaller than 44 points")
        }
        try await check(false)
        let tab = Composing.Intent.key(name: "tab", said: "Tab")
        ask(tab)
        try await wait("busy writer") { composing.outcome.contains("Another device has control") }
        try await check(false)
        fputs("watch: busy\n", stderr)
        try await wait("desk release") { FileManager.default.fileExists(atPath: released) }
        // Leave in the same main-thread turn, before the grant can be processed.
        ask(tab)
        giveControlBack()
        try await wait("cancelled grant") { composing.free }
        try await check(false)
        guard announcements.isEmpty else { throw Failure(why: "Announced a cancelled grant") }
        ask(tab)
        try await wait("grant") { composing.controller }
        try await check(true)
        giveControlBack()
        try await check(false)
        ask(tab)
        try await wait("second grant") { composing.controller }
        try await check(true)
        fputs("watch: cut\n", stderr)
        try await wait("loss") { !composing.connected }
        try await wait("stale cursor to disappear") { pixels() == 0 }
        guard !composing.free, !composing.controller else {
            throw Failure(why: "stale cursor or control")
        }
        try await wait("reconnect") { composing.connected }
        guard try store.last()?.last == recent else { throw Failure(why: "Reconnect rewrote the shortcut") }
        try await check(false)
        ask(.enter)
        try await wait("Return receipt") { composing.controller && composing.free }
        try await check(true, hidden: true)
        giveControlBack()
        try await check(false, hidden: true)
        let grant = "Live · You have control", release = "Live · Read only"
        guard announcements == [grant, release, grant, "Control lost. Read only.", grant, release] else {
            throw Failure(why: "Unexpected control announcements: \(announcements)")
        }
        fputs("watch: final\n", stderr)
        try await wait("terminal end") { composing.status == "ended · Read only" }
        guard bar.accessibilityLabel == "Ended. Final screen · read only",
              terminal.alpha == 1, !composing.free, composing.again == nil else {
            throw Failure(why: "Final screen: \(bar.accessibilityLabel ?? "missing"), alpha \(terminal.alpha)")
        }
    }
}
#endif
