# When is it the same terminal?

**Kajo 2 / Salomoniko · proposed backbone contract.** This document defines what Kajo may tell a person who leaves work on one device and returns on another. It does not change the shipping shell, select a mobile toolkit, or introduce a wire protocol. [Salomoniko](salomoniko.md) sets the architectural direction; [KPT1](persistent-v0/contract.md) describes the existing experimental implementation. **Today** below means evidenced at `d38530c`; **required** means a condition for the proposed shared client, not a claim that it ships.

Start a build at the desk. Close the window. Open Kajo on the phone. If the host is reachable, read the build without touching its keyboard. If the host is not reachable, see where the build was running and when it was last observed. If the machine restarted, find the project again without being told that a replacement shell is the original. An ordinary, temporary local shell needs none of this infrastructure.

## What survives what?

| Thing | Who may speak for it | What survives |
|---|---|---|
| Working context | Kajo's existing [Workspaces](workspaces.md), Projects and [Return](return.md); Git for repository/worktree membership | The starting directory, optional layout, references, selected results and human notes have lives apart from a pane. A saved layout can open new shells; that does not reattach old ones. A path on machine A is not a portable identity for a directory on B. |
| Hosted terminal | The host catalogue identifies the resource; its per-terminal owner holds the PTY master, child handle, emulator, live history and control lease | A live execution can have no viewers. Closing its last view does not stop it. Its in-memory state does not survive destruction of the owner or host. A launch spec describes a **new attempt**, not a checkpoint. |
| Terminal view | The client owns its connection, replica, selection, viewport and draft. The host owns terminal dimensions, cell widths, modes and replies to the program. | A view is disposable. A verified snapshot can replace it. A disconnected screen is evidence of the past, not evidence of present liveness. |
| Result or status | The program can report work or completion; the host can observe a child exit; a person or tool can select evidence for Return. | Keep producer, execution reference when known, and observation time. A prompt, an idle PTY, an exit code, and “tests passed” are four different observations. Host-local Return records do not automatically sync to a phone. |

Use the existing handle **(host ID, terminal ID, incarnation)**, here called **H**. A name helps discovery; names can collide. A PID helps local supervision; the kernel can reuse it. Neither is H. Authenticate the route to the host independently: knowing H does not prove host identity or grant control. Associate H with a workspace by reference. Removing that reference must neither stop execution nor delete a Git worktree. One execution has one host; a context may refer to another host without either host becoming coordinator for the other.

## State the promise, then derive the guard

E. W. Dijkstra's [*A Discipline of Programming*](https://seriouscomputerist.atariverse.com/media/pdf/book/Discipline%20of%20Programming.pdf), chapters 2–4 and 6, develops a way to reason from a desired final condition back to the initial conditions and steps that establish it. We borrow that method, not a claim of formal verification. For a network operation there are two questions: **what happened at the owner**, and **what does this client have evidence to say happened?** An operation may succeed at the owner without its caller ever learning the outcome.

**Worked example: show “Live · Read only.”** What must already be true?

1. The client authenticated the intended host and opened an observation of exactly H. The peer supports a cell profile the client understands. The client has no right to mutate through this observation.
2. The owner supplied a whole viewport at sequence *s*. The client validated dimensions, row indices, widths and payload before replacing its previous view. This establishes a known starting state.
3. For every later displayed cut *n*, the client applied exactly the valid transitions from *s + 1* through *n* on this attachment. This preserves the starting guarantee by induction. If a transition is missing, applying the next one cannot establish the promise: a row it omitted might have changed in the missing transition.
4. The attachment is still current and has not detected loss or end. “Live” means following this verified stream, not proof the process is running at this instant. On loss, retire the attachment generation, mark any retained frame **last seen**, and reconnect as an observer using a new cut. Late events from the retired generation cannot paint or grant control.

If the product only needs the visible state at *n*, those conditions do **not** require a complete transcript, replay of terminal escape sequences, the same client font or a second emulator on the phone. They do require the host to own widths and terminal replies. The smaller promise removes work without weakening correctness.

## Three questions that must never share one status flag

| Question | Facts sufficient to answer it | Unsafe shortcut |
|---|---|---|
| What happened to the execution? | Host observed the direct child running or reaped; separately, PTY still open or at EOF; separately, Stop confirmed for H. Otherwise say **unknown**. | Treating EOF as an exit code, or a lost network connection as either event. |
| What can I see or do here? | Disconnected → synchronizing → observing a verified cut. A current lease additionally permits input and resize. Release, expiry and reconnect leave no assumed writer authority. | Treating a focused pane, an SSH login, or a lease cached before sleep as current control. |
| What happened to my input? | Local draft; not admitted; admitted at the PTY; partial or uncertain delivery; separately, an explicit program receipt if one exists. | Calling a socket write “sent to agent,” or equating program acceptance with task completion. |

