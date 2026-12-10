# Keep the workspace, not the window

**Architecture discovery and persistence assessment · 10 December 2026**

**Recommendation — Proposed.** Keep “open a shell” exactly as it is. For work that must outlive a window, first qualify a named session in an **optional existing multiplexer**, locally or through the user's SSH client. The multiplexer, not Kajo, would own that work; the Kajo pane would own only its attachment. Kajo already preserves something useful when every pane is gone: named layouts, worktree registrations, notes and selected results. None of those can reconnect to a process. The smallest plausible addition is a way to remember and explicitly reopen an existing execution target alongside that context; it is **not** a daemon on every installation. A laptop-independent shell requires a surviving machine elsewhere. Reboot recovery requires the application's cooperation; permanent host loss additionally requires independently retained data. external task backend can already own certain remote **pipe-based tasks**, not interactive PTYs. Do not implement a new terminal protocol, add a mandatory backend, or promise recovery at all four levels on the strength of this assessment.

**Scope and evidence.** Kajo links below name the [audited default-branch commit][tree], `5d926a74fb9ed87b497c785eb27ce121b491a312` (148 tracked files; same tree as [v0.2.0][release]). The working checkout, `b425f5f`, was 23 commits behind: notably the newer Projects view and saved-result handoff are in the audited tree. The checkout was not updated. The inventory covers the tracked source, contracts, docs, build, tests, platform code, packaging and experiments; untracked branding and historical research are not evidence of shipped execution. **Verified** means observed in named code, an identified test/experiment, or an explicitly attributed primary specification; a vendor specification verifies what is specified, not how its closed server behaves. **Inferred** means a consequence with conditions, not an observed failure test. **Proposed** describes a choice or test, not a commitment. **Unknown** means the evidence does not settle the question.

## 1. What runs when someone opens Kajo

**Verified.** The fork in the architecture is at the terminal widget, not at an abstraction called “host.” The shared Rust model knows the pane, its starting workspace and its place in the layout. **It does not hold a PTY master.** On macOS the view embeds SwiftTerm and starts a local process when mounted; on Linux the GTK application creates a VTE terminal and asynchronously spawns its child. Both terminal byte paths are in the desktop process. Neither the standalone CLI, the publication socket, nor the Git or Workflow plugin lies between the keyboard and the foreground job. ([Mac entry and launch][macapp], [Linux run][linuxrun], [Deck::open][deckopen], [Mac mount][macmount], [VTE spawn][vtespawn])

```mermaid
flowchart TB
  M["macOS: AppKit window and Swift TerminalDeck"] <--> S["SwiftTerm: emulator, view and local PTY master"]
  L["Linux: GTK window and Rust Deck controller"] <--> V["VTE: emulator, view and local PTY master"]
  S <--> J["PTY slave: shell or reviewed agent launcher; foreground jobs"]
  V <--> J
  M <-->|"in-process C ABI and JSON"| R["Shared Rust model: deck, context, Git, navigation, preferences"]
  L <-->|"direct Rust calls"| R
  J -->|"explicit publication, not stdout scraping"| C["kajo CLI"]
  C -->|"same-user Unix socket: inspection or attention"| U["UI-owned listener and bounded dispatch"]
  U --> R
  R <--> F["Private local files; repository and worktrees via Git"]
  R <-->|"bounded request and reply"| P["User-registered executables; bundled Git and Workflow"]
  P --> T["Optional installed workflow CLIs"]
```

The left and right desktop paths are alternatives, not two clients of one shell. A terminal's keystroke goes to its emulator, then via the master to the slave and foreground process group; output travels back to the same emulator and native renderer. Resize changes the PTY geometry. In the other direction, a command explicitly piping a result to `kajo` sends one inspection request to the local UI; the UI can update an instrument without injecting keys, changing focus or retaining terminal output. Switching a view in the same process is neither remote attachment nor replay. ([SwiftTerm view][swiftview], [VTE PTY][vtepty], [socket operations][socket], [Return routing][route])

### Component inventory — verified

| Boundary | Implementation and what crosses it |
|---|---|
| Desktop entry and presentation | [Sources/main.swift:3][mainmac] → [KajoApp.runKajo][macapp], AppKit window, tabs, native instruments and first shell. Linux [rust/desktop.rs:51,432][linuxrun] uses GTK/GApplication; presents the existing window when appropriate or acquires the profile socket before opening Workshop and a shell. Mac starts its first shell before normal Workshop setup. There is no independently running session server. |
| Terminal controllers and model | [Sources/MacTerminals.swift:361][macopen] maps pane IDs to TerminalSession objects; [rust/terminal.rs:25][gtkdeck] keeps the model, weak widget refs and observed PIDs. [deck::Pane/Tab][deck] tracks launch/workspace paths, tokens, focus, names, split and ended/failed states, at most 12 panes and one split per tab. [bridge::the_deck][bridge] is process-local, not a remote authority. Commands, palette, chrome, find, settings and native views consume this model. |
| Rendering, keyboard and threads | SwiftTerm handles parser/grid, input, resize and process I/O via DispatchIO and a child monitor; Kajo prefers Metal with native fallback. Linux uses GTK's main loop, VTE widget, async spawn and child-exit callback. UI dispatch, Git/plugin work and socket handling are distinct from PTY reads: bounded worker threads/queues and GTK wake fd; GCD listener, worker limit and main dispatch on Mac. No mailbox stores every key/output for later replay. ([Mac mount][macmount], [LocalProcess][swiftproc], [VTE spawn][vtespawn], [GTK events][events], [Mac transport][mactrans]) |
| Shared core, CLI, IPC | Rust library/static library and standalone `kajo`; Swift invokes [include/kajo.h:4][cabi] and [Rust JSON dispatch][dispatch] **in-process**. Shell publications instead use a **same-UID local Unix socket**, one versioned newline JSON request/reply per connection: inspect JSON/commit/path, open saved result, attention. Private directory, instance lock, peer credential checks both ways, 1 MiB frame, eight workers and deadlines. No input, resize, PTY FD passing or remote run. ([protocol][socket], [transport.rs:35][peer], [worker pool][workers]) |
| Private state, Git, projects | `Locations` selects Application Support on Mac or XDG locations on Linux; `KAJO_DATA_DIR` can isolate a profile. [paths.rs:51][paths], [core::save_atomic][atomic] check private paths and write/sync a temporary file then rename, not a replicated transaction. [preferences.rs:5][prefs] is configuration, not a saved process. Git owns its own objects, refs, index and worktrees; Kajo resolves and registers verified local roots, reads status/history and offers confirmed scoped index changes. No backup or push. ([register_worktree][register], [Git index actions][gitindex], [graph][graph]) |
| Extensions, agents, integrations | Reviewed executable manifests and plain argv commands; selected context and allowlisted env, stdin request → bounded validated text/JSON reply → native rows and explicit actions. Four concurrent runs, 8 s default, 1–60 s deadlines; bounded pipes, cancellation and group cleanup where configured. A confirmed side effect is not rolled back by closing its view. Registration is trust in same-user code, not sandboxing. Built-in Git and Workflow use the same executable boundary. Workflow discovers Toimija, Sykli, Ohjaa and Vessa only when available. An agent is **not** one of these plugin runs. ([manifest and trust][plugins], [plugin::run][pluginrun], [process::run][process], [Workflow][workflow]) |
| Launching and observing agents | A normal shell can run any agent. The optional reviewed action verifies worktree/branch and launches `toimija run … -- codex` or `claude` as a terminal child. Kajo reads external session reports, retains warnings/partial coverage and checks process identity to jump to a live pane. It owns no agent SDK, conversation, scheduling or model state. ([launch_args][agentargs], [Linux launch][agentlinux], [work_sessions][roster], [Mac match][macmatch]) |
| Build, validation, distribution and intent | [Cargo.toml:10][cargo] declares shared Rust, CLI, Git/Workflow executables and optional Linux desktop GTK4/VTE; [Package.swift:8][spm], [Package.resolved:13][pin] pin SwiftTerm; [Makefile:60][make] distinguishes app/build/package, core and graphical probes. Info.plist and packaging cover app, desktop entry, source/distribution, cask, Debian/RPM; assets are editorial/UI, not execution. [contract/][contracts] holds socket fixtures and plugin schema/examples; [Tests/][tests] covers contract, Git, plugins, desktops, terminals and Swift harness; [sykli.json][gate] declares the gate. [Experiments/GhosttySurface][experiment] is a probe, **not** the shipping Mac emulator. Read [FOUNDING.md][founding] as direction; [README architecture][readme] and [terminal contract][term] explicitly disclaim detach and recording. |

