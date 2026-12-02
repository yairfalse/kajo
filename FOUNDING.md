# KAJO

## Computing as a Craft

### Founding Engineering Directive — 001

Build Kajo: an open, native, high-performance, programmable personal computing environment founded on the terminal. An experienced Unix engineer should want to use it every day whether or not AI exists. Agents participate through the same meaningful interfaces as people and Unix programs; they do not organize the instrument. The operator owns the data, retains authority, and can inspect what the machine is doing.

The first objective is a usable native macOS application. The long objective is an instrument that outlasts operating systems, language fashions, AI providers, and ways of working. Reward mastery. Preserve ordinary terminal behavior. Never substitute simulated output, a browser renderer, an AI wrapper, or IDE scaffolding for a working instrument.

### Execution mandate

Read this directive, then build. Inspect the actual machine and upstream interfaces. Decide reversible questions locally; prefer small integration experiments to architectural speculation. Work in vertical slices, keep the tree buildable, make coherent commits, and exercise the running app after each slice. Use Toimija to coordinate independent implementation and verification agents when available; give them explicit scopes and keep verification independent of implementation claims. Do not modify unrelated repositories, shell settings or installed applications; do not install unverified dependencies or use elevated privileges without authorization. Ship the strongest honest subset if an external dependency blocks a slice. Document tradeoffs, not imagined completeness.

### Intellectual foundations

