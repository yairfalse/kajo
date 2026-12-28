// Kajo's phone app starts here: the machines this phone knows (docs/remote-access.md,
// slice 1).
//
// A machine is added by its address (AddMachine.swift). Before it is saved, the app asks
// it for its key and the person confirms the fingerprint; from then on only that key is
// accepted. A saved machine lists its terminals (Terminals.swift); one of them is
// watched, and written to from a draft (Watch.swift). The screens are made of the parts
// in Look.swift. They draw and ask; what they reach a machine with is in SSH.swift. Text
// from a host is shown as text and nothing else.
import UIKit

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
