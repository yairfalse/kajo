import Foundation

/// A machine this phone may reach. Nothing here is secret. Addresses are canonicalized
/// by `MachineStore` at every storage and comparison boundary.
struct Machine: Codable, Hashable {
    var address: String
    var user: String
    /// The machine's key as the person confirmed it; the only one accepted.
    var hostKey: String
}

/// The terminal this phone looked at last, to open again in one tap. Nothing secret.
struct LastTerminal: Codable, Equatable {
    var address: String
    var user: String
    var handle: String
    var name: String
    var at: Date
}

enum MachineStoreError: Error, Equatable {
    case unreadable(String)
    case invalidAddress(String)
    case saveFailed(String)
    case machineChanged
}

extension MachineStoreError: LocalizedError {
    var errorDescription: String? {
        switch self {
        case .unreadable(let why): return "Saved machine data is unreadable: \(why)"
        case .invalidAddress(let why): return "Invalid machine address: \(why)"
        case .saveFailed(let why): return "Could not save machine data: \(why)"
        case .machineChanged: return "The saved machine changed."
        }
    }
}

/// One visit spans all automatic reattachments of a watch controller.
struct ShortcutVisit {
    private var finished = false
    private var retryAfter: TimeInterval?
    private var checkedCatalog: Data?
    private(set) var error: Error?

    mutating func reconnecting() {
        retryAfter = nil
    }

    mutating func record(
        in store: MachineStore, machine: Machine, handle: String, name: String,
        now: @autoclosure () -> TimeInterval = ProcessInfo.processInfo.systemUptime
    ) {
        guard !finished else { return }
        let waiting = retryAfter.map { now() < $0 } ?? false
        do {
            if waiting {
                // Back off writes, not revocation. Recheck the login only
                // when the stored list changes, not on every painted row.
                let data = try store.machineData()
                if data == nil || data != checkedCatalog {
                    _ = try store.savedMachine(machine)
                    checkedCatalog = data
                }
                return
            }
            try store.keepLast(machine, handle: handle, name: name)
            error = nil
            checkedCatalog = nil
            finished = true
        } catch MachineStoreError.machineChanged {
            // A forgotten or replaced login cannot become this visit again.
            error = MachineStoreError.machineChanged
            finished = true
        } catch {
            // Retry once on the next usable frame. A busy terminal must not
            // drive defaults writes at frame rate during a prolonged outage.
            if !waiting && self.error != nil { retryAfter = now() + 15 }
            self.error = error
        }
    }
}

/// The machine rules, independent of UIKit and of the particular defaults backend.
/// Every read canonicalizes legacy addresses; every write canonicalizes before encoding.
/// A malformed record or a failed write is thrown, never treated as an empty store.
struct MachineStore {
    static let machinesKey = "machines"
    static let lastTerminalKey = "last-terminal"
    static let seenKey = "seen-terminals"
    static let typeKey = "terminal-type"

    private let read: (String) throws -> Data?
    private let store: (String, Data?) throws -> Void
    private let canonicalize: (String) throws -> String

    init(
        read: @escaping (String) throws -> Data?,
        store: @escaping (String, Data?) throws -> Void,
        canonicalize: @escaping (String) throws -> String
    ) {
        self.read = read
        self.store = store
        self.canonicalize = canonicalize
    }

    init(defaults: UserDefaults = .standard, canonicalize: @escaping (String) throws -> String) {
        self.init(
            read: { key in
                guard let value = defaults.object(forKey: key) else { return nil }
                guard let data = value as? Data else { throw MachineStoreError.unreadable(key) }
                return data
            },
            store: { key, data in
                // `UserDefaults.set` cannot throw. Verify the exact value came back
                // instead of treating an encoding or backend failure as success.
                if let data {
                    defaults.set(data, forKey: key)
                    guard defaults.data(forKey: key) == data else {
                        throw MachineStoreError.saveFailed(key)
                    }
                } else {
                    defaults.removeObject(forKey: key)
                    guard defaults.object(forKey: key) == nil else {
                        throw MachineStoreError.saveFailed(key)
                    }
                }
            },
            canonicalize: canonicalize
        )
    }

    /// The size of a terminal's type, or `usual` until the person set one. One that cannot be
    /// read is nothing to stop for: it is set again with two fingers.
    func typeSize(usual: CGFloat) -> TypeSize {
        TypeSize((try? decode(CGFloat.self, key: Self.typeKey)) ?? usual)
    }

    func keep(_ size: TypeSize) throws { try write(size.points, key: Self.typeKey) }

