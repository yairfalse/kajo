// Kajo's phone app: the machines this phone knows (docs/remote-access.md, slice 1).
//
// A machine is added by its address. The phone has one key of its own, made here and
// kept in the Keychain; a machine lets it in once its public line is in that machine's
// authorized_keys. Before a machine is saved, the app asks it for its key and the
// person confirms the fingerprint; from then on only that key is accepted. A saved
// machine lists its terminals; one of them is watched, and written to from a draft.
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

/// Kajo's Ink and Paper, for the app's own screens.
enum Look {
    static let ground = UIColor(cgColor: Theme().ground.cg)
    static let text = UIColor(cgColor: Theme().text.cg)
    static let quiet = UIColor(cgColor: Theme().text.mixed(with: Theme().ground, 0.45).cg)
    static let signal = UIColor(cgColor: Theme().cursor.cg)
    static let body = UIFont.preferredFont(forTextStyle: .body)
    static let mono = UIFont.monospacedSystemFont(ofSize: 13, weight: .regular)

    static func label(_ text: String, font: UIFont = body, color: UIColor = Look.text) -> UILabel {
        let label = UILabel()
        label.text = text
        label.font = font
        label.textColor = color
        label.numberOfLines = 0
        return label
    }

    static func cell(_ title: String, _ detail: String) -> UITableViewCell {
        let cell = UITableViewCell(style: .subtitle, reuseIdentifier: nil)
        cell.backgroundColor = ground
        cell.textLabel?.text = title
        cell.textLabel?.textColor = text
        cell.detailTextLabel?.text = detail
        cell.detailTextLabel?.textColor = quiet
        cell.detailTextLabel?.font = mono
        cell.accessoryType = .disclosureIndicator
        return cell
    }
}

/// The machines this phone knows.
final class MachinesController: UITableViewController {
    private var machines = Machine.all()

    init() {
        super.init(style: .plain)
        title = "Machines"
        navigationItem.rightBarButtonItem = UIBarButtonItem(
            barButtonSystemItem: .add, target: self, action: #selector(add))
        navigationItem.rightBarButtonItem?.accessibilityLabel = "Add a machine"
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        tableView.backgroundColor = Look.ground
        tableView.separatorColor = Look.quiet.withAlphaComponent(0.3)
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        machines = Machine.all()
        tableView.reloadData()
        let empty = Look.label(
            "No machines yet.\nAdd one by its address to watch its terminals.", color: Look.quiet)
        empty.textAlignment = .center
        tableView.backgroundView = machines.isEmpty ? empty : nil
    }

    @objc private func add() {
        navigationController?.pushViewController(AddMachineController(), animated: true)
    }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        machines.count
    }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        let machine = machines[indexPath.row]
        return Look.cell(machine.address, machine.user)
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        navigationController?.pushViewController(
            TerminalsController(machine: machines[indexPath.row]), animated: true)
    }

    override func tableView(
        _ tableView: UITableView, commit editingStyle: UITableViewCell.EditingStyle, forRowAt indexPath: IndexPath
    ) {
        guard editingStyle == .delete else { return }
        machines.remove(at: indexPath.row)
        Machine.save(machines)
        tableView.deleteRows(at: [indexPath], with: .automatic)
    }
}

/// Adds a machine: its address and user, this phone's line for its authorized_keys, and
/// the machine's own key, confirmed by the person before it is saved.
final class AddMachineController: UIViewController, UITextFieldDelegate {
    private let address = AddMachineController.field("Address, such as [2001:db8::7]:22", .URL)
    private let user = AddMachineController.field("User on the machine", .asciiCapable)
    private let line = Look.label("", font: Look.mono, color: Look.quiet)
    private let status = Look.label("", color: Look.quiet)
    private let ask = UIButton(type: .system)
    private var authorized = ""

