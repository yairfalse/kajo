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

Use a new private directory on a disposable test machine. With `umask 077` set, create `ROOT` and its subdirectories `t1`, `t2`, `t3`, `raw1` and `ids`. Put the test devices' explicit grant lines (`DEVICE observe,control`, for example) in `ROOT/grants`. `kt identity DIR` prints the two public names for a test device. Start the necessary components separately, in their own foreground terminals:

```text
native-host serve ROOT/t1       # repeat for t2 and t3
raw-host ROOT/raw1
kt-gateway quic ROOT 127.0.0.1:47200 ROOT/ids
kt-gateway iroh ROOT ROOT/ids   # configure the intended test relay if needed
```

Choose an explicit reachable lab interface only for cross-machine trials. Read the gateway fingerprint or ticket from its own terminal; do not publish tickets or unsanitized logs.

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
lab-run measure KT NEW_OUTPUT_DIR LINK          # the full latency set for one link
netlab LISTEN UPSTREAM delay=20 kbit=5000         # a shaped UDP path; dial LISTEN
lab-run paths BIN_DIR LINK_VIA_SHAPER LISTEN UPSTREAM T NEW_OUTPUT_DIR
```

Path transcripts are observations, not pass/fail assertions: inspect the individual replies, and redact local addresses and device identifiers before sharing raw logs.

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
