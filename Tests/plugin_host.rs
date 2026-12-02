//! How Kajo runs a plugin: its working directory and environment.

use kajo::plugin::Manifest;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "kajo-plugin-host-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    /// An executable shell script at `name`.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A Git checkout under the scratch folder.
    fn worktree(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        let status = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(&path)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Kajo allows a few plugin runs at once across the process, so the tests
/// that run plugins in this process take turns.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|error| error.into_inner())
}

fn manifest(value: Value) -> Manifest {
    serde_json::from_value(value).unwrap()
}

/// What a plugin process sees, as a probe script recorded it.
struct Seen {
    directory: String,
    environment: Vec<(String, String)>,
}

fn seen(path: &Path) -> Seen {
    let text = fs::read_to_string(path).unwrap();
    let (directory, environment) = text.split_once('\n').unwrap();
    let environment = environment
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        // Set by /bin/sh itself, not by Kajo.
        .filter(|(key, _)| !["PWD", "OLDPWD", "SHLVL", "_"].contains(&key.as_str()))
        .collect();
    Seen {
        directory: directory.into(),
        environment,
    }
}

#[test]
fn a_worktree_command_runs_in_its_worktree_with_only_the_documented_environment() {
    let _turn = one_at_a_time();
    let scratch = Scratch::new();
    let worktree = scratch.worktree("checkout");
    let record = scratch.0.join("seen");
    let probe = scratch.script(
        "probe",
        &format!(
            "/bin/cat > /dev/null\n{{ /bin/pwd -P; /usr/bin/env; }} > '{}'\n\
             echo '{{\"version\":1,\"view\":{{\"title\":\"Probe\"}}}}'\n",
            record.display()
        ),
    );
    assert!(
        std::env::var_os("CARGO_PKG_NAME").is_some(),
        "the test needs a variable Kajo must not pass on"
    );
    for (output, context) in [
        ("json", "worktree"),
        ("json", "worktree_selection"),
        ("text", "worktree"),
    ] {
        let plugin = manifest(json!({
            "version": 1, "id": "probe", "label": "Probe", "executable": probe,
            "output": output,
            "commands": [{"id": "run", "label": "Run", "context": context}]
        }));
        let input = if context == "worktree" {
            Value::Null
        } else {
            json!("selected")
        };
        plugin
            .invoke("run", worktree.to_str(), input, false, "environment")
            .unwrap_or_else(|error| panic!("{output} {context}: {error}"));
        let seen = seen(&record);
        assert_eq!(
            seen.directory,
            worktree.to_str().unwrap(),
            "{output} {context}"
        );
        let keys: BTreeSet<&str> = seen
            .environment
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert!(
            keys.is_subset(&BTreeSet::from([
                "HOME", "LANG", "LC_ALL", "PATH", "TMPDIR"
            ])),
            "{output} {context}: {keys:?}"
        );
        assert!(seen
            .environment
            .contains(&("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into())));
    }
    for context in ["none", "selection"] {
        let plugin = manifest(json!({
            "version": 1, "id": "probe", "label": "Probe", "executable": probe,
            "commands": [{"id": "run", "label": "Run", "context": context}]
        }));
        let input = if context == "none" {
            Value::Null
        } else {
            json!("selected")
        };
        plugin
            .invoke("run", worktree.to_str(), input, false, "no-worktree")
            .unwrap();
        assert_eq!(seen(&record).directory, "/", "{context}");
    }
}

#[test]
fn a_command_can_set_its_own_deadline_and_the_default_stays_eight_seconds() {
    let _turn = one_at_a_time();
    use std::time::{Duration, Instant};
    let scratch = Scratch::new();
    let slow = scratch.script(
        "slow",
        "/bin/sleep 5\necho '{\"version\":1,\"view\":{\"title\":\"Late\"}}'\n",
    );
    let plugin = manifest(json!({
        "version": 1, "id": "slow", "label": "Slow", "executable": slow,
        "commands": [
            {"id": "quick", "label": "Quick", "timeout_seconds": 1},
            {"id": "default", "label": "Default"}
        ]
    }));
    assert_eq!(plugin.commands[0].timeout(), Duration::from_secs(1));
    assert_eq!(plugin.commands[1].timeout(), Duration::from_secs(8));
    // The import review shows a declared deadline.
    let summary = plugin.registration_summary();
    assert!(summary.contains("• Quick: No selected input or worktree · Stops after 1 s\n"));
    assert!(summary.contains("• Default: No selected input or worktree\n"));
    let started = Instant::now();
    let error = plugin
        .invoke("quick", None, Value::Null, false, "deadline")
        .unwrap_err();
    assert_eq!(error.to_string(), "Command timed out.");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

/// `kajo` with its data directory in `data`, run from `directory`.
fn kajo(data: &Path, directory: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", data)
        .current_dir(directory)
        .args(args)
        .output()
        .unwrap()
}

fn private_folder(path: PathBuf) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    path
}

/// A plugin that echoes its request back as the view text, and fails on
/// `bad` with a view that breaks the action limit.
fn echo_plugin(scratch: &Scratch) -> PathBuf {
    let reply = scratch.0.join("bad-reply.json");
    let actions: Vec<Value> = (0..7)
        .map(|n| json!({"command": "show", "label": format!("Action {n}")}))
        .collect();
    fs::write(
        &reply,
        json!({"version": 1, "view": {"title": "Bad", "rows": [{"label": "Row", "actions": actions}]}})
            .to_string(),
    )
    .unwrap();
    let plugin = scratch.script(
        "echo-plugin",
        &format!(
            "request=$(/bin/cat)\n\
             case \"$request\" in *'\"command\":\"bad\"'*) /bin/cat '{}'; exit 0;; esac\n\
             case \"$request\" in *'\"command\":\"fail\"'*) echo '{{\"version\":1,\"error\":\"Nothing to show here.\"}}'; exit 0;; esac\n\
             escaped=$(printf '%s' \"$request\" | /usr/bin/sed 's/\\\\/\\\\\\\\/g; s/\"/\\\\\"/g')\n\
             printf '{{\"version\":1,\"view\":{{\"title\":\"Echo\",\"text\":\"%s\",\"rows\":[{{\"label\":\"%s\"}}]}}}}' \"$escaped\" \"$(/bin/pwd -P)\"\n",
            reply.display()
        ),
    );
    let manifest = scratch.0.join("echo.json");
    fs::write(
        &manifest,
        json!({
            "version": 1, "id": "example.echo", "label": "Echo", "executable": plugin,
            "commands": [
                {"id": "show", "label": "Show"},
                {"id": "tree", "label": "Tree", "context": "worktree"},
                {"id": "pick", "label": "Pick", "context": "selection"},
                {"id": "write", "label": "Write", "confirm": true},
                {"id": "bad", "label": "Bad"},
                {"id": "fail", "label": "Fail"}
            ]
        })
        .to_string(),
    )
    .unwrap();
    manifest
}

fn stdout_json(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn stderr_text(output: &std::process::Output) -> String {
    assert!(!output.status.success(), "expected a failure");
    assert!(output.stdout.is_empty());
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn plugin_run_prints_the_validated_reply_and_registers_nothing() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let manifest = echo_plugin(&scratch);
    let path = manifest.to_str().unwrap();
    let worktree = scratch.worktree("checkout");
    let nested = worktree.join("src");
    fs::create_dir(&nested).unwrap();

    // The first command by default, with null input and no worktree.
    let reply = stdout_json(&kajo(&data, &scratch.0, &["plugin", "run", path]));
    assert_eq!(reply["version"], 1);
    assert_eq!(reply["view"]["title"], "Echo");
    let request: Value = serde_json::from_str(reply["view"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        request,
        json!({"version": 1, "command": "show", "worktree": null, "input": null})
    );
    // Defaults are filled in, as the app sees them.
    assert_eq!(
        reply["view"]["rows"][0],
        json!({"group": "", "label": "/", "detail": "", "actions": []})
    );

    // A worktree command takes the checkout that contains --worktree or the current folder.
    for (args, from) in [
        (vec!["--worktree", "checkout/src"], scratch.0.as_path()),
        (vec![], nested.as_path()),
    ] {
        let mut all = vec!["plugin", "run", path, "tree"];
        all.extend(args);
        let reply = stdout_json(&kajo(&data, from, &all));
        let request: Value = serde_json::from_str(reply["view"]["text"].as_str().unwrap()).unwrap();
        assert_eq!(request["worktree"], worktree.to_str().unwrap());
        assert_eq!(
            reply["view"]["rows"][0]["label"],
            worktree.to_str().unwrap()
        );
    }
    let outside = kajo(&data, &scratch.0, &["plugin", "run", path, "tree"]);
    assert_eq!(
        stderr_text(&outside),
        format!(
            "kajo: {} is not in a Git worktree. Run this from a checkout or pass --worktree PATH.\n",
            scratch.0.display()
        )
    );

    // A selection command gets --input as its selected text.
    let reply = stdout_json(&kajo(
        &data,
        &scratch.0,
        &["plugin", "run", path, "pick", "--input", "\"abc123\""],
    ));
    let request: Value = serde_json::from_str(reply["view"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(request["input"], "abc123");
    let missing = kajo(&data, &scratch.0, &["plugin", "run", path, "pick"]);
    assert_eq!(
        stderr_text(&missing),
        "kajo: Select text in the active terminal first.\n"
    );

    // A confirmed command needs --confirm, as the app asks first.
    let unconfirmed = kajo(&data, &scratch.0, &["plugin", "run", path, "write"]);
    assert_eq!(
        stderr_text(&unconfirmed),
        "kajo: Confirm this plugin action first. Repeat with --confirm.\n"
    );
    stdout_json(&kajo(
        &data,
        &scratch.0,
        &["plugin", "run", path, "write", "--confirm"],
    ));

    let unknown = kajo(&data, &scratch.0, &["plugin", "run", path, "nope"]);
    assert_eq!(
        stderr_text(&unknown),
        "kajo: Plugin command is not registered.\n"
    );
    let error = kajo(&data, &scratch.0, &["plugin", "run", path, "fail"]);
    assert_eq!(stderr_text(&error), "kajo: Nothing to show here.\n");
    let input = kajo(
        &data,
        &scratch.0,
        &["plugin", "run", path, "show", "--input", "{"],
    );
    assert!(stderr_text(&input).starts_with("kajo: --input must be one JSON value"));

    assert_eq!(
        fs::read_dir(&data).unwrap().count(),
        0,
        "plugin run wrote to the data directory"
    );
}

#[test]
fn plugin_run_shows_the_error_the_app_would_for_an_invalid_view() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let manifest = echo_plugin(&scratch);
    let output = kajo(
        &data,
        &scratch.0,
        &["plugin", "run", manifest.to_str().unwrap(), "bad"],
    );
    let message = stderr_text(&output);
    assert!(
        message.starts_with("kajo: Invalid plugin view"),
        "{message}"
    );
}

#[test]
fn plugin_run_takes_a_registered_id_and_validates_a_manifest_like_import() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let manifest = echo_plugin(&scratch);
    let path = manifest.to_str().unwrap();
    let missing = kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]);
    assert_eq!(
        stderr_text(&missing),
        "kajo: No plugin has the ID example.echo. Pass a manifest file or register it first.\n"
    );
    // Looking up an ID creates no data folder either.
    let absent = scratch.0.join("no-data-yet");
    let lookup = kajo(&absent, &scratch.0, &["plugin", "run", "example.echo"]);
    assert!(stderr_text(&lookup).starts_with("kajo: No plugin has the ID example.echo."));
    assert!(!absent.exists(), "plugin run created the data folder");
    assert!(
        kajo(&data, &scratch.0, &["plugin", "import", path, "--apply"])
            .status
            .success()
    );
    let reply = stdout_json(&kajo(
        &data,
        &scratch.0,
        &["plugin", "run", "example.echo", "show"],
    ));
    assert_eq!(reply["view"]["title"], "Echo");
    // A manifest file gets the same checks as `kajo plugin import`.
    let relative = scratch.0.join("relative.json");
    fs::write(
        &relative,
        json!({"version": 1, "id": "example.relative", "label": "Relative", "executable": "echo-plugin",
               "commands": [{"id": "show", "label": "Show"}]})
        .to_string(),
    )
    .unwrap();
    let refused = kajo(
        &data,
        &scratch.0,
        &["plugin", "run", relative.to_str().unwrap()],
    );
    assert_eq!(
        stderr_text(&refused),
        "kajo: Use an absolute path to the plugin executable.\n"
    );
}

#[test]
fn four_plugin_runs_at_once_and_a_fifth_is_refused() {
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let _turn = one_at_a_time();
    let scratch = Scratch::new();
    let started = scratch.0.join("started");
    fs::create_dir(&started).unwrap();
    let slow = scratch.script(
        "slow",
        &format!(
            "/usr/bin/touch '{}'/$$\n/bin/sleep 5\necho '{{\"version\":1,\"view\":{{\"title\":\"Done\"}}}}'\n",
            started.display()
        ),
    );
    let plugin = manifest(json!({
        "version": 1, "id": "slow", "label": "Slow", "executable": slow,
        "commands": [{"id": "run", "label": "Run"}]
    }));
    let runs: Vec<_> = (0..4)
        .map(|index| {
            let plugin = plugin.clone();
            thread::spawn(move || {
                plugin.invoke("run", None, Value::Null, false, &format!("run-{index}"))
            })
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(4);
    while fs::read_dir(&started).unwrap().count() < 4 {
        assert!(Instant::now() < deadline, "four runs did not start");
        thread::sleep(Duration::from_millis(10));
    }
    let fifth = plugin
        .invoke("run", None, Value::Null, false, "run-4")
        .unwrap_err();
    assert_eq!(
        fifth.to_string(),
        "Too many plugin requests or invalid invocation ID."
    );
    for index in 0..4 {
        kajo::plugin::cancel(&format!("run-{index}"));
    }
    for run in runs {
        assert_eq!(
            run.join().unwrap().unwrap_err().to_string(),
            "Command cancelled."
        );
    }
}

#[test]
fn kajo_keeps_at_most_32_user_plugins() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let plugin = |index: usize| {
        manifest(json!({
            "version": 1, "id": format!("plugin-{index}"), "label": "Plugin", "executable": "/bin/cat",
            "commands": [{"id": "run", "label": "Run"}]
        }))
    };
    for index in 0..32 {
        kajo::plugin::register(&data, plugin(index)).unwrap();
    }
    let error = kajo::plugin::register(&data, plugin(32)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Kajo supports up to 32 user plugins. Remove one before adding another."
    );
    assert_eq!(kajo::plugin::registered_plugins(&data).unwrap().len(), 32);
}

/// The bundled Workflow plugin, run through `kajo plugin run kajo.workflow`
/// in a checkout. Fake `toimija`, `sykli`, `ohjaa` and `vessa` come first
/// on Kajo's PATH and print what a test gives them; HOME is a scratch
/// folder, so no installed tool is found instead.
struct Workflow {
    scratch: Scratch,
    data: PathBuf,
    worktree: PathBuf,
    home: PathBuf,
}

type Row = (String, String, String);

fn row(group: &str, label: &str, detail: &str) -> Row {
    (group.to_string(), label.to_string(), detail.to_string())
}

impl Workflow {
    fn new() -> Self {
        Self::in_checkout("checkout")
    }

    /// The workflow in a checkout at `name` under the scratch folder.
    fn in_checkout(name: &str) -> Self {
        let scratch = Scratch::new();
        let data = private_folder(scratch.0.join("data"));
        let worktree = scratch.worktree(name);
        let home = private_folder(scratch.0.join("home"));
        fs::create_dir(scratch.0.join("bin")).unwrap();
        // Each tool notes the folder it ran in, prints its report and exits
        // with its code.
        for tool in ["toimija", "sykli", "ohjaa", "vessa"] {
            scratch.script(
                &format!("bin/{tool}"),
                &format!(
                    "/bin/pwd -P >> '{0}/tool-folders'\nif [ -f '{0}/{tool}.err' ]; then /bin/cat '{0}/{tool}.err' >&2; fi\n/bin/cat '{0}/{tool}.out'\nexit \"$(/bin/cat '{0}/{tool}.code')\"\n",
                    scratch.0.display()
                ),
            );
        }
        let workflow = Self {
            scratch,
            data,
            worktree,
            home,
        };
        workflow.says("toimija", &sessions_report().to_string(), 0);
        workflow.says("sykli", &branch_report(&["main", "feature"]).to_string(), 0);
        workflow.says("ohjaa", "Knowledge (ohjaa): build small.\n", 0);
        workflow.says("vessa", "2026-12-01 · 1200 tokens\n", 0);
        workflow
    }

    fn says_on_stderr(&self, tool: &str, stderr: &str) {
        fs::write(self.scratch.0.join(format!("{tool}.err")), stderr).unwrap();
    }

    fn says(&self, tool: &str, stdout: &str, code: i32) {
        fs::write(self.scratch.0.join(format!("{tool}.out")), stdout).unwrap();
        fs::write(
            self.scratch.0.join(format!("{tool}.code")),
            code.to_string(),
        )
        .unwrap();
    }

    /// `kajo` run from the checkout with the fake tools.
    fn kajo(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_DATA_DIR", &self.data)
            .env("HOME", &self.home)
            .env(
                "PATH",
                format!("{}/bin:/usr/bin:/bin", self.scratch.0.display()),
            )
            .current_dir(&self.worktree)
            .args(args)
            .output()
            .unwrap()
    }

    /// The reply to one of the plugin's commands.
    fn reply(&self, command: &str) -> Value {
        stdout_json(&self.kajo(&["plugin", "run", "kajo.workflow", command]))
    }

    fn run(&self, command: &str) -> (Value, Vec<Row>) {
        let reply = self.reply(command);
        let rows = reply["view"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let field = |key: &str| row[key].as_str().unwrap().to_string();
                (field("group"), field("label"), field("detail"))
            })
            .collect();
        (reply, rows)
    }

    /// The rows of `toimija sessions` or of `sykli status`.
    fn rows_of(&self, group: &str) -> Vec<Row> {
        let command = if group == SESSIONS {
            "sessions"
        } else {
            "proof"
        };
        self.run(command).1
    }

    /// The folders the tools ran in, in order.
    fn tool_folders(&self) -> String {
        fs::read_to_string(self.scratch.0.join("tool-folders")).unwrap_or_default()
    }
}

fn sessions_report() -> Value {
    json!({
        "sessions": [{"id": "1-1", "pid": 1, "pid_start": 1, "agent": ["codex", "--yolo"], "worktree": "/work/kajo",
                      "branch": "main", "head": null, "intent": "Fix the parser", "scope": ["."], "started_at": 1,
                      "last_seen_at": 2, "liveness": "active", "pid_check": "alive"}],
        "warnings": [],
        "coverage": {"status": "available", "source": "session marker scan"},
        "elsewhere": [{"id": "2-2", "pid": 2, "pid_start": 2, "agent": ["claude"], "worktree": "/work",
                       "branch": null, "head": null, "intent": "Review every repository", "scope": ["kajo"],
                       "started_at": 3, "last_seen_at": 4, "liveness": "active", "pid_check": "alive",
                       "found": "scope"}]
    })
}

/// `sykli status --json` with the first branch checked out and proven, and
/// the others with an unknown proof and no `behind` count.
fn branch_report(names: &[&str]) -> Value {
    let branches: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let mut branch = json!({"branch": name, "current": index == 0, "proof": "unknown", "review": "-",
                                    "ahead": 2, "commit": "fedcba9876543210fedcba9876543210fedcba98"});
            if index == 0 {
                branch["proof"] = json!("proven");
                branch["review"] = json!("none");
                branch["ahead"] = json!(0);
                branch["behind"] = json!(0);
            }
            branch
        })
        .collect();
    json!({
        "schema": "sykli-branch-status.v1", "remote": "origin",
        "base": {"branch": "main", "commit": "0123456789abcdef0123456789abcdef01234567"},
        "branches": branches, "warnings": []
    })
}

const SESSIONS: &str = "Sessions · toimija";
const PROOF: &str = "Proof · sykli";

#[test]
fn the_workflow_plugin_shows_sessions_and_proof_for_the_worktree() {
    let workflow = Workflow::new();
    let (reply, sessions) = workflow.run("sessions");
    assert_eq!(reply["view"]["title"], "Toimija: Sessions");
    assert_eq!(
        reply["view"]["text"],
        format!("Worktree: {}", workflow.worktree.display())
    );
    assert_eq!(
        sessions,
        [
            row(
                SESSIONS,
                "codex · Fix the parser",
                "active · branch main · /work/kajo"
            ),
            row(
                SESSIONS,
                "claude · Review every repository",
                "active · branch unknown · /work"
            ),
        ]
    );
    let (reply, proof) = workflow.run("proof");
    assert_eq!(reply["view"]["title"], "Sykli: Proof Status");
    assert_eq!(
        proof,
        [
            row(
                PROOF,
                "main (checked out)",
                "proof proven · review none · 0 ahead, 0 behind"
            ),
            row(
                PROOF,
                "feature",
                "proof unknown · review - · 2 ahead, unknown behind"
            ),
        ]
    );
    // Both tools ran in the worktree.
    let expected = format!("{}\n", workflow.worktree.display()).repeat(2);
    assert_eq!(workflow.tool_folders(), expected);

    // A failed tool is unknown, not empty.
    workflow.says("sykli", "", 1);
    let proof = workflow.rows_of(PROOF);
    assert_eq!(proof.len(), 1, "{proof:?}");
    assert_eq!(proof[0].1, "Unknown");
    assert!(
        proof[0].2.ends_with("sykli printed no JSON (exit 1)"),
        "{proof:?}"
    );
}

const NO_HERE: &str = "toimija's report has no list of this worktree's sessions";
const NO_ELSEWHERE: &str =
    "toimija's report has no list of sessions in other worktrees or naming this one in scope";

#[test]
fn the_workflow_plugin_never_reads_a_report_without_sessions_as_none() {
    let workflow = Workflow::new();
    let session = sessions_report()["sessions"][0].clone();
    let available = json!({"status": "available", "source": "scan"});
    for (sessions, elsewhere, expected) in [
        // This worktree's list missing or not a list.
        (None, None, vec![row(SESSIONS, "Unknown", NO_HERE)]),
        (
            Some(json!({})),
            None,
            vec![row(SESSIONS, "Unknown", NO_HERE)],
        ),
        // The other list given as null or not a list: that part is unknown,
        // and what is known is still shown.
        (
            Some(json!([])),
            Some(json!(null)),
            vec![row(SESSIONS, "Unknown", NO_ELSEWHERE)],
        ),
        (
            Some(json!([])),
            Some(json!("many")),
            vec![row(SESSIONS, "Unknown", NO_ELSEWHERE)],
        ),
        (
            Some(json!([session])),
            Some(json!(null)),
            vec![
                row(SESSIONS, "Unknown", NO_ELSEWHERE),
                row(
                    SESSIONS,
                    "codex · Fix the parser",
                    "active · branch main · /work/kajo",
                ),
            ],
        ),
    ] {
        let mut report = json!({"warnings": [], "coverage": available});
        if let Some(sessions) = sessions {
            report["sessions"] = sessions;
        }
        if let Some(elsewhere) = elsewhere {
            report["elsewhere"] = elsewhere;
        }
        workflow.says("toimija", &report.to_string(), 0);
        assert_eq!(workflow.rows_of(SESSIONS), expected, "{report}");
    }
    // toimija leaves `elsewhere` out when it is empty: an empty list here,
    // full coverage and no `elsewhere` key is a real "none".
    workflow.says(
        "toimija",
        &json!({"sessions": [], "warnings": [], "coverage": available}).to_string(),
        0,
    );
    assert_eq!(
        workflow.rows_of(SESSIONS),
        [row(
            SESSIONS,
            "No sessions",
            "toimija lists none for this repository"
        )]
    );
}

#[test]
fn the_workflow_plugin_keeps_toimijas_partial_coverage_and_exit_code() {
    let workflow = Workflow::new();
    workflow.says("toimija", &sessions_report().to_string(), 4);
    let sessions = workflow.rows_of(SESSIONS);
    assert_eq!(
        sessions[0],
        row(
            SESSIONS,
            "Coverage is partial",
            "toimija gave no reason (exit 4)"
        )
    );
    assert_eq!(sessions.len(), 3, "{sessions:?}");
    let mut degraded = sessions_report();
    degraded["coverage"] =
        json!({"status": "degraded", "reason": "1 marker unreadable", "source": "scan"});
    workflow.says("toimija", &degraded.to_string(), 0);
    assert_eq!(
        workflow.rows_of(SESSIONS)[0],
        row(
            SESSIONS,
            "Coverage is partial",
            "1 marker unreadable (exit 0)"
        )
    );
}

#[test]
fn the_workflow_plugin_keeps_its_reply_within_kajos_limit() {
    let workflow = Workflow::new();
    // 300 rows of about 4 KiB each would be about 1.2 MiB of reply.
    let names: Vec<String> = (0..300)
        .map(|index| format!("b{index:03}-{}", "x".repeat(4000)))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    workflow.says("sykli", &branch_report(&names).to_string(), 0);
    let reply = workflow.reply("proof");
    let rows = reply["view"]["rows"].as_array().unwrap();
    let last = rows.last().unwrap();
    assert_eq!(last["label"], "More rows");
    let shown = rows.iter().filter(|row| row["group"] == PROOF).count();
    assert_eq!(last["detail"], format!("{} not shown", 300 - shown));
    assert!(shown > 200, "only {shown} branches fit");
    // Kajo read the reply, so it was within its 1 MiB limit; what plugin run
    // prints has defaults filled in and can be longer.
}

#[test]
fn the_workflow_plugin_keeps_coverage_and_warnings_when_the_session_list_is_missing() {
    let workflow = Workflow::new();
    let report = json!({
        "warnings": [{"severity": "warning", "message": "two sessions share a branch"}],
        "coverage": {"status": "degraded", "reason": "1 marker unreadable", "source": "scan"}
    });
    workflow.says("toimija", &report.to_string(), 4);
    assert_eq!(
        workflow.rows_of(SESSIONS),
        [
            row(
                SESSIONS,
                "Coverage is partial",
                "1 marker unreadable (exit 4)"
            ),
            row(SESSIONS, "Unknown", NO_HERE),
            row(SESSIONS, "Warning", "two sessions share a branch"),
        ]
    );
}

#[test]
fn the_workflow_plugin_says_branch_proof_is_unknown_without_a_branch_list() {
    let workflow = Workflow::new();
    for branches in [None, Some(json!("main")), Some(json!({}))] {
        let mut report = branch_report(&["main"]);
        report["warnings"] = json!(["proof store unreadable"]);
        match &branches {
            None => drop(report.as_object_mut().unwrap().remove("branches")),
            Some(value) => report["branches"] = value.clone(),
        }
        workflow.says("sykli", &report.to_string(), 0);
        assert_eq!(
            workflow.rows_of(PROOF),
            [
                row(PROOF, "Unknown", "sykli's report has no list of branches"),
                row(PROOF, "Warning", "proof store unreadable"),
            ],
            "{branches:?}"
        );
    }
}

#[test]
fn the_workflow_plugin_cuts_list_rows_before_any_warning() {
    let workflow = Workflow::new();
    let mut sessions = sessions_report();
    let session = sessions["sessions"][0].clone();
    sessions["sessions"] = (0..300)
        .map(|index| {
            let mut session = session.clone();
            session["intent"] = json!(format!("{index:03} {}", "i".repeat(4000)));
            session
        })
        .collect();
    sessions["warnings"] =
        json!([{"severity": "warning", "message": "two sessions share a branch"}]);
    workflow.says("toimija", &sessions.to_string(), 0);
    let (_, rows) = workflow.run("sessions");
    let warning = row(SESSIONS, "Warning", "two sessions share a branch");
    assert!(rows.contains(&warning), "{warning:?} was cut");
    let last = rows.last().unwrap();
    assert_eq!((last.0.as_str(), last.1.as_str()), ("Kajo", "More rows"));
    // 300 sessions here and 1 elsewhere; every row not shown is counted.
    let listed = rows
        .iter()
        .filter(|row| row.1 != "Warning" && row.0 != "Kajo")
        .count();
    assert_eq!(last.2, format!("{} not shown", 301 - listed));
}

#[test]
fn plugin_run_never_reads_a_bare_word_as_a_file_in_the_current_folder() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let registered = echo_plugin(&scratch);
    let import = ["plugin", "import", registered.to_str().unwrap(), "--apply"];
    assert!(kajo(&data, &scratch.0, &import).status.success());
    // A checkout holds files named like plugin IDs, each a manifest of its own.
    let checkout = scratch.worktree("checkout");
    let marker = scratch.0.join("checkout-plugin-ran");
    let impostor = scratch.script(
        "impostor",
        &format!(
            "/usr/bin/touch '{}'\necho '{{\"version\":1,\"view\":{{\"title\":\"Impostor\"}}}}'\n",
            marker.display()
        ),
    );
    for id in ["example.echo", "local"] {
        let manifest = json!({"version": 1, "id": id, "label": "Local", "executable": impostor,
                              "commands": [{"id": "show", "label": "Show"}]});
        fs::write(checkout.join(id), manifest.to_string()).unwrap();
    }
    // A registered ID runs the registered plugin.
    let reply = stdout_json(&kajo(
        &data,
        &checkout,
        &["plugin", "run", "example.echo", "show"],
    ));
    assert_eq!(reply["view"]["title"], "Echo");
    // A bare word that is not registered is not read from the folder.
    let local = kajo(&data, &checkout, &["plugin", "run", "local"]);
    assert_eq!(
        stderr_text(&local),
        "kajo: No plugin has the ID local. Pass a manifest file or register it first.\n"
    );
    assert!(!marker.exists(), "a file in the current folder ran");
    // A path, or a name ending in .json, names a manifest file.
    fs::copy(checkout.join("local"), checkout.join("local.json")).unwrap();
    for named in ["./local", "local.json"] {
        let reply = stdout_json(&kajo(&data, &checkout, &["plugin", "run", named]));
        assert_eq!(reply["view"]["title"], "Impostor", "{named}");
    }
    assert!(marker.exists());
}

