import AppKit
import SwiftTerm
import SwiftUI

extension TerminalTheme {
    var label: String {
        switch self {
        case .kajo: "Kajo"
        case .light: "Light"
        case .dark: "Dark"
        }
    }

    var background: NSColor {
        switch self {
        case .kajo: InstrumentStyle.field
        case .light: Self.color(0xF8F6F0)
        case .dark: Self.color(0x171717)
        }
    }

    private static func color(_ rgb: UInt32) -> NSColor {
        NSColor(srgbRed: CGFloat((rgb >> 16) & 255) / 255,
                green: CGFloat((rgb >> 8) & 255) / 255,
                blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    @MainActor
    func apply(to terminal: MountedTerminal) {
        if case .kajo = self {
            let font = terminal.font
            InstrumentStyle.apply(to: terminal)
            terminal.font = font
            return
        }
        let light = self == .light
        let text = light ? Self.color(0x171717) : Self.color(0xEAEAEA)
        terminal.nativeBackgroundColor = background
        terminal.nativeForegroundColor = text
        terminal.caretColor = text
        terminal.caretTextColor = background
        terminal.selectedTextBackgroundColor = Self.color(light ? 0xC7D7ED : 0x384F70)
        terminal.selectedTextForegroundColor = text
        let colors: [UInt32] = light
            ? [0x212121, 0x9A272C, 0x376315, 0x785900, 0x204BA8, 0x793F83, 0x00676D, 0x535353,
               0x626262, 0xA3292F, 0x42682B, 0x795626, 0x205AA2, 0x894584, 0x016B68, 0x414141]
            : [0x282828, 0xE87979, 0xA9C87E, 0xE1C16E, 0x8AB4F8, 0xC89ADC, 0x7AC4BF, 0xCCCCCC,
               0x818181, 0xFF9898, 0xBCDB99, 0xF3D690, 0xA8C8FF, 0xE0B7F3, 0x9AE0DA, 0xFFFFFF]
        terminal.installColors(colors.map {
            SwiftTerm.Color(red: UInt16(($0 >> 16) & 255) * 257,
                            green: UInt16(($0 >> 8) & 255) * 257,
                            blue: UInt16($0 & 255) * 257)
        })
    }
}

extension TerminalPreferences {
    @MainActor
    func font(at size: CGFloat) -> NSFont {
        if let family = fontFamily {
            let font = NSFont(name: family, size: size)
                ?? NSFontManager.shared.font(withFamily: family, traits: .fixedPitchFontMask, weight: 5, size: size)
            if let font, font.isFixedPitch { return font }
        }
        return NSFont(name: "JetBrainsMono-Regular", size: size)
            ?? NSFont(name: "Menlo-Regular", size: size)
            ?? NSFont.monospacedSystemFont(ofSize: size, weight: .regular)
    }
}

struct TerminalSettings: View {
    let apply: (TerminalPreferences) -> Void
    @Environment(\.dismiss) private var dismiss
    @StateObject private var state = Draft()

    private final class Draft: ObservableObject {
        @Published var font = ""
        @Published var size = ""
        @Published var theme = TerminalTheme.kajo
        @Published var scrollback = ""
        @Published var shell = ""
        @Published var working = true
        @Published var loaded = false
        @Published var error: String?
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Terminal Settings").font(.title2.bold())
            Form {
                TextField("Monospace font", text: $state.font, prompt: Text("Automatic"))
                TextField("Font size (pt)", text: $state.size)
                Picker("Color theme", selection: $state.theme) {
                    ForEach([TerminalTheme.kajo, .light, .dark], id: \.self) { Text($0.label).tag($0) }
                }
                TextField("Scrollback lines", text: $state.scrollback)
                TextField("Shell executable", text: $state.shell, prompt: Text("Use the default shell"))
            }.disabled(!state.loaded || state.working)
            Text("Appearance updates open panes. Unavailable fonts fall back to Automatic. Reducing scrollback can discard older lines; the shell path applies only to new shells.")
                .font(.callout).foregroundStyle(.secondary)
            if let error = state.error {
                Label(error, systemImage: "exclamationmark.triangle")
                    .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            }
            HStack {
                Button("Reload from Disk", action: reload).disabled(state.working)
                Button("Open Settings File", action: openFile).disabled(state.working)
                Spacer()
                if state.working { ProgressView().controlSize(.small) }
                Button("Close") { dismiss() }.keyboardShortcut(.cancelAction).disabled(state.working)
                Button("Save", action: save).keyboardShortcut(.defaultAction).disabled(!state.loaded || state.working)
            }
        }
        .padding(20).frame(width: 535)
        .interactiveDismissDisabled(state.working)
        .task { reload() }
    }

    private func reload() {
        state.working = true
        state.error = nil
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try TerminalPreferences.load() }
            DispatchQueue.main.async {
                state.working = false
                switch result {
                case let .success(settings):
                    state.font = settings.fontFamily ?? ""
                    state.size = String(settings.fontSize)
                    state.theme = settings.theme
                    state.scrollback = String(settings.scrollbackLines)
                    state.shell = settings.shell ?? ""
                    state.loaded = true
                    apply(settings)
                case let .failure(failure):
                    state.loaded = false
                    state.error = failure.localizedDescription
                }
            }
        }
    }

    private func save() {
        guard let points = Double(state.size.trimmingCharacters(in: .whitespaces)), points.isFinite,
              let lines = UInt32(state.scrollback.trimmingCharacters(in: .whitespaces)) else {
            state.error = "Enter a valid font size and a whole number of scrollback lines."
            return
        }
        let settings = TerminalPreferences(fontFamily: state.font.isEmpty ? nil : state.font, fontSize: points,
                                            theme: state.theme, scrollbackLines: lines,
                                            shell: state.shell.isEmpty ? nil : state.shell)
        state.working = true
        state.error = nil
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try settings.save() }
            DispatchQueue.main.async {
                state.working = false
                switch result {
                case .success: apply(settings); dismiss()
                case let .failure(failure): state.error = failure.localizedDescription
                }
            }
        }
    }

    private func openFile() {
        do {
            let directory = try LocalTransport.directory()
            let file = directory.appendingPathComponent("preferences.json")
            guard FileManager.default.fileExists(atPath: file.path) else {
                throw KajoError("There is no settings file yet. Save settings to create one.")
            }
            if !NSWorkspace.shared.open(file) { throw KajoError("Could not open the Kajo settings file.") }
        } catch { state.error = error.localizedDescription }
    }
}
