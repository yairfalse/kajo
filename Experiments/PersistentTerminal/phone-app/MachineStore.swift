import Foundation

/// A machine this phone may reach. Nothing here is secret. Addresses are canonicalized
/// by `MachineStore` at every storage and comparison boundary.
struct Machine: Codable, Equatable {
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
}

extension MachineStoreError: LocalizedError {
    var errorDescription: String? {
        switch self {
        case .unreadable(let why): return "Saved machine data is unreadable: \(why)"
        case .invalidAddress(let why): return "Invalid machine address: \(why)"
        case .saveFailed(let why): return "Could not save machine data: \(why)"
        }
    }
}

/// The machine rules, independent of UIKit and of the particular defaults backend.
/// Every read canonicalizes legacy addresses; every write canonicalizes before encoding.
/// A malformed record or a failed write is thrown, never treated as an empty store.
struct MachineStore {
    static let machinesKey = "machines"
    static let lastTerminalKey = "last-terminal"

    private let read: (String) -> Data?
    private let store: (String, Data?) throws -> Void
    private let canonicalize: (String) throws -> String

    init(
        read: @escaping (String) -> Data?,
        store: @escaping (String, Data?) throws -> Void,
        canonicalize: @escaping (String) throws -> String
    ) {
        self.read = read
        self.store = store
        self.canonicalize = canonicalize
    }

    init(defaults: UserDefaults = .standard, canonicalize: @escaping (String) throws -> String) {
        self.init(
            read: { defaults.data(forKey: $0) },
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
                    guard defaults.data(forKey: key) == nil else {
                        throw MachineStoreError.saveFailed(key)
                    }
                }
            },
            canonicalize: canonicalize
        )
    }

    private func decode<T: Decodable>(_ type: T.Type, key: String) throws -> T? {
        guard let data = read(key) else { return nil }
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
        return try machines.map { try canonicalStoredMachine($0) }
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

    /// Forget the machine, not just one login: no other user may retain its old key.
    func forget(_ machine: Machine) throws {
        let machine = try canonicalMachine(machine)
        let last = try decode(LastTerminal.self, key: Self.lastTerminalKey)
        var clearLast = false
        if let last {
            do {
                let lastAddress = try canonicalize(last.address)
                clearLast = lastAddress == machine.address
            } catch {
                throw MachineStoreError.unreadable("\(Self.lastTerminalKey): \(error)")
            }
        }
        let remaining = try all().filter { $0.address != machine.address }
        try save(remaining)
        if clearLast { try remove(key: Self.lastTerminalKey) }
    }

    /// The last terminal and its machine, while that machine is still known.
    func last() throws -> (last: LastTerminal, machine: Machine)? {
        guard let decoded = try decode(LastTerminal.self, key: Self.lastTerminalKey) else { return nil }
        var last = decoded
        do {
            last.address = try canonicalize(last.address)
        } catch {
            throw MachineStoreError.unreadable("\(Self.lastTerminalKey): \(error)")
        }
        let machines = try all()
        guard let machine = machines.first(where: {
            $0.address == last.address && $0.user == last.user
        }) else { return nil }
        return (last, machine)
    }

    func keepLast(_ machine: Machine, handle: String, name: String) throws {
        let machine = try canonicalMachine(machine)
        try write(
            LastTerminal(
                address: machine.address, user: machine.user, handle: handle, name: name, at: Date()
            ),
            key: Self.lastTerminalKey
        )
    }
}