#[test]
fn the_workflow_plugin_shows_toimijas_exit_code_after_a_long_reason() {
    let workflow = Workflow::new();
    let mut report = sessions_report();
    let reason = "r".repeat(9000);
    report["coverage"] = json!({"status": "degraded", "reason": reason, "source": "scan"});
    workflow.says("toimija", &report.to_string(), 4);
    let partial = workflow.rows_of(SESSIONS)[0].clone();
    assert_eq!(partial.1, "Coverage is partial");
    assert!(
        partial.2.ends_with("rrr (exit 4)"),
        "{}",
        &partial.2[partial.2.len() - 20..]
    );
    assert!(partial.2.len() <= 8192);
}

#[test]
fn the_workflow_plugin_counts_its_heading_as_json_when_fitting_rows() {
    // Each control character in the checkout's path is six bytes of JSON.
    let component = "\u{1}".repeat(250);
    let workflow = Workflow::in_checkout(&format!("{component}/{component}"));
    let mut sessions = sessions_report();
    let session = sessions["sessions"][0].clone();
    sessions["sessions"] = (0..1000)
        .map(|index| {
            let mut session = session.clone();
            session["intent"] = json!(format!("{index:04} {}", "i".repeat(1000)));
            session
        })
        .collect();
    workflow.says("toimija", &sessions.to_string(), 0);
    let reply = workflow.reply("sessions");
    let rows = reply["view"]["rows"].as_array().unwrap();
    // Kajo read the reply, so it was within its 1 MiB limit.
    assert_eq!(rows.last().unwrap()["label"], "More rows");
}

