# B viewport → native pixels, without a second emulator

This standalone Rust experiment takes a **complete structured viewport**, not terminal output. The producer is the independent experimental [PTY host](../host/main.rs). The [new 80×24 frame](../../results/host/viewport.bin) and [40×12 frame](../../results/host/viewport-40x12.bin) came from one real shell, separated by a controller-authorized PTY resize. An identically shaped fixture is **not** the provenance of those two inputs. The renderer itself neither launches a shell nor connects to a socket.

[Findings and selection recommendation](../../design/engines-and-rendering.md) · [quantiles](../../results/presentation/summary.csv) · [GTK interaction receipt](../../results/presentation/gtk-probe.log).

**Build on each target**, from repository root. No Cargo package, third-party Rust crate, or production target is added. On macOS rustc links the public CoreText/CoreGraphics/CoreFoundation frameworks. Linux needs a native compiler/linker and the existing PangoCairo, Pango, Cairo and GObject development/link libraries. GTK4 is only needed for the optional mapped-picture probe. Use a locally built Linux binary, not the Darwin binary.

```sh
lab=research/native-execution/lab/presentation
host=research/native-execution/results/host
tmp=$(mktemp -d)
rustc --edition 2024 -O "$lab/main.rs" -o "$tmp/render"
rustc --edition 2024 --test "$lab/main.rs" -o "$tmp/test"
"$tmp/test"
"$tmp/render" render "$host/viewport.bin" "$tmp/host"
"$tmp/render" render "$host/viewport-40x12.bin" "$tmp/resize"
"$tmp/render" fixture "$tmp/synthetic.bin" 24 5
"$tmp/render" render "$tmp/synthetic.bin" "$tmp/font-test"
"$tmp/render" widths
"$tmp/render" dense "$tmp/dense.bin" 120 40
"$tmp/render" render "$tmp/dense.bin" "$tmp/dense"
rustc --edition 2024 -O "$lab/pixel_check.rs" -o "$tmp/pixel-check"
"$tmp/pixel-check" "$host/viewport.bin" "$tmp/host/native.ppm"
rustc --edition 2024 -O "$lab/summarize.rs" -o "$tmp/summarize"
"$tmp/summarize" "$tmp"
```

Use these same commands inside `linux-dev`: supply the lab, the two input files and [wire.rs](../../../execution-independence/experiments/state-lab/wire.rs) at the same relative paths. Output files per case: `samples.csv`, `inspection.txt`, `native.ppm` (binary RGB). The checked-in PNGs are lossless conversions of these **unselected** bitmaps, not window screenshots. On this Mac: `sips -s format png "$tmp/host/native.ppm" --out "$tmp/host/native.png"`. All timings exclude PNG/PPM encoding, PNG transfers and disk writes.

**Linux font control (optional).** The ordinary VM has DejaVu 2.37-8, not the needed CJK/color emoji fonts. To reproduce the second profile on Ubuntu 24.04, stage fonts privately; do **not** install them into the system. Packages were `fonts-noto-cjk` 1:20230817+repack1-3 and `fonts-noto-color-emoji` 2.047-0ubuntu0.24.04.1, downloaded from Ubuntu's own package repository.

```sh
mkdir "$tmp/packages" "$tmp/cache"
(cd "$tmp/packages" && apt-get download fonts-noto-cjk fonts-noto-color-emoji)
for pkg in "$tmp"/packages/*.deb; do dpkg-deb -x "$pkg" "$tmp/fonts" || exit 1; done
printf '<fontconfig><include>/etc/fonts/fonts.conf</include><dir>%s/fonts/usr/share/fonts</dir><cachedir>%s/cache</cachedir></fontconfig>\n' "$tmp" "$tmp" > "$tmp/private-fonts.conf"
FONTCONFIG_FILE="$tmp/private-fonts.conf" XDG_CACHE_HOME="$tmp/cache" "$tmp/render" render "$tmp/synthetic.bin" "$tmp/fontkit"
FONTCONFIG_FILE="$tmp/private-fonts.conf" XDG_CACHE_HOME="$tmp/cache" "$tmp/render" render "$host/viewport.bin" "$tmp/host-fontkit"
FONTCONFIG_FILE="$tmp/private-fonts.conf" XDG_CACHE_HOME="$tmp/cache" "$tmp/render" widths
```

