# Kajo

**Computing as a craft.** Kajo is a native macOS instrument for organizing Unix work and inspecting real objects. This first build is a **Ghostty companion**, not the terminal-hosting alpha described in [the founding directive](FOUNDING.md). Ghostty runs in a separate app; Kajo doesn't emulate a terminal or read its output in the background.

## Build and open

Use macOS 14 or later and Swift command-line tools with a macOS SDK. Ghostty 1.4.0 is the reference installation for **Open in Ghostty**. No package downloads, runtime daemon, or account are required.

```sh
make build
make run
```

The ad hoc signed bundle is at `.build/Kajo.app`. Open it with `make run`; an installer isn't required. The arm64 build was verified on macOS 27.0.1, including the automated desktop test from a normal macOS Terminal.

## Use the workshop

1. Add a project, then **Register…** one or more Git worktrees. Use the project and repository pickers to choose the active context.
2. Choose **Open in Ghostty** (`⌘⇧T`) to launch a separate Ghostty instance in that directory. Kajo leaves Ghostty and shell configuration alone. It doesn't own or reattach these sessions.
3. Run `git log --oneline` there. Copy a hash, return to Kajo, select **Git commit**, and press `⌘⇧I` (**Paste & Inspect**). The selected **local** repository is the resolution context. A path can be inspected the same way using **Local path**.
4. With Kajo open, run these commands from the Kajo checkout:

   ```sh
   KAJO="$PWD/.build/Kajo.app/Contents/MacOS/kajo"
   printf '%s\n' '{"revisions":[1,2],"verified":true}' | "$KAJO" view json
   "$KAJO" inspect commit "$(git rev-parse --short HEAD)" "$PWD"
   "$KAJO" inspect path README.md "$PWD"
   ```

   Each successful CLI request replaces the current inspector. JSON uses an expandable native tree. Git reports commit identity, author, time, parents, refs, changed files and a bounded diff. Paths show metadata, not contents. Run `"$KAJO" --help` for the built-in command reference.

Workspace metadata lives at `~/Library/Application Support/Kajo/workspace.json` and is restored on launch. The app does not record terminal I/O, keystrokes, history or inspector payloads. It stores local worktree paths. There are no background observers or automatic routes.

## Verify

```sh
make test-core  # real Git workspace, JSON and socket-pair checks
make test       # all of the above, plus binding and connecting a named Unix socket
make test-desktop  # launch the built app and exercise its CLI from a macOS desktop terminal
```

The desktop test opens and closes an isolated Kajo instance, publishes JSON and a real Git commit from a second process, and expects malformed JSON to fail. It neither starts Ghostty nor checks pixels. To verify the UI and Ghostty launch, use the workshop steps above. Quit and reopen to verify the project list survives. While Kajo is running, `printf '{' | "$KAJO" view json` must fail without replacing the current inspector.

- **Demonstrated:** arm64 AppKit/SwiftUI build, ad hoc signing, Git commit and diff inspection, path metadata, on-disk workspace round-trip, JSON tree and bounds, and the request/reply handler over a connected socket pair. In the desktop test the built app accepted separate-process JSON and real Git publications over its named socket and rejected malformed JSON.
- **Still to verify:** interactive rendering and keyboard use, Launch Services launch via `make run`, and Ghostty window and zsh lifecycle via Kajo. In the restricted runner, AppKit registration aborts and named socket binding is denied; use a normal macOS login session for those checks.
- **Not implemented:** embedded terminal, live selection or terminal working directory capture, layout/session restoration, command history, subscriptions, automatic routing, attention, work graph, tmux reattachment, optional integrations and performance comparisons.

The [terminal integration decision](docs/terminal.md) and [local protocol](docs/protocol.md) describe the current boundaries. Kajo source is MIT licensed. Ghostty is a separately installed upstream program; the build includes no Ghostty code or binary.