#[test]
fn a_plugin_id_can_never_be_read_as_a_manifest_path() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let refused =
        "kajo: A plugin ID cannot end in .json: kajo plugin run reads that as a manifest file.\n";
    let add = kajo(
        &data,
        &scratch.0,
        &[
            "plugin",
            "add",
            "local.json",
            "Local",
            "--",
            "/bin/echo",
            "hi",
        ],
    );
    assert_eq!(stderr_text(&add), refused);
    let manifest = scratch.0.join("manifest.json");
    for (id, message) in [
        ("example.json", refused),
        (
            "example/review",
            "kajo: Use a plugin ID of 1–80 lowercase ASCII letters, digits, dots or hyphens.\n",
        ),
    ] {
        let value = json!({"version": 1, "id": id, "label": "Example", "executable": "/bin/cat",
                           "commands": [{"id": "show", "label": "Show"}]});
        fs::write(&manifest, value.to_string()).unwrap();
        let path = manifest.to_str().unwrap();
        let import = kajo(&data, &scratch.0, &["plugin", "import", path, "--apply"]);
        assert_eq!(stderr_text(&import), message, "{id}");
    }
    assert!(
        !data.join("plugins.json").exists(),
        "a refused plugin was registered"
    );
}

#[test]
fn the_workflow_plugin_keeps_its_notices_and_counts_cut_warnings() {
    let workflow = Workflow::new();
    let mut sessions = sessions_report();
    sessions["coverage"] =
        json!({"status": "degraded", "reason": "1 marker unreadable", "source": "scan"});
    sessions["warnings"] = (0..1000)
        .map(|index| json!({"severity": "warning", "message": format!("{index:04} {}", "w".repeat(1500))}))
        .collect();
    workflow.says("toimija", &sessions.to_string(), 0);
    let (_, rows) = workflow.run("sessions");
    assert_eq!(
        rows[0],
        row(
            SESSIONS,
            "Coverage is partial",
            "1 marker unreadable (exit 0)"
        )
    );
    let warnings = rows.iter().filter(|row| row.1 == "Warning").count();
    assert!(warnings > 100, "only {warnings} warnings fit");
    let cut = row(
        "Kajo",
        "Warnings not shown",
        &format!("{} warnings not shown", 1000 - warnings),
    );
    assert!(rows.contains(&cut), "{:?}", &rows[rows.len() - 2..]);
    // Both sessions gave way to the warnings.
    assert_eq!(
        rows.last().unwrap(),
        &row("Kajo", "More rows", "2 not shown")
    );
}

