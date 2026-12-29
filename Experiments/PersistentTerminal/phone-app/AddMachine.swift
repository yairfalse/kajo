import UIKit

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
        guard !authorized.isEmpty else {
            let why = line.text
            status.text = "Nothing to copy: \(why.isEmpty ? "this phone's key is not ready yet." : why)"
            return refresh()
        }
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