Unix gives Kajo real processes, pipes, file descriptors, I/O, signals, explicit interfaces and composition. Plan 9 is the primary inspiration: study [the system](https://9p.io/sys/doc/9.html), [Acme](https://9p.io/sys/doc/acme/acme.html), and [plumbing](https://9p.io/sys/doc/plumb.html), as well as Rio, 9P and per-process namespaces. Prefer the resource interface that works here, without implementing 9P for historical fidelity. Study Smalltalk and Lisp machines for live inspectors and self-programmable environments; Emacs, Org and Oberon for executable text, context and keyboard mastery. Extract primitives and boundaries, not appearances.

Compare the actual implementations and licenses of Ghostty, libghostty, Ghostling, kitty, WezTerm, iTerm2, Alacritty, Contour, tmux, Zellij, cmux, cy, Atuin, Wave Terminal, Warp, DomTerm, Nushell, asciinema and Glamorous Toolkit. Compare rendering and compatibility; native architecture and cross-platform support; shell integration, multiplexing, attachment and persistence; structured views, history and replay; attention, agents, programmability and isolation. Use primary sources and credit prior art. Keep the research proportionate to the decision it supports.

### Engine and boundaries

Establish OS, hardware, compilers, Xcode/Swift, Zig, Rust if needed, installed Ghostty, shell, tmux, Atuin, and optional Toimija interfaces. Prefer a native app embedding Ghostty's full terminal surface. Use a disciplined fork of Ghostty macOS if independent embedding is materially blocked and the fork can be built. Implement presentation over libghostty-vt only with a specific justification; VT parsing is not a complete terminal surface. Pin working revisions, honor upstream licenses, and record the evidence in an ADR. Prefer the smallest language and native build system that works without extra cross-language boundaries.

- **Terminal:** engine, input, mouse, clipboard, selection, Unicode, resize, scrollback, profiles and TUI compatibility. Keep Kajo semantics out of the engine.
- **Core:** object identity, relationships, workspace and project state, context, routing and queries. Keep it independent of presentation.
- **Session:** execution backend, lifecycle, attachment and declared capabilities. A process, PTY, surface, view, persistent session, execution and operation are different things.
- **Protocol:** typed requests and replies, events, subscriptions, permissions and capability discovery. Start with versioned, bounded messages on an authenticated Unix-domain socket; no network listener by default. The CLI is its first external client.
- **UI:** native representation of workspaces, inspectors, terminal views, timelines, attention and layouts. Closing a view does not necessarily destroy the underlying object. UI does not own execution state.
- **Adapters:** filesystem, Git, processes, shells, tmux, JSON, compiler and test output first. SSH, Kubernetes, agent tools, Toimija, Atuin and other services are optional integrations. Learn and preserve their actual contracts; do not duplicate them in Core.

### Semantics and authority

Start with workspace, project, objective, session, execution, operation, resource, observation, artifact, context, view, route, and attention request. A workspace spans projects, repositories, environments, sessions and views. An execution records explicit command boundaries, identity, timing, backend, context, evidence and result only where known. An operation may contain several executions; map an external system's operations explicitly. Relationships such as `belongs_to`, `depends_on`, `produces`, `observes`, `references`, `verifies`, `follows` and `blocks` have provenance. Keep observation distinct from verified fact and events from current state. Do not retroactively change an observation's meaning, infer certainty from text, or resolve a remote resource as a similarly named local one. Unknown is a valid state.

Prefer local operation, native accessibility, keyboard-first interaction, open interfaces, graceful failures and bounded work. No mandatory account, network, AI provider, telemetry, website or cloud. Terminal bytes, imported context and extension messages are untrusted. Resolution is read-only; mutation requires explicit authority. Separate reading output/history, publishing views/events, requesting attention, opening sessions, sending input, executing commands and modifying resources. Data export is explicit. Never store secrets in portable configuration.

### The instrument

1. **Object Terminal.** Select actual terminal text, capture available context, use deterministic adapters to produce candidates, surface ambiguity, resolve identity, then show capabilities. For `git log --oneline`, resolve the selected hash in the right repository and show full ID, author, date, parents, relevant refs, files and diff. Navigate related commits by keyboard. Add paths, JSON and compiler locations through the same small inspection boundary. Do not use an LLM as the default resolver. Never execute a selection as a command.
2. **Patchbay.** Apply Plan 9 plumbing to structured data, objects, views, and Unix processes. Begin with explicit routes: e.g. `git diff | kajo inspect --type diff` or `kubectl get pods -o json | kajo view --type json` (syntax is provisional). Model source, match, transform, destination, delivery and permission. Prove external publication to a native view; require registration and authority for automatic routes, and prevent cycles and unbounded propagation.
3. **Living Workspace.** Persist user-owned projects, repositories and worktrees, directories, sessions, objectives and layouts. Restore views without restarting commands. Permit GUI and CLI edits. Evaluate readable, versionable declarations such as TOML; keep machine-local paths and secrets separate from portable configuration.
4. **Time Instrument.** Preserve structured command history using supported boundaries such as OSC 133. Respect zsh, oh-my-zsh, nested/remote shells and full-screen TUIs; install hooks only explicitly. Search real execution records, evaluate SQLite/FTS and Atuin interoperability. Evaluate asciicast for bounded replay with dimensions, resize, alternate screen and timestamps. Replay displays evidence; re-run executes; reproduce attempts to recover conditions. Recording is configurable, raw keyboard capture off by default, private sessions and deletion supported. Do not promise arbitrary stream redaction.
5. **Work Graph.** An objective spans repositories, worktrees, sessions, executions, decisions and artifacts. Present explicit relationships, not guessed dependencies. Learn and optionally display Toimija's actual graph without requiring directories to be nested or Toimija to be installed.
6. **Explicit Context.** Inspectable, editable, exportable, attributable, versioned, bounded packets of objectives, repositories, worktrees, specs, decisions, constraints, results and questions. For example `kajo context export --objective recovery`. Inheritance requires policy. Never send context to a model provider by default or treat an import as trusted instructions.
7. **Attention and agents.** Independent tools can request attention through the same documented programmatic interface, e.g. `kajo attention request --reason 'Review required'`. Show source, session, objective, reason, time, state and actions; navigate to the session. Only use supported hooks or verified observations for lifecycle; uncertainty stays visible. Avoid noisy notifications.
8. **Detachable Machine.** Separate presentation from execution: local PTY, tmux attachment and ordinary SSH first. Explicitly report survival of view closure, application exit, network loss and host restart; report concurrent attachment, history, resize and remote identity limits. Reattach to continuing execution on its original host. Evaluate a daemon only if needed. Add optional remote backends following their existing identity and authorization semantics.
9. **Pocket Laboratory.** Extract exportable, comparable experiments from real historical executions. Record purpose, commands, inputs, environment, revisions, measurements, results and uncertainty. Do not invent recoverability or a general workflow engine.

### The native programmable surface

Let external programs query authorized metadata and relationships, open views and sessions, publish structures, subscribe to events and request attention. Start with out-of-process extensions and declarative native text, table, tree, graph, timeline, inspector, chart and action views as real slices require them. Do not load arbitrary executable HTML, JavaScript or native modules by default. Failures remain isolated from unrelated sessions. Evaluate a Plan 9–inspired filesystem representation after proving the object protocol; do not start with FUSE.

Make an instrument, not a dashboard or a retro toy. Study Bauhaus, Dieter Rams, Braun, HP instruments, DEC terminals, Apollo and SGI workstations and professional laboratory equipment. Prefer compact native controls, alignment, disciplined typography, functional color, clear focus, native menus and an unobstructed terminal. Focus, Workshop, Control and History should be views of shared state. Provide discoverable keyboard commands, pane and workspace navigation, inspector invocation and focus restoration, without taking keys needed by TUIs.

### Engineering discipline

Measure against installed Ghostty: startup, terminal creation, input-to-display where measurable, scrollback, sustained output, switching, idle/load CPU and memory, searches and event throughput. Set bounds on queues, recording, retention, indexes, caches, messages and graph work. Keep expensive work off the UI thread. Observers must not block execution; show dropped or incomplete observations. Use transactional local storage where it earns its keep, filesystem for large artifacts, macOS directory conventions, explicit schema versions, recovery and portable exports. Do not depend on any external service for a usable alpha.

Test with real Git, PTYs, shell boundaries, on-disk state, CLI-to-app publication and session lifecycle. Test ambiguity, malformed and oversized inputs, unauthorized peers/actions, path and identity confusion, malicious output, injection, route loops, extension death, interruption and corruption. Exercise real zsh/bash, Vim, less, tmux, SSH, Git, fzf and agent TUIs where available. Measure rather than claim compatibility. Require an independent verification pass, actual commands and results, and checks that can fail for the right reason. Do not weaken checks or turn unknowns into successes.

### Execution sequence

1. **Boot:** build and launch the smallest real native Ghostty terminal. Preserve shell input, resize, clipboard, scrollback, multiple windows and TUI behavior before expanding the terminal surface.
2. **Workspace:** register real repositories and worktrees, persist projects, name sessions, switch by keyboard, restore layout.
3. **Object Terminal:** inspect a selected real Git commit; add path and structured JSON inspection, then diagnostic resolution. Keep resolution explicit and inspectable.
4. **Protocol and Patchbay:** serve authorized local clients. Demonstrate plain Unix input becoming a native structured view; add explicit configurable routes with permissions only then.
5. **Memory:** real command boundaries, searchable records, local persistence, private sessions and retention.
6. **Attention, work graph, detachable execution:** real producers and objectives, optional Toimija, and verified tmux attachment. Refine performance, keyboard navigation, accessibility, typography, packaging and failure behavior through use.

Make directories only when they contain real implementation. Document build, launch, test, status, known limits, credits and license. Provide a discoverable command reference and small working examples without mandatory onboarding.

### Alpha acceptance and reporting

On the actual development machine, launch a native app hosting a real terminal. Use existing zsh, terminal I/O and multiple sessions; reopen persistent workspaces with real registered worktrees; inspect a real selected commit and native JSON; publish from Unix commands through the CLI; search real command history; demonstrate private operation and clear failures. The operator should be able to build, test and launch it again without assistance. Optional integrations do not gate use. A successful compilation, an empty window or a description is not alpha acceptance.

Report what was demonstrated, build and launch commands, usable interactions, executed tests, measured performance, decisions and their evidence, security boundaries, known limits, blockers, commits and the next highest-value slice. Do not claim the whole vision is done. When the first terminal runs, use it. Turn every moment when a different tool is more comfortable into research.

**Terminal fidelity. Object Terminal. Patchbay. Living Workspace. Time Instrument.** Protect the Ghostty-quality terminal; make real Unix work more expressive, understandable, composable and reusable. Preserve control, reward mastery, and build something worth keeping twenty years from now.

**Plan 9 in its soul. Unix in its bones. Ghostty in its engine. Computing as a craft.**
