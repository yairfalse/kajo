// How this phone reaches a machine: the questions it asks the binding about SSH, its own
// key, the route to a machine, and the store that checks addresses with the binding.
//
// The phone has one key of its own, made here and kept in the Keychain; a machine lets
// it in once its public line is in that machine's authorized_keys. The binding owns
// address and key decisions; MachineStore owns saved identity and pin rules.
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
func machineStore(defaults: UserDefaults = .standard) -> MachineStore {
    MachineStore(defaults: defaults) { typed in
        let reply = askSSH(["ask": "address", "typed": typed])
        guard let address = reply["address"] as? String else {
            throw MachineStoreError.invalidAddress(
                Listing.plain("\(reply["error"] ?? "The address was rejected.")", most: 300))
        }
        return address
    }
}

func machineStoreMessage(_ error: Error) -> String {
    Listing.plain("Machine storage: \(error)", most: 300)
}