## 2. A pane owns a view; today its view also owns the session

### From creation to teardown

**Verified — macOS.** [TerminalDeck.open][macopen] allocates a transient model identity and a native session. At first mount the local shell starts with `-il`, configured executable or inherited shell/fallback, initial directory and app-derived environment including pane tokens, `TERM=xterm-256color` and truecolor. In pinned SwiftTerm, [LocalProcess][swiftproc] uses a PTY, stores the child's PID, reads the master and uses a duplicated descriptor on the write path. The child's slave is its controlling terminal and standard streams. SwiftTerm's parser and buffers are inside the desktop process. Normal stop asks the direct child to terminate; [terminate][swiftstop] sends TERM, and [deinitialization][swiftdeinit] can escalate to KILL after a grace interval if still signalable. This is not a synchronous wait for every descendant. ([Kajo mount][macmount], [shell selection][macshell], [Kajo close][macclose])

**Verified — Linux.** The shell runs with `-i`; [terminal.rs:450][linuxshell] resolves the executable. [spawn_async][vtespawn] supplies cwd/argv/environment to VTE and later records the direct PID. In the inspected **VTE 0.76.0** implementation, [pty.cc][vtepty] opens the master, establishes the child session and controlling terminal and duplicates the peer to 0/1/2; [vte.cc][vtewatch] watches/reaps the direct child. Kajo [removes the widget][linuxclose]; VTE [tears down the PTY][vteteardown] and [sends SIGHUP][vtehup] to the watched child's group if safe and to the direct child. The watched child's group need not be the foreground application's group. Do not generalize this exact sequence to every supported distro build.

| Resource | Authority while live | After the view goes away |
|---|---|---|
| PTY pair, FDs, PID, groups | OS owns kernel objects; native library in UI holds master FD(s), child holds slave (inherited by attached jobs). Library watches direct child; shell/kernel implement foreground groups, job control, termios and signals. Deck IDs do not name kernel sessions. Separate bounded tool processes may have a Kajo-created process group. ([swiftproc][swiftproc], [vtepty][vtepty], [process.rs:130][group]) | No master handover or reopen API. Inherited FDs and deliberately detached descendants complicate **process death**, not loss of Kajo's attachment. |
| Terminal and output history | SwiftTerm or VTE owns parser, screen, modes, scrollback and search; view owns selection/focus. Defaults [500 lines Mac, 10,000 Linux; configurable 0–100,000][scroll]. | No Kajo transcript or durable screen snapshot. Shell history, application logs and files, if any, belong to those programs. |
| Cwd and environment | Each process owns its current cwd/env; shell owns variables/functions. Kajo sets launch dir and tokens; later queries the **direct local child** via [Mac proc_pidinfo][maccwd] or [Linux /proc/PID/cwd][linuxcwd]. Initial workspace association can remain constant across `cd`. | Saved layout can retain directory, not live variables, foreground descendant cwd, inner tmux cwd, SSH remote cwd or credentials. |
| Agent and task state | Agent owns application state and any resume handle; Toimija owns its session report. Dedicated pane watches launcher, not necessarily agent process. No Kajo task ledger. ([agentargs][agentargs], [roster][roster]) | Last observed exit may be retained; no inferred completion, resume, retry or restart. |
| Workspace metadata and files | Rust manages local profile stores; person names layouts, Git/filesystem own work. Derived Projects list is not an owner. ([navigation][nav], [Project/Workspace][project], [Return][context], [Projects][projects]) | Saved local files can outlive a window; local storage and path identity cannot survive permanent disk loss unaided. |

### Failure ledger: what the user can count on

