# Terminals on several machines, one workbench

**Assessment, 29 December 2026. Nothing here is built because it is written here.** The
owner's brief asks how Kajo becomes a workbench for terminals that run on several
machines, and asks for an assessment before any code. This is that assessment: what
exists, what others do, what is missing, a model, the experiments still needed, the
risks and a plan. The decisions are in [decisions.md](decisions.md), today's experiment in
[results/several-hosts.md](results/several-hosts.md).

Words used below: **tested** means a test or a recorded run in this repository;
**documented** means the vendor's page says so and nobody here tried it; **not stated**
means the pages read do not say. Kajo is described at `f68b84e`; what waits in an open pull
request is called open.

## The answer in short

1. **No hub is needed.** Four independent hosts already merge into one list on the client.
   Twelve terminals with only two different names stayed distinct, one unreachable host
   left the other three alone, and coming back found the same processes (tested today).
2. **The host side is strong and the finding side is weak.** Ownership, control and input
   receipts are well tested. What is missing is seeing all work in one place, knowing what
   needs you, and reading a result without the terminal around it.
3. **Two things are worse than they should be.** One frozen terminal holds up its host's
   whole list for 3 seconds, and a host that cannot be reached is explained to the person as
   "failed to fill whole buffer". Both were fixed the same day (#258); the evidence is under
   "Lists" in [validation.md](../../docs/persistent-v0/validation.md).
4. **Against Rex, a list with status is catching up.** What Rex's pages do not offer is a
   stated answer to "did my input arrive?" and results tied to the execution they came from.

## 1. What Kajo has today

| Capability | State | Evidence, or what is missing |
|---|---|---|
| A terminal outlives every client; one owner process each | Tested | `the_same_execution_survives_zero_clients_and_a_replacement_is_not_it`; an owner killed today took down only its own terminal |
| Identity: host, terminal, incarnation | Tested | An old handle never reaches a replacement of the same name, also with several hosts |
| Several observers see the same screen | Tested | `two_clients_show_the_same_expected_grid_at_the_same_host_sequence` |
| One writer, a lease of at most 5 s, no stealing | Tested | `after_control_passes_the_old_writer_can_neither_write_resize_nor_release` |
| Input receipts; nothing is sent twice after a cut | Tested over SSH | `over_ssh_a_cut_after_the_host_wrote_a_submission_leaves_one_copy` and its siblings |
| Reattach after a cut or a silent network | Tested on one machine | `over_ssh_the_view_reattaches_after_the_network_goes_silent`; not on a real mobile network |
| Input stays quick during a flood | Tested locally | Receipts within 2 ms beside a megabyte of output; slow links below |
| History and search on the host | Tested | At most 512 KiB for each terminal. The phone app does not use it: it cannot scroll back |
| Phone app: watch, type, dictate | Tested in the simulator; the owner has watched and typed on an iPhone | No recorded run on a phone of locking, a change of network, VoiceOver or a hardware keyboard |
| Several machines on the phone | Partly | It stores several and lists the terminals of one at a time; it keeps name and state and drops folder and project |
| Lasting shells in the desktop apps | Linux only, local host only | `rust/lasting.rs`. The Mac app has none; neither app opens another machine's terminals |
| Remote terminals from the CLI | Tested | `kajo terminal --ssh ALIAS …`, one host for each call |
| Program status | Missing | The engine notices a bell; no client of a hosted terminal hears of it. `OSC 7501` is read and dropped |
| Results on another device | Missing | Return records stay on the machine that made them |
| Where a result came from | Partly | A record can name its terminal and worktree; it does not name the commit it examined, or a hosted execution |
| Rights for each device | Missing | The phone's key reaches only `kajo-host`, but there it may create, stop and remove as well as watch |
| Finding hosts, pairing, router setup, mesh | Designed only | `docs/remote-access.md`; the network parts are withdrawn, see [decision 1](decisions.md) |

## 2. What others do

Read on 29 December 2026. Rex: its documentation, Mac 1.0.2, iOS 1.0.4, `OSC 7501` draft
0.4; nobody here has run it. Mosh: its site, 1.4.0, and the 2012 paper. tmux: its manual and
wiki, 3.8; run here.

| Question | SSH | SSH + tmux | Mosh | Rex | Kajo |
|---|---|---|---|---|---|
| Work survives a lost client | No | Yes | Yes; a new client needs tmux ([site][mosh]) | Yes, "keeps running when no app is connected" ([doc][rex]) | Yes |
| One crash takes how much | One session (inferred) | Every session of that server (tested: 60 of 60) | One session (inferred) | Not stated | One terminal (tested) |
| Two people type at once | – | Both go into one line ([tested earlier][mux]) | Not stated | Ownership events exist; the rule is not stated ([events][rexev]) | One writer, the other is refused (tested) |
| Did my input arrive? | Not said | Not said | Not said | Not stated | A receipt, or "may have been sent" (tested) |
| Several machines together | No | Not stated | Not stated | Yes ([hosts][rexremote]) | Each separately |
| Program status | Only what the local terminal shows | Bell, activity, silence | Not stated | Five states, progress, messages ([spec][osc]) | No |
| Slow or lossy network | Everything queues | As SSH | Skips to the newest screen; Ctrl-C works within a round trip ([paper][paper]) | Not stated | Drops a viewer that falls four updates behind, which attaches again |
| After a host restarts | Nothing | Not stated | Not stated | New shells in the old layout, and programs that a trust rule accepts are started again ([restore][restore]) | Nothing, and says so |
| Scrollback | Local | Yes | Visible screen only ([site][mosh]) | About 64 MiB ([CLI][rexcli]) | 512 KiB |
| Memory on the host | – | 4.5 MiB for 60 sessions (tested) | Not measured | Not measured | About 3 MiB for each terminal (tested) |

**Rex.** One server runs the shells; sessions, windows and blocks have identifiers that are
"never reused". Its restore is not a checkpoint: its own upgrade page says "Restarting ends
every program in every session". The original process never comes back; a program that has
named its own resume command is started again if a rule trusts it. Anyone connected "can do
anything that server can". Pairing a phone uses Tailscale's relays.

**`OSC 7501`** is worth supporting instead of inventing another. It has states `idle`,
`working`, `done`, `blocked` and `error`; `blocked` can say permission, question or auth.
A terminal may ignore it, it asks for no Rex software, and it treats everything as
untrusted text. It is a draft with four revisions in two weeks, its page names no licence and
no other terminal, and whether coding agents send it by themselves is unknown.

**Mosh** synchronises what the screen is, not the bytes that made it. So does Kajo: the host
owns the grid and clients hold copies. The difference is on a slow link. Mosh computes a
change from any state to the newest one, about one in flight, so queues stay short. Kajo's
owner sends every change in order and disconnects a viewer whose queue of four is full. In the
[transport study](../remote-transport/results/README.md) that happened up to 4,138 times in
one run. The lesson fits into Kajo's relay and needs no UDP.

**Predicted typing** brought Mosh's median response from 503 ms to under 5 ms on a 3G network,
with 0.9 % of keystrokes shown wrongly for a moment. Kajo should not copy it now. On the phone
a line is written locally and sent whole, so there is no echo to wait for, and a wrong guess
inside a full-screen program is a screen that was never there. Measure typing from a desktop
over a slow link first.

**tmux** is the comparison that counts, not plain SSH. It is everywhere, light, scriptable,
and its control mode has flow control (`pause-after`). Kajo loses on memory, history and
years of trust.

## 3. What is missing

| Gap | Why it matters | Size |
|---|---|---|
| No list across machines in any client | It is the first thing a person wants on a phone | Small on the host, a page in the app |
| A frozen terminal delays the list by 3 s, and several add up | The list must be the most dependable part | Fixed in #258: 0.4 s |
| "Failed to fill whole buffer" for every unreachable host | A person cannot tell a wrong key from a sleeping machine | Fixed in #258 for the CLI; the phone's own SSH client already gave reasons |
| Nothing says "needs you" | Without it the list is a longer list of terminals | Medium: read, bound and carry the status |
| Slow links disconnect the viewer | This is the train | Medium, in the relay |
| Results stay on their machine and do not name their commit | "Tests passed" means little without "of what" | Medium, and a protocol change |
| Any paired key may stop or remove | Matters with a second device or person | Medium, security review |
| 512 KiB of history, no scrolling on the phone | Reading what happened is most of the use | Small for the phone; the limit is a memory question |

## 4. The model

```mermaid
flowchart LR
  subgraph client["Client: phone, desktop or CLI"]
    C["Catalogue: merged list, last seen, drafts"]
  end
  subgraph h1["Host A"]
    A1["owner: terminal"]
    A2["owner: terminal"]
    R1["results"]
  end
  subgraph h2["Host B"]
    B1["owner: terminal"]
  end
  C -- "SSH or a local socket" --> h1
  C -- "SSH or a local socket" --> h2
```

- **A host is the only authority for its terminals.** Hosts do not know about each other.
- **The client merges.** It asks each host by itself, at the same time, and keeps the answers
  apart by handle. Nothing is synchronised between clients, and no name is an identity.
- **A list entry has a source and an age.** What the client remembers of an unreachable host
  is shown as last seen, never as running or ended.

| A host, seen from a client | Shown | Never concluded |
|---|---|---|
| asking | the old list, marked with its age | that it is empty |
| answered | its terminals | |
| answered in part | its terminals and "not the whole list" | that the rest ended |
| unreachable, with the reason | last seen, with the time | that any terminal ended |
| another key than the pinned one | refused | that it is the same machine |

**Four kinds of statement stay apart**, in the data and on the screen:

| Kind | Example | Who says it |
|---|---|---|
| Observed by the host | the process runs; its terminal is closed; the bell rang | the owner process |
| Reported by a program | "blocked: allow the migration?", "68 %" | the program, unverified |
| Published result | 48 tests passed, commit `abc`, at 14:02 | a tool, with its source |
| Decided by a person | approved, dismissed | the person |

A program's report never becomes a result, and no screen text is read to guess either.

## 5. Experiments

| | Question | State |
|---|---|---|
| A | Several hosts, one list | **Done for the CLI** on four hosts. Open: the same from the phone app |
| B | Two clients, one execution | Done earlier. Open (#256): a phone that types gives the terminal its own shape, because the owner found the type too small; a watching one does not |
| C | Two writers | Done earlier, including late input after control has moved |
| D | Bad networks | **Partly**: 40 ms and 5 Mbit/s. Open: loss, jitter, 100 to 500 ms, tmux and Mosh beside it, a real phone on a train |
| E | Uncertain input | Done earlier, before and after the host wrote it, over SSH |
| F | Output flood | Done locally. Open: on a slow link, where the viewer is dropped |
| G | Program status | **Probe only**: `OSC 7501` leaves the screen clean and reaches no client |
| H | A result read elsewhere | Not started |
| I | Failures | Owner crash and reboot done earlier. Open: an app killed by iOS, a host asleep |

Most useful next: D with loss and delay, because it decides whether the relay must skip to the
newest screen; and G with real programs, because it decides whether "needs you" can work.

## 6. Risks

- **A paired key is close to a login.** It can start a shell and type into it. Say so, and
  separate watching, typing and managing before a second person gets one.
- **Status is a way to lie.** Any program, or a file shown with `cat`, can claim "blocked:
  permission". It may draw attention. It must never press a key or offer an approve button that
  types.
- **One stream carries everything.** On SSH at 40 ms and 5 Mbit/s a keystroke behind 1 MiB took
  1.75 s. Lists, history and results must stay small or wait.
- **A draft protocol moves.** Keep the reader small, and never let another part depend on its words.
- **A phone's list of machines is sensitive.** Only the phone's own key is in the Keychain. Addresses, user
  names and pinned host keys are in the app's ordinary settings, which a backup of the phone may copy.
- **Memory grows with terminals.** 60 cost about 190 MiB where tmux needs 4.5, shells not counted in either. Fine for people,
  not for hundreds; it is the price of one crash taking one terminal.

## 7. Plan

Each step ships by itself and is proven before the next begins.

| Step | What a person gets | Proof |
|---|---|---|
| 1. Finish the phone's terminal (#255, #256) | Large type, Return, no lost drafts | Its live check; the owner's hands |
| 2. Honest lists (done, #258) | A list in under half a second beside a frozen terminal; a reason for every unreachable host | A stopped owner process, a wrong key, a missing helper, a closed port |
| 3. All work on one page | Every terminal of every machine, with folder and project, and swiping between them | Experiment A from the app: equal names, one host cut, the same processes after |
| 4. Needs you | Blocked, failed and finished on top, each marked as reported | Experiment G: real programs, hostile and oversized reports, a program that dies while "working" |
| 5. Bad networks | The newest screen instead of a disconnect; scrolling back | Experiment D beside tmux and Mosh, then a train |
| 6. Rights for each device | Watch, type and manage as separate permissions | Every refused operation, and a removed device cut off |
| 7. Results elsewhere | Tests and diffs as pages, with commit and execution | Experiment H: a result whose worktree has moved on says so |
| 8. Resume, if wanted | Starting a program again by explicit choice | Nothing starts by itself |

**Two changes to the order in the brief.** Status comes before network work, because reconnecting
is already well tested and status does not exist. Rights come before results, because results are
the first thing worth showing to someone else.

## Why use it, and what not to build

- **Instead of SSH and tmux:** you want to know whether your input arrived, one person types at a
  time, and one crash takes one terminal. If you need none of these, tmux is lighter.
- **Instead of Mosh:** you want to leave a phone and continue at a desk without tmux. On a bad
  network Mosh is better today.
- **Instead of Rex:** today, mainly the receipts, one terminal for each crash, open source and no
  relay. Rex is ahead on machines in one place, status, history, automation and platforms.
- **Different but not useful by itself:** 128-bit handles, incarnations, sequence numbers. People
  notice only what these prevent.
- **Not to build:** a VPN, a mesh, a relay, discovery over a public network, router setup, accounts,
  a scheduler, a required agent, automatic restarts, or a button that approves by typing.

## Limits of this assessment

Rex was read, not run, and its command reference and changelog only in part. Mosh was not run.
The two Linux hosts are virtual machines on the same computer as the client, so times say
nothing about a network. The machine was busy (load about 14 on 12 cores), so read times as
orders of size. No phone took part in today's experiment.

[mosh]: https://mosh.org/
[paper]: https://mosh.org/mosh-paper.pdf
[rex]: https://www.superlogical.com/rex/docs/what-is-rex
[rexev]: https://www.superlogical.com/rex/docs/reference/events
[rexremote]: https://www.superlogical.com/rex/docs/linux/remote-access
[rexcli]: https://www.superlogical.com/rex/docs/reference/cli
[restore]: https://www.superlogical.com/rex/docs/features/session-restore
[osc]: https://www.superlogical.com/rex/docs/build/program-status
[mux]: ../execution-independence/README.md
