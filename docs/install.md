# Install and remove Kajo

Build and package on the target OS and architecture. See the [README](../README.md#install)
for minimum versions, Linux runtime dependencies, and source build prerequisites.
The archives are local build outputs; the macOS app is ad hoc signed, not notarized.

```sh
make build
make package
```

On macOS, the archive contains `Kajo.app` and its standalone `kajo` CLI,
with the bundled `kajo-git` and `kajo-workflow` beside it so that `kajo
plugin run` finds them. Move the app to `~/Applications` and the three
executables to a directory on your `PATH`, such as `~/.local/bin`. `make
install` uses those locations by default.
On Linux, extract the archive relative to the prefix (usually `~/.local`),
or run `make install PREFIX="$HOME/.local"`. The desktop session must have
that prefix's `bin` directory on `PATH` for the menu entry to appear.

Quit Kajo first. Remove only the installed files if you no longer need them:

- macOS: `~/Applications/Kajo.app`, and `~/.local/bin/kajo`, `kajo-git` and
  `kajo-workflow`. Unpin the icon from the Dock if you pinned it.
- Linux: `bin/kajo`, `bin/kajo-desktop`, `bin/kajo-git`, `bin/kajo-workflow`,
  `share/applications/app.kajo.instrument.desktop`, `share/doc/kajo/LICENSE`,
  and the `app.kajo.instrument.png` icons in the installed
  `share/icons/hicolor/<size>x<size>/apps/` directories for sizes
  16, 32, 48, 64, 128, 256, and 512,
  all relative to the prefix. Leave other applications' files alone.

Removing the app does not remove your preferences, registered checkouts or
Return records. See [configuration](configuration.md) for the separate data directory.
