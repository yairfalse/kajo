# Signed-out Codex under a disappearing client

**Measured.** The actual [Codex CLI 0.175.0](https://github.com/openai/codex/releases/tag/rust-v0.175.0), [Git e238de1](https://github.com/openai/codex/tree/e238de1bcd1053af0d24da373a37391f5dd4df63), remained on its signed-out alternate screen with the same process identity after its tmux control client was killed. A fresh control client attached to that same pane. This is a real agent TUI lifecycle smoke, not a model run, conversation replay, signed-in workspace, native Kajo window, or proof of interactive task resumption.

- **Environment:** Linux aarch64 Lima guest, Ubuntu 24.04.5 LTS, kernel 6.8.0-151-generic, tmux 3.4, bubblewrap 0.9.0. Standalone official `codex-aarch64-unknown-linux-musl.zst` release asset ID 853220291; SHA-256 `ceab5ff3bb64e46e0514ab960b6b4acb1778e9295adbb3e0a2ab932ac091ee32`, checked before decompression. No system installation.
- **Isolation:** The release download happened **outside** the workload sandbox. The TUI itself ran with a cleared environment, empty tmpfs profile and workspace, no host home/config/etc mounts, 0 non-loopback network interfaces and 0 IPv4 routes. It ran as VM uid/gid 65534 with effective capabilities 0 and no-new-privileges. No tokens, existing chats, model, shell commands sent to the agent, or real workspace. Sudo was used to construct the namespaces, not to run Codex with root privileges.
- **Observation:** [Raw numeric observations](observations.txt). Every sample verified the **actual Codex PID and kernel start tick**, not the tmux pane wrapper's PID. Clients: 0 → 1 → 0 → 1 → 0. Each client PID was checked against tmux before SIGKILL. Same `%0`, 80×24, alternate screen on, nine nonblank rows and four sign-in-hint rows in every sample. No screen capture or transcript saved: the generated pane was reduced to counts in memory. Explicitly stopping the private tmux server then removed the Codex PID. No process restart, reboot, restore from disk, program input, provider call, network access by Codex, UI pixel equivalence or performance claim.
- **Correction retained:** In [the preparatory attempt](wrapper-preflight.txt) killing a shell function's wrapper did **not** disconnect its tmux client; counts went 1 → 1 → 2. That attempt is not detach evidence. The final run directly started each tmux executable, verified its PID, and additionally removed root mapping on the VM side.

## Reproduce on a disposable Linux aarch64 VM

Do not point at an existing profile, socket, or session. Run the following in the VM. Only the publicly downloadable program should be reachable through the temporary parent; keep the control socket and FIFO inputs under mode 0700. The namespace setup needs a usable `sudo -n bwrap`. If isolated network/filesystem or unprivileged execution cannot be established, skip the trial; never fall back to the real user environment.

```sh
stage=$(mktemp -d)
mkdir -m 700 "$stage/control"
cd "$stage"
curl -fLsS https://github.com/openai/codex/releases/download/rust-v0.175.0/codex-aarch64-unknown-linux-musl.zst -o codex.zst
printf '%s\n' 'ceab5ff3bb64e46e0514ab960b6b4acb1778e9295adbb3e0a2ab932ac091ee32  codex.zst' | sha256sum -c - && zstd -qd codex.zst -o codex && chmod 755 codex
chmod 711 "$stage"
sock="$stage/control/mux.sock"
printf '%s\n' 'set -g remain-on-exit on' > control/tmux.conf
tmux -S "$sock" -f "$stage/control/tmux.conf" new-session -d -x 80 -y 24 -s signedout \
  sudo -n bwrap --unshare-net --unshare-pid --unshare-uts --unshare-ipc --die-with-parent \
  --cap-drop ALL --cap-add CAP_SETUID --cap-add CAP_SETGID --cap-add CAP_SETPCAP \
  --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib \
  --ro-bind "$stage/codex" /codex --proc /proc --dev /dev \
  --perms 0777 --tmpfs /tmp --perms 0777 --tmpfs /profile --clearenv \
  --setenv HOME /profile --setenv PATH /usr/bin:/bin --setenv TERM xterm-256color \
  --setenv LC_ALL C.UTF-8 --chdir /tmp -- /usr/bin/setpriv --reuid=65534 --regid=65534 \
  --clear-groups --no-new-privs --bounding-set=-all --inh-caps=-all --ambient-caps=-all -- /codex
```

After two seconds, resolve the pane PID via `tmux -S "$sock" display -p '#{pane_pid}'`; find `codex(PID)` **under that process only**, using `pstree -p`. Set `p` to that PID. Check `awk '/^Uid:|^CapEff:|^NoNewPrivs:/' "/proc/$p/status"`, `sudo -n nsenter -t "$p" -n ip -o link` and field 22 of `/proc/$p/stat`. All process observations are for the synthetic fixture. Sample with:

```sh
tmux -S "$sock" display -p 'clients=#{session_attached} pane=#{pane_id} alt=#{alternate_on} width=#{pane_width} height=#{pane_height} dead=#{pane_dead}'
tmux -S "$sock" capture-pane -p | awk 'NF{n++} /ign in|og in|uthenticat|account/{a++} END{printf "nonblank_rows=%d auth_hint_rows=%d\n",n,a}'
```

Open a FIFO with no user input on it; start **tmux itself**, not a wrapper. Repeat the sample and kernel-start-tick check before and after killing the client, then repeat with a new client. No input to the signed-out program is necessary.

```sh
mkfifo "$stage/control/in"
exec 3<>"$stage/control/in"
tmux -S "$sock" -C attach-session -t signedout <"$stage/control/in" >/dev/null & client=$!
sleep .5
test "$(tmux -S "$sock" list-clients -F '#{client_pid}')" = "$client" && kill -KILL "$client"
wait "$client" || :
# After the second fresh client trial and its detach:
tmux -S "$sock" kill-server
```
