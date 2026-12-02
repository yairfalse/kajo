# Instruments: write a Kajo plugin

An instrument is an ordinary executable that Kajo runs from the palette. It
reads one JSON request on standard input and prints one JSON reply, a native
view or an error, on standard output. The design and the trust rules are in
the [public plugin contract](git-plugin.md#public-plugin-contract); this page
shows how to write one and is the reference for doing it.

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

**2. Describe it in a manifest.** Paths are absolute: Kajo runs the program
directly with a minimal `PATH`, so name any tool it calls in `arguments`
too. Add `"context": "worktree"` to a command to receive the tab's checkout,
which is then also its working directory. Give a slower command
`timeout_seconds`, up to 60.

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
would show, and exits 1 on failure. It writes nothing.

```sh
kajo plugin run hello.json         # runs the manifest's first command
kajo plugin run hello.json show    # or the one you name
```

A worktree command uses the checkout containing `--worktree PATH`, or the
current folder. `--input JSON` sends what a selection or a row action would:
a JSON string for selected text, any JSON for an action. `--confirm` stands
in for the confirmation a `confirm` command asks for. An argument with a `/`
or ending in `.json` is a manifest file; any other word is the ID of a
registered plugin, such as `kajo.git` when `kajo-git` is installed beside
`kajo`, and is never read from a file in the current folder. Write
`./name` to run a manifest file with another name.

**4. Check the shapes as you go.** Point your editor or tests at the
[schemas](#schemas). An invalid reply fails with the field and the rule,
for example `Invalid plugin view: rows[0].detail is 9000 bytes; at most 8192.`

**5. Register it.** `kajo plugin import hello.json` shows what would be
registered; `--apply` registers it. Then open **Plugins** in Kajo and choose
**Say Hello**, or give it a shortcut from the palette.

### A complete example

The bundled Workflow plugin, [`rust/workflow.rs`](../rust/workflow.rs) run
as `kajo-workflow`, shows rows for who works in the repository (`toimija
sessions --json`) and the proof of each branch (`sykli status --json`), and
text for the accepted knowledge (`ohjaa brief --knowledge-only`) and the
recorded token usage (`vessa stats --period day`). Kajo registers it with
each installed tool's absolute path as an argument, so it needs no `PATH`
of its own, and with only the commands those tools can answer. Each command
sets `timeout_seconds`. What a tool could not give is shown as unknown,
never as none. From the Kajo checkout:

```sh
make cli .build/kajo-workflow
.build/kajo plugin run kajo.workflow sessions --worktree .
.build/kajo plugin run kajo.workflow proof --worktree .
```

The plugin host tests run it this way, with fake tools.

### Not yet

Replies are text and rows of a list; row actions run commands of the same
plugin. Kajo does not yet offer app actions to plugins (open a file, open a
shell at a path, request attention, copy to the clipboard), nor table or
tree views. These are the next steps for instruments.

## How Kajo runs an instrument

Kajo starts the manifest's absolute `executable` directly, with the
manifest's `arguments` as its argument vector. No shell runs and nothing is
looked up on a search path.

- **Working directory:** for a `worktree` or `worktree_selection` command,
  the root of the verified checkout, as `git rev-parse --show-toplevel`
  prints it; this is also the request's `worktree`. For a `none` or
  `selection` command, `/`. Text and JSON plugins follow the same rule.
- **Environment:** emptied, then `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, plus
  `HOME`, `LANG`, `LC_ALL` and `TMPDIR` copied from Kajo's own environment
  when they are set. Nothing else is passed: no terminal, pane or attention
  token, and none of your shell's variables. Name any other program by its
  absolute path, for example as a manifest argument.
- **Standard input:** a JSON plugin gets the request and a newline, then end
  of file. A text plugin gets the selected text for a `selection` or
  `worktree_selection` command and an empty input otherwise.
- **Standard output and error:** stdout is the reply. stderr is diagnostic:
  after a nonzero exit, Kajo shows it with the exit status. More than 8 KiB of
  stderr is an error.
- **Process:** the instrument runs in its own process group. When the
  deadline passes, or its view closes before a command without `confirm`
  finishes, Kajo sends the group SIGTERM, then SIGKILL 50 ms later.

## Limits

Kajo refuses anything over these limits; the run fails with a message that
names the field and the rule, such as
`Invalid plugin view: rows[0] has 7 actions; at most 6.` Sizes are UTF-8 bytes.

| What | Limit |
| --- | --- |
| User plugins in `plugins.json` | 32, plus bundled Git and Workflow |
| Plugin runs at once, all plugins together | 4; a fifth is refused, not queued |
| Deadline per run | 8 s, or the command's `timeout_seconds`, 1–60 |
| Request on stdin, newline included | 32 KiB (32768 bytes) |
| Reply on stdout | 1 MiB (1048576 bytes) |
| Diagnostics on stderr | 8 KiB (8192 bytes) |
| Manifest file; `plugins.json` as a whole | 64 KiB |
| Plugin ID | 1–80 bytes of `a-z`, `0-9`, `.` and `-`, not ending in `.json`; `builtin`, `builtin.*`, `kajo.git` and `kajo.workflow` are reserved |
| Command ID | 1–80 bytes of `a-z`, `0-9` and `-`, unique in the manifest |
| Plugin, command and action labels, view title | 1–160 bytes, not blank, no control characters |
| Arguments | at most 64, each at most 4096 bytes, no NUL |
| Commands per manifest | 1–64 |
| Rows per view | 1000 |
| Row `label` / `group` / `detail` | 4096 / 160 / 8192 bytes |
| Row `lanes` | at most 128 lines of at most 160 bytes, only spaces and `*\|/\-_.` |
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
Three rules need more than a schema: the executable must exist and be
executable, command IDs must be unique, and an action must name a command in
the same manifest. `kajo plugin run` checks all of them.
