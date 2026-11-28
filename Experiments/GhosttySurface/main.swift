import AppKit
import GhosttyKit

// A fixed, executable embedding check. It does not load the user's Ghostty
// config, read the clipboard, or send selected text to a shell.
final class SurfaceProbe: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let marker = "KAJO_GHOSTTY_PTY_OK"
    private var config: ghostty_config_t?
    private var engine: ghostty_app_t?
    private var surface: ghostty_surface_t?
    private var window: NSWindow?
    private var timer: Timer?
    private var deadline = 0.0
    private var beforeResize: UInt16?

    func applicationDidFinishLaunching(_ notification: Notification) {
        guard let config = ghostty_config_new() else { finish("Could not create Ghostty config.", status: 1) }
        self.config = config
        ghostty_config_finalize(config)
        var runtime = ghostty_runtime_config_s(
            userdata: Unmanaged.passUnretained(self).toOpaque(),
            supports_selection_clipboard: false,
            wakeup_cb: { data in
                guard let data else { return }
                let probe = Unmanaged<SurfaceProbe>.fromOpaque(data).takeUnretainedValue()
                DispatchQueue.main.async { [weak probe] in
                    if let engine = probe?.engine { ghostty_app_tick(engine) }
                }
            },
            action_cb: { _, _, _ in false },
            read_clipboard_cb: { _, _, _, _, _, _ in GHOSTTY_CLIPBOARD_READ_UNSUPPORTED },
            confirm_read_clipboard_cb: { _, _, _, _ in },
            write_clipboard_cb: { _, _, _, _, _ in },
            close_surface_cb: { _, _ in }
        )
        guard let engine = ghostty_app_new(&runtime, config) else { finish("Could not start GhosttyKit.", status: 1) }
        self.engine = engine

        let frame = NSRect(x: 0, y: 0, width: 560, height: 300)
        let window = NSWindow(contentRect: frame, styleMask: [.titled, .closable, .resizable],
                              backing: .buffered, defer: false)
        let view = NSView(frame: frame)
        window.contentView = view
        window.title = "Kajo — GhosttyKit probe"
        window.delegate = self
        window.center()
        self.window = window

        var options = ghostty_surface_config_new()
        options.platform_tag = GHOSTTY_PLATFORM_MACOS
        options.platform.macos.nsview = Unmanaged.passUnretained(view).toOpaque()
        options.scale_factor = window.backingScaleFactor
        options.wait_after_command = true
        let command = "/bin/zsh -fc '[[ -t 0 && -t 1 && -n $ZSH_VERSION ]] && print -r -- \(marker)'"
        guard let surface = command.withCString({ command in
            options.command = command
            return ghostty_surface_new(engine, &options)
        }) else { finish("Could not create the full Ghostty surface.", status: 1) }
        self.surface = surface
        window.makeKeyAndOrderFront(nil)
        NSApplication.shared.activate(ignoringOtherApps: true)
        ghostty_app_set_focus(engine, true)
        ghostty_surface_set_focus(surface, true)
        if let display = window.screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
            ghostty_surface_set_display_id(surface, display.uint32Value)
        }
        syncSize()
        deadline = ProcessInfo.processInfo.systemUptime + 10
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in self?.poll() }
    }

    func windowDidResize(_ notification: Notification) { syncSize() }
    func windowWillClose(_ notification: Notification) { finish("Probe window closed before completion.", status: 1) }

    private func syncSize() {
        guard let surface, let window, let view = window.contentView else { return }
        let pixels = view.convertToBacking(view.bounds).size
        ghostty_surface_set_content_scale(surface, window.backingScaleFactor, window.backingScaleFactor)
        ghostty_surface_set_size(surface, UInt32(pixels.width), UInt32(pixels.height))
    }

    private func poll() {
        guard let surface, let window else { return }
        if ProcessInfo.processInfo.systemUptime >= deadline {
            finish(beforeResize == nil ? "Real zsh PTY output not observed." : "Surface did not report a wider terminal grid.", status: 1)
        }
        let columns = ghostty_surface_size(surface).columns
        if let beforeResize {
            if columns > beforeResize {
                finish("PASS GhosttyKit: zsh PTY marker observed; grid widened from \(beforeResize) to \(columns) columns.", status: 0)
            }
            return
        }
        let region = ghostty_selection_s(
            top_left: ghostty_point_s(tag: GHOSTTY_POINT_VIEWPORT, coord: GHOSTTY_POINT_COORD_TOP_LEFT, x: 0, y: 0),
            bottom_right: ghostty_point_s(tag: GHOSTTY_POINT_VIEWPORT, coord: GHOSTTY_POINT_COORD_BOTTOM_RIGHT, x: 0, y: 0),
            rectangle: false
        )
        var text = ghostty_text_s()
        guard columns > 0, ghostty_surface_read_text(surface, region, &text) else { return }
        let found = text.text.map { String(cString: $0).contains(marker) } ?? false
        ghostty_surface_free_text(surface, &text)
        guard found else { return }
        beforeResize = columns
        window.setContentSize(NSSize(width: 850, height: 360))
        syncSize()
    }

    private func finish(_ message: String, status: Int32) -> Never {
        timer?.invalidate()
        if let surface { ghostty_surface_free(surface) }
        if let engine { ghostty_app_free(engine) }
        if let config { ghostty_config_free(config) }
        if status == 0 { print(message) }
        else { FileHandle.standardError.write(Data("FAIL: \(message)\n".utf8)) }
        exit(status)
    }
}

guard ghostty_init(UInt(CommandLine.argc), CommandLine.unsafeArgv) == GHOSTTY_SUCCESS else {
    FileHandle.standardError.write(Data("FAIL: Ghostty initialization failed.\n".utf8))
    exit(1)
}
let app = NSApplication.shared
_ = app.setActivationPolicy(.regular)
let probe = SurfaceProbe()
app.delegate = probe
withExtendedLifetime(probe) { app.run() }
