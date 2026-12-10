# Measure key to visible X drawable change

Linux only. [Rust probe](main.rs) with direct X11 and XTEST library calls; no production modification. Build native **Kajo 5d926a74fb9ed87b497c785eb27ce121b491a312** in linux-dev from an isolated copy using `make build`. Requirements: GTK4/VTE, Xvfb, XTEST runtime libXtst.so.6, X11 headers/link library, xdotool, tmux, stty, Rust. Run only under a private virtual X server. Example (bind KAJODESKTOP to that absolute build path):

```sh
rustc --edition=2024 -O main.rs -o frame-lab
export KAJODESKTOP=/absolute/path/to/kajo/.build/kajo-desktop
scratch=$(mktemp -d)
GTK_A11Y=none FRAME_PRIVATE_XVFB=1 dbus-run-session -- xvfb-run -a timeout 110 ./frame-lab "$KAJODESKTOP" "$scratch/trials" > frame.raw 2> frame.log
rg '^(metric|startup|key_to_xpixel),' frame.raw > samples.csv
```

It sets only the test Kajo's SHELL to its own fixture, supplies a separate KAJO_DATA_DIR, clears the terminal into a known red field, waits for the native window and focuses it. In mux mode an isolated tmux server/socket runs exactly the same fixture job; no personal tmux server. XTEST sends press/release of `a`. The job reads the byte from its real PTY and explicitly paints 18 rows of 60 colored cells. XGetImage polls the same window pixel until its value switches to the expected alternating color; an unexpected color, missing transition or stuck fixture fails the run. No clipboard or desktop screenshot captured. The observed HTML/PNG previews in other labs are separate fixtures.

Quiet vs synthetic continuous output: ~4 KiB positioned text per burst in a lower row with 3 ms sleep between bursts; pacing is requested, not measured wire rate. Same job, coordinates and application build for direct and nested mux. Two rounds in reverse order; four transitions discarded per condition/round, 50 retained each. New test window each time; startup is first job-ready marker, not interactive frame and not cold-disk boot. Private Xvfb, no hardware acceleration guarantee, no physical panel/IME/Wayland coverage. Polling and frame scheduling are in the latency. Do not compare directly to protocol ACK, PTY-to-Cairo-buffer or Kajo's historical Wayland measurements.

[First fixture](../../results/frame-lab/initial-erase-only.log) used only a background change + erase-display. Direct mode changed the pixel, but nested tmux did not produce the expected first transition; exact cause not established. This is why the shared fixture now writes explicit changed cells. [Complete rerun](../../results/frame-lab/explicit-cells.raw), [backend diagnostics](../../results/frame-lab/explicit-cells.log), [normalized CSV](../../results/frame-lab/samples.csv). A failed old oracle is not evidence that the mux dropped a keystroke.
