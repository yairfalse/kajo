# Decisions for execution-independent Kajo

**Status: proposed for qualification, not authorized for production.** These are bets a trial can disprove. The default shell must stay responsive, the person returning to a session must know exactly what survived, and maintainers must be able to change an engine or renderer without changing who owns the work. [Executive report](../README.md) · [method and failure ledger](../studies/failures-and-method.md).

## ADR 1 — Separate the execution from its views

**Decision.** A durable execution has exactly one owner. A workspace records a reference to it, not a master FD, PID, framebuffer, bearer token or restart command. An attachment is a revocable relationship with its own lifetime and capabilities. An unreachable owner is unavailable; mark an attempt ended only from an authoritative observation. A new process—even if restored to identical application content—is a new attempt. Expose **Detach view**, **Stop this execution**, **Forget reference** and **Recover a new attempt** as different operations.

**Evidence.** A separate owner retained a shell through client loss on both OSes; a terminal server reused display IDs after replacement; reboot lost the live execution but not deliberately stored context. Reacquiring a familiar socket is not reattachment. Embedding the owner inside the GUI retains this coupling. Requiring a machine-wide service introduces unnecessary failure modes for direct shells. ([Owner checks](../results/owner-lab/linux.csv), [mux observations](../results/mux-lab/mac/run.log), [reboot](../results/power/after.txt))

**Deployment trade-off.** Keep direct native sessions. A managed execution owner should initially be per-session or lazy per-user with independently bounded sessions; choose after aggregate memory, wakeup, logout and upgrade trials. Per-session isolates crash risk and upgrade drain at the cost of repeated processes/buffers. Per-user pools resources but has a wider failure domain. An embedded library in a *surviving owner* can work. External backends need neither design recreated by Kajo. Retain with zero viewers by explicit policy; reclaim on explicit stop or stated expiry, not on disconnection. Reaping a direct child is not proof every descendant stopped. [Ownership study](../studies/ownership-and-protocol.md).

## ADR 2 — Prefer one authoritative model; qualify native mux and replica options fairly

**Decision.** For a new Kajo-owned durable interactive terminal, pursue B: one emulation history, one source of replies, native clients consuming semantic revisions and bounded history pages. Run C as a peer architectural candidate and interoperability route. Consider A for explicitly compatible replicas where bandwidth or native fidelity warrants it. Do **not** implement three production stacks before one qualifies. The first durable release could reasonably ship **only C** if it meets the native and authority requirements. Conversely, do not retain two parsers just because Kajo already ships them.

| Trade-off | A · Matched replicas | B · Authoritative render model | C · Native mux adapter |
|---|---|---|---|
| Interactive fidelity | Engine features available locally if config agrees. Every viewer runs an emulator. | Host decides graphemes, modes, effects, history and geometry. Native client still owns shaping and input. Unsupported semantics must be explicit. | Mature job control, SSH deployments and topology. Native chrome can hide traditional split UI. Fidelity depends on backend and native adapter. |
| Bandwidth and latency | Compact VT tail for sparse fixtures; potentially large snapshot/history and per-client parse cost. | Skip transient frames but sparse text can expand. Batch dirty spans, page history/assets, prefetch likely rows. | Control-mode escaping, captures and synchronization cost. Nested Xvfb results do not certify the control-mode presenter. |
| Maintenance and versions | Match parser/width profiles, input/reply behavior and **snapshot byte** version. Stable C ABI does not settle the last question. | Own a semantic wire contract; never expose engine memory or renderer structs. Less parser divergence, more protocol surface. | External backend version/support matrix, recyclable identity, controls unsuitable for delegated access unless proved. The backend CLI remains an exit path. |
| Failure action | Abort or redraw on incompatible state. Signal partial history rather than silently treating it as complete. | Refresh from a committed revision on a gap; do not splice old row IDs into a new geometry. Drop slow view, not execution. | Attach only to an existing selection. If continuity cannot be established, stop automatic reconnection; explicit new selection can still be useful. |