    private static func field(_ placeholder: String, _ keyboard: UIKeyboardType) -> UITextField {
        let field = UITextField()
        field.attributedPlaceholder = NSAttributedString(
            string: placeholder, attributes: [.foregroundColor: Look.quiet])
        field.keyboardType = keyboard
        field.autocapitalizationType = .none
        field.autocorrectionType = .no
        field.spellCheckingType = .no
        field.font = Look.mono
        field.textColor = Look.text
        field.borderStyle = .none
        field.heightAnchor.constraint(greaterThanOrEqualToConstant: 44).isActive = true
        return field
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        title = "Add a machine"
        view.backgroundColor = Look.ground
        address.accessibilityLabel = "Address"
        user.accessibilityLabel = "User"
        address.delegate = self
        user.delegate = self
        let copy = UIButton(type: .system)
        copy.setTitle("Copy the line", for: .normal)
        copy.addTarget(self, action: #selector(copyLine), for: .touchUpInside)
        ask.setTitle("Ask the machine for its key", for: .normal)
        ask.addTarget(self, action: #selector(askForKey), for: .touchUpInside)
        let stack = UIStackView(arrangedSubviews: [
            address, user,
            Look.label("This phone's key. Add this line to ~/.ssh/authorized_keys on the machine:"),
            line, copy, ask, status,
        ])
        stack.axis = .vertical
        stack.spacing = 12
        stack.alignment = .fill
        stack.setCustomSpacing(24, after: user)
        stack.setCustomSpacing(24, after: copy)
        let scroll = UIScrollView()
        scroll.keyboardDismissMode = .interactive
        scroll.translatesAutoresizingMaskIntoConstraints = false
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)
        view.addSubview(scroll)
        NSLayoutConstraint.activate([
            scroll.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor),
            scroll.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor),
            scroll.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor, constant: 16),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor, constant: -16),
            stack.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
        ])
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

    func textFieldShouldReturn(_ field: UITextField) -> Bool {
        if field === address { user.becomeFirstResponder() } else { field.resignFirstResponder() }
        return true
    }

    @objc private func copyLine() {
        guard !authorized.isEmpty else { return }
        UIPasteboard.general.string = authorized
        status.text = "Copied. It lets this phone reach Kajo on the machine and nothing else."
    }

    @objc private func askForKey() {
        view.endEditing(true)
        let typed = address.text ?? ""
        let user = (self.user.text ?? "").trimmingCharacters(in: .whitespaces)
        guard !user.isEmpty else {
            status.text = "Say which user to log in as."
            return
        }
        ask.isEnabled = false
        status.text = "Asking the machine for its key…"
        DispatchQueue.global(qos: .userInitiated).async {
            var reply = askSSH(["ask": "address", "typed": typed])
            let address = reply["address"] as? String
            if let address {
                reply = askSSH(["ask": "host-key", "address": address])
            }
            DispatchQueue.main.async {
                self.ask.isEnabled = true
                guard let address, let key = reply["host_key"] as? String,
                    let fingerprint = reply["fingerprint"] as? String
                else {
                    self.status.text = "\(reply["error"] ?? "The machine did not answer.")"
                    return
                }
                self.status.text = ""
                self.confirm(Machine(address: address, user: user, hostKey: key), fingerprint: fingerprint)
            }
        }
    }

    /// The person compares the fingerprint with the machine's own before it is pinned.
    private func confirm(_ machine: Machine, fingerprint: String) {
        // A machine already pinned with another key: said first, never replaced quietly.
        let changed = Machine.all().contains {
            $0.address == machine.address && $0.user == machine.user && $0.hostKey != machine.hostKey
        }
        let alert = UIAlertController(
            title: changed ? "This machine's key has changed" : "Is this your machine?",
            message: (changed
                ? "You pinned a different key for \(machine.address) before. A changed key can mean "
                    + "someone is between you and the machine. Replace the pin only if you changed "
                    + "the machine's key yourself.\n\nIt now offers\n\n"
                : "\(machine.address) offers the key\n\n")
                + "\(fingerprint)\n\n"
                + "On the machine, ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub prints its own. "
                + "Pin it only if they are the same.",
            preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(
            UIAlertAction(title: changed ? "Replace the pin" : "Pin this key", style: changed ? .destructive : .default) { _ in
                var machines = Machine.all().filter { $0.address != machine.address || $0.user != machine.user }
                machines.append(machine)
                Machine.save(machines)
                self.navigationController?.popViewController(animated: true)
            })
        present(alert, animated: true)
    }
}

