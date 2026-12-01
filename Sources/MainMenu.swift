import AppKit

/// The menu bar's layout. Each command item names a registry ID; its title
/// and keys arrive from the registry (`Workshop.reloadCommands`). Only the
/// keys macOS and the palette keep for themselves are written here, and the
/// core reserves them so no binding can take them.
@MainActor
func mainMenu(delegate: KajoApp) -> NSMenu {
    func command(_ id: String, dialog: Bool = false) -> NSMenuItem {
        let item = CommandMenuItem("builtin." + id, dialog: dialog)
        item.target = delegate
        return item
    }
    func submenu(_ title: String, _ items: [NSMenuItem]) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        item.submenu = NSMenu(title: title)
        items.forEach { item.submenu?.addItem($0) }
        return item
    }
    func fixed(_ title: String, _ action: Selector, _ key: String, target: AnyObject? = nil) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.target = target
        return item
    }

    let palette = fixed("Commands", #selector(KajoApp.commands), "", target: delegate)
    palette.identifier = .commandPalette
    let tabs = (1...9).map { number in
        let item = fixed(number == 9 ? "Last Tab" : "Tab \(number)", #selector(KajoApp.selectTab(_:)), "\(number)",
                         target: delegate)
        item.tag = number
        return item
    }
    let menu = NSMenu()
    for item in [
        submenu("Kajo", [
            command("terminal-settings", dialog: true),
            .separator(),
            fixed("Quit Kajo", #selector(NSApplication.terminate(_:)), "q"),
        ]),
        submenu("Edit", [
            fixed("Copy", #selector(NSText.copy(_:)), "c"),
            fixed("Paste", #selector(NSText.paste(_:)), "v"),
            fixed("Select All", #selector(NSText.selectAll(_:)), "a"),
            submenu("Find", [command("find-in-terminal"), command("next-match"), command("previous-match")]),
        ]),
        submenu("Terminal", [
            command("new-shell"), command("open-directory-shell", dialog: true), command("open-worktree-shell", dialog: true),
            command("rename-tab", dialog: true), command("move-tab-left"), command("move-tab-right"),
            command("close-pane"), command("split-terminal"), command("split-terminal-below"),
            .separator(),
            palette, command("open-file", dialog: true), command("workshop"), command("inspect-commit"),
            command("start-agent", dialog: true), command("agent-sessions"), command("next-attention"),
            command("review-changes"),
            .separator(),
            command("next-tab"), command("previous-tab"), submenu("Go to Tab", tabs),
            command("widen-pane"), command("narrow-pane"), command("focus-other-pane"),
        ]),
        submenu("View", [
            command("return"), command("git-graph"), command("workspaces"),
            .separator(),
            command("increase-text-size"), command("decrease-text-size"), command("reset-text-size"),
        ]),
    ] {
        menu.addItem(item)
    }
    return menu
}
