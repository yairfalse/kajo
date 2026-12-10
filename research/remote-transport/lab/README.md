# Transport lab

Research binaries, not Kajo production. They start only their own processes, in
private directories you name, and use no project, shell profile or credential.

```sh
cargo build --release                       # local path only: std, no runtime
cargo build --release --features net        # + SSH helper (tokio)
cargo build --release --features quic       # + Quinn
cargo build --release --features quic,iroh  # everything
```

Use a private `CARGO_TARGET_DIR`. The owner is `native-host` from
[the native execution lab](../../native-execution/lab/host/README.md); build it as
described there on each machine (it links the pinned libghostty-vt).

## A host

```sh
scripts/host-up.sh BIN_DIR NATIVE_HOST NEW_ROOT 0.0.0.0:47200 "DEVICE observe,control" [relay=URL|n0] [prio=1]
```

starts three terminals (`t1` to `t3`), a raw PTY (`raw1`), a Quinn gateway and an Iroh
gateway, and prints the host's Quinn fingerprint and Iroh ticket. `NEW_ROOT/grants`
holds one `DEVICE word,word` line per paired device; words are `observe`, `control`,
`stop`. `kt identity DIR` prints a device's two public names. Process ids are in
`NEW_ROOT/pids`; stop them by those ids.

## A client

```text
kt unix:ROOT                                         local, no gateway
kt ssh:SSH_CONFIG,ALIAS,REMOTE_GATEWAY,REMOTE_ROOT,DEVICE
kt quic:ADDR,HOST_FINGERPRINT,IDENTITY_DIR[,idle=MS][,ka=MS][,early]
kt iroh:TICKET,IDENTITY_DIR[,relay=n0|URL][,relay-only]
   ...+mux                                           one multiplexed stream per terminal
```

followed by `ops T`, `connect-bench N`, `attach-bench T A|B N`,
`input-bench T N [flood=T2] [hist=T2] [bulk=BYTES] [bulkon=T]`, `raw-bench T N` or
`repl` (scripted steps on stdin; the list is at the top of
[kt.rs](src/bin/kt.rs)). `KT_SAMPLES=DIR` writes raw samples. `KT_PATHS=1` on an Iroh
gateway logs its path changes; `KT_TRACE=iroh=debug,noq_udp=debug` prints Iroh's trace.

## The experiments

```sh
scripts/measure.sh KT OUT_DIR LABEL LINK          # the full latency set for one link
netlab LISTEN UPSTREAM delay=20 kbit=5000         # a shaped UDP path; dial LISTEN
scripts/path-scenarios.sh BIN_DIR LINK_VIA_SHAPER LISTEN UPSTREAM T WORK_DIR
```

The [recorded firewall trial](../results/connectivity/udp-blocked.log) used a disposable Linux guest. Its original privileged wrapper is not distributed: it assumed ownership of a machine-wide firewall table. The userspace shaper below exercises loss without changing the machine firewall; it is not equivalent to a real firewall trial.

`netlab` takes commands on stdin: `drop on|off`, `rebind`, `delay MS`, `kbit N`,
`record N FILE`, `replay FILE`.

## Known limits

- The gateway is research quality: no fuzzing, fixed caps, a 250 ms poll for
  revocation. Do not expose it to a network you do not control.
- Iroh on macOS cannot keep a connection whose local address is 127.0.0.1 (seen with a
  VPN as default route). Test Iroh between distinct addresses.
- A flooded owner drops calls without replying; the flood in `input-bench` therefore
  ends by its own alarm and not by an interrupt.
- Lab keys are 0600 files in the identity directory.