    private func decode<T: Decodable>(_ type: T.Type, key: String) throws -> T? {
        guard let data = try read(key) else { return nil }
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw MachineStoreError.unreadable("\(key): \(error)")
        }
    }

    private func write<T: Encodable>(_ value: T, key: String) throws {
        do {
            let data = try JSONEncoder().encode(value)
            try store(key, data)
        } catch let error as MachineStoreError {
            throw error
        } catch {
            throw MachineStoreError.saveFailed("\(key): \(error)")
        }
    }

    private func remove(key: String) throws {
        do {
            try store(key, nil)
        } catch let error as MachineStoreError {
            throw error
        } catch {
            throw MachineStoreError.saveFailed("\(key): \(error)")
        }
    }

    private func canonicalMachine(_ machine: Machine) throws -> Machine {
        var machine = machine
        do {
            machine.address = try canonicalize(machine.address)
        } catch {
            throw MachineStoreError.invalidAddress("\(error)")
        }
        return machine
    }

    private func canonicalStoredMachine(_ machine: Machine) throws -> Machine {
        do {
            return try canonicalMachine(machine)
        } catch {
            throw MachineStoreError.unreadable("\(Self.machinesKey): \(error)")
        }
    }

    /// All saved machines, or an error. Missing data alone means an empty store.
    func all() throws -> [Machine] {
        guard let machines = try decode([Machine].self, key: Self.machinesKey) else { return [] }
        var seen = Set<Machine>()
        return try machines.map { try canonicalStoredMachine($0) }.filter { seen.insert($0).inserted }
    }

    /// Keep conflicting records for the replacement comparison, never for opening.
    /// A disagreement affects the host, even if the two logins differ.
    struct Catalog {
        let machines: [Machine]
        let conflicts: [String]
    }

    func catalog() throws -> Catalog {
        let machines = try all()
        var keys: [String: String] = [:]
        var conflicts = Set<String>()
        for machine in machines {
            if let key = keys.updateValue(machine.hostKey, forKey: machine.address), key != machine.hostKey {
                conflicts.insert(machine.address)
            }
        }
        return Catalog(machines: machines.filter { !conflicts.contains($0.address) }, conflicts: conflicts.sorted())
    }

    /// Save only after every address and the complete encoding have succeeded.
    func save(_ machines: [Machine]) throws {
        let machines = try machines.map { try canonicalMachine($0) }
        try write(machines, key: Self.machinesKey)
    }

    /// Whether any user of this canonical machine has a different pinned host key.
    func keyChanged(for offered: Machine) throws -> Bool {
        let offered = try canonicalMachine(offered)
        return try all().contains {
            $0.address == offered.address && $0.hostKey != offered.hostKey
        }
    }

    /// Pin one user and make the host key machine-wide. Other users keep their login,
    /// but receive the replacement key too; duplicate entries for the offered user collapse.
    func pin(_ offered: Machine) throws {
        let offered = try canonicalMachine(offered)
        var machines = try all()
        var found = false
        var index = 0
        while index < machines.count {
            guard machines[index].address == offered.address else {
                index += 1
                continue
            }
            if machines[index].user == offered.user {
                if found {
                    machines.remove(at: index)
                    continue
                }
                machines[index] = offered
                found = true
            } else {
                machines[index].hostKey = offered.hostKey
            }
            index += 1
        }
        if !found { machines.append(offered) }
        try save(machines)
    }

    /// The last list a machine gave, to show while it is out of reach.
    private struct Remembered: Codable {
        var machine: Machine
        var seen: Seen
    }

    /// What is remembered. It is only a copy of what machines said, so one that cannot be
    /// read is no error: the machines are asked again.
    private func remembered() -> [Remembered] {
        ((try? decode([Remembered].self, key: Self.seenKey)) ?? nil) ?? []
    }

    func seen(_ machine: Machine) -> Seen? {
        remembered().first { $0.machine == machine }?.seen
    }

    /// Remembers the machine's list, and drops those of machines no longer saved.
    func keepSeen(_ seen: Seen, of machine: Machine) throws {
        let saved = try catalog().machines
        guard saved.contains(machine) else { return }
        let others = remembered().filter { $0.machine != machine && saved.contains($0.machine) }
        try write(others + [Remembered(machine: machine, seen: seen)], key: Self.seenKey)
    }

    /// Forget the machine, not just one login: no other user may retain its old key.
    func forget(_ machine: Machine) throws {
        let machine = try canonicalMachine(machine)
        // Names and folders from the machine go before the machine does.
        if try read(Self.seenKey) != nil {
            let others = remembered().filter { $0.machine.address != machine.address }
            others.isEmpty ? try remove(key: Self.seenKey) : try write(others, key: Self.seenKey)
        }
        let remaining = try all().filter { $0.address != machine.address }
        let last: LastTerminal?
        do {
            last = try recent()
        } catch MachineStoreError.unreadable {
            // A broken convenience shortcut must not prevent forgetting a login.
            try clearLast()
            return try save(remaining)
        }
        guard let last, last.address == machine.address else { return try save(remaining) }
        // Clear first so a failure cannot leave a shortcut that revives on re-add.
        // Restore it only if the failed list write actually left the login in place.
        try clearLast()
        do {
            try save(remaining)
        } catch {
            if try all().contains(where: { $0.address == last.address && $0.user == last.user }) {
                try write(last, key: Self.lastTerminalKey)
            }
            throw error
        }
    }

    func clearLast() throws {
        try remove(key: Self.lastTerminalKey)
    }

    private func recent() throws -> LastTerminal? {
        guard let decoded = try decode(LastTerminal.self, key: Self.lastTerminalKey) else { return nil }
        var last = decoded
        do {
            last.address = try canonicalize(last.address)
        } catch {
            throw MachineStoreError.unreadable("\(Self.lastTerminalKey): \(error)")
        }
        return last
    }

    /// The last terminal and its machine, while that machine is still unambiguous.
    func last(in known: Catalog? = nil) throws -> (last: LastTerminal, machine: Machine)? {
        guard let last = try recent() else { return nil }
        let known = try known ?? catalog()
        guard let machine = known.machines.first(where: {
            $0.address == last.address && $0.user == last.user
        }) else { return nil }
        return (last, machine)
    }

    fileprivate func machineData() throws -> Data? {
        try read(Self.machinesKey)
    }

    fileprivate func savedMachine(_ machine: Machine) throws -> Machine {
        let machine = try canonicalMachine(machine)
        // A screen queued before a login was forgotten or replaced is not
        // evidence that the route is still one of the phone's saved machines.
        guard try catalog().machines.contains(machine) else {
            throw MachineStoreError.machineChanged
        }
        return machine
    }

    func keepLast(_ machine: Machine, handle: String, name: String) throws {
        let machine = try savedMachine(machine)
        try write(
            LastTerminal(
                address: machine.address, user: machine.user, handle: handle, name: name, at: Date()
            ),
            key: Self.lastTerminalKey
        )
    }
}
