# Kajo Git: design for the first plugin

**Status: proposed.** Ship an optional Git workbench that feels like part of
Kajo, without giving it a private interface. Borrow GitKraken's readable branch
graph and Magit's keyboard-first review flow. The shell remains useful without
the plugin, and an operator can choose a different provider for the same work.

## What the operator should be able to do

From a worktree terminal, run **Git: Review Worktree** from the palette or a
shortcut. The view names the exact checkout and shows the branch and HEAD, then
the staged, unstaged, conflicted, and untracked paths. Select a row to inspect
its side of the diff; the same path can appear under both staged and unstaged.
Show which side the operator is reading. An untracked path can be opened with
the existing explicitly invoked file preview; don't read its contents just to
populate the list. Escape returns focus to the originating terminal when it
still exists.

**Git: History** uses the same checkout and opens a bounded graph with branch
labels. Select a commit or invoke **Git: Inspect Commit** on a hash selected in
the terminal to open the same commit detail view. Show the full ID and parents;
label which parent a merge diff is against. A later command can bring verified
Toimija sessions alongside the worktree or ask Sykli about the **exact** commit.
Git does not infer who owns a change, whether a check passed, or whether an
agent has finished.

## What belongs where

| Owner | Responsibility |
| --- | --- |
| Kajo host | Commands, shortcut conflicts, worktree and selection capture, bounded process execution, native rendering, focus, and opening read-only file references. No Git-specific UI toolkit or terminal access for plugins. |
| Bundled Git plugin | A Rust executable built and packaged with Kajo. It turns Git data into commands and native view descriptions. It uses the same installation and invocation contract as alternatives. |
| Git | Authoritative repository, index, worktree, objects and refs. Keep using the system Git executable; do not add another Git implementation. |
| Toimija and Sykli | Session identity and proof, respectively. Integrate through their own interfaces once the review flow is useful. |

Today `rust/core.rs` already resolves worktrees, disambiguates commit IDs, and
wraps read-only Git calls. `worktree_changes` currently assembles status and two
full patches into inspector text. Keep the existing public CLI and inspector
behavior; reuse the Git guardrails and commit resolution from the shared Rust
code. Add structured reads and fetch patches on demand instead of parsing the
old display text. The macOS Rust bridge and Linux desktop can share validation
and invocation logic; only widget rendering and focus behavior belong in the
native hosts.

## A small public contract

- **Registration:** Start with a versioned manifest and an executable the user
  explicitly enables (or disables for a bundled plugin). Declare a unique
  plugin ID, stable namespaced command IDs, labels, and the context each command
  needs. Do not auto-load executables from a checkout. Multiple providers can
  coexist under distinct IDs. The operator binds the provider they prefer;
  installing one cannot silently replace an existing command or binding.
- **Invocation:** For the first release, start a child on demand with an argument
  vector, not a shell. Send one versioned JSON request on stdin and receive one
  bounded reply on stdout; stderr is diagnostic. Include only declared context,
  such as a verified local worktree and, for **Inspect Commit**, the explicitly
  selected text. No transcript, terminal-input API, or implicit remote path
  mapping. Keep this separate from the current Unix socket: that socket accepts
  inspection and attention publications, not command execution requests.
- **Replies:** Start with native list and text views, plus explicit row actions.
  A row action can invoke a registered command with typed row data or open a
  host-validated file reference. It cannot embed shell, HTML, or arbitrary app
  code. Keep the originating checkout in host-owned view context; neither tab
  switching nor row data can retarget it. Add graph rendering only after the
  basic list and detail flow works. The plugin sends IDs and parent edges, not
  drawing instructions.
- **Execution and trust:** Run off the UI thread with a deadline, request and
  output limits, and bounded concurrency. Kill and reap abandoned work and
  discard late results after a view closes or another request supersedes them.
  Show loading, failure, and truncated results explicitly; preserve the last
  good view on refresh failure. Plugins are explicitly trusted same-user
  programs, not sandboxed by this protocol. The host should not pass attention
  tokens or unrelated session environment to plugin processes.
- **Bindings:** Save bindings against stable IDs, not display names. The palette
  shows provider and current shortcut and offers **Set Shortcut**: press the
  desired chord, see any conflict, and confirm a replacement. Built-ins and
  plugins use the same flow; shell keys stay with the terminal by default.
  Remember a disabled provider's bindings without silently redirecting them.

## Git details that keep the workbench honest

Use `git status --porcelain=v2 -z --branch` for structured status. Reuse the
existing read-only guardrails (no pager, external diff, textconv, interactive
prompts, or lazy fetch). Verify that each supported read does not invoke
repository-configured helpers, including worktree filters, or do network I/O.
Keep machine output separate from diagnostics, drain both streams under limits,
and never parse a truncated record as a good one.
Use literal path arguments after `--`; never round-trip a lossy display name
into a Git invocation. If a path cannot be represented in the first wire
format, report it as unsupported rather than acting on a different path.

Resolve a selected hash to a unique full object ID in the chosen checkout and
verify it's a commit. Handle detached and unborn HEAD explicitly. For history,
start with a bounded current-branch window plus visible ref labels and edges
from commit parent IDs. Add a bounded all-local-refs view once branch history
works; keep edges to off-screen parents distinguishable from root commits.
Load diffs separately, with an explicit size cap. A status refresh is a snapshot,
not a lock on the checkout; concurrent shell or agent edits are normal. Refresh
explicitly in the first release, rather than watching every checkout in the
background.

## Build it in slices

1. **Review one worktree.** Add one public manifest, the bundled Git executable,
   the shared command runner, and the native list/text renderer. Wire Git status
   → selected staged or unstaged diff on macOS and Linux. Keep existing review
   and inspector behavior until the new path is usable. This slice has no graph,
   index writes, network operations, or Git-hosting integration.
2. **Make the route reusable.** Add palette shortcut editing and the terminal
   selection route to commit details. Run a tiny independent provider through
   the same manifest, runner, renderer, and shortcut editor without adding a
   plugin-specific path to either desktop. Have a hanging provider time out while
   the operator continues typing and switching tabs.
3. **Make history worth opening.** Add bounded history, branch labels and a
   keyboard-navigable commit graph. Open the same commit details from a graph
   node and a selected terminal hash. Compare the visible IDs and parent edges
   with real Git, including a merge and an off-screen parent.
4. **Add explicit writes only after review feels right.** Start with Stage File
   and Unstage File. Confirm the checkout and target when needed, revalidate the
   intended operation against current state, let Git handle locking, and refresh
   from Git after the operation. Use a separate write path; do not reuse the
   read-only runner's overrides as a way to bypass signing or hooks for future
   commits. Leave branch switching, commit, push, history rewriting, and remote
   hosting for separate slices.

Use real temporary Git repositories as ground truth. Include two linked
worktrees, one file with both staged and unstaged edits, a rename, an untracked
path, an unusual filename, an unborn branch, a detached HEAD, and an ambiguous
or missing commit selection. Compare the presented state to Git. On each OS,
exercise the palette, diff selection, focus return, and cancellation in the
running app. Measure responsiveness while a Git command or unrelated plugin is
busy; the workbench is optional, so opening a plain terminal must not need to
start it or run a Git command.