| Event | Current outcome and qualification |
|---|---|
| Close pane | **Verified:** confirm a live terminal, remove its model/widget, promote sibling if present. Do not interpret deliberate close as a successful exit. SwiftTerm/VTE differences above apply. A real [Linux test checks closed child disappears and sibling's PID survives][closeprobe]. |
| Close tab | **Verified:** the model's close operation removes a pane. Closing the last pane removes the tab; closing one of two is not an independent “kill tab process group” operation. An ended pane can be dismissed without the live-close prompt. ([Deck::close][deckclose], [Mac confirmation][macconfirm], [Linux confirmation][linuxconfirm]) |
| Close window | **Verified:** Mac prompts for live terminals, stops all on acceptance and quits on last window; cancel keeps them. GTK prompts if live and suppresses final exit recording during window teardown. No “leave running” session owner is selected. ([Mac close/termination delegate][macquit], [GTK close][gtkquit]) |
| Normal app exit | **Verified:** native PTYs are not detached. Mac uses the same stop/quit decision; Linux tears down the desktop and its widgets. A known natural exit can be recorded asynchronously but no guaranteed final per-process receipt. ([terminal contract][term], [Mac observation][macexit], [GTK observation][gtkexit]) |
| UI crashes or is killed | **Inferred:** no orderly stop callbacks required; kernel closes the dead process's FDs. UI loses emulator, master ownership, live identities and socket service. Ordinary terminal-bound processes can receive hangup/exit; ignored signals, different groups, disowning, independent masters and remote servers prevent an “all descendants killed” promise. Last observation can be missing. **Unknown:** actual outcome for a particular shell/job unless observed. ([owners above][swiftproc], [VTE hangup path][vtehup]) |
| Laptop sleeps | **Inferred:** a normal suspend/resume on the same OS can retain RAM, PTY and processes, but offers no local execution progress while suspended, deadline guarantee or Kajo checkpoint. Network sessions may time out. **Unknown:** OS power policy, app behavior or failure to resume for a given device. ([current local-only contract][term]) |
| OS restarts | **Inferred:** process address space, FDs, PTY and screen are gone. Persisted local files may survive; explicit layout restore opens new shells in available directories, not old commands. No automatic agent restart. ([Mac restore][macrestore], [GTK restore][linrestore]) |
| Network lost | **Verified:** no network link on the native PTY path. **Inferred:** local shell remains usable; a command using the network can fail/block. A plain SSH connection can break; remote job survival depends on remote owner and policy. Kajo cannot distinguish remote death from unreachability or reconnect by itself. ([terminal contract][term], [SSH channels][ssh]) |
| Agent dies unexpectedly | **Verified:** if run in an ordinary shell the shell can continue. In a dedicated pane Kajo sees its *launcher* exit/failure, clears live routing state as applicable and can retain an ended display. Linux exposes normal exit status when available; Mac status is optional. If the launcher is still live Kajo has no independent proof of the agent's state. No transcript scraping, synthetic success or automatic relaunch. ([Mac termination][macended], [GTK child exit][linended], [session observations][roster]) |

The control-flow asymmetry matters: reopening an existing live layout can just focus a pane and preserve everything. Reopening **the same named layout after exit** constructs new shells and new identities. An unchanged tab title, prompt and directory are not evidence that a job survived. ([Mac openWorkspace][openws], [layout capture][capture], [Linux restore][linrestore])

## 3. What is persistent already, and what would “workspace” add?

**Verified.** Four related concepts have different identities. [Workshop's `core::Workspace`][project] groups named projects with IDs and verified local Git roots in `workspace.json`. [Navigation][nav] bookmarks an absolute root, optional name, tab titles, directories, split and orientation: up to 12 recent and 32 named entries, 24 tabs/layout, 512 KiB. It can focus a live shell or open a saved layout on request; missing directories can be skipped and a surviving split promoted. [Projects][projects] is a **derived chooser**, combining live/recent/registered roots and a bounded scan of direct children under the nearest workspace marker, with partial coverage surfaced. It need not run Toimija. [Return][context] is a local, root-keyed journal of explicit publications, notes, attention and observed exits. Its checkpoint means “reviewed up to here,” not a process checkpoint. Forgetting a layout does not delete a worktree, close a job, or erase Return. ([Workspaces][wsdoc], [Return behavior][returndoc])

Return already supports handoff without a running UI: [`result save/show`][resultcli] stores/retrieves a bounded inspector snapshot keyed by a local reference. An isolated installed 0.2.0 CLI saved and retrieved an inspector object with `text,title,tree`; the private profile contained only `context.json` and `context.lock`. The [store][context] caps records at 96 per root, retained snapshots at 16 per root/8 KiB each and the store at 2 MiB; [eviction/refusal][evict] is meaningful. A saved result is not durable artifact storage, command history or a live output stream. Atomic replacement is useful for reader consistency, but [save_atomic][atomic] does not itself fsync the containing directory or replicate off-host.

### Four tests of persistence, not four names for reattach

| Level | Current / partial support | Necessary evolution and honest limit |
|---|---|---|
| **1 · UI loss; original host stays up** | **Verified:** no built-in continuity for direct-mode terminals. Already possible inside an ordinary pane with an external owner: the Linux crash comparison below kept a tmux-owned process. | **Proposed:** make the optional attachment target explicit; the mux must survive and retain the PTY/state. Reconnect to the *same live execution*, not “start if absent.” No guarantee past mux death, logout policy, or host reboot. |
| **2 · Laptop goes away; remote host stays up** | **Verified:** users can run ordinary SSH commands; Kajo has no remote host catalogue, durable credential or reconnect protocol. **Inferred:** SSH to a surviving remote mux can already provide this level independently of Kajo. | **Proposed:** authenticate with system SSH, attach on the named execution host, handle host-key and endpoint changes explicitly. A remote owner independent of the SSH login must remain running; no guarantee if that host dies, is suspended, blocks on I/O or loses required services. Device independence is about *where the work runs*, not copying the laptop process after shutdown. |
| **3 · Execution host restarts** | **Verified:** local layouts/results can survive disk-preserving restarts; no application recovery contract. An external app may already support its own session file or resume command. | **Proposed:** on explicit request a supported app validates its checkpoint/handle and starts a **new attempt** with known inputs. Preserve old attempt, time and unknown outcome. Never rerun a deployment, build with side effects or agent action just because the old host vanished. No arbitrary shell heap, unsaved editor buffer, open socket or job-control restoration. |
| **4 · Original host is permanently lost** | **Verified:** profile and worktree stores are local; no remote replication or restore drill in Kajo. User-managed Git remotes/backups can cover *some* material. A pushed commit contains neither the entire dirty checkout nor every artifact. | **Proposed:** opt-in off-host recovery inventory and backups with retention/access policy; restore to a clean replacement host, map paths, retrieve verified files/artifacts, reinstall dependencies, then offer supported app/task recovery. State recovery point/date and omissions. Only previously captured, decryptable, available data is recoverable; not the original live execution, external service state, or changes after backup. |
**Inferred.** Reattachment preserves an original running process on its original kernel. Restart launches another process; application-specific resumption loads its own persisted state. Process checkpoint restoration would require a compatible OS/runtime and captured resources; live migration additionally must transfer execution and external dependencies consistently while work moves. No examined Kajo path or mux/SSH attachment establishes either of the latter guarantees. [SSH RFC][ssh], [Rex restore][rexrestore] and [Zellij resurrection][zellij] each solve a smaller problem.

### A durable workspace without a fleet manager — proposed

Make a logical workspace a **bookmark for work**, not a parent process, VM or remote shell account. Keep path-keyed navigation for ordinary shells. Only when a user explicitly needs portability, give the bookmark an identity independent of its name and current path, with explicit host-local root bindings. A Workshop project ID might serve as the anchor *when the person chose that project*; it currently denotes a group of registered Git roots, not every navigable folder or remote job. Do not silently equate those concepts or migrate all users to a new schema. Renaming a folder, reusing a pathname, or mounting two unrelated checkouts at the same path must not reconnect a process. ([existing Project][project], [navigation Entry][nav], [Return key][contextroot])

| Concept | Keep, reference or defer |
|---|---|
| Workspace / host | Keep layout, context and optional nonsecret target reference together. One explicit execution host per persistent target; permit a person to have many independent bookmarks. Host identity comes from its backend trust mechanism, not display name or DNS string alone. Switching host for recovery creates a new binding, never silently a continuing attempt. |
| Process / terminal attachment | Process belongs to native widget in direct mode or to selected backend. PID is host-local and recyclable. Pane is a live view, not a durable process ID. A persistent target references owner + opaque session/incarnation; two views can refer to it without creating two jobs. |
| Task / repository / worktree | An interactive shell, editor, agent, build, test, development server or background job is still an ordinary program. Inside an interactive session the shell/mux handles job control. Only store a task/attempt reference when an owner really exposes one, e.g. external task backend. Git owns refs/objects and per-worktree index; capture dirty/untracked state separately and only by consent. Keep repository identity separate from host-local worktree path. |
| Artifact / lifecycle event | Store a bounded **reference** to an owner's log/result or explicitly exported artifact; name owner, generating attempt/revision, digest, coverage, retention/expiry and retrieval permissions. Return can show a selected summary. Events say *who observed/reported what and when*, not a merged global log. Do not retain raw output/environment by default. Unknown, expired and missing are different from empty. |

**Inferred trade-off.** A list of links to independent targets on different hosts is cheap; a single simultaneously writable workspace spanning hosts introduces file conflict resolution, credential propagation, source-of-truth disputes and cross-host ordering. There is no demonstrated need for that complexity in the local-root [navigation][nav] and [project discovery][projects] code. Begin with one active authoritative host for a given execution and user-selected bindings; allow links out, no cross-host transaction, scheduling, shared working directory or migration. Reconsider only after observing a recurring workflow that separate bookmarks cannot support.

## 4. What Rex and existing systems actually solve

**Rex — Verified specification, corroborated client path.** Superlogical [documents][rexarch] a server owning terminal programs and retained screen/history even with no clients. Sessions contain windows and blocks with IDs distinct from names; clients can connect to multiple servers. That places logical PTY custody on the execution host, not in the rendering client. The [control API][rexapi] and [method introspection][rexmethods] distinguish session discovery, attach and observing the session catalogue. Bootstrap takes a snapshot at a sequence and applies later events; a lagging catalogue client (>8 MiB behind) reconnects for a new snapshot. **That is not a terminal-byte replay/ACK guarantee.**

After authorized session attachment, `data.connect` issues an expiring single-use, principal-bound ticket for a block data reference. A client presents it to `/api/data` with a negotiated protocol. The independent open [rex-attach handshake/reader][rexstream] and [terminal state code][rexstate] implement a GHOSTSNP v1 snapshot followed by VT data **and** size/other metadata. This is implementation evidence for that client, not private server source or a guarantee across releases. Multiple clients can observe; `session.own_block` arbitrates size/preferences and **confers no other right**. Ordering of events on a connection does not prevent another client's input interleaving. **Adapt** the separation of discovery, authentication, data attachment and size control; do not copy that last operation as a write-access policy.

On Linux, Rex [documents][rexremote] Unix sockets and system SSH/optional private networking; a personal server can be killed on logout without suitable service policy. A [shared account][rexshared] is broad execution authority. Encryption/authentication of transport and permission to write/stop a specific process answer different questions. Do not introduce a shared account, anonymous listener, pairing service or publicly reachable endpoint to solve Kajo's initial problem. **Unknown:** exact master FD layout, exit-signal escalation, disk consistency, terminal-byte recovery range and native VTE/SwiftTerm interoperability. No Rex server binary was exercised.

Rex's [status protocol][rexstatus] (OSC 7501) lets a program **report** working, blocked, done or error. It is not an observed exit or permission to act. Its [resume specification][rexresume] (OSC 7577) carries proposed argv, time, PID and a MAC bound to a terminal-scoped token; separate [policy][rexpolicy] determines whether a reported executable/args qualify. Same-user actors or a child given the token are outside that protection. Supported hooks and rules differ by app, argv can contain secrets, and old environment is not restored. [Session restore][rexrestore] is a new invocation, not process memory. **Adapt** provenance and explicit supported-app opt-in; **reject** auto-executing printed instructions, capturing arbitrary argv or assuming “agent detected” implies safe restart. Kajo's existing explicit publications are a better default than a metadata channel hidden in terminal output.

| System / primary evidence | What to adopt, adapt, avoid or investigate |
|---|---|
| **tmux** — [server spawn][tmuxspawn], [redraw][tmuxdraw], [manual][tmuxman] | Server owns pane master/PID and screen. Ordinary attached clients are redrawn from server state; detach does not mean kill-session. This already separates the two lifetimes on both OSs. **Try first:** ordinary tmux inside Kajo; optional system SSH to a remote tmux. Control mode supports commands, asynchronous output/events, pause/flow control, sizing and read-only/ignore-size options; `capture-pane` is not full VT state. [iTerm2's -CC integration][iterm] shows native integration is possible but introduces another layout/control contract. Do not assume it is free or use a user's default socket destructively. |
| **Zellij** — [resurrection documentation][zellij] | Distinguishes live attach from reconstructing a dead session using a periodically saved layout, optional viewport/scrollback and commands that normally wait for confirmation. **Adapt** “stopped, press to start,” **avoid** treating cached layout/guessed foreground argv as a verified task or off-host copy. A viable user-chosen mux; duplicating its native layout/plugin features in Kajo has no demonstrated benefit. |
| **Mosh** — [project FAQ/SSP][mosh], [design paper][moshpaper] | SSH bootstrap/authentication then encrypted UDP state synchronization, roaming and predicted echo. Visible screen can converge while intermediate frames are skipped; scrollback is incomplete. **Adapt** bounded convergence for a lagging view; **avoid** treating it as a transcript, independent-device session catalogue, or recovery from host death. It requires another transport on the host/network. |
| **WezTerm** — [domains and multiplexing][wez], [codec/PDUs][wezcodec] | Distinguishes ordinary SSH from mux domains over Unix/SSH/TLS, with product-specific render/line and versioned codec messages. **Adapt** explicit choice of persistent domain and existing SSH identity; do not require a TLS listener, shared engine or WezTerm codec in the native Kajo path. |
| **Ghostty/libghostty-vt** — [snapshot guide][ghostsnap], [format/fixtures][ghostformat] | Serializes far more than a screen: includes pending UTF-8/VT state, handles readiness before old history, limits/truncation. Upstream expressly gives **no binary compatibility guarantee for v1 snapshots**. **Investigate** as a state correctness oracle; **reject** adopting GHOSTSNP as a durable Kajo file/wire format without stable compatibility and two viable consumers. A renderer/emulator library is not a PTY supervisor. |
| **SSH** — [RFC 4254 §§5–6][ssh], [auth][sshauth], [transport][sshtrans] | Open standard for authenticated, encrypted connections, channels, PTY/shell/exec requests, window-change, flow control, EOF and optional exit information. **Reuse** host verification, credentials and transport. The standard does not define persistent session discovery, screen restore, multi-client arbitration, task resurrection or backup. Use SSH *plus* an independent remote session owner for L2. |

## 5. Alternatives and the ownership decision

**Proposed; comparisons are architectural inferences, not measured performance estimates.** B and C deserve serious consideration if Kajo must provide native per-pane fidelity unavailable through a mux. They are far larger commitments than “keep the master open.” The evidence for the baseline is the two native [spawn][vtespawn] [paths][macmount]; evidence for reuse is [tmux ownership/redraw][tmuxdraw] and the Linux comparison below.

| Criterion | A · Incremental, direct | B · Independent local owner | C · Unified local/remote host | D · Existing backend |
|---|---|---|---|---|
| Guarantee / recovery | Direct UI loss still ends attachment; better layout/context only. User can run other tools. | L1 while host process lives; supervisor crash still loses PTYs, reboot not solved. | L1/L2 if correct owner survives; independent remote failures, partition ≠ exit. L3/L4 separate. | tmux gives conditional L1, SSH + remote tmux conditional L2; Zellij optionally reconstructs. external task backend pipe tasks only. None automatically gives L4. |
| Complexity / migration | Lowest; no new lifecycle. Remains best default. | Two launch paths, process management, attach/redraw, discovery and cleanup. Must not silently convert direct sessions. | All of B plus identity, versions, retries, fencing, partial failure and distribution. Highest. | Ordinary mux client needs no emulator replacement. Optional bookmark is small. Native control-mode client or Rex protocol is materially larger. |
| Compatibility / platforms | Already native AppKit/SwiftTerm, GTK/VTE. Current selectors, cwd, focus work. | POSIX PTYs exist on both, but both UI wrappers currently spawn locally; separating emulator/input/process is platform-specific. Launch/service policies differ. | Same split plus two independently versioned machines; host install and remote terminfo matter. | Native outer widgets remain; install compatible mux only on execution host; system SSH on viewing device. Inner cwd, TERM, keybindings and outer find can differ. |
| Terminal correctness / UX | One emulator owns state; best fit for direct native input, scrollback and filters. Refresh means new shell. | Host must parse when detached; second emulator or redraw adapter must agree on full state. Clear detach vs stop UX. | Adds reconnect mid-sequence, size conflicts, slow observers, stale control and incompatible clients. | tmux supplies redraw, terminal model and detach UI today; nested controls, native scrollback vs copy-mode, clipboard/graphics need qualification. Rex snapshots not portable to Kajo widgets as shown. |
| Latency / resource use | No extra stream, server or network hop. | Extra IPC, retained host RAM/scrollback and idle process; potential independent drain under load. | Adds RTT, queues, snapshots and encryption; risk to responsiveness, especially on reconnect. | Extra mux parsing/rendering and host memory **only when used**; SSH costs RTT; no baseline cost if inactive. Benchmark input-to-frame, attach time and RSS, not bytes drained. |
| Security | Existing local same-user surface and user-selected executables. | New same-user service can now inject input/stop jobs; stale sockets, logging, privilege confusion. | Remote identity, host verification, least privilege, revocation and replay are product obligations. | Existing mux sockets and SSH trust already grant real power; don't forward local tokens, run guessed commands or weaken host-key checks. Backend-specific authority must remain visible. |
| Dependencies / maintenance | No new package or protocol. Already maintains two native stacks. | Own supervisor, updater, lifecycle policy and host/renderer compatibility indefinitely. | Own host client/server compatibility, transport failures and credential lifecycle across releases; largest operational support cost. | Optional installed binary/version is still a support matrix. Smaller for ordinary attached CLI; native control mode or snapshot import increases lock-in. No bundled mandatory dependency. |
| Extensibility / exit cost | Hard ceiling for native detach but reversible, shell composes. | Good path to a deeply integrated local owner if evidence demands it; no free remote semantics. | Most uniform future UX; risks pretending pipes, terminals and job ledgers have interchangeable guarantees. Hard to unwind. | Start backend-specific. Add a small common *capability description* only once two real owners need it; user can always return to direct mode or backend CLI. |

**Decision — Proposed:** retain A, test D for opt-in L1/L2. Defer B until D demonstrably fails native usability or correctness requirements that matter to users; defer C until remote needs justify independent version/security ownership. Do not decide on a database, language, transport encoding or new server from this comparison. A direct shell shouldn't even probe the network or discover a mux on startup.

### Proposed boundaries: one owner per execution

```mermaid
flowchart LR
  U["Kajo native UI: choose target; own view, focus, selection"] <--> W["Local workspace bookmark, layout, Return and references"]
  U -->|"ordinary shell: unchanged"| D["Direct native widget owns local PTY and emulator"]
  U -->|"explicit persistent terminal"| A["Native widget owns PTY of attachment client only"]
  A <-->|"local mux client or system SSH"| M["Chosen host: mux owns inner PTY, terminal state and shell"]
  U -.->|"optional task observation, no terminal capability implied"| H["external task backend client: authorization and pairing"]
  H <--> O["external task backend Host: Operation, exact attempt, pipes and retained evidence"]
  W -.->|"explicit references only"| B["User-managed backup or artifact owner"]
```

There are **two PTYs** in the nested local mux case: kill the outer attachment client and the mux-owned inner job can remain; stop the inner job and the outer interface may still exist. With SSH there may be additional session-channel PTYs. The pane label should say *direct*, *attached* or *disconnected*, name the host/target and report unsupported features. **Close view / Detach**, **Stop execution**, **Forget bookmark** and **Recover on a different host** must be distinct actions. Never make “attach missing” create a new job under a familiar name, or “forget” destroy the backend's session. No auto-restart unless the person explicitly selects a supported recovery path.

### Terminal correctness: the state is at the owner

**Inferred from [xterm's control sequences][xterm], [tmux redraw][tmuxdraw] and [libghostty snapshots][ghostsnap].** Raw live PTY bytes are appropriate for a synchronized emulator. **A tail of those bytes is insufficient for reattachment.** Two screens can look identical while one has bracketed paste, different margins or a different hidden primary buffer enabled. Replaying a suffix that starts mid-UTF-8 character or mid-OSC is ambiguous. Replaying from a known reset could work in principle only with *all* ordered bytes, sizes, capability decisions and equivalent parser/width behavior. It is unbounded, slow and risks replaying old queries, clipboard writes and other side effects. A screenshot, line capture or saved scrollback is still less information. Mosh's visible-state convergence, tmux's redraw and Ghostty's parser snapshot are **different** solutions.

**Proposed for D:** let the mux be authoritative for terminal semantics, active screen and history while detached. Use its normal attached terminal redraw; use its own attach/resize/access rules, and document which ones the chosen version actually supports. The local widget paints its own grid; host-side copy-mode/history may be the only complete history. Do not promise that local find searches the host's retained history or that the outer emulator has the same extensions. Do not let Kajo and the mux both answer a query *on behalf of the inner terminal*. Local application owns fonts, display scale, focus, selection and viewport. Do not synthesize file or Git context from OSC, foreign path strings or a mux client's cwd.

**Proposed only if B/C becomes justified:** host owns inner PTY, authoritative emulator, foreground child lifecycle, canonical size, terminal replies and sequenced output. It drains even with zero attached clients within explicit quotas. Negotiate versions, feature set, TERM/terminfo, width/Unicode and input modes **before** enabling input. One authorized controller at a time writes and sets size; use an expiring/revocable writer epoch, not “last resize wins.” Other clients observe and crop/letterbox/scale without resizing the program. Resizing and bytes must have a consistent order; the owner applies the PTY size and the application handles SIGWINCH. No forced write takeover or “read-only” implemented only by disabling a local button.

```mermaid
sequenceDiagram
  participant C as Kajo attachment
  participant H as Selected host or mux
  participant P as Original process
  C->>H: Authenticate, discover, select existing target
  alt Denied, stale target, or unsupported version
    H-->>C: Explicit error, no input and no new job
  else Same live target
    H-->>C: Host incarnation, capabilities, authoritative redraw or snapshot at N
    H-->>C: Ordered updates after N
    C->>H: Request control and size, if authorized
    H->>P: Apply accepted input and resize
  end
  Note over C,H: UI closes or connection drops, detach does not send EOF or stop
  C->>H: Reauthenticate, select target and verify incarnation
  alt Same incarnation with retained cursor
    H-->>C: Resume after acknowledged boundary or redraw
  else Missing history or new client
    H-->>C: Resnapshot or redraw, identify omissions
  else Dead owner, new incarnation, or no authority
    H-->>C: Gone, stale, or denied, no implicit restart
  end
```

This diagram describes **required semantics**, not tmux or Rex wire messages. With a normal mux the redraw branch is sufficient; do not invent cursors or ship snapshot serialization merely to draw this diagram. For a new protocol, take the snapshot and its boundary atomically, then send only ordered deltas after it. Include both screens, history coverage, wraps/width, cursor and saved cursor, tabs, margins, modes, attributes, charset/palette and parser/UTF-8 continuation or take a proven quiescent boundary; negotiate graphics or reject explicitly. Deduplicate by incarnation and sequence; buffer only within bounded reorder windows or resnapshot on a gap. Never splice old bytes into a new incarnation. An input whose delivery is uncertain is **not automatically retried**. Duplicate keypresses, pasted commands, EOF or interrupt can have real side effects. App-specific operation IDs/acks can resolve particular requests, not establish universal exactly-once execution.

Bound scrollback by bytes as well as lines, cap frames, decoded graphics/decompression, subscriber queue and snapshot cost; page older history and identify truncation. During a slow-client or output-flood event, keep one lagging observer from blocking everyone: redraw/resnapshot or disconnect that observer, don't drop arbitrary bytes into a running parser. Where backpressure intentionally stalls the child, disclose it; process survival does not imply progress. On owner death, mark “last seen/unknown” until positively reconciled; never reuse PIDs, a socket pathname or human session name as proof of continuity. Backend owns reaping, explicit stop, idle retention and resource reclamation. Remove only positively identified stale endpoints/resources owned by that backend; no sweeping unrelated shells.

### Security: the existing socket is the wrong place to add a host

**Verified.** Today's publisher verifies a local peer identity and bounds a short publication; that is not authority to control every job of that user, let alone a remote person. The publisher's pane token is an attribution hint; the separate attention token must match a live pane. A valid publication with stale/missing origin may still display but is not filed under the focused pane. [CLI token construction][clictx], [Mac attribution][route], [Linux attribution][events], [attention matching][attention]. Mac [TerminalBoundary][boundary] suppresses terminal-requested clipboard/link side effects; do not assume identical VTE filtering. A registered executable can act with the user's OS privileges regardless of Kajo's environment filtering. [Plugin trust][plugins].

| Failure or trust error | Proposed behavior |
|---|---|
| Mux/shell retains old pane tokens; remote path resembles a local checkout | Do not forward publication socket, tokens, inherited secrets or worktree capabilities. A stale *still-live* token can misattribute activity to the wrong surviving pane. Suppress implicit Git-follow, Return filing and pane-attention where inner context is not verified. User may choose a separate verified local repo. No remote-to-local path guessing. |
| Host replacement, unauthorized reader/writer, expired grant | Verify SSH host key and account, or use the backend's paired identity. Do not bypass changed keys. Split attach/read, acquire input/resize, start, stop and read artifacts; do not equate encryption with authorization or size ownership with a grant. Re-check on reconnect; no unsecured fallback, shared anonymous listener or implicit agent/socket forwarding. |
| Malicious or ambiguous target, terminal output, clipboard or resume metadata | Treat bytes/reported status as untrusted presentation. Avoid triggering clipboard, URL launches, terminal queries or commands on replay. Use fixed operations and validated opaque targets. **Local argv does not imply remote argv:** [OpenSSH documents][sshman] joining command arguments with spaces for the remote command. Start with manual SSH attachment; a managed action must avoid interpolating paths/names into a remote shell or mux command language. |
| Remote goes silent during input, start or stop; PID/name reused | Disconnected is not exited. Preserve last observation, its age, attempt/epoch and uncertainty. Reconcile with authoritative owner; no blind retries, auto-create or stop-by-name. Confirm destructive operations against the exact target. |
| History, artifact, log or credential disclosure | No transcript by default. Explicit retention/expiry, truncation, restrictive private files and per-reader scope; never place tokens, private env, sensitive argv or session credentials in portable workspace metadata, uploaded manifests or logs. Snapshots/scrollback contain secrets even when the current viewport looks harmless. |
| Disk full, stale socket, lost host or quota | Keep direct mode usable, expose partial state and failure to persist; never turn absent records into zero/success. Do not surface newly bound socket as the old execution. Recover verified off-host material only, report uncovered data, leave evidence access/reaping to its owner. |

### Optional execution backends

The terminal owner and a task backend need not be the same component. Kajo should reference tasks and published results without taking ownership of their processes. Backend-specific source audits are not included in this public edition.

## 6. Evidence, migration gates and open decisions

### What was exercised in this assessment

| Verification | Result | What that does **not** show |
|---|---|---|
| Clean macOS upstream snapshot, declared [Sykli gate][gate] | `verified: receipt matches this tree and contract`; five task records, outcome passed. fmt/clippy cached after initial run; test, swift-typecheck and Swift harness passed when local sockets/process checks/Swift cache were available. Machine-local receipt retained outside the public evidence set. | Not a graphical Mac crash, laptop sleep, SSH or host-loss test. Receipt binds declared inputs; not proof of remote behavior. |
| Linux aarch64 VTE 0.76.0, native build in linux-dev, Xvfb | First `make test-terminal`: **16 desktop unit tests passed; 4/5 terminal integrations passed**. Workspace probe observed explicit restore opening **three fresh shells**, then timed out awaiting Workspaces dialog. Repeat terminal suite with `KAJO_TMUX_PROBE=1`: **5/5 passed**, including entering an isolated tmux and detaching to original shell. Initial timeout cause **unknown**. ([Linux probes][linuxprobe], [tmux branch][muxprobe]) | X11, not Wayland, hardware frame latency or macOS. Passing retry does not explain the timeout. |
| Kill only disposable Kajo, direct vs external owner, same Linux build | Direct zsh: process inspection showed child of Kajo, PID=PGID=SID, foreground tty; one second after UI SIGKILL the shell PID was absent. Profile still had socket and lock **pathnames**. With tmux 3.4/private socket, disposable cat process: `before pid=45614 attached=1 → after crash pid=45614 attached=0 → new Kajo pid=45614 attached=1`. Input from the first and fresh second window produced both synthetic markers in the **host's** captured pane. | One ordinary direct child, not a proof about all descendants. Second window explicitly targeted the test mux; no built-in Kajo restore, viewport fidelity, SSH, restart or permanent-loss result. Existing socket file is not a running listener. |
| Isolated Mac tmux 3.8, private socket, two separate clients | Same pane PID and test marker captured before/after detach and reattach. Installed Kajo CLI also saved/showed an inspector result without a running profile UI (above). | Mac tmux alone, not a Mac Kajo GUI trial; stored evidence is not a live task. No live Rex, Zellij, Mosh, WezTerm or external task backend backend was certified. |

The Linux comparison is the reason to try reuse before a daemon: the original job accepted input in a new Kajo with **no Kajo change**. It is not evidence that a visually identical session or a session with the same name is the same one. The disposable setup used `new-session -A` to arrange its test target. **Do not use create-if-absent to implement reattach.** Use attach-only, exact server + exact target, authenticated identity where applicable and a verified server/session incarnation; if that identity cannot be verified across server restart, say so and require manual target selection. Never promote a recycled ID, name or PID into a continuity claim. ([tmux attach/new-session semantics][tmuxman])

### Incremental migration and testing — proposed, not authorized implementation

| Decision point | Acceptance test and stopping rule |
|---|---|
| **0. Establish the direct baseline.** Keep existing launch and close behavior; document the difference between reopening layout and attaching. | Run existing Swift/GTK suites and native graphical probes on Mac, Linux X11 and Wayland. Protect shell-first launch when no mux, network, agents or external task backend are installed; compare cold prompt time, idle RSS/energy, key-to-presented-frame under output and focus/selection. Establish acceptable deviations with users *before* comparing options. Stop if the default path acquires a required service or loses focus/input correctness. |
| **1. Qualify an explicit existing mux, no new protocol.** First use manual attach-only on local and remote; if it helps, evaluate a bookmark/action. Never import a running direct pane as a managed process. | In disposable hosts, distinguish UI close/kill, attachment-client kill, owner kill, OS restart, remote logout, network partition and laptop suspend. Check unique in-memory nonce and/or uninterrupted counter plus PID/start time on **original host**, output received and ability to type after attach. Verify no auto-create/re-exec after owner death or stale identifier. On remote, close/shut the laptop while an independently observable remote task advances, then reconnect from another authorized device. If only manual attach is trustworthy, keep it manual. |
| **2. Qualify the terminal as a terminal.** Compare direct native behavior with ordinary mux redraw before attempting control-mode/native pane integration. | Synthetic alternate buffer → back, Vim/TUI, rapid resize, wrapped/wide/CJK/combining/emoji chars, partial UTF-8/OSC, mouse/cursor/bracketed paste/IME, history limits, find, clipboard blocked, local/remote TERM/terminfo. Compare logical cells, hidden/active buffer, modes, cursor, terminal replies and next input's effect, not just text or screenshot. Test two differently sized clients and read-only observer. Zero lost/duplicate input, wrong-repo actions, unauthorized writer, accidental clipboard/URL execution or hidden session creation. Benchmark attach time, redraw, input-to-frame p50/p95 under load, bytes/CPU/RSS and slow observer on both platforms. No agreed latency/retention budget yet; measure, don't assume parity. |
| **3. Introduce only the missing workspace reference.** Try one explicit host/session alongside local layout and a user-selected artifact/note; if needed, add read-only external task backend task view independently. | Move/rename root, duplicate human names across hosts, retain stale pane env, change SSH key, revoke grant, rotate attempt, lose access mid-input, lose ack, replace server with same name. No implicit publication routing/security downgrade; wrong target must never get input. Unknowns stay unknown; overflow/coverage/gaps visible. Removing bookmark never kills processes. A task pipe without PTY is labeled as such. Stop if implementing the reference requires syncing secrets or inventing a second project's source of truth. |
| **4. Evaluate B/C only for demonstrated gaps.** Require a specific missed native workflow or correctness failure not solvable with existing tools, two independent consumers, ownership agreement and a bounded compatibility policy. | For any new wire path inject duplicate, missing, reordered and partial frames at snapshot boundary N; stall one of two clients, exhaust queues/disk, force old/new client versions, owner crash and recycled PID. Assert deterministic state or explicit resnapshot/reject; stale controller cannot write/resize; no unbounded memory, deadlock or replayed action. Require matched performance evidence and a maintenance owner; otherwise stop at D. |
| **5. Treat L3/L4 as distinct products of recovery.** One supported program and one reproducible workspace restore before making any wider promise. | L3: reboot disposable host, old attempt gone; explicitly approve an app-validated checkpoint/restart, verify new attempt and resumed app state, refuse unsupported or ambiguous side effects. L4: make old host unavailable, restore pinned Git objects/ref, dirty tracked/untracked material if opted in, artifact digests and provenance, dependencies and configured key recovery to a different host. Reconcile missing, conflicted, secret/excluded and expired files explicitly. Publish coverage, recovery point and measured recovery time; if any promised asset had only one copy, fail the guarantee. |

**Unknowns that should decide the next investment.** Does the intended user need a GUI-native single pane across devices, or simply a reliable way back into an existing shell? Which exact nested-mux regressions in keys, local find, visual fidelity or repo context make manual attach unacceptable? Can a selected backend prove incarnation and grant read-only access, or only offer a human a list of names? Is a portable workspace a deliberately syncable list of references or a promise to preserve dirty source, secrets and large generated artifacts, and who operates the second copy and holds its keys? Which supported programs offer trustworthy resumable handles rather than replayable commands? What should happen on host logout and when a detached task fills its output quota? These are acceptance criteria and ownership questions, not reasons to choose a serialization format.

**Decision to make next:** authorize, if useful, only a two-platform usability and correctness trial of **explicit attach to an existing session** over local mux and system SSH. The measured Linux case establishes a real benefit at L1 without architectural surgery. Stop there if the terminal remains good and users can recover the right work; if it fails, name the failed test before discussing a new owner. Recovering files or completing an unattended task is a separate contract with its own owner, evidence and failure budget.

[mainmac]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/main.swift#L3
[macapp]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/KajoApp.swift#L15
[linuxrun]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/desktop.rs#L51
[deckopen]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/deck.rs#L413
[macmount]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L147
[vtespawn]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L735
[socket]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/docs/protocol.md#L3
[route]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/Workshop.swift#L119
[macopen]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L361
[gtkdeck]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L25
[deck]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/deck.rs#L68
[bridge]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/bridge.rs#L163
[events]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/events.rs#L54
[mactrans]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/Transport.swift#L10
[cabi]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/include/kajo.h#L4
[dispatch]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/bridge.rs#L675
[peer]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/transport.rs#L35
[workers]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/transport.rs#L348
[paths]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/paths.rs#L51
[atomic]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/core.rs#L123
[prefs]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/preferences.rs#L5
[register]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/core.rs#L145
[gitindex]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/git_workbench.rs#L448
[graph]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/git_workbench.rs#L870
[plugins]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/docs/plugins.md#L25
[pluginrun]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/plugin.rs#L1039
[process]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/process.rs#L27
[workflow]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/workflow.rs#L29
[agentargs]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/core.rs#L237
[agentlinux]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/agents.rs#L17
[roster]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/workbench.rs#L404
[macmatch]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L569
[cargo]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Cargo.toml#L10
[spm]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Package.swift#L8
[pin]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Package.resolved#L13
[make]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Makefile#L60
[gate]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/sykli.json#L5
[founding]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/FOUNDING.md#L1
[readme]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/README.md#L249
[term]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/docs/terminal.md#L12
[macshell]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L297
[macclose]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L640
[linuxshell]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L450
[linuxclose]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L779
[group]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/process.rs#L130
[scroll]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/docs/configuration.md#L43
[maccwd]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L203
[linuxcwd]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L1224
[nav]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/navigation.rs#L12
[project]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/core.rs#L54
[context]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/context.rs#L15
[projects]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/repositories.rs#L67
[closeprobe]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Tests/terminal.rs#L827
[deckclose]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/deck.rs#L604
[macconfirm]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/Workshop.swift#L251
[linuxconfirm]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L683
[macquit]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/KajoApp.swift#L89
[gtkquit]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/workshop.rs#L303
[macexit]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/Workshop.swift#L152
[gtkexit]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/workshop.rs#L355
[macrestore]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L435
[linrestore]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L365
[macended]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/MacTerminals.swift#L221
[linended]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/terminal.rs#L655
[openws]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/Workshop.swift#L391
[capture]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/deck.rs#L757
[wsdoc]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/docs/workspaces.md#L20
[returndoc]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/docs/return.md#L44
[resultcli]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/cli.rs#L165
[evict]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/context.rs#L359
[contextroot]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/context.rs#L244
[clictx]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/cli.rs#L115
[attention]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/rust/deck.rs#L656
[boundary]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Sources/TerminalBoundary.swift#L9
[linuxprobe]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Tests/terminal.rs#L1209
[muxprobe]: https://github.com/yairfalse/kajo/blob/5d926a74fb9ed87b497c785eb27ce121b491a312/Tests/terminal.rs#L877
[release]: https://github.com/yairfalse/kajo/releases/tag/v0.2.0
[tree]: https://github.com/yairfalse/kajo/tree/5d926a74fb9ed87b497c785eb27ce121b491a312
[contracts]: https://github.com/yairfalse/kajo/tree/5d926a74fb9ed87b497c785eb27ce121b491a312/contract
[tests]: https://github.com/yairfalse/kajo/tree/5d926a74fb9ed87b497c785eb27ce121b491a312/Tests
[experiment]: https://github.com/yairfalse/kajo/tree/5d926a74fb9ed87b497c785eb27ce121b491a312/Experiments/GhosttySurface
[swiftview]: https://github.com/migueldeicaza/SwiftTerm/blob/b30669619244453a66b14a6b10ec859e3016d6fd/Sources/SwiftTerm/Mac/MacLocalTerminalView.swift#L237
[swiftproc]: https://github.com/migueldeicaza/SwiftTerm/blob/b30669619244453a66b14a6b10ec859e3016d6fd/Sources/SwiftTerm/LocalProcess.swift#L637
[swiftstop]: https://github.com/migueldeicaza/SwiftTerm/blob/b30669619244453a66b14a6b10ec859e3016d6fd/Sources/SwiftTerm/LocalProcess.swift#L772
[swiftdeinit]: https://github.com/migueldeicaza/SwiftTerm/blob/b30669619244453a66b14a6b10ec859e3016d6fd/Sources/SwiftTerm/LocalProcess.swift#L496
[vtepty]: https://github.com/GNOME/vte/blob/0.76.0/src/pty.cc#L209
[vtewatch]: https://github.com/GNOME/vte/blob/0.76.0/src/vte.cc#L3823
[vteteardown]: https://github.com/GNOME/vte/blob/0.76.0/src/vte.cc#L8518
[vtehup]: https://github.com/GNOME/vte/blob/0.76.0/src/vte.cc#L10692
[ssh]: https://www.rfc-editor.org/rfc/rfc4254#section-6
[sshauth]: https://www.rfc-editor.org/rfc/rfc4252
[sshtrans]: https://www.rfc-editor.org/rfc/rfc4253
[sshman]: https://man.openbsd.org/ssh.1
[rexrestore]: https://www.superlogical.com/rex/docs/features/session-restore
[rexarch]: https://www.superlogical.com/rex/docs/what-is-rex
[rexapi]: https://www.superlogical.com/rex/docs/reference/api
[rexmethods]: https://www.superlogical.com/rex/docs/automate/server-api
[rexstream]: https://github.com/nivox/rex-attach/blob/0923e8d10e0f04271ea7df3735f29c52488900c6/src/stream.rs#L23
[rexstate]: https://github.com/nivox/rex-attach/blob/0923e8d10e0f04271ea7df3735f29c52488900c6/src/terminal.rs#L67
[rexremote]: https://www.superlogical.com/rex/docs/linux/remote-access
[rexshared]: https://www.superlogical.com/rex/docs/linux/shared-server
[rexstatus]: https://www.superlogical.com/rex/docs/build/program-status
[rexresume]: https://www.superlogical.com/rex/docs/build/program-resume
[rexpolicy]: https://www.superlogical.com/rex/docs/customize/resume-rules
[tmuxspawn]: https://github.com/tmux/tmux/blob/ce8d520c8c24cb7fdd1477816d51aa51c4fac0a1/spawn.c#L485
[tmuxdraw]: https://github.com/tmux/tmux/blob/ce8d520c8c24cb7fdd1477816d51aa51c4fac0a1/screen-redraw.c
[tmuxman]: https://github.com/tmux/tmux/blob/ce8d520c8c24cb7fdd1477816d51aa51c4fac0a1/tmux.1
[iterm]: https://iterm2.com/documentation-tmux-integration.html
[zellij]: https://zellij.dev/documentation/session-resurrection.html
[mosh]: https://mosh.org/
[moshpaper]: https://mosh.org/mosh-paper.pdf
[wez]: https://wezterm.org/multiplexing.html
[wezcodec]: https://github.com/wezterm/wezterm/blob/main/codec/src/lib.rs#L445
[ghostsnap]: https://github.com/ghostty-org/ghostty/blob/2f1c682bc2443198540ddf5eca5e863b65489fb5/dist/doxygen/pages/guides/snapshots.md
[ghostformat]: https://github.com/ghostty-org/ghostty/tree/2f1c682bc2443198540ddf5eca5e863b65489fb5/src/terminal/snapshot
[xterm]: https://invisible-island.net/xterm/ctlseqs/ctlseqs.html