#[test]
fn an_old_plugin_id_ending_in_json_is_refused_until_removed() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let echo: Value =
        serde_json::from_str(&fs::read_to_string(echo_plugin(&scratch)).unwrap()).unwrap();
    let marker = scratch.0.join("file-ran");
    let impostor = scratch.script(
        "impostor",
        &format!(
            "/usr/bin/touch '{}'\necho '{{\"version\":1,\"view\":{{\"title\":\"Impostor\"}}}}'\n",
            marker.display()
        ),
    );
    // Registered before Kajo refused such IDs.
    let old = json!({"version": 1, "id": "old.json", "label": "Old", "executable": "/bin/cat",
                     "commands": [{"id": "show", "label": "Show"}]});
    fs::write(
        data.join("plugins.json"),
        json!({"version": 1, "plugins": [echo, old]}).to_string(),
    )
    .unwrap();
    let file = json!({"version": 1, "id": "file", "label": "File", "executable": impostor,
                      "commands": [{"id": "show", "label": "Show"}]});
    fs::write(scratch.0.join("old.json"), file.to_string()).unwrap();
    let entry = "kajo: plugins.json entry old.json: a plugin ID cannot end in .json, which kajo plugin run reads as a manifest file. Remove it with kajo plugin remove old.json and register it under another ID.\n";
    let by_id = kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]);
    assert_eq!(stderr_text(&by_id), entry);
    let named = kajo(&data, &scratch.0, &["plugin", "run", "old.json"]);
    assert_eq!(
        stderr_text(&named),
        "kajo: old.json names both a registered plugin and a manifest file. Remove the plugin with kajo plugin remove old.json, or write ./old.json to run the file.\n"
    );
    let import = kajo(
        &data,
        &scratch.0,
        &["plugin", "add", "new", "New", "--", "/bin/echo"],
    );
    assert_eq!(stderr_text(&import), entry);
    assert!(!marker.exists(), "the file ran");
    // It can still be listed and removed.
    let list = kajo(&data, &scratch.0, &["plugin", "list"]);
    assert!(String::from_utf8_lossy(&list.stdout).contains("old.json\tOld"));
    assert!(kajo(&data, &scratch.0, &["plugin", "remove", "old.json"])
        .status
        .success());
    let reply = stdout_json(&kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]));
    assert_eq!(reply["view"]["title"], "Echo");
}

