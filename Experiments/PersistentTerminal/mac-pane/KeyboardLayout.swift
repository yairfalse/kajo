import Carbon

/// What the keys of a keyboard layout type, asked without changing the one in use.
struct KeyboardLayout {
    private let data: Data

    init?(_ source: TISInputSource) {
        guard let raw = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) else { return nil }
        data = Unmanaged<CFData>.fromOpaque(raw).takeUnretainedValue() as Data
    }

    static var current: KeyboardLayout? {
        TISCopyCurrentKeyboardLayoutInputSource().flatMap { KeyboardLayout($0.takeRetainedValue()) }
    }

    /// Option with this dead key is the only way to an ASCII character, as Option-N is to ~
    /// on a German layout. On a US one it makes an accent, and ~ has a key.
    func needsOption(_ key: UInt16, shift: Bool) -> Bool {
        guard let wanted = alone(key, optionKey | (shift ? shiftKey : 0)), wanted.dead,
              let ascii = wanted.text.utf8.first, wanted.text.utf8.count == 1, (33..<127).contains(ascii) else { return false }
        return !(0..<UInt16(128)).contains { key in
            [0, shiftKey].contains { alone(key, $0)?.text == wanted.text }
        }
    }

    /// The text of one key press, of a dead key with a space after it.
    private func alone(_ key: UInt16, _ modifiers: Int) -> (text: String, dead: Bool)? {
        data.withUnsafeBytes { bytes in
            guard let layout = bytes.bindMemory(to: UCKeyboardLayout.self).baseAddress else { return nil }
            var state: UInt32 = 0
            func press(_ key: Int, _ modifiers: Int) -> String {
                var units = [UniChar](repeating: 0, count: 8), count = 0
                let status = UCKeyTranslate(layout, UInt16(key), UInt16(kUCKeyActionDown), UInt32(modifiers >> 8),
                                            UInt32(LMGetKbdType()), 0, &state, units.count, &count, &units)
                return status == noErr ? String(decoding: units[..<count], as: UTF16.self) : ""
            }
            let text = press(Int(key), modifiers)
            return state == 0 ? (text, false) : (press(kVK_Space, 0), true)
        }
    }
}