**Why B despite its cost?** A native client should not need to reproduce the host's parser in order to draw, copy, search or observe. A presentation boundary can survive replacement of either host engine or renderer. The counterargument is strong: faithful modeling of images, Unicode, inputs, selection and history is substantial; a mature mux or A may provide better usability per year of maintenance. The measured A/B wire comparison is not equal-coverage for history and cannot choose the winner alone. [State experiment](../results/state-lab/run.log), [cross-engine case](../sources/frontier-corpus.log), [WezTerm and Rex precedents](../studies/rex-and-frontier.md), [control-mode study](../studies/backend-frontier.md).

## ADR 3 — Select engine, renderer and transport independently

**Decision.** Version what matters to the user: authoritative geometry, history coverage, grapheme text and width, wrapping, attributes/palette, cursor/modes, link/image placement references and advertised capabilities. Do not put pointers, serialized engine structs, glyph IDs, NSViews or GPU textures on the wire. Reset stale layout generations. A feature is not “supported” simply because colored pixels appear.

Test libghostty-vt and a Rust alternative on matched fixtures. Keep SwiftTerm's portable APIs and WezTerm's complete existing model in consideration; no reason to build adapters for all six. Keep a CPU oracle. First compare SwiftTerm's external AppKit view and a GTK-native model-fed path against one shared-GPU candidate. Own a new GPU renderer only if the adapters cannot meet measured acceptance or the shared path wins across both OSes **including native input and accessibility**. Kajo's Ghostty surface probe established neither full linkage nor a Linux surface ABI. [Engines](../studies/engines.md), [rendering scope](../studies/rendering.md), [Mac test limitation](../results/swiftterm/native-view.log).

**Authority path.** Distinguish read, sensitive history/artifacts, acquiring writer/resize, interrupt, stop, start and recovery. One writer generation controls the program’s canonical geometry; a second viewport pans or crops. IME preedit, selection and visual cursor belong locally; a committed shell action must not be guessed or repeated. A read-only observer must not be able to send handcrafted control messages that mutate the host. Bind operations to exact execution, attempt and grant; verify before effect. Try private Unix endpoints locally and system SSH with host-key checking remotely. No forwarding publication tokens, agent socket or credentials by default; no anonymous listener, remote command interpolation or automatic restart from output. A raw PTY tail can keep a synchronized A replica current; it is not a bootstrap, transcript or source of authority. ([Protocol analysis](../studies/ownership-and-protocol.md), [negative checks](../results/owner-lab/mac.csv))

```mermaid
sequenceDiagram
  actor Person
  participant K as Kajo view
  participant H as Execution owner
  participant P as Existing foreground job
  Person->>K: Choose an existing host and execution
  K->>H: Authenticate and verify existing incarnation and capabilities
  alt Denied or identity cannot be proved
    H-->>K: Denied, stale, incompatible or unavailable
    K-->>Person: No new job and no input sent
  else Authorized observer
    H-->>K: Snapshot or redraw at a committed boundary, coverage stated
    H-->>K: Ordered updates or paged history
    Person->>K: Request control
    K->>H: Acquire writer generation and canonical size
    H->>P: Apply only authorized input and resize
  end
  Note over K,H: Client lost. Owner drains within its retention policy
  K->>H: Reauthenticate and attach only to exact target
  alt Same owner and current view generation
    H-->>K: Continue from validated boundary or redraw
  else Missed updates
    H-->>K: Reset view with explicit gaps
  else New incarnation or host lost
    K-->>Person: Show last observation, no replay of uncertain input
    Person->>K: Optionally recover supported app as a new attempt
  end
```

## ADR 4 — Make the working context portable without a control plane

**Decision.** Give people a workspace they can identify independently of one laptop path. Resolve references to authorized hosts and checkouts on each installation. Reuse Workshop grouping, navigation/layout and Return; do not redefine old layouts as instructions to execute. References may span hosts; each execution and mutable worktree has one owner. Default to one host and one worktree; no global scheduler, automatic placement, distributed transactions, credential sync or path-based repository guessing.

Keep six promises separate: original process if the owner survived; screen/history if retained; workspace metadata if exported/backed up; distinct application resumption if supported; files/artifacts if an independent copy exists; human working context from explicit, source-qualified publications and decisions. Git owns revisions, worktrees and index; a backup owns captured dirty/untracked material. Kajo cannot resurrect process state from these records. A forgotten bookmark must not destroy a service. [Workspace design](../studies/workspace-and-integration.md), [reconstruction drill](../results/power/restore.txt).

