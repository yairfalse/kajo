# Instruments: write a Kajo plugin

An instrument is an ordinary executable that Kajo runs from the palette. It
reads one JSON request on standard input and prints one JSON reply, a native
view or an error, on standard output; or, as a text plugin, it simply prints
text. The standard every plugin follows, bundled or yours, is in
[Kajo plugins](plugins.md); this page shows how to write one and is the
reference for doing it.

## Write an instrument

**1. Write the program.** Any language works. This one ignores its request
and answers with a one-row view:

```sh
cat > hello.sh <<'EOF'
#!/bin/sh
cat > /dev/null
printf '%s\n' '{"version":1,"view":{"title":"Hello","rows":[{"label":"It works","detail":"from hello.sh"}]}}'
EOF
chmod +x hello.sh
```

**2. Describe it in a manifest.** Name the program by its absolute path, or
by a name Kajo finds as it finds any program (see
[how Kajo runs an instrument](#how-kajo-runs-an-instrument)). List other
tools it reads in `requires`: a command is offered only when Kajo finds
them, and a JSON plugin receives their paths in the request's `tools`. Add
`"context": "worktree"` to a command to receive the tab's checkout, which is
then also its working directory. Give a slower command `timeout_seconds`, up
to 60.

```sh
cat > hello.json <<EOF
{"version": 1, "id": "example.hello", "label": "Hello",
 "executable": "$PWD/hello.sh",
 "commands": [{"id": "show", "label": "Say Hello"}]}
EOF
```

**3. Try it without registering it.** `kajo plugin run` runs one command the
way the app does, with the same checks, environment, limits and deadline. It
prints the reply Kajo would draw, with defaults filled in, or the error Kajo
would show. It exits 1 on failure and 4 when the view says it is partial,
and writes nothing.

```sh
kajo plugin run hello.json         # runs the first command it offers
kajo plugin run hello.json show    # or the one you name
```

A worktree command uses the checkout containing `--worktree PATH`, or the
current folder. `--input JSON` sends what a selection or a row action would:
a JSON string for selected text, any JSON for an action. `--confirm` stands
in for the confirmation a `confirm` command asks for. An argument with a `/`
or ending in `.json` is a manifest file; any other word is the ID of a
registered or bundled plugin, such as `kajo.git`, and is never read from a
file in the current folder. Write `./name` to run a manifest file with
another name.

**4. Check the shapes as you go.** Point your editor or tests at the
[schemas](#schemas). An invalid reply fails with the field and the rule,
for example `Invalid plugin view: rows[0].detail is 9000 bytes; at most 8192.`

**5. Register it.** `kajo plugin import hello.json` shows what would be
registered; `--apply` copies it into Kajo's plugins folder as
`example.hello.json`. A tool's installer can copy its manifest there the
same way. Then open **Plugins** in Kajo and choose **Say Hello**, or give it
a shortcut from the palette. `kajo plugin list` shows every plugin, on or
off, with what it offers and what Kajo could not find; `kajo plugin
disable` and `enable` switch one off and on; `kajo plugin remove` deletes
yours.

A tool that only prints text needs no program of its own: one manifest
with `"output": "text"` and a command per subcommand is enough.

```json
{"version": 1, "id": "example.sykli", "label": "Sykli", "executable": "sykli", "output": "text",
 "commands": [{"id": "status", "label": "Sykli: Status", "context": "worktree", "arguments": ["status"]}]}
```

### A complete example

The bundled Workflow plugin is an ordinary manifest,
[`plugins/workflow.json`](../plugins/workflow.json), and a program,
[`rust/workflow.rs`](../rust/workflow.rs) run as `kajo-workflow`. It shows
rows for the branches in progress, as a graph of their tips with marks for
who works there, proof, review and what waits for a person (`toimija graph
--json`, against `origin/HEAD`), for who works in the repository (`toimija sessions --json`) and the
proof of each branch (`sykli status --json`) and of the commit selected in
the terminal (`sykli status --commit HASH --json`), and text for the accepted
knowledge (`ohjaa brief --knowledge-only`) and the recorded token usage
(`vessa stats --period day`); and rows, with marks, for the accepted
knowledge by kind and what waits for a decision (`ohjaa list`, `ohjaa review
--list`), Vessa's last digest snapshot (`vessa digest --json --no-collect`),
and a branch's kept review findings (the `sykli-review.v1` note on its tree). Each command `requires` its tool, so Kajo
offers only those it finds and passes each tool's path in the request's
`tools`. A tool's own word that its report is partial becomes the view's
`partial`; what a tool could not give is shown as unknown, never as none.
The selected-commit command reads the selection as Kajo's commit inspector
does: 7 to 64 hexadecimal digits that Git resolves to the full ID of one
commit. Sykli is asked about that full ID, so a branch or tag of the same
name, an option or a revision such as `HEAD~1` never reaches it, and an
answer about any other commit is unknown. Sykli's receipts bind a tree, not
a commit, and leave out anything tracked under `.sykli`: a run of another
commit whose tree is otherwise the same counts for this one. Every tool the
Workflow plugin runs gets `GIT_NO_REPLACE_OBJECTS=1`, so it reads Git as
Kajo does, never through replacement refs.
From the Kajo checkout:

```sh
make cli .build/kajo-workflow
.build/kajo plugin run kajo.workflow sessions --worktree .
.build/kajo plugin run kajo.workflow proof --worktree .
.build/kajo plugin run kajo.workflow commit-proof --worktree . \
  --input "\"$(git rev-parse HEAD)\""
```

The plugin host tests run it this way, with fake tools.

### Not yet

Replies are text and rows of a list; row actions run commands of the same
plugin. Kajo does not yet offer app actions to plugins (open a file, open a
shell at a path, request attention, copy to the clipboard), nor table or
tree views. These are the next steps for instruments.

## How Kajo runs an instrument

Kajo starts the manifest's `executable` directly, with the manifest's
`arguments` and then the command's as its argument vector. No shell runs. A
program named without a path is found beside `kajo`, then on `PATH`, then in
`~/.local/bin`, `~/.cargo/bin`, `/opt/homebrew/bin` and `/usr/local/bin`; a
bundled plugin's program only beside `kajo`. Tools in `requires` are found
the same way.

- **Working directory:** for a `worktree` or `worktree_selection` command,
  the root of the verified checkout, as `git rev-parse --show-toplevel`
  prints it; this is also the request's `worktree`. For a `none` or
  `selection` command, `/`. Text and JSON plugins follow the same rule.
- **Environment:** emptied, then `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, plus
  `HOME`, `LANG`, `LC_ALL` and `TMPDIR` and the variables the manifest names
  in `environment`, copied from Kajo's own environment when they are set.
  Nothing else is passed: no terminal, pane or attention token (a `KAJO_`
  name is refused), and none of your shell's other variables. A JSON plugin
  finds the tools it requires in the request's `tools`.
- **Standard input:** a JSON plugin gets the request and a newline, then end
  of file. A text plugin gets the selected text for a `selection` or
  `worktree_selection` command and an empty input otherwise.
- **Standard output and error:** stdout is the reply. stderr is diagnostic:
  after a nonzero exit, Kajo shows it with the exit status. More than 8 KiB of
  stderr is an error. A text plugin's exit 4 is a partial result: Kajo shows
  its stdout and marks the view partial with what it said on stderr. A JSON
  plugin says so in its view's `partial`.
- **Process:** the instrument runs in its own process group. When the
  deadline passes, or its view closes before a command without `confirm`
  finishes, Kajo sends the group SIGTERM, then SIGKILL 50 ms later.

## Limits

Kajo refuses anything over these limits; the run fails with a message that
names the field and the rule, such as
`Invalid plugin view: rows[0] has 7 actions; at most 6.` Sizes are UTF-8 bytes.

| What | Limit |
| --- | --- |
| Your plugins in the plugins folder | 32, plus bundled Git, Workflow and Machines |
| Pinned commands | 1 per manifest; Kajo shows 3: Git and Workflow, then yours, then Machines |
| `requires` | at most 16 tools per manifest and per command |
| `environment` | at most 32 names, not `PATH` and none starting with `KAJO_` |
| View `partial` | 1–8192 bytes, not blank |
| Plugin runs at once, all plugins together | 4; a fifth is refused, not queued |
| Deadline per run | 8 s, or the command's `timeout_seconds`, 1–60 |
| Request on stdin, newline included | 32 KiB (32768 bytes) |
| Reply on stdout | 1 MiB (1048576 bytes) |
| Diagnostics on stderr | 8 KiB (8192 bytes) |
| Manifest file; `disabled-plugins.json` | 64 KiB |
| Plugin ID | 1–80 bytes of `a-z`, `0-9`, `.` and `-`, starting with a letter or digit, not ending in `.json`; `builtin`, `builtin.*`, `kajo.git` and `kajo.workflow` are reserved |
| Command ID | 1–80 bytes of `a-z`, `0-9` and `-`, unique in the manifest |
| Plugin, command and action labels, view title | 1–160 bytes, not blank, no control characters |
| Arguments, manifest's and command's together | at most 64, each at most 4096 bytes, no NUL |
| Commands per manifest | 1–64 |
| Rows per view | 1000 |
| Row `label` / `group` / `detail` | 4096 / 160 / 8192 bytes |
| Row `lanes` | at most 128 lines of at most 160 bytes, only spaces and `*\|/\-_.` |
| Row `graph` | columns 0–31, tones 0–5, at most 32 lines in each of `up`, `down` and `pass`; a view's rows use `graph` or `lanes`, not both |
| Row `marks` | at most 6, each 1–40 bytes, not blank, no control characters; tone `plain`, `quiet`, `good`, `warn`, `bad` or `accent` |
| View `focus` | the index of one of its rows |
| Row `actions` | at most 6, each naming a command in the same manifest |
| Action `input` | 16 KiB (16384 bytes) as compact JSON |

A text plugin's output must be UTF-8 and fits the same 1 MiB reply limit.

## Schemas

[`contract/plugin-manifest.schema.json`](../contract/plugin-manifest.schema.json),
[`contract/plugin-request.schema.json`](../contract/plugin-request.schema.json)
and [`contract/plugin-reply.schema.json`](../contract/plugin-reply.schema.json)
are JSON Schemas (draft 2020-12) for the three documents. Point your editor or
test suite at them. They state every limit above that JSON Schema can
express. Where Kajo counts bytes, the schema's `maxLength` counts characters,
so it is exact only for ASCII; `x-kajo-max-bytes` gives the byte limit.
Four rules need more than a schema: Kajo must find the executable, command
IDs must be unique, at most one command is pinned, and an action must name a
command in the same manifest. `kajo plugin run` checks all of them.
