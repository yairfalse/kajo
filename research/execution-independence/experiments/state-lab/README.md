# A/B state lab: the same terminal, two kinds of client

This is a standalone Rust research harness for **macOS**. It links a pinned, real Ghostty VT static library and the installed Cairo CPU rasterizer. It does not link to, start, or replace Kajo. There is no service, account, listening address, package installation, repository dependency or production input. The static Ghostty framework and executable are deliberately not vendored. Linux has not run this particular harness; its PTY fixture capture command is BSD `script`.

**Read [measured results and limitations](../../results/state-lab/README.md) first. The integrated comparison deliberately exits 4, not 0:** the restored replica has less scrollback than its source under the tested memory budget. A panic/other nonzero exit is a different failure. Do not mark that case passed or discard its output.

## Reproduce

Needs the recorded [environment](../../results/state-lab/environment.txt) or equivalent Apple Silicon macOS, a Rust compiler, macOS system Vim and Homebrew Cairo. No Zig build is needed for the measured binary. Start in this directory. Keep scratch outside the checkout. The tip tag moves; the **asset ID and digest**, not the word “tip”, identify the measured distribution.

```sh
labdir=$(pwd)
scratch=$(mktemp -d)
# The release asset 858711838 is gone (the tip release moved); the same bytes are kept per commit:
curl -fsSL -o "$scratch/ghostty-vt.zip" https://tip.files.ghostty.org/2f1c682bc2443198540ddf5eca5e863b65489fb5/ghostty-vt.xcframework.zip
(cd "$scratch" && printf '%s\n' '8d2c07e67b16354f1af6a7c83501aa3c51d66dfe9564760b25e72119d67fe130  ghostty-vt.zip' | shasum -a 256 -c - && unzip -q ghostty-vt.zip)
rustc --edition=2024 -O -Dwarnings main.rs \
  -L "$scratch/ghostty-vt.xcframework/macos-arm64_x86_64" \
  -L "$(brew --prefix cairo)/lib" -o "$scratch/lab"
rustc --edition=2024 -Dwarnings summarize.rs -o "$scratch/summarize"

# Exact input bytes from this research; never evaluate them as shell commands.
recorded="$labdir/../../results/state-lab"
out="$scratch/replay"
/usr/bin/time -lp "$scratch/lab" "$out" 101 "$recorded"
# Expected status 4: inspect the divergence counts. Do not chain subsequent
# commands with && or mask unrelated failures.
"$scratch/lab" parser "$recorded/shell.vt" > "$out/parser.csv"
"$scratch/lab" latency "$out" > "$out/latency.log"
"$scratch/summarize" "$out" > "$out/quantiles.csv"
(cd "$recorded" && shasum -a 256 -c SHA256SUMS)
```

To recapture rather than reuse recorded bytes, run `LAB_RUSTC="$(rustup which rustc)" /usr/bin/time -lp "$scratch/lab" "$scratch/new-capture" 101`. The release binary used here was downloaded from the [official upstream distributed framework](https://github.com/ghostty-org/ghostty/releases/tag/tip); its asset metadata named the pinned commit, its SHA-256 was verified, and its terminal header matched the pinned source. If upstream expires the rolling asset, do not substitute a new release for reproduction: use an archive with the given digest or build the [exact revision](https://github.com/ghostty-org/ghostty/tree/2f1c682bc2443198540ddf5eca5e863b65489fb5) and label that run separately.

The memory sweep ran each of these in fresh processes, with n=0,1,4,16,32: `/usr/bin/time -lp "$scratch/lab" memory "$n"` and `/usr/bin/time -lp "$scratch/lab" memory "$n" "$recorded/shell.vt"`. Darwin's `time -l` needs permission for local resource counters; an unavailable counter is not a zero. No benchmark results are release thresholds.

## What the code does

| File | Responsibility |
|---|---|
| [main.rs](main.rs) | Record controlled shell, real Vim initial paint and compiler diagnostic in slave PTYs; split the bytes, inject deterministic fixtures, compare independent terminal instances after each ordered event; separate capture, replay, parser and memory modes. |
| [engine.rs](engine.rs) | Rust bindings for the pinned C signatures only. Own and free terminal, render, row/cell iterator, decoder handles. Snapshot with 4 MiB encoded bound, 4 KiB VT continuation tracking from before first write, nominal 512 KiB scrollback. Dirty row iterator → grapheme UTF-8 plus resolved FG/BG overrides. No clipboard, title, program-launch or PTY-reply callback. |
| [wire.rs](wire.rs) | Private in-process Unix stream pair, binary version/incarnation/sequence/length envelope and finite row representation. Enforces length and geometry bounds, validates complete rows before mutating view. Each receiver independently reconstructs a full result on its own thread in the socket replay check. Deterministic incarnation is **not authentication**. |
| [raster.rs](raster.rs) | Deterministic geometry; Cairo image surface, per-cell Menlo text, cursor and color. Recreates the surface and redraws the full viewport. Not a GPU, interactive Cocoa window, accessible text view, or production renderer. |
| [latency.rs](latency.rs) | Real independent child on a raw PTY, receives one ASCII key and emits a marker, optionally behind 128 KiB of fixed output. Validate the *specific key* in parsed state and complete a CPU bitmap before stopping clock. This is not Kajo, a GUI event queue, a real TUI handling an input, a shell prompt, or scanout latency. |
| [summarize.rs](summarize.rs) | Nearest-rank p50/p95/p99 from the raw CSV, including per-sample throughput rather than reciprocal of pooled time. |

**A:** host encodes an actual GHOSTSNP while an alternate screen is active and a three-byte UTF-8 scalar is incomplete. The replica restores that engine state. Post-cut events contain ordered raw VT or an explicit resize. **B:** the same host instead produces an initial structured viewport followed by effective dirty-row replacements, with all rows on geometry change. Each cell carries a length-prefixed UTF-8 grapheme and optional RGB colors. No VT parser on the B client. It receives viewport size, numeric cursor, active screen/visibility, pending wrap, Kitty keyboard flags and the host's reported history **count**, not the history content. A clean reset/rebuild is not used as a substitute for restoring an A snapshot.

The benchmark holds fixtures, initial size (80×24), two resizes (68×19, back to 80×24), events and engine revision constant. The output trace is capped; shell output exceeds 50 KB and is split at 2 KiB after the snapshot. The fixture adds hidden primary text, explicit alternate-screen selection, paste mode, UTF-8 split and a final color/grapheme sample. Snapshot A runs two-pass sizing and encoding. The **oracle** is a fresh, independent instance fed from reset, never restored; it checks full grapheme/FG/BG projected rows, geometry, active screen, cursor, hidden-primary sentinel after switching back, history row count and bracketed paste. Same implementation on both sides is not a conformance oracle for VT semantics. B deliberately omits per-cell attributes such as bold and underline, selection, images, links, OSC effects, history paging and IME; it is not equivalent in capability to a full snapshot. This simple B encoding includes empty cells, has no compression or row scrolling opcode, and is not a proposed industry protocol.

The decoder checks length before allocating a transport frame (4 MiB maximum); viewport updates enforce 160×60 maximum, 255 UTF-8 bytes per cell, row order independence with no duplicate row indices, UTF-8 validity and complete geometry updates. These are trusted local research fixtures. Format bounds do **not** make an engine snapshot from an untrusted peer safe to decode without negotiated resource limits and independent input hardening. No capability grants, command endpoint or WAN stream are implemented.
