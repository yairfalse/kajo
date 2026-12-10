# Portable verbs, independent processes

The experimental controller uses one short-lived command per operation. Only the execution owner stays up. No database, listening catalogue service, automatic startup, or production Kajo dependency is added. The optional result adapter invokes an explicitly provisioned sibling Kajo CLI with an isolated data profile. Rust crate versions are pinned in [Cargo.lock](Cargo.lock); compile on the target host.

## Reproduce locally on macOS or Linux

Build the [native host](../host/README.md) first, including the pinned VT library (Linux instructions [here](../remote/README.md)). From this crate directory, set `NATIVE_HOST_BINARY` to that built binary. On dynamically linked Linux builds keep its pinned .so available at the built rpath. Use a short private absolute path; Unix socket paths have platform length limits. Only use a new catalogue and synthetic Git directory. No real transcripts or account settings are needed.

```sh
umask 077
scratch=$(mktemp -d /tmp/kr.XXXXXX)
scratch=$(cd "$scratch" && pwd -P)
git init -q "$scratch/tree"
printf '%s\n' synthetic > "$scratch/tree/demo.txt"
cargo test --locked --target-dir "$scratch/build"
cargo build --locked --release --target-dir "$scratch/build"
bin=$scratch/build/release
install -m 755 "$NATIVE_HOST_BINARY" "$bin/native-host"
chmod 755 "$bin/kajo-fixture-counter"
# Optional: use a known trusted Kajo CLI 0.2.0; omit both lines to skip Return.
ln -s "$(command -v kajo)" "$bin/kajo"
export NATIVE_PROVE_RETURN=1
"$bin/prove-resources" "$scratch/tree" "$bin/native-resource-lab" "$scratch/catalogue"
```

For a remote run, build and install the same components and synthetic tree on the remote host. Use a dedicated SSH configuration with an already verified host key. From the Mac, substitute **absolute remote paths** and a fresh catalogue:

```sh
"$bin/prove-resources" "$remote_tree" "$bin/native-resource-lab" remote \
  "$private_ssh_config" "$alias" "$remote_bin/native-resource-lab" "$new_remote_catalogue"
```

The catalogue helper uses `ssh -T`, no agent/X11/port forwarding, strict host checks and no inherited master connection. Only validated fixed remote paths and `rpc` become remote-shell syntax; action fields travel on stdin as bounded JSON. Discovery (`list`) returns the catalogue ID; remote management requests must use `on HOST_ID ...`, and live operations also require the exact attempt fence. This is owner-level administration, **not a read-only observer credential**. The separate [live SSH trial](../remote/README.md) tunnels an observer stream and tests explicitly denied controls.

| Verb (after local catalogue or remote prefix) | Result |
|---|---|
| `init`, `list`, `on HOST_ID inspect ID` | Create new private host catalogue, explicitly enumerate resources, inspect known/unknown child state without starting it. |
| `on HOST_ID create NAME shell\|counter-v1 WORKSPACE ABSOLUTE_GIT_ROOT` | New stable resource plus attempt token, private control dir and independent PTY owner. |
| `attach ID FENCE A\|B N`, `input ID FENCE TEXT`, `resize ID FENCE COLS ROWS` | Attach N frames and emit final structured binary viewport, or issue fenced control. Never pipe binary output or retained events to an interactive terminal. |
| `rename ID NAME`, `forget ID`, `stop ID FENCE` | Change label, clear bookmark, or explicitly stop and confirm direct child reap. Only stop touches the process. |
| `retain ID FENCE FIRST_SEQUENCE`, `retained ID FENCE` | One deliberate bounded capture per attempt; read the captured file after stop. Header records range; exit 4 for partial coverage. Not semantic scrollback. |
| `recover ID FENCE` | Only after confirmed stop of the fixed checkpoint fixture, start a new attempt and PID with the saved counter. Never run text from output or spec. |
| `save-result ID FENCE FILE:LINE MESSAGE`, `show-result ID FENCE` | Use Return in this host's private test profile; one selection per attempt, independent of PTY state. Absolute repository mappings remain host-local. |

After discovery prefix the remaining remote verbs with `on HOST_ID` too. [Black-box assertions](src/bin/prove-resources.rs) include same PID plus unexported shell state, full/evicted historical ranges, stale fence refusal, checkpoint vs unsaved data, and selected result after stop. [Final Mac log](../../results/resources/mac-final.log) and [final remote log](../../results/resources/ssh.log) exercised Return. An earlier [Linux refusal](../../results/resources/ssh-fixture-refused.log) occurred with a group-writable fixture binary and left an unconfirmed attempt; installing a non-group-writable file and starting a *new* catalogue passed. Do not re-run or “fix” by relaxing the launch guard.

**Research limitations:** private owner-operated dirs and trusted binaries, not hostile same-user isolation. Labels and paths are not portable repo identities. No automatic reconciliation or migration, distributed catalogue, idle timeout policy, off-host backups or unlimited recordings. At most 128 terminal resources, 32 attempts each, one explicit archive and result link per attempt; a forgotten resource still consumes a slot. A future eviction/delete policy must not silently kill another person's job.
