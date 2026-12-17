// Kajo's phone app: the machines this phone knows (docs/remote-access.md, slice 1).
//
// A machine is added by its address. The phone has one key of its own, made here and
// kept in the Keychain; a machine lets it in once its public line is in that machine's
// authorized_keys. Before a machine is saved, the app asks it for its key and the
// person confirms the fingerprint; from then on only that key is accepted. A saved
// machine lists its terminals; one of them is watched, and written to from a draft.
// The screens are made of the parts in Look.swift.
//
// Every decision is the binding's (address, keys, pinning, the list): this file draws,
// stores and asks. Text that comes from a host is shown as text and nothing else.
import KajoClient
import Security
import UIKit

/// One question to the binding about SSH; may block for seconds, so never on the main
/// thread.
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

/// A machine this phone may reach. Nothing here is secret.
struct Machine: Codable, Equatable {
    /// What the machine's login shell runs for this phone: Kajo's relay.
    static let relay = "kajo-host rpc"

    var address: String
    var user: String
    /// The machine's key as the person confirmed it; the only one accepted.
    var hostKey: String

    /// The route the binding takes, with this phone's key.
    func route() throws -> [String: Any] {
        [
            "address": address, "user": user, "key_seed": try DeviceKey.seed(),
            "host_key": hostKey, "command": Machine.relay,
        ]
    }

    private static let stored = "machines"

    static func all() -> [Machine] {
        guard let data = UserDefaults.standard.data(forKey: stored) else { return [] }
        return (try? JSONDecoder().decode([Machine].self, from: data)) ?? []
    }

    static func save(_ machines: [Machine]) {
        UserDefaults.standard.set(try? JSONEncoder().encode(machines), forKey: stored)
    }
}

/// The terminal this phone looked at last, to open again in one tap. Nothing secret.
struct LastTerminal: Codable {
    var address: String
    var user: String
    var handle: String
    var name: String
    var at: Date

    private static let stored = "last-terminal"

    /// The last terminal and its machine, while that machine is still known.
    static func read() -> (last: LastTerminal, machine: Machine)? {
        guard let data = UserDefaults.standard.data(forKey: stored),
            let last = try? JSONDecoder().decode(LastTerminal.self, from: data),
            let machine = Machine.all().first(where: { $0.address == last.address && $0.user == last.user })
        else { return nil }
        return (last, machine)
    }

    static func keep(_ machine: Machine, handle: String, name: String) {
        let last = LastTerminal(address: machine.address, user: machine.user, handle: handle, name: name, at: Date())
        UserDefaults.standard.set(try? JSONEncoder().encode(last), forKey: stored)
    }
}


/// The first screen: where you were, and the machines this phone knows.
final class HomeController: Page {
    private let list = UIStackView()
    private let add = Press("Add a machine", .outline)
    private var machines: [Machine] = []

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
        // The second line in Signal, as Kajo's card sets its second line apart.
        second.attributedText = NSAttributedString(
            string: "the thread.",
            attributes: [.font: Look.sans(50, .semibold), .kern: -0.05 * 50, .foregroundColor: Look.signal])
        add(opening)
        add(Plate())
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