**GTK interaction probe (Linux only):** only run with `xvfb-run` and a new private display. It opens a GTK picture showing the terminal bitmap and uses `xdotool` for a synthetic compose sequence in that private window. No data is written to a real terminal, user clipboard or host. The GTK4 test accessibility context checks **one explicitly set label**, not assistive-technology integration. No real desktop is inspected. GTK 4.14 on this guest needs an explicit accessible LABEL in addition to picture alternative text; omitting the update caused the label assertion to fail.

```sh
rustc --edition 2024 -O "$lab/gtk_probe.rs" -o "$tmp/gtk-probe"
GDK_BACKEND=x11 GTK_A11Y=test GSK_RENDERER=cairo KAJO_PRIVATE_XVFB=1 \
  xvfb-run -a dbus-run-session -- "$tmp/gtk-probe" "$tmp/host-fontkit/native.ppm"
```

**What the tests measure.** Rust 1.97.1 both targets. macOS 27.2.1 (26B131), Apple M4 Pro arm64; Ubuntu 24.04 Lima aarch64, PangoCairo 1.52.1, Cairo 1.18.0, GTK 4.14.5; guest shares the physical Mac, not a matched native Linux machine. Each invocation draws one fixed viewport once cold (per-process cold shape cache, not cold OS font/file caches), then 101 decode/full/one-local-selection-row redraws. Timings in ns from a monotonic clock end after flushing the native CPU bitmap, **before display/compositor**; no GPU or input-to-display timings. Quantiles use nearest rank. Layouts are cached by text for a fixed 16 px font, scale, style and one frame. These cache keys and lifetime would be inadequate for a live product. Native runs are independent, not randomized interleaved comparisons. No cross-platform speed ranking.

GUI-local selection is restricted to row 1 and columns [0,min(16,cols)); its resulting dirty-row image must byte-match a full selected redraw. Redrawing that row unselected must recover the original bitmap exactly. A separate [pixel audit](../../results/presentation/pixel-checks.log) checks cursor coordinates/color and explicit background samples against the **actual saved PPM**. It counts cells with at least one exact unblended foreground RGB pixel descriptively; an antialiased glyph need not have any. Negative tests reject invalid cursor, truncated viewport and invalid UTF-8, then accept the undamaged frame. Decode is capped at 2 MiB and 160×60. No B delta decoder is claimed in the presenter: every incoming base is validated as complete. Styling implemented here means **foreground/background RGB and a visible fixed underline cursor only**.

**Input hashes (SHA-256, generated 10 December 2026):**

The [negative pixel receipt](../../results/presentation/pixel-negative.log) altered the first cursor pixel's red channel in a temporary copy of the Mac live 80×24 PPM: the independent audit failed exactly at (60,45), then passed on unchanged bytes. Native font width receipts report CoreText typographic advance or Pango layout width divided by 1024; neither is a terminal column width.

| Frame | Hex |
|---|---|
| Real 80×24 | `64060df050e035a5a018bac96073e9b5bdd579d1e8206224262da333e32e9bea` |
| Same PTY 40×12 | `d0b238bb5348944c5d2f48f4e5e02c19f50acf35bb0e5824946e1f5ef9866e7b` |
| Unicode 24×5 | `3d883fc68212425a386dd3642e45cf1164d6414f24ca6583ba98f9a77d8ed83f` |
| Dense 120×40 | `df5d182a8c46967b76884e115f02f8e8c743cd1706d50f101a5278e620e7e647` |
