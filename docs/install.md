# Install and remove Kajo

## From a release

Pick your platform below. Archives, the Debian package and checksums are
on the [latest release page](https://github.com/yairfalse/kajo/releases/latest).

Each release has:

| File | For |
| --- | --- |
| `kajo-VERSION-macos-arm64.tar.gz` | macOS 14 or later on Apple silicon: `Kajo.app` with Ghostty's engine, the `kajo` command line and the bundled `kajo-git`, `kajo-workflow` and `kajo-host` |
| `kajo_VERSION_ubuntu-24.04_arm64.deb`, `…_amd64.deb` | Ubuntu 24.04 on arm64, and on x86_64 (Intel and AMD) |
| `kajo-VERSION-linux-aarch64.tar.gz`, `…-x86_64.tar.gz` | Other Linux on arm64 and on x86_64, with GTK 4 and VTE GTK 4 (0.76 or later) installed. Ghostty's engine is inside; VTE is the other kind of pane |
| `kajo-VERSION.tar.gz` | The source, with every crate it needs: with the engine below, Linux builds need no network (macOS still fetches SwiftTerm) |
| `libghostty-vt-linux-ARCH.tar.gz` | Ghostty's engine as Kajo uses it, to [build from source](terminal.md#ghostty-desktop-on-linux) on that Linux. You do not need it to run Kajo |
| `SHA256SUMS` | The checksum of each |

**macOS, with Homebrew:**

```sh
brew install --cask yairfalse/kajo/kajo
```

If Homebrew refuses the untrusted tap, `brew trust --cask
yairfalse/kajo/kajo` trusts Kajo's cask alone, not the whole tap; then
install again. The cask installs `Kajo.app` and puts `kajo`, `kajo-git`,
`kajo-workflow` and `kajo-host` on your `PATH`.

Kajo is not notarized yet, so macOS blocks the app and its `kajo` commands
the first time. Clear the download flag on both:

```sh
xattr -dr com.apple.quarantine "/Applications/Kajo.app" "$(brew --prefix)/Caskroom/kajo"
```

If you install apps elsewhere with `--appdir`, use that folder instead of
`/Applications`. Or choose **Open Anyway** in System Settings > Privacy &
Security when macOS asks. Never choose **Move to Trash**: it deletes the
command.

**macOS, by hand:** extract the archive, run `xattr -dr
com.apple.quarantine Kajo.app kajo kajo-git kajo-workflow kajo-host` where you
extracted it, then move `Kajo.app` to `~/Applications` and the four
commands together to a directory on your `PATH`.

**Ubuntu 24.04:** download the `.deb` for your processor: `amd64` for Intel and AMD, or
`arm64`. From your downloads folder,
run `sudo apt install ./kajo_VERSION_ubuntu-24.04_amd64.deb`, replacing
`VERSION` with the version in the downloaded filename.

**Other Linux:** extract the Linux archive under `~/.local` and keep
`~/.local/bin` on the desktop session's `PATH` for the menu entry.

Fedora and Ubuntu package repositories (`dnf copr enable`, a PPA) come
later; `packaging/` holds what they build from.

**First launch:** open **Kajo** from your app launcher, or run `kajo open`.
In Kajo, click **Commands** to find splits, themes, and native views. Try
the [one-minute walkthrough](../README.md#try-it-in-one-minute) for an
example that works without any extra tools.

## From source

Build and package on the target OS and architecture. See the [README](../README.md#install)
for minimum versions, Linux runtime dependencies, and source build prerequisites.
The archives are local build outputs; the macOS app is ad hoc signed, not notarized.

```sh
make build
make package    # .build/kajo-VERSION-<os>-<arch>.tar.gz
make source     # .build/kajo-VERSION.tar.gz, crates vendored
```

On macOS, the archive contains `Kajo.app` and its standalone `kajo` CLI,
with the bundled `kajo-git` and `kajo-workflow` beside it so that `kajo
plugin run` finds them. Move the app to `~/Applications` and the three
executables to a directory on your `PATH`, such as `~/.local/bin`. `make
install` uses those locations by default. On Apple silicon there is a fourth
executable, `kajo-host`; keep it beside the others.
On Linux, extract the archive relative to the prefix (usually `~/.local`),
or run `make install PREFIX="$HOME/.local"`. Both have
[Ghostty's engine](terminal.md#ghostty-desktop-on-linux), in `lib/kajo`.
To go back to a VTE build, move `bin/kajo-host` and `lib/kajo` aside in that prefix,
then run `make KAJO_ENGINE=vte install`. Settings and workspaces are shared. The desktop session must have
that prefix's `bin` directory on `PATH` for the menu entry to appear.

`packaging/` builds the distribution packages from the source archive and the engine:
`rpm/kajo.spec` for Fedora, `debian/` for Ubuntu (with `rustc-1.97` and
`cargo-1.97` from noble-updates), and `homebrew/kajo.rb` for the tap, whose
checksum `packaging/cask.sh` fills in.

## Ghostty desktop build

On Apple silicon `make package` [builds the Ghostty desktop](terminal.md#ghostty-desktop-on-macos)
into `.build/kajo-VERSION-macos-arm64.tar.gz`. The SwiftTerm build's archive
ends in `-swiftterm.tar.gz`, and VTE's on Linux in `-vte.tar.gz`. To try one without installing it, extract it to a new folder. Keep `Kajo.app`, `kajo`, `kajo-git`,
`kajo-workflow` and `kajo-host` together. The engine is linked into the
app and host. No Ghostty.app or developer library directory is needed
to run them. The local signature is ad hoc, not notarization.

The host build checks the Cargo target OS and CPU as well as the library
digest. A matching Apple silicon archive is not an Intel Mac build input.
An upgrade requires a new [engine qualification](persistent-v0/validation.md#reproduce),
including its license, ABI checks and independent rollback test; changing a
digest to accept a local build is not qualification.

`make source` vendors the crates of both the desktop and the host, on Apple
silicon and on Linux. With `KAJO_ENGINE=swiftterm` or `KAJO_ENGINE=vte` it vendors
only the desktop's, and what is built from such an archive needs the same setting.
Building from source still requires the qualified VT library, and SwiftTerm
on a Mac; neither is fetched by Cargo.

To try it without installing, quit Kajo, then run `./kajo open` in the
extracted folder. A local shell closes when its pane closes; do not
expect switching builds to transfer live processes. For a side-by-side
install use `make install PREFIX="$HOME/Applications/Kajo-Ghostty" APPLICATIONS="$HOME/Applications/Kajo-Ghostty/bin"`.
This puts the app and matching tools together under `PREFIX/bin` so
that `kajo open` selects the right bundle. In the shell where you want these commands, including new shells
inside Kajo, put the matching tools first:

```sh
export PATH="$HOME/Applications/Kajo-Ghostty/bin:$PATH"
command -v kajo
```

For a lasting change, add the export to your shell startup file. Remove
it when rolling back and start a fresh shell.

To roll back, quit the Ghostty build, move its `Kajo.app` aside and run the
SwiftTerm app and CLI together. `make KAJO_ENGINE=swiftterm package` builds
that archive independently. Keep the matching host and CLI for persistent
executions. No profile migration or removal is needed.

## Remove Kajo

Quit Kajo first. Remove only the installed files if you no longer need them:

- macOS with Homebrew: `brew uninstall --cask kajo`.
- Ubuntu package: `sudo apt remove kajo`.
- macOS by hand: `~/Applications/Kajo.app`, and `~/.local/bin/kajo`, `kajo-git`,
  `kajo-workflow` and, with a Ghostty build, `kajo-host`. Unpin the icon from the Dock if you pinned it.
- Linux: `bin/kajo`, `bin/kajo-desktop`, `bin/kajo-git`, `bin/kajo-workflow`,
  `bin/kajo-host`, `lib/kajo`,
  `share/applications/app.kajo.instrument.desktop`, `share/doc/kajo`,
  and the `app.kajo.instrument.png` icons in the installed
  `share/icons/hicolor/<size>x<size>/apps/` directories for sizes
  16, 32, 48, 64, 128, 256, and 512,
  all relative to the prefix. Leave other applications' files alone.

Removing the app does not remove your preferences, registered checkouts or
Return records. See [configuration](configuration.md) for the separate data directory.
