// Kajo's phone app: the machines this phone knows (docs/remote-access.md, slice 1).
//
// A machine is added by its address. The phone has one key of its own, made here and
// kept in the Keychain; a machine lets it in once its public line is in that machine's
// authorized_keys. Before a machine is saved, the app asks it for its key and the
// person confirms the fingerprint; from then on only that key is accepted. A saved
// machine lists its terminals, and one of them can be watched, read only.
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
        let alert = UIAlertController(
            title: "Is this your machine?",
            message: "\(machine.address) offers the key\n\n\(fingerprint)\n\n"
                + "On the machine, ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub prints its own. "
                + "Pin it only if they are the same.",
            preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "Cancel", style: .cancel))
        alert.addAction(
            UIAlertAction(title: "Pin this key", style: .default) { _ in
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

/// One terminal, watched: the host's screen as it is, read only. Host columns are kept
/// and panned, not resized (docs/mobile-companion.md).
final class WatchController: UIViewController {
    private let machine: Machine
    private let handle: String
    private let status = Look.label("Connecting…", font: Look.mono, color: Look.quiet)
    private let scroll = UIScrollView()
    private var terminal: TerminalView?
    /// Set when the screen goes away; the watching thread ends and closes its session.
    private let gone = Gone()

    private final class Gone: @unchecked Sendable {
        private let lock = NSLock()
        private var value = false
        var isSet: Bool {
            lock.lock()
            defer { lock.unlock() }
            return value
        }
        func set() {
            lock.lock()
            value = true
            lock.unlock()
        }
    }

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
        status.translatesAutoresizingMaskIntoConstraints = false
        scroll.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(status)
        view.addSubview(scroll)
        NSLayoutConstraint.activate([
            status.leadingAnchor.constraint(equalTo: view.layoutMarginsGuide.leadingAnchor),
            status.trailingAnchor.constraint(equalTo: view.layoutMarginsGuide.trailingAnchor),
            status.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 8),
            scroll.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: status.bottomAnchor, constant: 8),
            scroll.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor),
        ])
        let terminal = TerminalView(
            frame: CGRect(x: 0, y: 0, width: 10, height: 10), font: Look.mono as CTFont,
            scale: view.window?.screen.scale ?? UIScreen.main.scale)
        scroll.addSubview(terminal)
        self.terminal = terminal
        watch(terminal.model)
    }

    override func viewDidDisappear(_ animated: Bool) {
        super.viewDidDisappear(animated)
        if isMovingFromParent { gone.set() }
    }

    private func say(_ text: String) {
        DispatchQueue.main.async { self.status.text = text }
    }

    /// Attaches on a thread of its own and shows each screen as it arrives.
    private func watch(_ model: ScreenModel) {
        let (machine, handle, gone) = (self.machine, self.handle, self.gone)
        Thread.detachNewThread { [weak self] in
            let session: Session
            do {
                session = try Session(handle: handle, route: ["ssh": try machine.route()])
            } catch {
                self?.say((error as? Failure)?.why ?? "\(error)")
                return
            }
            while !gone.isSet {
                let event = session.next(500)
                switch event["event"] as? String {
                case "screen":
                    model.show(event, decoded: session.decoded)
                    let live = event["status"] as? String ?? ""
                    self?.say(live == "live" ? "Live · Read only" : "\(live) · Read only")
                case "disconnected":
                    self?.say("Disconnected: \(event["why"] ?? "the connection ended")")
                    return
                default:
                    break
                }
            }
        }
    }
}
