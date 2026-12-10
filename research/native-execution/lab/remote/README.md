# Native Linux execution, macOS terminal clients

**Measured:** A Linux PTY and headless Ghostty emulator served native Mac replicas over a system SSH tunnel. No tmux, terminal multiplexer, SSH PTY, resident Mac renderer, external task backend service or cloud account was part of this path. The [full run](../../results/remote/final/run.log) distinguishes a true application continuation from an attractive screen capture.

```mermaid
flowchart LR
  MacA["Mac client A: Ghostty snapshot decoder and VT replica"] --> S["Private Mac Unix socket"]
  MacB["Mac client B: structured row decoder"] --> S
  S --> T["Authenticated system SSH streamlocal forwarding"]
  T --> L["Linux owner's private Unix socket"]
  W["Authorized Linux CLI reads local private writer file"] --> L
  L --> E["Single Linux owner: leases, cell model, Ghostty parser, PTY master"]
  E --> J["Linux PTY slave: shell and foreground Vim process group"]
```

A and B are **not different process supervisors**. The SSH connection carries the experimental KNP1 stream over the same owner socket used locally. Only explicit management commands execute on the guest. The Mac receives terminal state/deltas; the workload and emulator of record remain in the guest. Presentation here ends at the decoded render-state artifact, **not** a rendered Mac frame.

## What ran

