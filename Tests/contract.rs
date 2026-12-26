//! Runs the fixtures in `contract/` against the shared core. Both desktops and
//! the CLI use this code, so a fixture that passes here holds on every platform.
//! An expected error of `"*"` accepts any message; others must match exactly.

mod program;

use kajo::{context, inspect, plugin::Manifest, transport::Server};
use serde_json::{json, Value};
use std::{
    fs::{self, DirBuilder},
    io::{BufRead, BufReader, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // Short and under /tmp: Unix socket paths are limited on both OSes.
        let path = PathBuf::from("/tmp").join(format!(
            "kajo-contract-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn agent_launch_stops_before_opening_a_shared_desktop() {
    // No HOME or sibling desktop: even a broken guard cannot open the user's app.
    let scratch = Scratch::new();
    let cli = scratch.0.join("kajo");
    program::copy(env!("CARGO_BIN_EXE_kajo"), &cli).unwrap();
    for (args, name, value) in [
        (&[][..], "CLAUDECODE", "private-test-value"),
        (&["open"][..], "CODEX_THREAD_ID", ""),
        (&["open"][..], "TOIMIJA_SESSION", "private-test-value"),
    ] {
        let output = Command::new(&cli)
            .env_clear()
            .env(name, value)
            .args(args)
            .output()
            .unwrap();
        let message = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(message.contains(name), "{message}");
        assert!(!message.contains("private-test-value"));
        assert!(message.contains("app launcher"), "{message}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_alias_for_shared_data_or_runtime_is_not_an_isolated_desktop() {
    let scratch = Scratch::new();
    let cli = scratch.0.join("cli");
    program::copy(env!("CARGO_BIN_EXE_kajo"), &cli).unwrap();
    let alias = scratch.0.join("alias");
    std::os::unix::fs::symlink(&scratch.0, &alias).unwrap();
    for shared in ["XDG_DATA_HOME", "XDG_RUNTIME_DIR"] {
        let output = Command::new(&cli)
            .env_clear()
            .env("XDG_DATA_HOME", scratch.0.join("other"))
            .env(shared, &scratch.0)
            .env("KAJO_DATA_DIR", alias.join("kajo"))
            .env("AI_AGENT", "1")
            .arg("open")
            .output()
            .unwrap();
        let message = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(message.contains("AI_AGENT"), "{message}");
    }
}

fn cases(name: &str) -> Vec<Value> {
    let cwd = std::env::current_dir().expect("read the contract test's working directory");
    let directory = cwd
        .ancestors()
        .map(|path| path.join("contract"))
        .find(|path| path.is_dir())
        .unwrap_or_else(|| panic!("no contract directory above {}", cwd.display()));
    let path = directory.join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    let fixture: Value =
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    let cases = fixture["cases"].as_array().expect("cases").clone();
    assert!(!cases.is_empty(), "{name} has no cases");
    cases
}

fn check_error(case: &Value, expected: &Value, actual: Option<&str>) {
    let name = &case["case"];
    match (expected.as_str(), actual) {
        (Some("*"), Some(actual)) => assert!(!actual.is_empty(), "{name}: empty error"),
        (Some(expected), Some(actual)) => assert_eq!(actual, expected, "{name}"),
        (_, None) => panic!("{name}: expected error {expected}, got success"),
        (None, Some(actual)) => panic!("{name}: unexpected error {actual}"),
    }
}

#[test]
fn a_handoff_reference_reopens_the_saved_diagnostic_not_the_current_source() {
    let scratch = Scratch::new();
    let project = scratch.0.join("project");
    fs::create_dir(&project).unwrap();
    let project = project.canonicalize().unwrap();
    assert!(Command::new("/usr/bin/git")
        .args(["init", "-q"])
        .current_dir(&project)
        .status()
        .unwrap()
        .success());
    let nested = project.join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(project.join("check.rs"), "fn main() {\n    wrong();\n}\n").unwrap();
    let file = nested.join("check.rs");
    fs::write(&file, "fn main() {\n    missing();\n}\n").unwrap();
    let kajo = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_kajo"))
            .args(args)
            .current_dir(&nested)
            .env("KAJO_DATA_DIR", &scratch.0)
            .output()
            .unwrap()
    };
    let output = kajo(&["result", "save", "check.rs:2:5", "Cannot find `missing`"]);
    assert!(output.status.success(), "{output:?}");
    let reference = std::str::from_utf8(&output.stdout).unwrap().trim();
    let next = kajo(&["result", "save", "check.rs:1", "A different result"]);
    assert!(next.status.success(), "{next:?}");
    assert_ne!(output.stdout, next.stdout);
    fs::write(&file, "fn main() {}\n").unwrap();
    let shown = kajo(&["result", "show", reference]);
    assert!(shown.status.success(), "{shown:?}");
    let view: Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert!(view["title"]
        .as_str()
        .unwrap()
        .ends_with("nested/check.rs:2:5"));
    let text = view["text"].as_str().unwrap();
    assert!(text.contains("Cannot find `missing`") && text.contains(">     2      missing();"));
    let snapshot = context::snapshot(&scratch.0, project.to_str().unwrap()).unwrap();
    assert_eq!(snapshot.records.len(), 2);
    assert!(snapshot.records.iter().all(|record| record.has_evidence));
    assert!(!kajo(&["result", "save", "check.rs", "No line"])
        .status
        .success());
    fs::write(scratch.0.join("outside"), "not in the worktree\n").unwrap();
    assert!(
        !kajo(&["result", "save", "../../outside:1", "Outside the worktree"])
            .status
            .success()
    );
    fs::write(nested.join("long.rs"), "x".repeat(9000)).unwrap();
    let oversized = kajo(&["result", "save", "long.rs:1", "Too big to retain"]);
    assert!(!oversized.status.success() && oversized.stdout.is_empty());
    assert!(String::from_utf8_lossy(&oversized.stderr).contains("must fit in 8 KiB"));
    let malformed = kajo(&["result", "show", "not-a-reference"]);
    assert!(!malformed.status.success() && malformed.stdout.is_empty());
    context::change(
        &scratch.0,
        project.to_str().unwrap(),
        context::Action::Clear,
    )
    .unwrap();
    assert!(!kajo(&["result", "show", reference]).status.success());
}

#[test]
fn view_log_drains_a_large_build_and_publishes_its_tail_to_the_originating_pane() {
    let scratch = Scratch::new();
    let server = Server::bind(&scratch.0).unwrap();
    let (send, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        server.serve(|request| {
            let view = inspect(&request)?;
            send.send((request.pane, view)).unwrap();
            Ok(())
        })
    });
    let pane = "0123456789abcdef0123456789abcdef";
    let mut child = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .args(["view", "log"])
        .env("KAJO_DATA_DIR", &scratch.0)
        .env(kajo::PANE_TOKEN_ENV, pane)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let block = "old line\n".repeat(4096);
    for _ in 0..64 {
        input.write_all(block.as_bytes()).unwrap();
    }
    assert!(received.try_recv().is_err());
    input.write_all(b"\x1b[31merror\x1b[0m\r\n").unwrap();
    input.write_all("final: café".as_bytes()).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
    let (origin, view) = received.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(origin.as_deref(), Some(pane));
    assert_eq!(view.title, "Log");
    assert!(view.tree.is_none());
    assert_eq!(
        view.text,
        format!(
            "[Earlier output omitted]\n{}error\nfinal: café",
            "old line\n".repeat(18)
        )
    );
}

#[test]
fn socket_requests_get_the_documented_replies_and_views() {
    let scratch = Scratch::new();
    let server = Server::bind(&scratch.0).unwrap();
    let shown: Arc<Mutex<Option<Value>>> = Arc::default();
    let installed = shown.clone();
    thread::spawn(move || {
        server.serve(|request| {
            let view = inspect(&request)?;
            *installed.lock().unwrap() = Some(serde_json::to_value(view)?);
            Ok(())
        })
    });
    let socket = scratch.0.join("socket");
    for case in cases("socket.json") {
        let name = &case["case"];
        *shown.lock().unwrap() = None;
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        writeln!(stream, "{}", case["send"].as_str().expect("send")).unwrap();
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .unwrap_or_else(|error| panic!("{name}: read socket reply: {error}"));
        let reply: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{name}: {line}"));
        assert_eq!(reply["version"], 1, "{name}");
        let expected = &case["reply"];
        if expected.get("error").is_some() {
            check_error(&case, &expected["error"], reply["error"].as_str());
            assert!(
                shown.lock().unwrap().is_none(),
                "{name}: a failed request changed the view"
            );
        } else {
            assert_eq!(reply, *expected, "{name}");
        }
        if let Some(view) = case.get("view") {
            assert_eq!(shown.lock().unwrap().as_ref(), Some(view), "{name}");
        }
    }
}

#[test]
fn plugin_manifests_register_or_fail_as_documented() {
    let scratch = Scratch::new();
    for (index, case) in cases("plugin-manifests.json").into_iter().enumerate() {
        let path = scratch.0.join(format!("manifest-{index}.json"));
        fs::write(&path, serde_json::to_vec(&case["manifest"]).unwrap()).unwrap();
        let result = kajo::plugin::read_manifest(&path);
        match &case["expect"] {
            Value::String(ok) if ok == "ok" => {
                if let Err(error) = result {
                    panic!("{}: {error}", case["case"]);
                }
            }
            expect => check_error(
                &case,
                &expect["error"],
                result.err().map(|e| e.to_string()).as_deref(),
            ),
        }
    }
}

#[test]
fn plugin_replies_become_views_or_errors_as_documented() {
    let scratch = Scratch::new();
    for (index, case) in cases("plugin-replies.json").into_iter().enumerate() {
        let name = &case["case"];
        let stdout = scratch.0.join(format!("reply-{index}"));
        let bytes = match &case["stdout"] {
            Value::String(text) => text.clone().into_bytes(),
            value => serde_json::to_vec(value).unwrap(),
        };
        fs::write(&stdout, bytes).unwrap();
        // The provider prints the fixture and ignores its request.
        let manifest: Manifest = serde_json::from_value(json!({
            "version": 1,
            "id": "contract.provider",
            "label": "Contract Provider",
            "executable": "/bin/cat",
            "arguments": [stdout],
            "commands": [
                {"id": "show", "label": "Show"},
                {"id": "open", "label": "Open", "hidden": true}
            ]
        }))
        .unwrap();
        let ticket = format!("contract-{index}");
        let result = manifest.invoke("show", None, Value::Null, false, &ticket);
        match case.get("view") {
            Some(view) => match result {
                Ok(actual) => assert_eq!(serde_json::to_value(actual).unwrap(), *view, "{name}"),
                Err(error) => panic!("{name}: {error}"),
            },
            None => check_error(
                &case,
                &case["error"],
                result.err().map(|e| e.to_string()).as_deref(),
            ),
        }
    }
}

fn schema(name: &str) -> Value {
    let cwd = std::env::current_dir().unwrap();
    let path = cwd
        .ancestors()
        .map(|path| path.join("contract").join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("no contract/{name} above {}", cwd.display()));
    let schema: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    schema
}

/// The number at `pointer`. Where the schema also states a byte limit,
/// the two must be equal: Kajo counts bytes, maxLength counts characters.
fn limit(schema: &Value, pointer: &str) -> usize {
    let value = schema
        .pointer(pointer)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("no number at {pointer}"));
    if let Some(parent) = pointer.strip_suffix("/maxLength") {
        let bytes = schema.pointer(&format!("{parent}/x-kajo-max-bytes"));
        assert_eq!(bytes.and_then(Value::as_u64), Some(value), "{pointer}");
    }
    value as usize
}

/// Kajo accepts `make(at)` and refuses `make(at + 1)` with `refusal`.
fn holds_at<T: std::fmt::Debug>(
    name: &str,
    at: usize,
    refusal: &str,
    run: impl Fn(usize) -> Result<T, String>,
) {
    if let Err(error) = run(at) {
        panic!("{name}: Kajo refused {at}, the schema's limit: {error}");
    }
    match run(at + 1) {
        Ok(_) => panic!("{name}: Kajo accepted {}, over the schema's limit", at + 1),
        Err(error) => assert!(error.starts_with(refusal), "{name}: {error}"),
    }
}

/// Kajo accepts `make(at)` and refuses `make(at - 1)` with `refusal`.
fn holds_from<T: std::fmt::Debug>(
    name: &str,
    at: usize,
    refusal: &str,
    run: impl Fn(usize) -> Result<T, String>,
) {
    assert!(at > 0, "{name}: no lower limit to cross");
    if let Err(error) = run(at) {
        panic!("{name}: Kajo refused {at}, the schema's lower limit: {error}");
    }
    match run(at - 1) {
        Ok(_) => panic!("{name}: Kajo accepted {}, under the schema's limit", at - 1),
        Err(error) => assert!(error.starts_with(refusal), "{name}: {error}"),
    }
}

#[test]
fn plugin_schemas_and_the_host_agree_on_every_limit() {
    let scratch = Scratch::new();
    let reply = schema("plugin-reply.schema.json");
    let manifest = schema("plugin-manifest.schema.json");
    let request = schema("plugin-request.schema.json");
    let next = AtomicUsize::new(0);
    // A provider that prints `stdout` whatever it is asked, as in the reply fixtures.
    let provider = |stdout: Vec<u8>, input: Value| {
        let index = next.fetch_add(1, Ordering::Relaxed);
        let path = scratch.0.join(format!("limit-{index}"));
        fs::write(&path, stdout).unwrap();
        let manifest: Manifest = serde_json::from_value(json!({
            "version": 1, "id": "contract.limits", "label": "Limits", "executable": "/bin/cat",
            "arguments": [path],
            "commands": [{"id": "show", "label": "Show"}, {"id": "pick", "label": "Pick", "context": "selection"}]
        }))
        .unwrap();
        let command = if input.is_null() { "show" } else { "pick" };
        manifest
            .invoke(command, None, input, false, &format!("limit-{index}"))
            .map_err(|error| error.to_string())
    };
    let view = |view: Value| {
        provider(
            serde_json::to_vec(&json!({"version": 1, "view": view})).unwrap(),
            Value::Null,
        )
    };
    let row = |row: Value| view(json!({"title": "Limits", "rows": [row]}));
    let action = |action: Value| row(json!({"label": "Row", "actions": [action]}));
    let refused = "Invalid plugin view: ";

    let label = limit(&reply, "/$defs/label/maxLength");
    holds_at("title", label, refused, |n| {
        view(json!({"title": "t".repeat(n)}))
    });
    holds_at("action label", label, refused, |n| {
        action(json!({"command": "show", "label": "a".repeat(n)}))
    });
    holds_at(
        "rows",
        limit(&reply, "/$defs/view/properties/rows/maxItems"),
        refused,
        |n| view(json!({"title": "Rows", "rows": vec![json!({"label": "r"}); n]})),
    );
    for field in ["label", "group", "detail"] {
        let at = limit(&reply, &format!("/$defs/row/properties/{field}/maxLength"));
        holds_at(field, at, refused, |n| {
            let mut value = json!({"label": "r"});
            value[field] = json!("x".repeat(n));
            row(value)
        });
    }
    holds_at(
        "lanes",
        limit(&reply, "/$defs/row/properties/lanes/maxItems"),
        refused,
        |n| row(json!({"label": "r", "lanes": vec!["*"; n]})),
    );
    let lane = limit(&reply, "/$defs/row/properties/lanes/items/maxLength");
    holds_at("lane", lane, refused, |n| {
        row(json!({"label": "r", "lanes": ["|".repeat(n)]}))
    });
    holds_at(
        "actions",
        limit(&reply, "/$defs/row/properties/actions/maxItems"),
        refused,
        |n| {
            row(json!({"label": "r", "actions": vec![json!({"command": "show", "label": "a"}); n]}))
        },
    );
    // A JSON string of n - 2 characters is n bytes of JSON.
    let input = limit(&reply, "/$defs/action/properties/input/x-kajo-max-bytes");
    holds_at("action input", input, refused, |n| {
        action(json!({"command": "show", "label": "a", "input": "x".repeat(n - 2)}))
    });
    let bytes = limit(&reply, "/x-kajo-max-bytes");
    holds_at(
        "reply bytes",
        bytes,
        "Plugin reply exceeded the limit.",
        |n| {
            let mut stdout = br#"{"version":1,"view":{"title":"Big"}}"#.to_vec();
            stdout.resize(n, b' ');
            provider(stdout, Value::Null)
        },
    );

    let request_bytes = limit(&request, "/x-kajo-max-bytes");
    let empty = serde_json::to_vec(&kajo::plugin::Invocation {
        version: 1,
        command: "pick".into(),
        worktree: None,
        input: json!(""),
        tools: Default::default(),
    })
    .unwrap()
    .len()
        + 1;
    holds_at(
        "request bytes",
        request_bytes,
        "Plugin input is too large.",
        |n| {
            let good = serde_json::to_vec(&json!({"version": 1, "view": {"title": "Ok"}})).unwrap();
            provider(good, json!("x".repeat(n - empty)))
        },
    );

    let refused = "Invalid plugin manifest: ";
    let read = |value: Value| {
        let index = next.fetch_add(1, Ordering::Relaxed);
        let path = scratch.0.join(format!("manifest-limit-{index}.json"));
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        kajo::plugin::read_manifest(&path).map_err(|error| error.to_string())
    };
    let base = || {
        json!({"version": 1, "id": "limits", "label": "Limits", "executable": "/bin/cat",
               "commands": [{"id": "show", "label": "Show"}]})
    };
    let with = |pointer: &str, value: Value| {
        let mut manifest = base();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        let parent = manifest.pointer_mut(parent).unwrap();
        parent.as_object_mut().unwrap().insert(key.into(), value);
        read(manifest)
    };
    // Registration states its own messages for the plugin's ID and label.
    holds_at(
        "plugin id",
        limit(&manifest, "/properties/id/maxLength"),
        "Use a plugin ID of 1–80",
        |n| with("/id", json!("p".repeat(n))),
    );
    let label = limit(&manifest, "/$defs/label/maxLength");
    holds_at("plugin label", label, "Use a nonempty plugin name", |n| {
        with("/label", json!("l".repeat(n)))
    });
    holds_at("command label", label, refused, |n| {
        with("/commands/0/label", json!("l".repeat(n)))
    });
    holds_at(
        "command id",
        limit(&manifest, "/$defs/command/properties/id/maxLength"),
        refused,
        |n| with("/commands/0/id", json!("c".repeat(n))),
    );
    holds_at(
        "arguments",
        limit(&manifest, "/properties/arguments/maxItems"),
        refused,
        |n| {
            let mut manifest = base();
            manifest["arguments"] = json!(vec!["a"; n]);
            read(manifest)
        },
    );
    holds_at(
        "argument",
        limit(&manifest, "/properties/arguments/items/maxLength"),
        refused,
        |n| {
            let mut manifest = base();
            manifest["arguments"] = json!(["a".repeat(n)]);
            read(manifest)
        },
    );
    holds_at(
        "commands",
        limit(&manifest, "/properties/commands/maxItems"),
        refused,
        |n| {
            let commands: Vec<Value> = (0..n)
                .map(|index| json!({"id": format!("c{index}"), "label": "Command"}))
                .collect();
            with("/commands", json!(commands))
        },
    );
    let timeout = "/$defs/command/properties/timeout_seconds";
    let maximum = limit(&manifest, &format!("{timeout}/maximum"));
    holds_at("timeout_seconds", maximum, refused, |n| {
        with("/commands/0/timeout_seconds", json!(n))
    });
    let minimum = limit(&manifest, &format!("{timeout}/minimum"));
    holds_from("timeout_seconds", minimum, refused, |n| {
        with("/commands/0/timeout_seconds", json!(n))
    });
    let default = with("/commands/0/label", json!("Show")).unwrap();
    assert_eq!(
        default.commands[0].timeout().as_secs() as usize,
        limit(&manifest, &format!("{timeout}/default"))
    );

    // The lower ends: lengths and counts a schema requires at least.
    let view_refused = "Invalid plugin view: ";
    let label = limit(&reply, "/$defs/label/minLength");
    holds_from("title", label, view_refused, |n| {
        view(json!({"title": "t".repeat(n)}))
    });
    holds_from("action label", label, view_refused, |n| {
        action(json!({"command": "show", "label": "a".repeat(n)}))
    });
    let id = limit(&manifest, "/properties/id/minLength");
    holds_from("plugin id", id, "Use a plugin ID of 1–80", |n| {
        with("/id", json!("p".repeat(n)))
    });
    let label = limit(&manifest, "/$defs/label/minLength");
    holds_from("plugin label", label, "Use a nonempty plugin name", |n| {
        with("/label", json!("l".repeat(n)))
    });
    holds_from("command label", label, refused, |n| {
        with("/commands/0/label", json!("l".repeat(n)))
    });
    let id = limit(&manifest, "/$defs/command/properties/id/minLength");
    holds_from("command id", id, refused, |n| {
        with("/commands/0/id", json!("c".repeat(n)))
    });
    let commands = limit(&manifest, "/properties/commands/minItems");
    holds_from("commands", commands, refused, |n| {
        let commands: Vec<Value> = (0..n)
            .map(|index| json!({"id": format!("c{index}"), "label": "Command"}))
            .collect();
        with("/commands", json!(commands))
    });
}

/// Every field the host reads or writes is in the schema, and no other.
#[test]
fn plugin_schemas_name_the_same_fields_as_the_host() {
    use kajo::plugin::{Invocation, Reply};
    let keys = |value: &Value| -> Vec<String> {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    let properties =
        |schema: &Value, pointer: &str| keys(&schema.pointer(pointer).unwrap()["properties"]);
    let manifest: Manifest = serde_json::from_value(json!({
        "version": 1, "id": "fields", "label": "Fields", "executable": "/bin/cat",
        "arguments": ["a"], "output": "text", "requires": ["git"], "environment": ["LANG"],
        "commands": [{"id": "show", "label": "Show", "context": "worktree", "hidden": true,
                      "confirm": true, "timeout_seconds": 9, "arguments": ["b"],
                      "requires": ["git"], "pinned": true}]
    }))
    .unwrap();
    let manifest = serde_json::to_value(manifest).unwrap();
    let schema_manifest = schema("plugin-manifest.schema.json");
    assert_eq!(keys(&manifest), properties(&schema_manifest, ""));
    assert_eq!(
        keys(&manifest["commands"][0]),
        properties(&schema_manifest, "/$defs/command")
    );
    let request = serde_json::to_value(Invocation {
        version: 1,
        command: "show".into(),
        worktree: Some("/checkout".into()),
        input: json!(null),
        tools: [("git".to_string(), "/usr/bin/git".to_string())].into(),
    })
    .unwrap();
    assert_eq!(
        keys(&request),
        properties(&schema("plugin-request.schema.json"), "")
    );
    let reply: Reply = serde_json::from_value(json!({"version": 1, "view": {
        "title": "Fields", "text": "t", "partial": "p", "compact": true, "focus": 1,
        "rows": [{"group": "g", "label": "l", "detail": "d", "lanes": ["*"],
                  "actions": [{"command": "show", "label": "Go", "input": 1}]},
                 {"label": "graph", "marks": [{"text": "main", "tone": "accent"}],
                  "graph": {"node": {"col": 0, "tone": 0}, "up": [{"col": 0, "tone": 0}],
                            "down": [{"col": 1, "tone": 1}], "pass": [{"col": 2, "tone": 2}], "more": 1}}]}}))
    .unwrap();
    let reply = serde_json::to_value(reply).unwrap();
    let schema_reply = schema("plugin-reply.schema.json");
    let mut reply_keys = keys(&reply);
    reply_keys.push("error".into());
    reply_keys.sort();
    assert_eq!(reply_keys, properties(&schema_reply, ""));
    assert_eq!(
        keys(&reply["view"]),
        properties(&schema_reply, "/$defs/view")
    );
    // The first row has lanes, the second a graph and marks.
    let mut row_keys = keys(&reply["view"]["rows"][0]);
    row_keys.extend(keys(&reply["view"]["rows"][1]));
    row_keys.sort();
    row_keys.dedup();
    assert_eq!(row_keys, properties(&schema_reply, "/$defs/row"));
    let graph = &reply["view"]["rows"][1]["graph"];
    assert_eq!(keys(graph), properties(&schema_reply, "/$defs/graph"));
    assert_eq!(
        keys(&graph["node"]),
        properties(&schema_reply, "/$defs/lane")
    );
    assert_eq!(
        keys(&reply["view"]["rows"][1]["marks"][0]),
        properties(&schema_reply, "/$defs/mark")
    );
    assert_eq!(
        keys(&reply["view"]["rows"][0]["actions"][0]),
        properties(&schema_reply, "/$defs/action")
    );
}

/// One version, from Cargo.toml: the command line says it, and the macOS
/// app's Info.plist gives the same.
#[test]
fn the_app_and_the_command_line_give_the_same_version() {
    let version = env!("CARGO_PKG_VERSION");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_kajo"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("kajo {version}\n")
    );
    let cwd = std::env::current_dir().unwrap();
    let plist = cwd
        .ancestors()
        .map(|folder| folder.join("Info.plist"))
        .find(|file| file.is_file())
        .expect("Info.plist above the current folder");
    let root = plist.parent().unwrap().to_path_buf();
    let plist = fs::read_to_string(plist).unwrap();
    assert!(
        plist.contains(&format!(
            "<key>CFBundleShortVersionString</key><string>{version}</string>"
        )),
        "Info.plist does not give version {version}"
    );
    // The packages name the same version.
    for (file, line) in [
        (
            "packaging/rpm/kajo.spec",
            format!("Version:        {version}\n"),
        ),
        (
            "packaging/homebrew/kajo.rb",
            format!("  version \"{version}\"\n"),
        ),
    ] {
        let text = fs::read_to_string(root.join(file)).unwrap();
        assert!(
            text.contains(&line),
            "{file} does not give version {version}"
        );
    }
    // The newest Debian changelog entry, the first line, is the package's.
    let changelog = fs::read_to_string(root.join("packaging/debian/changelog")).unwrap();
    assert!(
        changelog
            .lines()
            .next()
            .unwrap()
            .starts_with(&format!("kajo ({version}-")),
        "packaging/debian/changelog's newest entry is not version {version}"
    );
}