/// A machine's terminals, as the machine lists them.
final class TerminalsController: UITableViewController {
    private let machine: Machine
    private var rows: [(handle: String, name: String, state: String)] = []
    private let note = Look.label("", color: Look.quiet)

    init(machine: Machine) {
        self.machine = machine
        super.init(style: .plain)
        title = machine.address
        refreshControl = UIRefreshControl()
        refreshControl?.addTarget(self, action: #selector(load), for: .valueChanged)
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        tableView.backgroundColor = Look.ground
        tableView.separatorColor = Look.quiet.withAlphaComponent(0.3)
        note.textAlignment = .center
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        load()
    }

    @objc private func load() {
        note.text = rows.isEmpty ? "Asking \(machine.address)…" : ""
        tableView.backgroundView = rows.isEmpty ? note : nil
        let machine = self.machine
        DispatchQueue.global(qos: .userInitiated).async {
            let reply: [String: Any]
            do {
                reply = askSSH(["ask": "terminals", "ssh": try machine.route()])
            } catch {
                reply = ["error": (error as? Failure)?.why ?? "\(error)"]
            }
            DispatchQueue.main.async { self.show(reply) }
        }
    }

    private func show(_ reply: [String: Any]) {
        refreshControl?.endRefreshing()
        let list = reply["list"] as? [String: Any]
        let listed = list?["terminals"] as? [[String: Any]] ?? []
        rows = listed.compactMap { row in
            guard let handle = row["handle"] as? String else { return nil }
            return (handle, row["name"] as? String ?? "(no name)", row["state"] as? String ?? "unknown")
        }
        if let why = reply["error"] {
            note.text = "\(why)"
        } else if list?["partial"] as? Bool == true {
            note.text = "The machine could not read all of its terminals."
        } else {
            note.text = rows.isEmpty ? "This machine has no terminals." : ""
        }
        // An error or a partial list is said even when rows are shown.
        if rows.isEmpty {
            tableView.backgroundView = note
            tableView.tableHeaderView = nil
        } else {
            tableView.backgroundView = nil
            note.frame.size = note.sizeThatFits(CGSize(width: tableView.bounds.width - 32, height: .infinity))
            note.frame.size.height += note.text?.isEmpty == false ? 24 : 0
            tableView.tableHeaderView = note.text?.isEmpty == false ? note : nil
        }
        tableView.reloadData()
    }

    override func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        rows.count
    }

    override func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        Look.cell(rows[indexPath.row].name, rows[indexPath.row].state)
    }

    override func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        let row = rows[indexPath.row]
        navigationController?.pushViewController(
            WatchController(machine: machine, handle: row.handle, name: row.name), animated: true)
    }
}

/// What the session thread and the screen share: the open session, and whether the
/// screen has gone.
private final class Shared: @unchecked Sendable {
    private let lock = NSLock()
    private var session: Session?
    private var gone = false

    var isGone: Bool {
        lock.lock()
        defer { lock.unlock() }
        return gone
    }