- Linux 6.8.0-151-generic aarch64, Ubuntu OpenSSH server 9.6p1 (package 1:9.6p1-3ubuntu13.20), Vim 9.1 (2:9.1.0016-1ubuntu7.20); macOS arm64/M4 Pro, OpenSSH 10.5p1, LibreSSL 3.3.6. rustc 1.97.1 on both, Zig 0.17.0 in a disposable guest directory only. The guest is on the **same physical Mac**; device independence is conditional on deployment to a separately powered host. No laptop sleep, VM reboot or real WAN impairment was induced.
- [Ghostty 2f1c682](https://github.com/ghostty-org/ghostty/tree/2f1c682bc2443198540ddf5eca5e863b65489fb5): its official tip release metadata at download named that precise commit, not just a moving branch. Both the Linux source archive (asset 858706466) and Apple's xcframework (asset 858711838) came from that release. The [Ghostty build](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/build.zig#L174) and [dependency manifest](https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/build.zig.zon) are pinned. Linux has a real ELF aarch64 shared library exporting the snapshot API. No alternate parser or pseudo-snapshot.
- [Mac](../../results/remote/final/mac-sha256.txt) and [Linux](../../results/remote/final/linux-sha256.txt) manifests pin all five compiled Rust source inputs and their distinct platform binaries. Same sources, different compilers' platform targets and native libraries. Mac links the official static archive; Linux links the locally built `libghostty-vt.so.1.0.3`. Verify against the recorded hashes before attributing differences to a backend.
- Both machines used private local directories. OpenSSH verified the pre-enrolled **development VM** host key. Agent, X11 and master connection sharing were disabled; the [effective test profile](../../results/remote/final/ssh-policy.txt) had no extra forwarded endpoints. Only the Unix owner socket was forwarded for observer traffic; control requests stayed guest-local. No writer keys or leases appeared in CLI arguments, network test logs, source, artifact names or the Mac profile. Untrusted remote/path metadata were not passed as shell source: OpenSSH's joined remote command uses explicit POSIX single quoting for controlled operands. Do not run this driver against production credentials or hosts.
- **Authority limit:** Linux sees SSH's forwarding peer as the authenticated guest Unix user, not the remote GUI/device. The socket can receive all protocol operations. On the forwarded socket we sent legitimate input and resize requests with **no valid writer key/lease**: the server returned its specific lease-denied error twice and kept 80×24 geometry. This is proof of the tested protocol distinction, not tenant isolation: a person with arbitrary SSH shell access under that same guest UID could read the writer file or start a guest-side management CLI. An untrusted observer would need a restricted account/subsystem or a separately authorized projection. Never give it same-UID general shell access and call that read-only.

## Why this is process continuity

The new guest owner launched a real interactive POSIX shell. The shell generated a random **nonexported** variable. It launched Vim with no user initialization, swap or Vim history; Vim created a second random variable and a modified, unsaved buffer. Linux `ps` reported the Vim PID equal to its PGID and foreground PTY group, with the original shell PID as session leader. An oracle compared both random values without publishing them. Two Mac render clients also attached at one cut, processed the **next event** (A received VT, B a row update), checked consecutive sequence numbers and produced byte-identical compared projections. Two additional wire readers were still subscribed when the local SSH transport was forcibly terminated.

A Vim timer updated in-memory state without a display. Both reader streams ended, and a separate authenticated query reported **zero** terminal subscribers and the same live owner incarnation. On a fresh SSH transport, new A/B clients decoded state again. Post-disconnect checks verified the exact same Vim PID, modified bit, buffer text, private variable and advanced timer; after Vim quit the same shell PID and its private variable remained. The pre/post oracle files themselves contain only synthetic data and cannot reconstruct Vim's heap; no app recovery command ran. [Exact sequence/PID/result evidence](../../results/remote/final/run.log). The short-lived samples do not establish continuous CPU progress during a partition, uptime beyond the test, full scrollback recovery, parser parity on every escape sequence, or identity security from a PID alone.

Explicit stop reported direct child reaped. A **successful** guest process query included PID 1 and no original owner or shell, and a separate positive guest round-trip succeeded. Inspecting the retired identity returned the observed missing-socket error and left the private directory without a listening socket. A deliberately launched *different* owner answered for its own new identity but explicitly rejected the formerly valid identity. Reconnect never called start-if-absent. Process-group behavior here is not a universal orphan cleanup guarantee.

## Timing

All values below are **measured end-to-end elapsed microseconds**, including launching a fresh local CLI, remote state acquisition, native decode, writing/syncing the projection. Workload for timing: the original idle shell after Vim quit, 80×24. A/B order alternated per iteration. Each new-tunnel sample additionally creates a fresh host-key-verified SSH connection, Unix forwarding and a bounded socket-readiness poll (25 ms poll granularity). Established-tunnel samples reuse transport but never a terminal client. These measurements cannot independently identify network RTT, paint, key latency, physical scanout or intrinsic parser speed.

| Route | Mode | n | p50 | p95 |
|---|---|---:|---:|---:|
| Existing SSH transport | A / snapshot | 40 | 7,177 | 9,909 |
| Existing SSH transport | B / rows | 40 | 7,019 | 9,177 |
| New SSH transport | A / snapshot | 20 | 77,229 | 92,925 |
| New SSH transport | B / rows | 20 | 76,382 | 91,189 |

Nearest-rank statistics from [summary](../../results/remote/final/summary.csv) and [existing](../../results/remote/final/attach.csv)/[fresh](../../results/remote/final/fresh-attach.csv) raw samples. No p99 from these small sets. A one-off first process launch was much slower (see log); it was not pooled. At one matched Vim cut through a live update A received **8,693 protocol bytes** total, B **13,574**; this is application data, not encrypted on-the-wire byte count, and one update is not representative of large scrolling screens or graphics. The final projection was 13,002 bytes in both cases ([digests](../../results/remote/final/projections.sha256)). A shared engine simplified equality here; equal projection does not certify hidden state, side effects, fidelity of every Unicode cluster or arbitrary binary snapshot compatibility.

## Reproduce

Use a disposable macOS account/guest and dedicated SSH configuration with a pinned host key, passwordless development credential and no additional configured forwards, agent or proxy. Both test hosts must have rustc; the guest needs standard Unix tools and Vim with timers. No root, daemon installation or production workspace changes. The driver starts standalone owners in new private `/tmp/kajo-native-wire.*` guest directories; stops only its own and leaves synthetic test files for inspection. It never scans an existing terminal directory or attaches to an existing job. Choose fresh output directories: artifacts use create-new writes.

1. **Build the Linux library in the guest.** Start in a new scratch directory. Verify the pinned archive SHA even if the official asset URL changes; do not substitute newer tip bits.

```sh
curl -fLsS https://github.com/ghostty-org/ghostty/releases/download/tip/libghostty-vt-source.tar.gz -o libghostty-vt-source.tar.gz
printf '%s\n' '0bd41903000c1bb53e34fcb776880b65a4be1df8f70c5f4c6ebce4a33b3c42ef  libghostty-vt-source.tar.gz' | sha256sum -c -
curl -fLsS https://ziglang.org/download/0.17.0/zig-aarch64-linux-0.17.0.tar.xz -o zig.tar.xz
printf '%s\n' '9e8d11661d4ae3bd57702a3832781e23ad151dde5798e16a5ccd503f65234ff8  zig.tar.xz' | sha256sum -c -
tar xf libghostty-vt-source.tar.gz
tar xf zig.tar.xz
scratch=$PWD
cd libghostty-vt-1.0.3-dev
ZIG_GLOBAL_CACHE_DIR="$scratch/zig-cache" "$scratch/zig-aarch64-linux-0.17.0/zig" build -j3 -Demit-lib-vt=true -Doptimize=ReleaseFast --prefix "$scratch/prefix"
```

Zig fetched the hash-pinned build dependencies; no global compiler installed. The [official compiler manifest](https://ziglang.org/download/index.json) publishes the Zig digest. The Linux source digest, not the moving tip label, is the release-content check.

2. **Compile the exact same host source on both platforms.** Copy only `research/native-execution/lab/host/{main,io,protocol}.rs` and `research/execution-independence/experiments/state-lab/{engine,wire}.rs` to guest scratch, preserving paths; compare using the manifests above. In the source root:

```sh
# Linux: set scratch to the absolute build directory from step 1.
rustc --edition=2024 -O research/native-execution/lab/host/main.rs \
  -L "$scratch/prefix/lib" -C "link-arg=-Wl,-rpath,$scratch/prefix/lib" -o "$scratch/native-host"
# macOS: use the checksum-verified pinned xcframework, not the app embedding ABI.
rustc --edition=2024 -O research/native-execution/lab/host/main.rs \
  -L "$xcframework/macos-arm64_x86_64" -o "$macscratch/native-host"
rustc --edition=2021 -O -Dwarnings research/native-execution/lab/remote/drive.rs -o "$macscratch/drive"
rustc --edition=2021 -Dwarnings research/native-execution/lab/remote/summary.rs -o "$macscratch/summary"
```

See the [pinned framework verification steps](../../../execution-independence/experiments/state-lab/README.md). Set the shell variables explicitly, to new private paths on the respective host. Only the guest paths used below must also be free of whitespace/colon for the narrowly scoped forwarding fixture.

3. **Drive from the Mac.** The local binary is a real Mac client, not a remote `ssh command` pretending to render locally. The driver uses SSH only as transport or for explicit guest management; no production credential or user shell environment is copied.

```sh
"$macscratch/drive" "$macscratch/native-host" "$ssh_config" "$guest_alias" "$guest_binary" "$new_output_dir" > "$new_output_dir/run.log"
(cd "$new_output_dir" && "$macscratch/summary" attach.csv fresh-attach.csv > summary.csv)
```

Create `new_output_dir` before shell redirection. A nonzero exit, timeout, mismatched state, malformed positive response or SSH failure is **not** a pass. The logs for earlier staging runs are separate, not pooled with the final dataset.