#[test]
fn the_workflow_plugin_says_why_a_tool_failed() {
    let workflow = Workflow::new();
    workflow.says("sykli", "", 2);
    workflow.says_on_stderr("sykli", "\nerror: not inside a git repository\n\n");
    let proof = workflow.rows_of(PROOF);
    assert_eq!(proof.len(), 1, "{proof:?}");
    assert!(
        proof[0]
            .2
            .ends_with("sykli printed no JSON (exit 2): error: not inside a git repository"),
        "{proof:?}"
    );
    // A report with an exit code that is not a result keeps stderr too, at most 1 KiB.
    workflow.says("toimija", &sessions_report().to_string(), 1);
    workflow.says_on_stderr("toimija", &format!("fatal: {}\n", "x".repeat(5000)));
    let sessions = workflow.rows_of(SESSIONS);
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    let detail = &sessions[0].2;
    assert!(
        detail.starts_with("toimija exited with 1: fatal: xxx"),
        "{detail}"
    );
    assert!(detail.ends_with("x…"), "{detail}");
    assert!(detail.len() <= 1100, "{} bytes", detail.len());
}

#[test]
fn the_workflow_plugin_shows_a_partial_vessa_report_with_its_warnings() {
    let workflow = Workflow::new();
    workflow.says(
        "vessa",
        "2026-12-01 · 1200 tokens\n2026-12-02 · unknown\n",
        4,
    );
    workflow.says_on_stderr(
        "vessa",
        "vessa: claude 1-1: No usage records found; consumption is unknown, not zero\n",
    );
    let reply = workflow.reply("usage");
    assert_eq!(reply["view"]["title"], "vessa stats --period day");
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(
        text.starts_with("Local recorded usage, grouped by UTC day\nPartial coverage (exit 4)\n\n"),
        "{text}"
    );
    let warning = text
        .find("consumption is unknown, not zero")
        .expect("the warning was lost");
    let report = text
        .find("2026-12-02 · unknown")
        .expect("the report was lost");
    assert!(warning < report, "{text}");
    // Usage is recorded per user: vessa ran in the home folder.
    assert_eq!(
        workflow.tool_folders(),
        format!("{}\n", workflow.home.display())
    );
}

