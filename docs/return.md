# Return to a workspace

Open **Return** from the command palette while working in a shell. The
view opens next to the terminal on macOS and in a separate native window
on Linux. It shows the directory whose context
you are reading; that is the shell's starting workspace, not every
directory it may visit with `cd`. It works for an ordinary folder without Git.
Find it later from [Workspaces](workspaces.md), with or without a saved layout.

1. Open Return and choose **Mark Seen** to establish a checkpoint.
2. Continue working, or leave that tab open and use another one. A tool
   running inside the first workspace's shell can publish:

   ```sh
   printf '%s\n' '{"checks":3,"passed":true}' | kajo view json
   kajo attention 'Review the check results'
   ```

3. Go back to the workspace, open or refresh Return, and look under
   **Needs Attention** and **New Tool Publications**. Use **Open Saved
   Result** to read retained evidence in the inspector.
4. Add a note, question, decision, or bookmark to keep your own context.
   Edit or remove it when it is no longer useful. Dismiss an attention
   request separately with **Dismiss Request**; **Mark Seen** does not
   dismiss it.

Return shows the same sections, in the same order, on macOS and Linux:
**Needs Attention** (requests not yet dismissed), the live terminals in
this workspace, **New Tool Publications** and **Observed Terminal Exits**
since your last checkpoint, your **Notes**, then **Earlier Tool
Publications** and **Earlier Activity** (dismissed requests and older
exits). Empty record sections are left out; the live terminals section is
always shown and says when there are none. Each entry says who supplied it: a
tool publication, an attention request, your note, or an exit observed
by Kajo.

Neither publishing nor requesting attention moves keyboard focus. Next
Attention is a deliberate jump to a live marked tab; a retained request
can still be read after the tab or app closes. It does not mean the
producer is still running. Dismissing the request clears its matching
live badge, not a newer badge from the same pane. Dismissal does not
approve or execute anything.

Use **Go to Terminal** on a publication or attention request to visit
its originating pane, if the same pane is still live. A fresh shell in
the same directory is not the same origin. For an exited or closed pane,
or after restart, Return can still show the saved evidence but cannot
jump to that origin.

**Observed Terminal Exits** shows when Kajo saw a pane's process exit,
with its exit status when available. These are historical observations,
not live sessions or a record of individual commands. Closing a pane
or quitting Kajo deliberately does not add a terminal-exit entry.

When Git is available, Return compares the current commit and working-tree
counts to the values shown at your last checkpoint. Counts cover staged,
unstaged, untracked, and conflicted entries, ignoring submodules.
A path can be both staged and unstaged. Counts that
did not change do not establish that the files are the same. This is a
comparison of two snapshots, not continuous observation. Unavailable
counts are not treated as zero, and a missing revision is not treated
as a change. Return also lists terminals Kajo last observed live in that
workspace. Choose one to focus its existing shell; the list is refreshed
when you open or refresh Return and is not saved as history.
Open Return again from a different workspace to see that workspace’s
context without switching the terminal back to the old one.

A tool's result is labelled as its publication,
not independently verified. Unattributed socket publications can appear
in the inspector, but do not get filed under whichever shell happens to
have focus.

Return retains explicitly published results and attention, observed exits,
your notes and checkpoints in `context.json` in Kajo's
[private data directory](configuration.md).
It does not record keystrokes, shell commands, arbitrary output, environment
variables, process IDs, or routing tokens as observation metadata. It uses
separate, noncredential references to link publications and attention to live
panes. Anything you explicitly publish may be retained, so do not publish
secrets. Kajo keeps up to 96 entries and up to 16 small inspector
snapshots (8 KiB each) per workspace, in one 2 MiB store shared by all
workspaces. When a workspace reaches 96 entries, Kajo removes that
workspace's oldest publications, observed exits and dismissed requests
to make room. When the shared store is full, it removes the oldest of
those across all workspaces, with their saved results. Either way, Return
says that the affected workspace's history was trimmed. Kajo never removes
your notes, outstanding attention requests or checkpoints to make room; it
refuses a new entry only when they alone fill the space. Large or older
publications may have a title without retained evidence. Use **Clear Return History** to remove the
workspace's retained data without touching its files or terminals.

Kajo's socket accepts same-user clients and checks live pane hints to
associate activity. Those hints do not prove a person's or program's
identity. See [local IPC](protocol.md) for the trust boundaries.

## Hand off a diagnostic

From a Git worktree, save the line a tool pointed at and the message it gave:

```sh
ref=$(kajo result save 'src/lib.rs:42:5' 'Cannot find `check` in this scope')
kajo result open "$ref"
```

Use the directory where you ran the check: the source path is relative to
the current directory, or to the directory passed as the last argument.
The file must resolve inside that Git worktree. Saving prints only the
reference and works with the app closed.
It adds a tool publication to that worktree's Return. It does not open a
pane, ask for attention, or run the check again.

Hand someone `kajo result open REFERENCE` on the same Kajo profile with the
app running, or use
`kajo result show REFERENCE` to read the inspector JSON from a script. Both
use the saved diagnostic and marked source excerpt, even if the source has
changed. Results that cannot be retained in 8 KiB are rejected before a
reference is issued. Saved results share Return's 16 snapshots per
worktree with ordinary publications. A reference stops working when its
snapshot is trimmed or the worktree's history is cleared. Nothing is sent
to another machine.

## Leave a review in one place

From a live Kajo terminal in the checkout to review, publish what the tool
actually checked. If the run had a useful saved diagnostic, pass its
reference as the second argument:

```sh
kajo review 'Two tests passed; the slug fix is ready' "$ref"
```

Omit the reference if there is no saved diagnostic. It must come from the
same Git worktree. In **Return → Needs Attention**, the entry keeps the
tool's summary, exact worktree and originating shell together, even if the
shell used `cd`. Return still belongs to the shell's starting workspace.

**Open Live Diff** reads the worktree's current staged and unstaged changes;
it does not compare committed branches. **Open Saved Diagnostic** shows the
retained excerpt, not today's file. If Return trims or clears that saved
excerpt, the review says it is no longer available. **Go to Terminal** is available while
the originating shell lives. None of these actions dismisses the request
or independently verifies a claim made by the tool.