The catalogue may outlive an owner. The direct child may exit while a descendant holds the slave open. Conversely, the PTY stream may end without conveying a child's wait status to a viewer. Keep these distinctions even if a presenter shows only one line. The same rule applies to discovery: unreadable catalogue entries make a list **partial**, not empty.

## Operation contract

These are behavioral requirements, not new CLI verbs. The guard is evaluated by the named authority when the effect is admitted, not just when a button is drawn. A **refusal** establishes no effect only when that authority knows it rejected the operation before the effect. Otherwise report uncertainty at the narrowest known boundary.

| Operation | Before the effect | What success means; what interruption means |
|---|---|---|
| **Create** | Authorized host, valid host-local spec, available resources. Reserve fresh identity before launching. | The host confirms the new execution and returns H; it need not stay alive until the client reads the reply. If the reply is lost, list/inspect. Do not retry creation automatically or choose a matching name as proof. |
| **List / inspect** | Authenticated access to the requested catalogue; inspect resolves exact H. | Return scoped facts and partial-read warnings. A timeout says nothing about how many terminals exist. A catalogue entry alone does not establish liveness. |
| **Observe / reattach** | Read access, exact H, compatible profile and validated full cut. | Produce a view as derived above. No fork, write, acquire or resize. Reject stale H, even if a new terminal has the same name. On a gap request a fresh cut; do not fill missing rows from guesswork. |
| **Acquire / release** | Owner serializes contenders for H. Acquisition must be allowed and no other valid writer may hold control; release applies to the particular lease it names. | At most one current writer for H. A losing contender remains an observer. A delayed release cannot clear a successor's lease. Lost release response: stop writing locally; do not report that another client already has control. |
| **Resize** | A current writer requests valid terminal dimensions; owner rechecks at admission. | The PTY and authoritative view adopt the change; publish the resulting geometry. Observer rotation, zoom and accessibility text size change only local presentation. No input or resize is replayed after reconnect. |
| **Send terminal input** | A deliberate input intent, exact H, current lease and supported input encoding. The owner encodes mode-dependent input; only it answers terminal queries. | A positive PTY receipt means precisely the acknowledged bytes entered the terminal driver. A partial write is not refusal. If a request or reply is lost, say **may have been sent**; never resend automatically, even to the same H. |
| **Read history / retain result** | Authorized read of H and its history cut; a separate deliberate selection to publish a result. | History is bounded and host-owned. If the cut changed, refresh rather than join incompatible pages. A Return result is a separately retained record, not a saved PTY or an implicit permission to read the referenced file remotely. |
| **Detach** | A client has an attachment, or detects it has lost one. | End local input/renewal; release when possible. The owner may still see the old connection until closure or expiry. No Stop, no replacement execution, no promise that a program will otherwise keep running. |
| **Stop** | Explicit management authority for exact H; check at owner. An input lease is not Stop permission. | Report the owner's bounded result: shell reaped, terminal retired, and any groups it could not signal. Never claim every descendant is dead. A lost reply calls for inspection, not a signal to a recorded PID. Stop retires live memory/history; it does not clear Return. |
| **Forget / remove** | Removing a workspace reference is local bookkeeping. Removing a **host record** requires confirmed Stop, or an explicit lost-resource operation with the owner lock free. | Remove only the stated reference or record. Never imply Stop, delete a checkout, or recreate an execution. Unknown reachability alone is not proof that the lifetime lock is free. |

**Where today's implementation stops.** The experimental [catalogue](../Experiments/PersistentTerminal/src/registry.rs) and [owner](../Experiments/PersistentTerminal/src/main.rs) implement fenced handles, owner-side lease checks, bounded history and distinct stop/remove operations. The [bridge and presenter](../Experiments/PersistentTerminal/src/client.rs) and [cell decoder](../Experiments/PersistentTerminal/src/wire.rs) implement the current compatible projection. KPT1 does **not** give a phone a negotiated per-request positive input receipt. A new client must not reinterpret legacy ACKs. Device-scoped grants, an independently consumable client core, a program-targeted Send and portable workspace synchronization are **not** established by this code.

## Two races the design must settle

**The phone sends while the train leaves Wi-Fi.** In run A the request never reaches the host. In run B the owner writes it, then the reply is lost. The phone sees the same disconnect in both runs. Reporting failure and retrying would duplicate B; reporting success would lie about A. Preserve the uncertain submission separately from an editable draft. Reconnect observing. Only a receipt bound to that request, H and the appropriate endpoint can narrow the outcome. For a normal shell, let the person inspect the live command line; never turn a dictated draft into paste-plus-Return. A one-tap agent follow-up additionally requires an explicitly advertised, independently framed program target that is still the same target at admission.

