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
   **Needs Attention** and **New Publications**. Use **Open Publication**
   to read retained evidence in the inspector.
4. Add a note, question, decision, or bookmark to keep your own context.
   Edit or remove it when it is no longer useful. Dismiss an attention
   request separately; **Mark Seen** does not dismiss it.

Neither publishing nor requesting attention moves keyboard focus. Next
Attention is a deliberate jump to a live marked tab; a retained request
can still be read after the tab or app closes. It does not mean the
producer is still running. Dismissal does not approve or execute anything.

When Git is available, Return compares the current commit to the commit
shown at your last checkpoint. That is a comparison of two snapshots,
not continuous observation. If either revision is unavailable, Kajo
does not report a change. A tool's result is labelled as its publication,
not independently verified. Unattributed socket publications can appear
in the inspector, but do not get filed under whichever shell happens to
have focus.

Return retains explicitly published results and attention, your notes,
and checkpoints in `context.json` in Kajo's [private data directory](configuration.md).
It does not record keystrokes, shell commands, arbitrary output, environment
variables, or routing tokens. Treat any data you explicitly publish as
potentially retained. Kajo keeps up to 96 entries per workspace and up
to 16 small inspector snapshots (8 KiB each) per workspace, within a
2 MiB total store. It removes earlier publications and dismissed requests
before refusing new entries; it does not silently discard human notes
or outstanding requests. Large or older publications may have a title
without retained evidence. Use **Clear Return History** to remove the
workspace's retained data without touching its files or terminals.

Kajo's socket accepts same-user clients and checks live pane hints to
associate activity. Those hints do not prove a person's or program's
identity. See [local IPC](protocol.md) for the trust boundaries.
