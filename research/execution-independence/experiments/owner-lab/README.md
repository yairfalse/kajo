# Per-session execution owner experiment

Isolated Rust binary, macOS and Linux, libc pinned to the same version as the audited Kajo lockfile. Not a release dependency, daemon installer, plugin, multi-user login service, renderer or terminal emulator. It never reads a person's shell config or chooses a caller-provided program: a private owner starts `/bin/sh -i` in a fresh directory with a cleared environment, /dev/null ENV and synthetic PS1. Run **bench**, not `serve` manually: the latter sends a private writer capability to its parent on stdout. Never record that handshake. Tests require real local PTYs, Unix sockets, ps and ordinary child/process-control privileges. No role for SSH/cloud credentials.

From this directory:

```sh
cargo build --locked --release --target-dir /tmp/kajo-owner-target
/tmp/kajo-owner-target/release/kajo-owner-lab bench > owner.csv
/tmp/kajo-owner-target/release/kajo-owner-lab limits
# Linux only; reads its own /proc counters
/tmp/kajo-owner-target/release/kajo-owner-lab scaling > scaling.csv
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
```

Rebuild in linux-dev rather than copying a Mac binary. Use a new scratch directory/target and keep the source here. `limits` restricts only that disposable process's open, unlinked test file (4 KiB) and, on Linux, address space (64 MiB); it does not intentionally exhaust the system. Source: [spawn/serve](src/main.rs), [instrument and assertions](src/trial.rs). Raw: [Mac](../../results/owner-lab/mac.csv), [Linux](../../results/owner-lab/linux.csv), [Linux scaling](../../results/owner-lab/scaling.csv).

**Procedure.** 40 independent server + shell launches on warm caches, time from before launch to first actual PTY prompt; per-process RSS via ps, not total application footprint. One new live session: observe child PID and private shell variable, SIGKILL a separate observer subprocess, reconnect and ask the original shell to print both. The state marker is expanded by the shell, not matched against an echoed command. Deny observer mutations, stale incarnation/version, duplicate and out-of-order mutation, and conflicting writer; confirm accepted resize from inside the child via stty. 200 timed new observer handshakes and 200 synthetic command-to-output-marker observations. Flood real PTY with 1 MiB zeroes and one marker while a client stalls partway through handshake. Confirm old cursor is a gap. SIGSTOP/SIGCONT only the test owner, disconnect a truncated mutation, SIGKILL only the disposable owner, then stop a fresh one and wait for child exit. Positive and negative results are printed only after assertions. No key-by-key durability or reconnect to an original child after host death.

**Implementation limits worth reproducing.** 100 ms poll timeout and one bounded worker per connected client (8). 64 KiB byte ring, 4 KiB maximum page, 256-byte control payload. No VT state, epoch-persistent input ledger, unbounded output logging, disk checkpoint or transport encryption. `X` is a stop request for the directly owned child, not escaped-descendant containment. A partial PTY write is uncertain; old mutation sequences are rejected, not treated as acknowledged delivery after reconnect. The wire is deliberately private research instrumentation. The first Mac prototype failed with BrokenPipe: accepted sockets needed explicit blocking mode for these timeout-based workers. Do not infer platform portability from Linux accept semantics alone.