**The old writer wakes after handoff.** Desktop holds lease L1, sleeps, and its lease expires. The phone explicitly acquires L2. A delayed desktop resize carrying L1 arrives next. If the owner checked only the handle, both callers would appear entitled to change the program's geometry. Check the current lease at the owner's serialized mutation boundary; reject L1 without applying it. The old desktop may still *think* it has control; its belief cannot change the PTY. For delegated access the same reasoning applies to revoked grant generations, including queued acquisitions; see [Salomoniko's revocation boundary](salomoniko.md#ownership-and-the-client-contract). A full SSH account is not a restricted observer credential.

## One build, four interruptions

| Event | Host fact | Honest client behavior |
|---|---|---|
| Desktop quits during a build on an independent host | No Stop. Owner may continue with zero attachments. | On the phone, observe H and read the screen; do not request a lease to find the result. |
| Phone loses the route while observing | Host has not thereby observed child exit. | Keep a labeled last-seen cut or show no screen. On reconnect, verify host, H and a fresh cut before showing live state. |
| Laptop sleeps | A remote, independently powered owner may progress. A local owner, including one inside a VM on that laptop, cannot execute during system sleep. | Display the execution location. Keep-awake is a separate host policy, never an authority acquired by opening a view. |
| Execution host restarts or disappears permanently | The original PTY and process memory are gone after restart; the client may not know that a restart occurred. Metadata or selected files may survive by independent means. | Without evidence report unavailable/unknown. Offer an explicitly **new** execution if appropriate. App-specific resume creates a new attempt linked to the old one. Restoring a Git checkout cannot restore uncommitted files, a live editor buffer, or unpublished results unless independently retained. |

**Progress has conditions.** No architecture can promise eventual reattach if the host is asleep, unreachable, incompatible, revoked, or gone. A slow observer must not stall a healthy PTY or postpone lease expiry indefinitely. Bound its queue; disconnect it if necessary. Prefer an explicit gap and fresh snapshot over displaying plausible old cells. During sustained overload, even a fresh snapshot may fail: surface the failure and allow detach. No mandatory background service, cloud account or external multiplexer follows from these rules.

## First proof, before a new interface

Use one real owner, the current desktop/CLI presenter, and a second headless consumer of the proposed portable client. A different transport or a mobile UI is not required for these checks. Record the host-side witness and what each client showed; a matching screenshot never suffices.

| Case | Stimulus and decisive observation |
|---|---|
| Same execution, zero clients | Set an **unexported** random shell variable and record the direct shell PID and H. Terminate both clients. Reattach; ask that shell for its variable and PID. All three match. Create another shell with the same name: it has a new H and the old reference cannot attach to it. |
| Same view, independent viewport | Send known wide and combining text, enter/leave alternate screen and resize under the writer. Compare both decoded grids, widths, cursor, modes and geometry at the **same host sequence**. Resize an observer window; the host PTY dimensions must not change. |
| Incomplete or late state | Drop one update immediately before END; send a malformed replacement row; deliver a callback from a retired attachment. No partially applied grid, false final screen or update to the new attachment. Reattach to an already-ended stream: same-sequence END is valid at its bootstrap cut; for a live end require the next sequence. |
| Authority across handoff | Race two acquires; expire the winner, acquire on the other client, then deliver the old writer's queued input, release and resize. Only the current writer can affect input or geometry. No queued old release cancels the new lease. |
| Uncertain input | Once receipts exist, cut the route immediately before admission and immediately after PTY admission but before receipt. Count effects at a controlled reader. Both cases display uncertainty until there is evidence; reconnect sends zero additional copies. |
| Stop and loss | Let a child exit while a job holds the PTY, then explicitly Stop. Compare the report to what the owner could actually signal. In a separate run kill the owner without a stop marker: no claimed exit code or confirmed Stop. Forgetting the lost record must not signal any process. |

**Evidence already available:** [real host lifecycle fixtures](../Experiments/PersistentTerminal/tests/lifecycle.rs) cover reattachment, stale control, owner loss, session jobs and interrupted catalogue operations; the [validation notes](persistent-v0/validation.md) describe the limits of those runs. **Next build:** extract snapshot, update, END and disconnect processing from the TTY presenter; run the first three cases through both consumers. Then add negotiated receipts and exercise handoff and uncertain delivery. Only after that, repeat the desk-to-phone story on a real iPhone and independently powered host, across Wi-Fi, cellular and screen lock. None of those proposed tests is claimed here as a new measurement.

**Decisions left open deliberately:** how two devices exchange authorized workspace references; what retention an application promises for selected artifacts; and whether an authenticated remote route other than SSH is necessary. Decide each against an observed failure of the simpler path. None is a prerequisite for identifying one live execution correctly.
