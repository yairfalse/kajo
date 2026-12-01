# Kajo contract fixtures

These files are the executable form of Kajo's public interfaces. Each case is
a frame a client sends and the reply or view Kajo must produce. They run
against the shared Rust core, which both desktops and the CLI use, so a
passing fixture holds on macOS and Linux alike.

| File | Interface | Prose |
| --- | --- | --- |
| `socket.json` | Local publication socket, version 1 | [protocol](../docs/protocol.md) |
| `plugin-manifests.json` | Plugin registration, version 1 | [plugin contract](../docs/git-plugin.md#public-plugin-contract) |
| `plugin-replies.json` | Plugin replies and native views, version 1 | [plugin contract](../docs/git-plugin.md#public-plugin-contract) |

Run them with `cargo test --test contract` (also part of `make test`).

An expected error of `"*"` accepts any message, for errors that come from a
parser rather than from Kajo. Other errors are user-facing text and must
match exactly.

Changing an expected reply changes the protocol. Add a case for new behaviour;
edit or remove one only together with the prose it documents, and bump the
version when an existing client or plugin would break.