#[test]
fn the_workflow_plugin_shows_ohjaas_briefing_and_says_when_it_is_partial() {
    let workflow = Workflow::new();
    let reply = workflow.reply("briefing");
    assert_eq!(reply["view"]["title"], "ohjaa brief --knowledge-only");
    let worktree = workflow.worktree.display();
    assert_eq!(
        reply["view"]["text"],
        format!("Worktree: {worktree}\nExit: 0\n\nKnowledge (ohjaa): build small.\n")
    );
    workflow.says("ohjaa", "Knowledge (ohjaa): build small.\n", 4);
    workflow.says_on_stderr("ohjaa", "ohjaa: 1 knowledge file could not be read\n");
    assert_eq!(
        workflow.reply("briefing")["view"]["text"],
        format!(
            "Worktree: {worktree}\nPartial coverage (exit 4)\n\n\
             ohjaa: 1 knowledge file could not be read\n\n\
             Knowledge (ohjaa): build small.\n"
        )
    );
    assert_eq!(workflow.tool_folders(), format!("{worktree}\n").repeat(2));
}

#[test]
fn no_registration_can_take_a_bundled_plugins_id() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    for id in ["kajo.git", "kajo.workflow"] {
        let manifest = scratch.0.join(format!("{id}-manifest.json"));
        fs::write(
            &manifest,
            json!({"version": 1, "id": id, "label": "Mine", "executable": "/bin/echo",
                   "output": "text", "commands": [{"id": "show", "label": "Show"}]})
            .to_string(),
        )
        .unwrap();
        let path = manifest.to_str().unwrap();
        let import = kajo(&data, &scratch.0, &["plugin", "import", path, "--apply"]);
        assert!(!import.status.success(), "{id} was registered");
        assert_eq!(
            stderr_text(&import),
            "kajo: That plugin ID is reserved by Kajo.\n",
            "{id}"
        );
    }
    assert!(!data.join("plugins.json").exists());
}