    /// Draws the sections again from what is stored.
    private func fill() {
        machines = Machine.all()
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        var number = 0
        func section(_ name: String, right: String) {
            number += 1
            if number > 1 { list.addArrangedSubview(Look.rule()) }
            let line = Line()
            line.set(name, number: String(format: "%02d", number), right: right)
            list.addArrangedSubview(line)
        }
        if let (last, _) = LastTerminal.read() {
            section("Where you were", right: Look.time(last.at))
            let row = Row(last.name, under: last.address, state: "")
            row.addTarget(self, action: #selector(openLast), for: .touchUpInside)
            list.addArrangedSubview(row)
            let open = Press("Open terminal", .sun)
            open.addTarget(self, action: #selector(openLast), for: .touchUpInside)
            list.addArrangedSubview(open)
        }
        section("Machines", right: "\(machines.count)")
        for (at, machine) in machines.enumerated() {
            let row = Row(machine.address, under: machine.user, machine: true)
            row.tag = at
            row.addTarget(self, action: #selector(openMachine(_:)), for: .touchUpInside)
            list.addArrangedSubview(row)
        }
        if machines.isEmpty {
            list.addArrangedSubview(Note("No machines yet. Add one by its address to watch its terminals."))
        }
        index.set("Kajo / Phone", right: "\(machines.count) machine\(machines.count == 1 ? "" : "s") / 00")
        bar.set("Kajo", machines.isEmpty ? "no machines yet" : "\(machines.count) machine\(machines.count == 1 ? "" : "s")")
    }

    @objc private func addMachine() {
        navigationController?.pushViewController(AddMachineController(), animated: true)
    }

    @objc private func openLast() {
        guard let (last, machine) = LastTerminal.read() else { return fill() }
        navigationController?.pushViewController(
            WatchController(machine: machine, handle: last.handle, name: last.name), animated: true)
    }

    @objc private func openMachine(_ row: UIControl) {
        guard machines.indices.contains(row.tag) else { return }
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
    private var keyChanged: Bool {
        guard let offered else { return false }
        // Whatever the user name: the key is the machine's.
        return Machine.all().contains { $0.address == offered.address && $0.hostKey != offered.hostKey }
    }

    private func refresh() {
        let isChanged = keyChanged
        show(fingerprint, offered != nil)
        show(changed, isChanged)
        show(ask, offered == nil)
        show(pin, offered != nil && !isChanged)
        show(replace, isChanged)
        show(status, !status.text.isEmpty)
        let ready = Listing.canPin(shown: shown, now: Date())
        pin.isEnabled = ready
        replace.isEnabled = ready
        if let offered {
            // A machine already pinned with another key: said first, never replaced quietly.
            changed.text =
                "This machine's key has changed. You pinned a different key for \(offered.address) before. "
                + "A changed key can mean someone is between you and the machine. Replace the pin only "
                + "if you changed the machine's key yourself."
            compare.text =
                "\(offered.address) offers this key. On the machine, "
                + "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub prints its own. Pin it only if they are the same."
            bar.set("New", "step 2 of 2 · compare, then pin", attention: isChanged)
        } else {
            compare.text = "Ask the machine for its key, then compare it with what the machine prints itself."
            bar.set("New", "step 1 of 2 · nothing is saved yet")
        }
    }

    /// The address or the user was changed: the key that was offered was another machine's.
    @objc private func edited() {
        guard offered != nil else { return }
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
        guard let machine = offered, Listing.canPin(shown: shown, now: Date()) else { return }
        var machines = Machine.all().filter { $0.address != machine.address || $0.user != machine.user }
        machines.append(machine)
        Machine.save(machines)
        navigationController?.popViewController(animated: true)
    }
}

/// A machine's terminals, as the machine lists them.
final class TerminalsController: Page {
    private let machine: Machine
    private var rows: [Listing.Row] = []
    private let list = UIStackView()
    private let count = Line()
    private let note = Note("", edge: Look.quiet)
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
        let machine = self.machine
        DispatchQueue.global(qos: .userInitiated).async {
            let reply: [String: Any]
            do {
                reply = askSSH(["ask": "terminals", "ssh": try machine.route()])
            } catch {
                reply = ["error": (error as? Failure)?.why ?? "\(error)"]
            }
            DispatchQueue.main.async { self.fill(reply) }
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
        sure.text = "Forget \(Listing.plain(machine.address, most: 80))? Its terminals keep running; "
            + "to come back you add it and compare its key again."
        sure.isHidden = !on
        yes.isHidden = !on
        forget.text = on ? "Keep it" : "Forget this machine"
    }

    @objc private func forgetForGood() {
        guard !sure.isHidden else { return }
        Machine.save(Machine.all().filter { $0 != machine })
        navigationController?.popViewController(animated: true)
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

/// What the session thread and the screen share: the open session, and whether the
/// screen has gone.
private final class Shared: @unchecked Sendable {
    private let lock = NSLock()
    private var session: Session?
    /// Whether and when the session thread attaches again.
    let turn = Turn()

    var isGone: Bool { turn.isGone }

    func leave() {
        turn.leave()
    }

    func open(_ session: Session?) {
        lock.lock()
        self.session = session
        lock.unlock()
    }

    /// Acts on the open session; the binding takes calls from any thread.
    func act(_ intent: [String: Any]) throws {
        lock.lock()
        let session = self.session
        lock.unlock()
        guard let session else { throw Failure(why: "Not connected.") }
        try session.act(intent)
    }
}

/// One terminal: the host's screen as it is, read only until the person writes
/// (docs/mobile-companion.md). The host's columns are never resized for the phone: the
/// screen is shown at a size that can be read, with the cursor's row in view, to be
/// dragged sideways; a double tap shows all of it small, and a pinch sets any size
/// between. Its last written lines are what VoiceOver reads of it.
///
/// "Write a follow-up" opens a command line over the keyboard, with the terminal still
/// large above it and the keys a phone lacks in a row between. Writing is a local draft in
/// a native editor, so the keyboard's dictation works as anywhere, and Speak puts what
/// is heard there too; Return in the editor, leaving or locking never sends. "Send text"
/// writes the draft to the terminal's input and "Return" is a tap of its own: never both
/// in one, so a draft with line breaks is not sent until they are taken out. Each is one
/// submission with one receipt (docs/input-receipts.md), one at a time, and none is ever
/// sent again. A lost connection is made again by itself, to observe only.
final class WatchController: Page, UITextViewDelegate, UIScrollViewDelegate {
    private let machine: Machine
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
    private let span = Span()
    private let caption = Line()
    private let columns = UIStackView()
    private let drag = Note("Drag sideways for the rest. Nothing on the machine is resized.")
    /// The room the well last had, and whether the person set the size or the place
    /// themselves: until then the size is the reading one and the cursor's row is kept.
    private var wellRoom: CGFloat = 0
    private var sized = false
    private var follows = true
    private let stale = Note("", edge: Look.signal, color: Look.text)
    private let looking = Note("Looking does not take the keyboard.")
    private let draftTitle = Line()
    private let to = Note("", font: Look.mono(11))
    private let draftBox = UIView()
    private let draft = UITextView()
    private var keyRow = UIStackView()
    private var inputRow = UIStackView()
    private let outcome = Note("", edge: Look.quiet)
    private let write = Press("Write a follow-up", .sun)
    private let send = Press("Send", .go)
    private let retry = Press("Try now", .outline)
    private let enter = Press("⏎", .key)
    private let mic = Press("Mic", .key)
    private let shared = Shared()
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

    /// A terminal is on Ink.
    override var onPaper: Bool { false }

    /// Over a draft the swipe from the edge does nothing: it would leave the terminal
    /// and lose the draft, where the way back on the screen only closes the draft.
    override var swipesBack: Bool { !writing }

    init(machine: Machine, handle: String, name: String) {
        self.machine = machine
        self.handle = handle
        called = name
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        LastTerminal.keep(machine, handle: handle, name: called)
        Look.title(heading, called, size: 30)
        add(heading)
        add(strip)
        well.backgroundColor = Look.well
        well.indicatorStyle = .white
        well.delegate = self
        well.bouncesZoom = false
        well.addSubview(terminal)
        well.isAccessibilityElement = true
        well.accessibilityLabel = "The terminal's screen"
        well.pinchGestureRecognizer?.addTarget(self, action: #selector(handled(_:)))
        well.panGestureRecognizer.addTarget(self, action: #selector(handled(_:)))
        let twice = UITapGestureRecognizer(target: self, action: #selector(closer(_:)))
        twice.numberOfTapsRequired = 2
        well.addGestureRecognizer(twice)
        wellHeight = well.heightAnchor.constraint(equalToConstant: 120)
        wellHeight?.isActive = true
        add(Look.rule(), bleed: true)
        add(well, bleed: true)
        add(Look.rule(), bleed: true)
        columns.addArrangedSubview(span)
        columns.addArrangedSubview(caption)
        columns.axis = .horizontal
        columns.alignment = .center
        columns.spacing = 12
        caption.setContentHuggingPriority(.required, for: .horizontal)
        add(columns)
        add(drag)
        add(stale)
        add(looking)

        draftBox.layer.borderWidth = 1
        draftBox.layer.borderColor = Look.quiet.resolvedColor(with: UITraitCollection(userInterfaceStyle: .dark)).cgColor
        draftBox.layer.cornerRadius = 2
        let prompt = Look.label("›", font: Look.mono(15), color: Look.quiet)
        prompt.isAccessibilityElement = false
        draft.font = Look.mono(14)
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
        draft.accessibilityHint = "Stopping speech never sends. Text and Return are two taps, never one."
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
            draft.heightAnchor.constraint(greaterThanOrEqualToConstant: 44),
            draft.heightAnchor.constraint(lessThanOrEqualToConstant: 120),
        ])
        prompt.setContentHuggingPriority(.required, for: .horizontal)
        prompt.setContentCompressionResistancePriority(.required, for: .horizontal)
        to.text = "To \(called) on \(Listing.plain(machine.address, most: 80)). Kept on this screen only: closing the app loses it."
        keyButtons = Composing.keys.enumerated().map { at, key in
            let button = Press(key.shows, .key)
            button.said = "\(key.said) key"
            button.tag = at
            button.addTarget(self, action: #selector(pressKey(_:)), for: .touchUpInside)
            return button
        }
        // Return is a key among the keys: a tap of its own, never part of sending text.
        keyRow = Page.pair(keyButtons + [enter], spacing: 6)
        enter.said = "Press Return in the terminal"
        enter.addTarget(self, action: #selector(pressReturn), for: .touchUpInside)
        mic.addTarget(self, action: #selector(toggleMic), for: .touchUpInside)
        send.said = "Send text"
        // The command line: speak, the draft, send. It sits on the keyboard, under the
        // keys, and grows upward with the draft.
        inputRow = UIStackView(arrangedSubviews: [mic, draftBox, send])
        inputRow.axis = .horizontal
        inputRow.alignment = .bottom
        inputRow.spacing = 8
        mic.widthAnchor.constraint(equalToConstant: 50).isActive = true
        send.widthAnchor.constraint(equalToConstant: 62).isActive = true

        write.addTarget(self, action: #selector(startWriting), for: .touchUpInside)
        send.addTarget(self, action: #selector(sendText), for: .touchUpInside)
        retry.addTarget(self, action: #selector(cameBack), for: .touchUpInside)
        addAction(outcome)
        addAction(retry)
        addAction(write)
        addAction(draftTitle)
        addAction(to)
        addAction(keyRow)
        addAction(inputRow)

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

    // The host's screen, at reading size or whole.

    /// The host painted a screen of another size: it is sized for this phone again.
    private func fit(_ size: CGSize) {
        well.zoomScale = 1
        terminal.frame = CGRect(origin: .zero, size: size)
        well.contentSize = size
        painted = size
        (wellWidth, sized, follows) = (0, false, true)
        view.setNeedsLayout()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        guard painted.width > 0, well.bounds.width > 0 else { return }
        // Sizing the screen shows and hides words about it, which changes the room
        // again: measured until it holds, a few times at most.
        for _ in 0..<4 {
            let room = max(writing ? 88 : 160, room(for: well))
            guard well.bounds.width != wellWidth || abs(room - wellRoom) > 0.5 else { break }
            (wellWidth, wellRoom) = (well.bounds.width, room)
            let whole = min(1, wellWidth / painted.width)
            well.minimumZoomScale = whole
            well.maximumZoomScale = 1
            // Over a draft the size stays what it was: only the room is smaller.
            if !sized, !writing { well.zoomScale = reading }
            well.zoomScale = min(1, max(whole, well.zoomScale))
            settle()
            refresh()
        }
    }

    /// A change of what the screen holds moves into place instead of jumping.
    private func glide() {
        view.setNeedsLayout()
        UIView.animate(
            withDuration: 0.3, delay: 0, usingSpringWithDamping: 0.9, initialSpringVelocity: 0,
            options: [.allowUserInteraction, .beginFromCurrentState]
        ) { self.view.layoutIfNeeded() }
    }

    /// The size at which the host's rows fill the room: never smaller than the whole
    /// screen, never larger than the terminal's own type.
    private var reading: CGFloat {
        min(1, max(well.minimumZoomScale, wellRoom / max(painted.height, 1)))
    }

    /// The well is as tall as the screen in it, up to the room there is.
    private func settle() {
        guard painted.width > 0, wellRoom > 0 else { return }
        wellHeight?.constant = min(painted.height * well.zoomScale, wellRoom)
        view.layoutIfNeeded()
        // Where the well is shorter than the screen, the cursor's row is the one kept in
        // view, with the rows above it: that is where the work is.
        let rows = CGFloat(max(grid?.rows ?? 1, 1))
        let below = (TerminalView.margin + (painted.height - 2 * TerminalView.margin) * CGFloat(cursorRow + 2) / rows) * well.zoomScale
        let most = max(0, well.contentSize.height - well.bounds.height)
        // Once the person moved the screen, they chose where to look: only kept inside it.
        well.contentOffset = CGPoint(
            x: min(well.contentOffset.x, max(0, well.contentSize.width - well.bounds.width)),
            y: follows ? min(max(0, below - well.bounds.height), most) : min(well.contentOffset.y, most))
        sharpen()
        columnsInView()
    }

    /// The screen is drawn again for the size it is shown at, so its type is as sharp
    /// small or large as at its own size: a scaled picture of type is soft.
    private func sharpen() {
        let wanted = UIScreen.main.scale * well.zoomScale
        guard abs(terminal.contentScaleFactor - wanted) > 0.001 else { return }
        terminal.contentScaleFactor = wanted
        terminal.setNeedsDisplay()
    }

    /// Says which of the host's columns are in view.
    private func columnsInView() {
        guard let grid, well.contentSize.width > 0 else { return }
        let (from, to) = (
            well.contentOffset.x / well.contentSize.width,
            (well.contentOffset.x + well.bounds.width) / well.contentSize.width
        )
        span.set(from, to)
        let (first, last) = (
            max(1, Int((from * CGFloat(grid.columns)).rounded(.down)) + 1),
            min(grid.columns, Int((to * CGFloat(grid.columns)).rounded(.down)))
        )
        let all = first <= 1 && last >= grid.columns
        caption.set(all ? "all \(grid.columns) columns" : "cols \(first)–\(last) of \(grid.columns)")
        show(drag, !writing && !all)
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        if scrollView === well { columnsInView() }
    }

    /// A pinch or a pan by hand: the size and the place are the person's from here.
    @objc private func handled(_ gesture: UIGestureRecognizer) {
        guard gesture.state == .began else { return }
        follows = false
        if gesture is UIPinchGestureRecognizer { sized = true }
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? {
        scrollView === well ? terminal : nil
    }

    func scrollViewDidEndZooming(_ scrollView: UIScrollView, with view: UIView?, atScale scale: CGFloat) {
        guard scrollView === well else { return }
        settle()
        refresh()
    }

    /// A double tap: the whole screen, or reading size again where it was tapped.
    @objc private func closer(_ tap: UITapGestureRecognizer) {
        let whole = well.minimumZoomScale
        guard whole < 1 else { return }
        sized = true
        if well.zoomScale > whole + 0.01 {
            well.setZoomScale(whole, animated: false)
            follows = true
        } else {
            let (at, scale) = (tap.location(in: terminal), max(reading, min(1, whole * 1.6)))
            let size = CGSize(width: well.bounds.width / scale, height: well.bounds.height / scale)
            well.zoom(to: CGRect(x: at.x - size.width / 2, y: at.y - size.height / 2, width: size.width, height: size.height), animated: false)
            follows = false
        }
        settle()
        refresh()
    }

    /// A screen from the session thread, on the main thread: its size and last lines.
    private func saw(columns: Int, rows: Int, cursorRow: Int, lines: [String], live: Bool) {
        grid = (columns, rows)
        if cursorRow != self.cursorRow {
            self.cursorRow = cursorRow
            if follows { settle() }
        }
        if live { lastLive = Date() }
        well.accessibilityValue = Listing.tail(lines, most: 3).joined(separator: "\n")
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
        follows = true
        refresh()
        glide()
    }

    @objc private func startWriting() {
        writing = true
        follows = true
        refresh()
        glide()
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
        let live = composing.connected
        // Seen once and not live now: what is shown is an old screen.
        let old = !live && grid != nil
        let size = grid.map { "\($0.columns) × \($0.rows)" } ?? ""
        index.set("Kajo / \(writing ? "Write" : "Terminal")", right: "\(Listing.plain(machine.address, most: 28)) / 02")
        back(to: writing ? "Terminal" : backName)
        strip.set(composing.status, right: size, attention: old)
        terminal.alpha = old ? 0.5 : 1
        if let lastLive, old {
            stale.text = "This is the screen as it was at \(Look.time(lastLive)); the program may have moved on."
        } else {
            stale.text = "This screen is not live; the program may have moved on."
        }
        show(heading, !writing)
        show(columns, !writing)
        // Over a draft the status line alone says the state: the room is the draft's.
        show(strip, !writing)
        show(stale, old)
        show(looking, !writing && live && !composing.controller)
        for part in [draftTitle, to, keyRow, inputRow] as [UIView] { show(part, writing) }
        show(write, !writing)
        show(retry, composing.again != nil)
        outcome.text = composing.outcome
        show(outcome, !composing.outcome.isEmpty)
        draftTitle.set("Draft", number: "01", right: (draft.text ?? "").isEmpty ? "" : "unsent")
        // What is shown changed, so the room for the terminal may have: measured again.
        view.setNeedsLayout()

        send.isEnabled = composing.free && !(draft.text ?? "").isEmpty
        enter.isEnabled = composing.free
        keyButtons.forEach { $0.isEnabled = composing.free }
        // Speaking only fills the draft, so it needs no connection and no control. Not
        // while something is on its way: its text is still in the draft.
        mic.isEnabled = dictation.isListening || (composing.sending == nil && composing.waiting == nil)
        mic.text = dictation.isListening ? "Stop" : "Mic"
        mic.said = dictation.isListening ? "Stop listening" : "Speak into the draft"
        // A draft taller than its box scrolls, so all of it can be read before sending.
        let tall = draft.sizeThatFits(CGSize(width: draft.bounds.width, height: .greatestFiniteMagnitude)).height
        draft.isScrollEnabled = draft.bounds.width > 0 && tall > 120

        if live {
            bar.set(
                composing.controller ? "Write" : "Live",
                "\(size) · \(composing.controller ? "you have control" : "read only")")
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

    /// The keyboard is up, or the draft grew.
    @objc private func bringDraftUp() {
        guard writing else { return }
        // The command line grew or the keyboard came: the terminal takes what is left.
        view.setNeedsLayout()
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
    private func take(_ event: [String: Any]) {
        let clear = composing.take(
            event, draft: draft.text ?? "", inFront: UIApplication.shared.applicationState != .background,
            id: WatchController.freshID(), act: shared.act)
        if clear { draft.text = "" }
        // The session is over: its thread waits to hear whether to attach again.
        if ["disconnected", "failed"].contains(event["event"] as? String ?? "") {
            shared.turn.decide(composing.again)
        }
        refresh()
    }

    /// The session thread is about to attach again.
    private func trying() {
        composing.trying()
        refresh()
    }

    /// Attaches on a thread of its own, shows each screen as it arrives and hands every
    /// event to the main thread.
    private func watch(_ model: ScreenModel) {
        let (machine, handle, shared) = (self.machine, self.handle, self.shared)
        Thread.detachNewThread { [weak self] in
            let tell = { (event: [String: Any]) in
                DispatchQueue.main.async { self?.take(event) }
            }
            // One attachment after another until the screen is left or it says to stop.
            // Each is new: it observes, and nothing from the one before is sent again.
            repeat {
                autoreleasepool {
                    let session: Session
                    do {
                        session = try Session(handle: handle, route: ["ssh": try machine.route()])
                    } catch {
                        return tell(["event": "failed", "why": (error as? Failure)?.why ?? "\(error)"])
                    }
                    shared.open(session)
                    defer { shared.open(nil) }
                    while !shared.isGone {
                        let event = session.next(500)
                        let kind = event["event"] as? String
                        if kind == "screen" {
                            model.show(event, decoded: session.decoded)
                            let (screen, lines) = (model.screen, model.rows)
                            DispatchQueue.main.async {
                                self?.saw(
                                    columns: screen.columns, rows: screen.rows, cursorRow: screen.cursorY, lines: lines,
                                    live: screen.live)
                            }
                            tell(["event": "screen", "status": event["status"] ?? ""])
                        } else if kind != "none" {
                            tell(event)
                        }
                        if kind == "disconnected" { return }
                    }
                }
                guard shared.turn.waitToTryAgain() else { return }
                DispatchQueue.main.async { self?.trying() }
            } while !shared.isGone
        }
    }
}
