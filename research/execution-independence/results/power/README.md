# Separate kernel, separate disk, explicit recovery

Measured on a new VZ Lima Ubuntu 24.04 aarch64 guest, no host mounts, 1 GiB RAM, 2 vCPUs, 6 GiB virtual disk. Image reported SHA-256 50e24e1fb79e89116e939d90aa7738f7af48c442fa1bc2510131e0b39c50348e. Rebuild only in **your own disposable instance**; never execute system power commands against the laptop, a user's session or the shared development VM. The replacement host was linux-dev in a freshly created private test directory. Guest A was stopped before the replacement-host restore; the disposable VM was removed after retaining and verifying the evidence.

1. `limactl start --name=<fresh-test-name> --tty=false --mount-none --containerd=none --cpus=2 --memory=1 --disk=6 template:ubuntu-24.04`. Probe uname, tmux, disk, lack of repository mount. In A: create private `/var/tmp/kajo-proof`, save `cat /proc/sys/kernel/random/boot_id > old_boot`, `tmux -S /var/tmp/kajo-proof/s -f /dev/null new-session -d -s console '/bin/bash --noprofile --norc -i'`; in that pane set `only_in_ram=17; echo 9 > /var/tmp/kajo-proof/supported.checkpoint; sync`. Record identity with `display-message -p '#{pane_pid} #{session_id}'`. [Before](before.txt).
2. **Physical sleep not tested.** `sudo -n rtcwake -m freeze -s 3` on this guest reported **set rtc wake alarm failed: Invalid argument**; no successful RTC suspend claim. Instead executed the Linux PM freezer *test stage* in A (`echo freezer > /sys/power/pm_test; echo mem > /sys/power/state; echo none > /sys/power/pm_test` as guest admin), then verified the original tmux pane PID **and** obtained `17` by expanding the variable in that original shell. [Freezer output](freezer.txt). This does not power down hardware or put the Mac into sleep.
3. `limactl restart --tty=false <fresh-test-name>`. Compare boot IDs, require `tmux -S .../s has-session -t =console` to fail. Start a new explicit recovery session on a different socket, read the checkpoint and print both the unexported variable (default unset) and the recovered value. [Restart](reboot.log), [after](after.txt): boot ID changed, attach-only gone, `ram=unset checkpoint=9`. No arbitrary process, terminal history or CPU/RAM checkpoint restored.
4. Make an explicit recovery kit in A. For repeatability, use a fresh Git repo with branch main, commit `engine.txt` containing `base`, set author/committer dates to 2026-01-01T00:00:00Z, then `git worktree add -qb review ../review main`. Append “unsaved to Git” to the tracked file. Create `sketch.txt`, `result.txt` and deliberately omitted `cache.tmp`. From the linked worktree: `git bundle create ../restore-kit/repo.bundle --all`, `git diff --binary HEAD -- engine.txt > ../restore-kit/dirty.patch`, copy **only** sketch.txt/result.txt, and `git rev-parse HEAD > ../restore-kit/revision`. Save explicit attention and exclusions in context. Generate SHA256SUMS over those six entries, tar them plus SHA256SUMS and copy the kit off-host. [Backup check](backup.txt), [actual synthetic kit](kit.tar.gz). No project/customer data or credentials.
5. Stop A; do not refer to its disk. The supplied **synthetic** kit alone is sufficient to reproduce the next test on B. In a fresh private directory:

```sh
tar -xzf /path/to/this/kit.tar.gz
sha256sum -c SHA256SUMS
git clone -qb main repo.bundle clone
git -C clone worktree add -qb review ../new-location origin/review
cd new-location
test "$(git rev-parse HEAD)" = "$(cat ../revision)"
git apply ../dirty.patch
cp ../sketch.txt ../result.txt .
grep -Fx 'unsaved to Git' engine.txt
cmp result.txt ../result.txt
cmp sketch.txt ../sketch.txt
test ! -e cache.tmp
git status --short
cat ../context
```

Finally deliberately alter **the disposable extracted** result.txt and require checksum verification to fail. [Restore and negative test](restore.txt). Checksums validated a known local fixture, not the authenticity/safety of arbitrary imported archives. A stayed offline, not physically destroyed. No continuous backup, index preservation, secret recovery or reliable app-specific recovery beyond this fixture is established.