    func leave() {
        lock.lock()
        gone = true
        lock.unlock()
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
/// (docs/mobile-companion.md). Writing is a local draft in a native editor, so the
/// keyboard's dictation works as anywhere; Return in the editor, leaving or locking never
/// sends. "Send text" writes the draft to the terminal's input and "Return" is a tap of
/// its own: never both in one. Each is one submission with one receipt
/// (docs/input-receipts.md), one at a time, and none is ever sent again.
final class WatchController: UIViewController, UITextViewDelegate {
    private let machine: Machine
    private let handle: String
    private let status = Look.label("Connecting…", font: Look.mono, color: Look.quiet)
    private let outcome = Look.label("", color: Look.quiet)
    private let scroll = UIScrollView()
    private let draft = UITextView()
    private let send = UIButton(type: .system)
    private let enter = UIButton(type: .system)
    private let shared = Shared()
    private var connected = false
    private var controller = false
    /// The submission whose receipt has not come: its id and what it was.
    private var sending: (id: UInt64, text: String, isReturn: Bool)?
    /// A submission waiting for control to be granted.
    private var waiting: (text: String, isReturn: Bool)?
    /// A key waiting for control to be granted.
    private var waitingKey: (name: String, said: String)?
    /// The keys a phone keyboard lacks: what the button shows, the binding's name, how
    /// VoiceOver and the outcome line say it.
    private static let keys: [(shows: String, name: String, said: String)] = [
        ("⌃C", "interrupt", "Interrupt"), ("Tab", "tab", "Tab"), ("Esc", "escape", "Escape"),
        ("←", "left", "Left"), ("↓", "down", "Down"), ("↑", "up", "Up"), ("→", "right", "Right"),
    ]
    private var keyButtons: [UIButton] = []
    private let mic = UIButton(type: .system)
    private let dictation = Dictation()
    /// The draft as it was when listening began: what is heard is added after it.
    private var spokenAfter = ""

    init(machine: Machine, handle: String, name: String) {
        self.machine = machine
        self.handle = handle
        super.init(nibName: nil, bundle: nil)
        title = name
    }

    required init?(coder: NSCoder) { nil }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Look.ground
        scroll.indicatorStyle = .white
        scroll.keyboardDismissMode = .interactive
        draft.font = Look.body
        draft.textColor = Look.text
        draft.backgroundColor = Look.text.withAlphaComponent(0.08)
        draft.layer.cornerRadius = 6
        draft.isScrollEnabled = false
        draft.autocapitalizationType = .none
        draft.autocorrectionType = .no
        draft.smartQuotesType = .no
        draft.smartDashesType = .no
        draft.delegate = self
        draft.accessibilityLabel = "Draft for \(title ?? "the terminal") on \(machine.address)"
        send.setTitle("Send text", for: .normal)
        send.addTarget(self, action: #selector(sendText), for: .touchUpInside)
        enter.setTitle("Return ⏎", for: .normal)
        enter.accessibilityLabel = "Press Return in the terminal"
        enter.addTarget(self, action: #selector(pressReturn), for: .touchUpInside)
        mic.addTarget(self, action: #selector(toggleMic), for: .touchUpInside)
        let buttons = UIStackView(arrangedSubviews: [mic, send, enter])
        buttons.axis = .horizontal
        buttons.distribution = .fillEqually
        keyButtons = WatchController.keys.enumerated().map { index, key in
            let button = UIButton(type: .system)
            button.setTitle(key.shows, for: .normal)
            button.titleLabel?.font = Look.mono
            button.accessibilityLabel = "\(key.said) key"
            button.tag = index
            button.addTarget(self, action: #selector(pressKey(_:)), for: .touchUpInside)
            return button
        }
        let keyRow = UIStackView(arrangedSubviews: keyButtons)
        keyRow.axis = .horizontal
        keyRow.distribution = .fillEqually
        let composer = UIStackView(arrangedSubviews: [
            Look.label(
                "To \(title ?? "the terminal") on \(machine.address). Kept on this screen only.",
                font: UIFont.preferredFont(forTextStyle: .footnote), color: Look.quiet),
            keyRow, draft, buttons, outcome,
        ])
        composer.axis = .vertical
        composer.spacing = 8
        for part in [status, scroll, composer] as [UIView] {
            part.translatesAutoresizingMaskIntoConstraints = false
            view.addSubview(part)
        }
        NSLayoutConstraint.activate([
            status.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            status.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
            status.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 8),
            scroll.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: status.bottomAnchor, constant: 8),
            scroll.bottomAnchor.constraint(equalTo: composer.topAnchor, constant: -8),
            composer.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            composer.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
            composer.bottomAnchor.constraint(equalTo: view.keyboardLayoutGuide.topAnchor, constant: -8),
            draft.heightAnchor.constraint(greaterThanOrEqualToConstant: 40),
            draft.heightAnchor.constraint(lessThanOrEqualToConstant: 120),
        ])
        let terminal = TerminalView(
            frame: CGRect(x: 0, y: 0, width: 10, height: 10), font: Look.mono as CTFont,
            scale: UIScreen.main.scale)
        scroll.addSubview(terminal)
        NotificationCenter.default.addObserver(
            self, selector: #selector(giveControlBack), name: UIApplication.willResignActiveNotification, object: nil)
        refresh()
        watch(terminal.model)
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        dictation.stop()
        if isMovingFromParent { shared.leave() }
    }

    /// Leaving the app gives control back; the draft stays here, unsent.
    @objc private func giveControlBack() {
        dictation.stop()
        // Something still waiting for control is dropped: a grant that comes after the
        // person left must not send it.
        let waited = waiting != nil || waitingKey != nil
        if waited {
            outcome.text = "Not sent: you left Kajo before control was granted."
        }
        waiting = nil
        waitingKey = nil
        refresh()
        // Released also when control was only asked for: the grant may be on its way.
        guard controller || waited else { return }
        try? shared.act(["act": "release"])
    }

    private func refresh() {
        let free = connected && sending == nil && waiting == nil && waitingKey == nil
        send.isEnabled = free && !(draft.text ?? "").isEmpty
        enter.isEnabled = free
        // The host types nothing while a submission is outstanding, so neither do the keys.
        keyButtons.forEach { $0.isEnabled = free }
        // Speaking only fills the draft, so it needs no connection and no control.
        mic.setTitle(dictation.isListening ? "Stop ◼︎" : "Speak", for: .normal)
        mic.accessibilityLabel = dictation.isListening ? "Stop listening" : "Speak into the draft"
    }

    func textViewDidChange(_ textView: UITextView) {
        refresh()
    }

    @objc private func sendText() {
        let text = draft.text ?? ""
        // A line break in a draft is a Return in the terminal: said before it is sent.
        let breaks = text.filter { $0 == "\n" || $0 == "\r" }.count
        guard breaks > 0 else { return submit(text, isReturn: false) }
        let alert = UIAlertController(
            title: "This draft presses Return",
            message: "It has \(breaks) line break\(breaks == 1 ? "" : "s"). Each one presses Return in the "
                + "terminal, so a command in it runs as soon as it is sent.",
            preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(
            UIAlertAction(title: "Send as it is", style: .destructive) { _ in
                // The draft may have changed while the question was showing.
                if self.draft.text == text { self.submit(text, isReturn: false) }
            })
        present(alert, animated: true)
    }

    @objc private func pressReturn() {
        submit("\r", isReturn: true)
    }

    /// Speech goes into the draft and stays there: only Send or Return sends anything.
    @objc private func toggleMic() {
        if dictation.isListening {
            dictation.stop()
            outcome.text = "Stopped listening. Read the draft before you send it."
            return refresh()
        }
        spokenAfter = draft.text ?? ""
        outcome.text = "Listening on this phone only…"
        dictation.start(
            heard: { [weak self] text in
                guard let self else { return }
                let gap = self.spokenAfter.isEmpty || self.spokenAfter.hasSuffix(" ") ? "" : " "
                self.draft.text = self.spokenAfter + gap + text
                self.refresh()
            },
            ended: { [weak self] refusal in
                guard let self else { return }
                self.outcome.text = refusal?.why ?? "Stopped listening. Read the draft before you send it."
                self.refresh()
            })
        refresh()
    }

    @objc private func pressKey(_ button: UIButton) {
        let key = WatchController.keys[button.tag]
        guard connected, sending == nil, waiting == nil, waitingKey == nil else { return }
        if controller {
            type(key.name, said: key.said)
        } else {
            waitingKey = (key.name, key.said)
            outcome.text = "Asking for control…"
            do {
                try shared.act(["act": "control"])
            } catch {
                waitingKey = nil
                outcome.text = "Not sent: \((error as? Failure)?.why ?? "\(error)")"
            }
        }
        refresh()
    }

    /// A key has no receipt: the line says it was sent, never that it arrived.
    private func type(_ name: String, said: String) {
        do {
            try shared.act(["act": "key", "key": name])
            outcome.text = "\(said) key sent. Look at the terminal."
        } catch {
            outcome.text = "Not sent: \((error as? Failure)?.why ?? "\(error)")"
        }
    }

    /// One submission: as the controller at once, otherwise once control is granted.
    private func submit(_ text: String, isReturn: Bool) {
        guard connected, sending == nil, waiting == nil, waitingKey == nil, !text.isEmpty else { return }
        // What is heard after a send would land in the next draft unasked.
        dictation.stop()
        if controller {
            write(text, isReturn: isReturn)
        } else {
            waiting = (text, isReturn)
            outcome.text = "Asking for control…"
            do {
                try shared.act(["act": "control"])
            } catch {
                waiting = nil
                outcome.text = "Not sent: \((error as? Failure)?.why ?? "\(error)")"
            }
        }
        refresh()
    }

    private func write(_ text: String, isReturn: Bool) {
        let id = UInt64.random(in: 1...(1 << 53))
        do {
            // An error here means it was not sent; after this only its receipt speaks.
            try shared.act(["act": "submit", "id": id, "text": text])
            sending = (id, text, isReturn)
            outcome.text = "Sending…"
        } catch {
            outcome.text = "Not sent: \((error as? Failure)?.why ?? "\(error)")"
        }
        refresh()
    }

    /// An event from the session thread, on the main thread.
    private func take(_ event: [String: Any]) {
        switch event["event"] as? String {
        case "screen":
            connected = true
            let live = event["status"] as? String ?? ""
            status.text = "\(live == "live" ? "Live" : live) · \(controller ? "You have control" : "Read only")"
        case "role":
            controller = event["role"] as? String == "controller"
            // Granted while the app is not in front: given straight back.
            if controller, UIApplication.shared.applicationState != .active {
                try? shared.act(["act": "release"])
            }
            if controller, let next = waiting {
                waiting = nil
                write(next.text, isReturn: next.isReturn)
            }
            if controller, let key = waitingKey {
                waitingKey = nil
                type(key.name, said: key.said)
            }
            status.text = controller ? "Live · You have control" : "Live · Read only"
        case "refused":
            let why = "\(event["why"] ?? "no reason given")"
            let reason = why.contains("controller busy") ? "Another device has control." : "The host refused: \(why)."
            if waitingKey != nil {
                waitingKey = nil
                outcome.text = "\(reason) The key was not sent."
            } else if waiting != nil {
                waiting = nil
                outcome.text = "\(reason) Your draft was not sent."
            } else {
                outcome.text = reason
            }
        case "receipt":
            guard let sent = sending else { break }
            sending = nil
            let what = sent.isReturn ? "The Return key" : "Your text"
            switch event["state"] as? String {
            case "written":
                outcome.text = "\(what) reached the terminal."
                if !sent.isReturn, draft.text == sent.text { draft.text = "" }
            case "partly-written":
                outcome.text =
                    "Only \(event["written"] ?? "part") of \(event["of"] ?? "it") bytes were written. "
                    + "Look at the command line; the rest is not sent again."
            case "may-have-been-sent":
                outcome.text =
                    "May have been sent: \(sent.isReturn ? "Return" : "“\(sent.text)”"). "
                    + "Look at the terminal; it is not sent again."
                if !sent.isReturn, draft.text == sent.text { draft.text = "" }
            case "busy":
                outcome.text = "Not sent: another submission to this terminal is still outstanding."
            case "duplicate":
                outcome.text = "Not sent again. Look at the terminal."
            default:
                outcome.text = "Not sent: \(event["why"] ?? "the host refused it")."
            }
        case "disconnected":
            connected = false
            controller = false
            waiting = nil
            waitingKey = nil
            status.text = "Disconnected: \(event["why"] ?? "the connection ended")"
            if let sent = sending {
                sending = nil
                outcome.text =
                    "May have been sent: \(sent.isReturn ? "Return" : "“\(sent.text)”"). It is not sent again."
            } else if !(draft.text ?? "").isEmpty {
                outcome.text = "Offline · Draft not sent."
            }
        case "failed":
            status.text = "\(event["why"] ?? "Could not connect.")"
        default:
            break
        }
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
                    tell(["event": "screen", "status": event["status"] ?? ""])
                } else if kind != "none" {
                    tell(event)
                }
                if kind == "disconnected" { return }
            }
        }
    }
}