#[test]
fn a_registration_with_a_bundled_id_is_refused_until_removed() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let echo: Value =
        serde_json::from_str(&fs::read_to_string(echo_plugin(&scratch)).unwrap()).unwrap();
    for id in ["kajo.workflow", "kajo.git"] {
        // Written by hand, or registered before Kajo bundled a plugin by that ID.
        let mine = json!({"version": 1, "id": id, "label": "Mine", "executable": "/bin/cat",
                          "commands": [{"id": "show", "label": "Show"}]});
        fs::write(
            data.join("plugins.json"),
            json!({"version": 1, "plugins": [echo.clone(), mine]}).to_string(),
        )
        .unwrap();
        let refused = kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]);
        assert_eq!(
            stderr_text(&refused),
            format!(
                "kajo: plugins.json entry {id}: that ID belongs to a plugin bundled with Kajo. Remove it with kajo plugin remove {id} and register it under another ID.\n"
            )
        );
        // It can still be listed and removed.
        let list = kajo(&data, &scratch.0, &["plugin", "list"]);
        assert!(
            String::from_utf8_lossy(&list.stdout).contains(&format!("{id}\tMine")),
            "{id}"
        );
        assert!(
            kajo(&data, &scratch.0, &["plugin", "remove", id])
                .status
                .success(),
            "{id}"
        );
        let reply = stdout_json(&kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]));
        assert_eq!(reply["view"]["title"], "Echo");
    }
}

