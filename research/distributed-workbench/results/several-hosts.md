# Several hosts, one list

29 December 2026. macOS 27.2 on Apple silicon, two Linux virtual machines on the same computer.
CLI and Mac hosts from `ba3fb20`, whose host code is that of `f68b84e`; Linux hosts from builds of
28 December. All hosts and terminals were made for this run and removed after it.

**Set-up.** Four hosts: two on the Mac with their own `KAJO_HOST_HOME`, and one on each Linux
machine through the system's SSH with pinned keys. On each, three terminals: `build`, `build` and
`shell`. A script asked all hosts at the same time with `kajo terminal [--ssh ALIAS] list`. It was
a throwaway; the lasting version is the test that step 3 of the [plan](../README.md#7-plan) adds,
when a client in this repository merges the lists.

```text
A1 12 terminals on 4 hosts, 12 different handles, 4 host ids, names ['build', 'shell']; all lists together 98 ms
   per host ms: {'mac-a': 10, 'mac-b': 9, 'linux-1': 93, 'linux-2': 92}
A2 send: {"of":21,"repeat":false,"sequence":1,"state":"written","why":null,"written":21}
A3 linux-1 cut: others [('mac-a', 3), ('mac-b', 3), ('linux-2', 3)]; linux-1 says 'kajo terminal: failed to fill whole buffer' exit 1; 135 ms
A4 back: same handles and same process ids everywhere: True
   private value kept in the one, absent in its namesake: [True, False]
A5 stop/remove: 0 0
   old handle after a replacement with the same name: exit 1 kajo terminal: No such file or directory (os error 2)
A6 killed owner: [('build', 'unknown'), ('shell', 'running'), ('build', 'running')] partial False [] exit 0
M1 list of  3: p50 8 ms, max 10; owners 2.9 MiB each, shells 5.3 MiB each
M1 list of 10: p50 9 ms, max 10; owners 3.0 MiB each, shells 6.3 MiB each
M1 list of 30: p50 11 ms, max 13; owners 3.1 MiB each, shells 6.5 MiB each
M1 list of 60: p50 32 ms, max 102; owners 3.1 MiB each, shells 6.5 MiB each
B1 one frozen terminal on mac-b: list took 3012 ms, exit 0, partial False, [('build', 'unknown'), ('shell', 'unknown'), ('build', 'running')]
   thawed: [('build', 'unknown'), ('shell', 'running'), ('build', 'running')]
B2 OSC 7501 and a bell: only the text after them on the screen | fields a client gets about it: none
M2 linux-1: fresh ssh to first whole screen p50 84 ms, max 89
M2 linux-2: fresh ssh to first whole screen p50 92 ms, max 134
M3 tmux: 60 sessions, one server of 4.5 MiB, listed in 15 ms
   after its server is killed: 0 sessions left
```

The line for B2 is shortened; the others are as printed.

**What it shows**

- Merging needs nothing but the handles. No host learned of another.
- An unreachable host costs the others nothing, but its reason is lost: the CLI sends the error
  output of `ssh` to nowhere, so a closed port, a refused key and an unknown host key all read
  "failed to fill whole buffer".
- A frozen owner (stopped with `SIGSTOP`) makes the list wait 3 s. The host asks its owners one
  after another ([registry.rs](../../../Experiments/PersistentTerminal/src/registry.rs), `list`),
  so by reading the code several add up; that was not run.
- A list with a terminal in state `unknown` is not marked partial. That is defensible, since every
  terminal is named, but a client must show `unknown` as its own state.

**What it does not show.** The cut host was a closed port, not a network that goes silent while a
list is under way. No phone and no real network took part. Nine samples for each time, on a busy
computer. Memory is resident memory as `ps` reports it, on the Mac.