**external task backend.** Consume task status, output gaps and retained results under external task backend grants. A common capability vocabulary is useful; a common wire or linked supervision library is not yet justified. Sharing a PTY helper only makes sense if the resulting code is genuinely independent of custody, authorization and retention, supports both OSes, and has an agreed owner and update policy. A external task backend interactive terminal, if independently worthwhile, belongs to external task backend; absence of that capability must never impair local Kajo. Never call a pipe view a TTY or interpret an “awaiting approval” OSC as a grant. external task backend study, [Rex protocols](../studies/rex-and-frontier.md).

## Release gates and a way back

These are **proposed** acceptance criteria, not numbers already attained. No experimental host or renderer goes into a release without explicit authorization, repeatable checks on supported platforms and a maintenance owner.

| Phase | Trial and acceptance | Stop or roll back when… |
|---|---|---|
| **0 · Common baseline** | Pin engine/renderer versions, terminal profile, binary, workload, cell geometry, retained history and quotas. Physical Mac plus native Wayland and X11. Synthetic shell, Vim/other TUI, build, Unicode, deep clean history, burst flood, slow observers and fake-agent state; include real agent only with a disposable authorized profile, otherwise mark untested. | Compared path transmits less information or times a different endpoint. Publish both figures without ranking them. |
| **1 · Qualify native control mode** | Native tabs/panes, explicit attach, no exposed mux interface needed. Test two clients, logout, disconnect, observer/canonical geometry and old/recreated IDs. Require original PID **plus unsaved application marker**, zero acknowledged unauthorized mutations (and an independent oracle that state did not change), and no implicit create. Compare keys, IME, alternate screen, search, selection and accessibility with direct Kajo. | Backend cannot enforce observer isolation: offer personal same-user attach only or no managed attach. If native integration fails but ordinary CLI works, keep manual attach; no data/commands migrated. |
| **2 · Compete B and A under equal semantics** | Same authoritative owner, history coverage and graphics scope. Test split UTF-8/OSC, alt state, resize during attach, add/remove images, schema skew, drop/duplicate/incomplete snapshot and reconnect after capture. Require semantic equality or explicit gap/denial, single responder and no duplicate input, clipboard or URL side effects. **Proposed latency gate:** p95 and p99 local key-to-present no more than one additional refresh interval over matched direct mode on same hardware under agreed idle/burst workloads. | A missing history or incompatible format → redraw/disable A, never silently replace. B passes cells but fails native IME, accessibility, graphics or keyboard → no B release. Source a better renderer/backend instead of weakening the gate. |
| **3 · Opt-in durability preview** | No process, network probe, account or transcript on default path. Mixed client/owner versions, host key change, revocation, stale PID/socket, owner crash, cleanup, quota failure, idle wakeups, suspend/logout and explicit retention. Qualify upgrades, distribution, support and uninstall separately. | Resource or control risk unacceptable: stop creating new sessions, preserve existing owner and compatible prior client/backend CLI until user explicitly stops it. Never kill live work or reinterpret old snapshots on downgrade. |
| **4 · Independent context and app recovery** | Export references and coverage without bearer credentials. Restore on clean host with missing and corrupt items. One supported app validates its own handle and creates a **new** attempt on explicit request; preserve old attempt and uncertainty. Verify ordinary Kajo starts with no optional backend installed. | Owner, retention, backup or grant cannot be proven → show a bookmark or last observation only. Do not infer checkpoint restoration, live migration or successful work from matching files. |

**Open questions that change the decision.** Does a person using C for real native tasks miss something worth owning a protocol for? With equal retained history and modern graphics, does B meet WAN latency, bandwidth and energy budgets against A? Can clients page old paragraphs while selection and accessible text stay correct through reflow? Which logout/retention guarantees can people understand and test? Can one independently deployable owner and one frame schema make two native apps *simpler* to maintain? Is external task backend's PTY use case distinct from Kajo's; are task results enough? Which editors and agents offer durable, non-secret recovery handles instead of replayable commands? These are reasons to invest in the next experiment, not to schedule a rewrite.
