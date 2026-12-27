import AppKit
import SwiftTerm
import SwiftUI

extension TerminalTheme {
    var label: String {
        switch self {
        case .kajo: "Kajo Ink"
        case .light: "Kajo Paper"
        case .dark: "Neutral Dark"
        }
    }
}

extension TerminalPreferences {
    var background: NSColor { NSColor(rgb: CorePalette.resolve(self).background) }

    @MainActor
    func applyCursor(to terminal: MountedTerminal) {
        // The preference picks a shape; Reduce Motion decides whether it blinks.
        let steady = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
        switch cursor {
        case .system, .block: terminal.setCursorStyle(steady ? .steadyBlock : .blinkBlock)
        case .bar: terminal.setCursorStyle(steady ? .steadyBar : .blinkBar)
        case .underline: terminal.setCursorStyle(steady ? .steadyUnderline : .blinkUnderline)
        }
    }

    @MainActor
    func font(at size: CGFloat) -> NSFont {
        if let family = fontFamily {
            let font = NSFont(name: family, size: size)
                ?? NSFontManager.shared.font(withFamily: family, traits: .fixedPitchFontMask, weight: 5, size: size)
            if let font, font.isFixedPitch { return font }
        }
        return InstrumentStyle.defaultFont(size: size)
    }
}

struct TerminalSettings: View {
    let apply: (TerminalPreferences) -> Void
    @Environment(\.dismiss) private var dismiss
    @StateObject private var state = Draft()

    private final class Draft: ObservableObject {
        @Published var font = ""
        @Published var installedFonts: [String] = []
        @Published var size = ""
        @Published var spacing = ""
        @Published var theme = TerminalTheme.kajo
        @Published var cursor = TerminalCursor.system
        @Published var colors: TerminalColors?
        @Published var scrollback = ""
        @Published var shell = ""
        @Published var working = true
        @Published var loaded = false
        @Published var error: String?
        /// The settings on disk; Close restores them after a preview.
        var saved: TerminalPreferences?
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack {
                Text("Terminal Settings").font(.title2.bold())
                Spacer()
                Button("Reset to Defaults") { show(.defaults) }.disabled(!state.loaded || state.working)
            }
            Form {
                HStack {
                    TextField("Monospace font", text: $state.font, prompt: Text("Automatic"))
                    Menu("Choose Font") {
                        Button("Automatic") { state.font = "" }
                        if !state.installedFonts.isEmpty {
                            Divider()
                            ForEach(state.installedFonts, id: \.self) { name in
                                Button(name) { state.font = name }
                            }
                        }
                    }.fixedSize()
                }
                TextField("Font size (pt)", text: $state.size)
                TextField("Line spacing (×)", text: $state.spacing)
                Picker("Color theme", selection: $state.theme) {
                    ForEach([TerminalTheme.kajo, .light, .dark], id: \.self) { Text($0.label).tag($0) }
                }
                Picker("Cursor", selection: $state.cursor) {
                    Text("System").tag(TerminalCursor.system)
                    Text("Block").tag(TerminalCursor.block)
                    Text("Bar").tag(TerminalCursor.bar)
                    Text("Underline").tag(TerminalCursor.underline)
                }
                TextField("Scrollback lines", text: $state.scrollback)
                TextField("Shell executable", text: $state.shell, prompt: Text("Use the default shell"))
            }.disabled(!state.loaded || state.working)
                .onChange(of: state.theme) { preview() }
                .onChange(of: state.cursor) { preview() }
                .onChange(of: state.font) { preview() }
                .onChange(of: state.size) { preview() }
                .onChange(of: state.spacing) { preview() }
            if state.colors != nil {
                Text("Custom colors from the settings file override this preset.").foregroundStyle(.secondary)
            }
            Text("Open panes preview appearance as you change it; Close restores the saved look. Unavailable fonts fall back to Automatic. Reducing scrollback can discard older lines; the shell path applies only to new shells.")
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
                Button("Close", action: close).keyboardShortcut(.cancelAction).disabled(state.working)
                Button("Save", action: save).keyboardShortcut(.defaultAction).disabled(!state.loaded || state.working)
            }
        }
        .padding(20).frame(width: 535)
        .interactiveDismissDisabled(state.working)
        .onExitCommand(perform: close)
        .task {
            reload()
            let manager = NSFontManager.shared
            state.installedFonts = manager.availableFontFamilies.filter { family in
                manager.font(withFamily: family, traits: .fixedPitchFontMask, weight: 5, size: 13)?
                    .isFixedPitch == true
            }.sorted { $0.localizedStandardCompare($1) == .orderedAscending }
        }
    }

    private func show(_ settings: TerminalPreferences) {
        state.font = settings.fontFamily ?? ""
        state.size = String(settings.fontSize)
        state.spacing = String(settings.lineSpacing)
        state.theme = settings.theme
        state.cursor = settings.cursor
        state.colors = settings.colors
        state.scrollback = String(settings.scrollbackLines)
        state.shell = settings.shell ?? ""
        state.error = nil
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
                    show(settings)
                    state.saved = settings
                    state.loaded = true
                    apply(settings)
                case let .failure(failure):
                    state.loaded = false
                    state.error = failure.localizedDescription
                }
            }
        }
    }

    /// The draft as settings, or nil while a number field is incomplete.
    private var draft: TerminalPreferences? {
        guard let points = Double(state.size.trimmingCharacters(in: .whitespaces)), points.isFinite,
              let spacing = Double(state.spacing.trimmingCharacters(in: .whitespaces)), spacing.isFinite,
              let lines = UInt32(state.scrollback.trimmingCharacters(in: .whitespaces)) else { return nil }
        return TerminalPreferences(fontFamily: state.font.isEmpty ? nil : state.font, fontSize: points,
                                   theme: state.theme, scrollbackLines: lines,
                                   shell: state.shell.isEmpty ? nil : state.shell,
                                   cursor: state.cursor, colors: state.colors, lineSpacing: spacing)
    }

    /// Show appearance changes on open panes without saving them. Scrollback
    /// is left alone because shrinking it can discard lines.
    private func preview() {
        guard state.loaded, !state.working, var settings = draft,
              (8...48).contains(settings.fontSize), (1...1.5).contains(settings.lineSpacing) else { return }
        if let saved = state.saved {
            settings.scrollbackLines = saved.scrollbackLines
            settings.shell = saved.shell
        }
        apply(settings)
    }

    private func close() {
        guard !state.working else { return }
        if let saved = state.saved { apply(saved) }
        dismiss()
    }

    private func save() {
        guard let settings = draft else {
            state.error = "Enter a valid font size, line spacing, and whole number of scrollback lines."
            return
        }
        state.working = true
        state.error = nil
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { try settings.save() }
            DispatchQueue.main.async {
                state.working = false
                switch result {
                case .success: state.saved = settings; apply(settings); dismiss()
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