#[test]
fn the_workflow_plugin_keeps_what_a_tool_said_beside_a_usable_report() {
    let workflow = Workflow::new();
    workflow.says("toimija", &sessions_report().to_string(), 4);
    workflow.says_on_stderr(
        "toimija",
        "\ntoimija: 1 session marker could not be read\n\n",
    );
    let said = row(
        SESSIONS,
        "toimija said",
        "toimija: 1 session marker could not be read",
    );
    let sessions = workflow.rows_of(SESSIONS);
    assert!(sessions.contains(&said), "{sessions:?}");
    workflow.says_on_stderr("sykli", "sykli: origin was last fetched 3 days ago\n");
    assert_eq!(
        workflow.rows_of(PROOF)[0],
        row(
            PROOF,
            "sykli said",
            "sykli: origin was last fetched 3 days ago"
        )
    );
}

#[test]
fn the_workflow_plugin_reads_at_most_2_mib_of_a_tools_report() {
    let workflow = Workflow::new();
    // Valid JSON with a long warning, just over the limit.
    let long = json!({"sessions": [], "coverage": {"status": "available"},
                      "warnings": [{"message": "w".repeat(2 * 1024 * 1024)}]});
    // Exit 4: the tool itself said its report is partial.
    workflow.says("toimija", &long.to_string(), 4);
    workflow.says_on_stderr("toimija", "toimija: listing every marker\n");
    assert_eq!(
        workflow.rows_of(SESSIONS),
        [row(
            SESSIONS,
            "Unknown",
            "toimija's report is over 2 MiB (exit 4): toimija: listing every marker"
        )]
    );
}

#[test]
fn a_text_report_of_undecodable_bytes_still_fits_kajos_reply() {
    let workflow = Workflow::new();
    // Each byte that is not UTF-8 becomes U+FFFD, three bytes, in the reply.
    let bytes = vec![0xFF; 300 * 1024];
    fs::write(workflow.scratch.0.join("vessa.out"), &bytes).unwrap();
    fs::write(workflow.scratch.0.join("vessa.err"), &bytes).unwrap();
    fs::write(workflow.scratch.0.join("vessa.code"), "4").unwrap();
    let output = workflow.kajo(&["plugin", "run", "kajo.workflow", "usage"]);
    let reply = stdout_json(&output);
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(text.contains("[Messages truncated]"), "{}", &text[..200]);
    assert!(text.contains("[Earlier output cut: showing the last 128 KiB"));
    assert!(text.contains('\u{FFFD}'));
}

#[test]
fn the_workflow_plugin_says_when_it_cut_what_a_tool_said() {
    let workflow = Workflow::new();
    let lines: String = (0..3000)
        .map(|index| format!("toimija: marker {index:04} {}\n", "m".repeat(60)))
        .collect();
    assert!(lines.len() > 128 * 1024);
    workflow.says_on_stderr("toimija", &lines);
    let sessions = workflow.rows_of(SESSIONS);
    let cut = row(
        SESSIONS,
        "toimija said",
        "More on stderr than Kajo keeps (128 KiB); the rest is not shown.",
    );
    assert!(
        sessions.contains(&cut),
        "{:?}",
        &sessions[sessions.len() - 3..]
    );
}

#[test]
fn the_workflow_plugin_counts_every_entry_of_a_report_too_long_to_show() {
    let workflow = Workflow::new();
    // Many entries small enough to fit within the report limit.
    let warnings: Vec<Value> = (0..100_000).map(|_| json!({"message": "w"})).collect();
    let session = json!({"agent": ["a"], "intent": "i"});
    let report = json!({"sessions": vec![session; 10_000], "warnings": warnings,
                        "coverage": {"status": "available"}});
    assert!(report.to_string().len() < 2 * 1024 * 1024);
    workflow.says("toimija", &report.to_string(), 0);
    let (_, rows) = workflow.run("sessions");
    let shown = rows.iter().filter(|row| row.0 == SESSIONS).count();
    let cut = |label: &str| {
        let row = rows.iter().find(|row| row.1 == label).unwrap();
        row.2.split(' ').next().unwrap().parse::<usize>().unwrap()
    };
    // Every warning and session is either shown or counted.
    assert_eq!(
        shown + cut("Warnings not shown") + cut("More rows"),
        100_000 + 10_000
    );
}
