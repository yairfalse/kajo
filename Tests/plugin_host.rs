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

/// A reply `kajo plugin run` printed: exit 0, or 4 exactly when the view
/// says it is partial.
fn stdout_json(output: &std::process::Output) -> Value {
    assert!(
        matches!(output.status.code(), Some(0 | 4)),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    let partial = !reply["view"]["partial"].is_null();
    assert_eq!(
        output.status.code(),
        Some(if partial { 4 } else { 0 }),
        "{reply}"
    );
    reply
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
    // A manifest file gets the same checks as `kajo plugin import`: a
    // program named without a path is found where Kajo looks for programs,
    // never in the current folder.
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
        "kajo: Kajo could not find the program echo-plugin. Install it, or name it by its absolute path.\n"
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
                    "/bin/pwd -P >> '{0}/tool-folders'\nprintf '%s\\n' \"{tool} $*\" >> '{0}/tool-args'\nprintf '%s\\n' \"${{GIT_NO_REPLACE_OBJECTS:-unset}}\" >> '{0}/tool-git'\nprintf '%s|%s|%s\\n' \"${{TOIMIJA_STATE_DIR:-unset}}\" \"${{XDG_DATA_HOME:-unset}}\" \"${{SECRET:-unset}}\" >> '{0}/tool-env'\nif [ -f '{0}/{tool}.err' ]; then /bin/cat '{0}/{tool}.err' >&2; fi\nif [ -f \"{0}/{tool}.$1.out\" ]; then /bin/cat \"{0}/{tool}.$1.out\"; exit \"$(/bin/cat \"{0}/{tool}.$1.code\")\"; fi\n/bin/cat '{0}/{tool}.out'\nexit \"$(/bin/cat '{0}/{tool}.code')\"\n",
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

    /// What `tool` prints for `subcommand` (its first argument) alone.
    fn says_to(&self, tool: &str, subcommand: &str, stdout: &str, code: i32) {
        let file = |end: &str| self.scratch.0.join(format!("{tool}.{subcommand}.{end}"));
        fs::write(file("out"), stdout).unwrap();
        fs::write(file("code"), code.to_string()).unwrap();
    }

    /// The reply to a hidden command, run with `input` as a row action would.
    fn act(&self, command: &str, input: &Value) -> Value {
        let input = input.to_string();
        stdout_json(&self.kajo(&["plugin", "run", "kajo.workflow", command, "--input", &input]))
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
            // Two settings Workflow's manifest names, and one it does not.
            .env("TOIMIJA_STATE_DIR", "/state")
            .env("XDG_DATA_HOME", "/xdg-data")
            .env("SECRET", "hidden")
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
        let rows = rows(&reply);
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

    /// Git in the checkout, as the tests' own user.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(&self.worktree)
            // Nothing from the developer's own Git settings: no signing, no hooks.
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test"])
            .args(["-c", "user.email=test@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A new empty commit in the checkout: its full ID.
    fn commit(&self) -> String {
        self.git(&["commit", "-q", "--allow-empty", "-m", "work"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The tree of the checkout's HEAD.
    fn tree(&self) -> String {
        self.git(&["rev-parse", "HEAD^{tree}"])
    }

    /// The rows of **Sykli: Proof for Selected Commit** for `selection`.
    fn commit_proof(&self, selection: &str) -> (Value, Vec<Row>) {
        let input = Value::from(selection).to_string();
        let args = [
            "plugin",
            "run",
            "kajo.workflow",
            "commit-proof",
            "--input",
            &input,
        ];
        let reply = stdout_json(&self.kajo(&args));
        let rows = rows(&reply);
        (reply, rows)
    }

    /// Each tool run so far, as `tool arguments`, in order.
    fn tool_runs(&self) -> String {
        fs::read_to_string(self.scratch.0.join("tool-args")).unwrap_or_default()
    }

    /// The folders the tools ran in, in order.
    fn tool_folders(&self) -> String {
        fs::read_to_string(self.scratch.0.join("tool-folders")).unwrap_or_default()
    }
}

/// A view's rows as group, label and detail; none when the reply is an error.
fn rows(reply: &Value) -> Vec<Row> {
    let rows = reply["view"]["rows"].as_array();
    rows.into_iter()
        .flatten()
        .map(|row| {
            let field = |key: &str| row[key].as_str().unwrap().to_string();
            (field("group"), field("label"), field("detail"))
        })
        .collect()
}

/// `sykli status --commit --json` for `commit`: one run that passed.
fn commit_report(commit: &str, tree: &str) -> Value {
    json!({
        "schema": "sykli-commit-status.v1", "commit": commit,
        "tree": tree,
        "contract": {"hash": "6dbc", "path": "sykli.json"},
        "verdict": "passed", "conflict": null,
        "trust": "established: a valid receipt; not established: that the tasks ran",
        "current": [{"digest": "37c046b1f2971ace0307", "judgement": "verified", "outcome": "passed",
                     "recorded": true, "refusal": null, "stage": null}],
        "historical": [{"digest": "0a0b0c0d0e0f0a0b0c0d", "judgement": "not-applicable", "outcome": "passed",
                        "recorded": false, "refusal": "another contract", "stage": "contract"}],
        "runs": [{"run": "8b31b111d2ddd7d46f759aa7d3125409", "state": "completed", "outcome": "passed",
                  "dirty": false,
                  "tasks": [{"name": "fmt", "state": "cached", "attempts": []},
                            {"name": "test", "state": "passed", "attempts": ["lost", "passed"]}]}],
        "unreadable_runs": []
    })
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
            // The branch once; proof and review are its marks.
            row(PROOF, "main", "fedcba987654 · 0 ahead, 0 behind"),
            row(PROOF, "feature", "fedcba987654 · 2 ahead, unknown behind"),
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

#[test]
fn the_workflow_plugin_asks_sykli_about_the_exact_selected_commit() {
    let workflow = Workflow::new();
    let commit = workflow.commit();
    let short = &commit[..7];
    workflow.says(
        "sykli",
        &commit_report(&commit, &workflow.tree()).to_string(),
        0,
    );
    // The selection as the terminal gives it: an abbreviation, with spaces.
    let (reply, proof) = workflow.commit_proof(&format!(" {short}\n"));
    assert_eq!(reply["view"]["title"], "Sykli: Proof for Selected Commit");
    assert_ne!(reply["view"]["compact"], true, "proof details can wrap");
    assert_eq!(
        reply["view"]["text"],
        format!(
            "Worktree: {}\nSelected: {short}",
            workflow.worktree.display()
        )
    );
    assert!(reply["view"]["partial"].is_null(), "{reply}");
    assert_eq!(
        proof,
        [
            row(PROOF, "Commit", &commit),
            row(PROOF, "Verdict", "passed · contract sykli.json"),
            row(PROOF, "Receipts", "1 current · 1 historical"),
            row(
                PROOF,
                "Sykli establishes",
                "established: a valid receipt; not established: that the tasks ran"
            ),
            row(
                PROOF,
                "Run 8b31b111d2dd · completed · passed",
                "fmt cached · test passed (attempts: lost, passed)"
            ),
            row(
                PROOF,
                "Receipt 37c046b1f297 · current",
                "verified · passed · recorded by its run"
            ),
            row(
                PROOF,
                "Receipt 0a0b0c0d0e0f · historical",
                "not-applicable · passed · not recorded by a run · another contract"
            ),
        ]
    );
    // Sykli was asked once, about the full ID Git resolved, in the worktree.
    assert_eq!(
        workflow.tool_runs(),
        format!("sykli status --commit {commit} --json\n")
    );
    assert_eq!(
        workflow.tool_folders(),
        format!("{}\n", workflow.worktree.display())
    );
}

#[test]
fn the_workflow_plugin_never_passes_a_selection_that_is_not_a_hash_to_sykli() {
    let workflow = Workflow::new();
    let commit = workflow.commit();
    workflow.says(
        "sykli",
        &commit_report(&commit, &workflow.tree()).to_string(),
        0,
    );
    // A tag and a branch whose names are hexadecimal: Git would read either
    // as a revision, but neither is the ID of an object.
    workflow.git(&["tag", "deadbeef"]);
    workflow.git(&["branch", "cafe1234"]);
    let tree = workflow.tree();
    const NOT_A_HASH: &str = "Select a hexadecimal commit ID (at least seven digits).";
    const NO_OBJECT: &str = "No unique Git object matches this ID in the selected repository.";
    // A name Git would resolve, an option, a command, too short, too long.
    let long = "a".repeat(65);
    // (Kajo itself refuses an empty selection before any plugin runs.)
    for (selection, why) in [
        ("HEAD", NOT_A_HASH),
        ("--help", NOT_A_HASH),
        ("abc; rm -rf /", NOT_A_HASH),
        ("abc123", NOT_A_HASH),
        (long.as_str(), NOT_A_HASH),
        ("deadbeef", NO_OBJECT),
        ("cafe1234", NO_OBJECT),
        // The tree is an object, but not a commit.
        (tree.as_str(), "The selected object is not a Git commit."),
    ] {
        let input = Value::from(selection).to_string();
        let output = workflow.kajo(&[
            "plugin",
            "run",
            "kajo.workflow",
            "commit-proof",
            "--input",
            &input,
        ]);
        assert!(!output.status.success(), "{selection:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("kajo: {why}\n"),
            "{selection:?}"
        );
    }
    assert_eq!(workflow.tool_runs(), "", "sykli must not run");
}

#[test]
fn the_workflow_plugin_keeps_a_commit_sykli_cannot_judge_unknown() {
    let workflow = Workflow::new();
    let commit = workflow.commit();
    let unknown = |why: &str| {
        let (reply, proof) = workflow.commit_proof(&commit[..7]);
        assert_eq!(proof.len(), 1, "{proof:?}");
        assert_eq!(proof[0].1, "Unknown", "{proof:?}");
        assert!(proof[0].2.contains(why), "{proof:?}");
        // Unknown is never a complete-looking view.
        assert!(!reply["view"]["partial"].is_null(), "{reply}");
    };
    // No such commit: sykli's own words.
    workflow.says("sykli", "", 2);
    workflow.says_on_stderr("sykli", "error: no receipts directory\n");
    unknown("sykli printed no JSON (exit 2): error: no receipts directory");
    workflow.says_on_stderr("sykli", "");
    // Another report than the one asked for.
    workflow.says("sykli", &branch_report(&["main"]).to_string(), 0);
    unknown("schema \"sykli-branch-status.v1\"");
    // An answer about another commit than the selected one.
    let mut report = commit_report(&commit, &workflow.tree());
    report["commit"] = json!("0123456789abcdef0123456789abcdef01234567");
    workflow.says("sykli", &report.to_string(), 0);
    unknown(&format!(
        "sykli answered about commit 0123456789abcdef0123456789abcdef01234567, not {commit}"
    ));
    report["commit"] = Value::Null;
    workflow.says("sykli", &report.to_string(), 0);
    unknown(&format!(
        "sykli answered about commit unknown, not {commit}"
    ));
    // In a repository with a Git replacement, sykli is told to read Git as
    // Kajo does, without replacements: it judges the commit Kajo resolved.
    workflow.says(
        "sykli",
        &commit_report(&commit, &workflow.tree()).to_string(),
        0,
    );
    let other = workflow.commit();
    workflow.git(&["replace", &commit, &other]);
    let (reply, proof) = workflow.commit_proof(&commit[..7]);
    assert!(reply["view"]["partial"].is_null(), "{reply}");
    assert_eq!(proof[0], row(PROOF, "Commit", &commit));
    let told = fs::read_to_string(workflow.scratch.0.join("tool-git")).unwrap();
    assert!(told.lines().all(|line| line == "1"), "{told:?}");
    // A long line sykli wrote beside a usable report is cut, and counted.
    workflow.git(&["replace", "-d", &commit]);
    workflow.says_on_stderr("sykli", &format!("{}\n", "w".repeat(9000)));
    let (reply, _) = workflow.commit_proof(&commit[..7]);
    assert_eq!(
        reply["view"]["partial"],
        "Kajo cut 1 row that did not fit; each says where."
    );
}

#[test]
fn the_workflow_plugin_never_shows_a_missing_verdict_or_unread_runs_as_complete() {
    let workflow = Workflow::new();
    let commit = workflow.commit();
    let short = &commit[..7];
    let mut report = commit_report(&commit, &workflow.tree());
    report["unreadable_runs"] = json!([
        {"run": "9f009f009f009f009f00", "error": "records/1: no such file"},
        {"run": "9f019f019f019f019f01", "error": "records/1: not JSON"},
    ]);
    report["conflict"] = json!("a recorded failure is newer than the pass");
    workflow.says("sykli", &report.to_string(), 0);
    let (reply, proof) = workflow.commit_proof(&short.to_uppercase());
    // Their tree is unknown: they may or may not be runs of this commit.
    const NO_TREE: &str =
        "sykli could not read 2 runs, so cannot tell whether they are of this commit's tree.";
    assert_eq!(reply["view"]["partial"], NO_TREE);
    // Sykli's own reason for each is kept.
    for (run, error) in [
        ("9f009f009f00", "records/1: no such file"),
        ("9f019f019f01", "records/1: not JSON"),
    ] {
        let label = format!("Run {run} · unreadable, tree unknown");
        assert!(proof.contains(&row(PROOF, &label, error)), "{proof:?}");
    }
    assert!(
        proof.contains(&row(
            PROOF,
            "Conflict",
            "a recorded failure is newer than the pass"
        )),
        "{proof:?}"
    );
    // A run sykli lists but could not read is counted too.
    report["runs"][0]["state"] = json!("unreadable");
    report["runs"][0]["outcome"] = Value::Null;
    report["runs"][0]["tasks"] = json!([]);
    workflow.says("sykli", &report.to_string(), 0);
    let (reply, _) = workflow.commit_proof(short);
    assert_eq!(
        reply["view"]["partial"],
        format!("sykli could not read 1 run of this commit's tree. {NO_TREE}").as_str()
    );
    report["unreadable_runs"] = json!([]);
    workflow.says("sykli", &report.to_string(), 0);
    let (reply, proof) = workflow.commit_proof(short);
    // Sykli lists no tasks for a run it could not read: unknown, not none.
    assert!(
        proof.contains(&row(
            PROOF,
            "Run 8b31b111d2dd · unreadable · unknown",
            "tasks unknown"
        )),
        "{proof:?}"
    );
    assert_eq!(
        reply["view"]["partial"],
        "sykli could not read 1 run of this commit's tree."
    );
    // A run with more tasks than one row holds is cut, and the view says so.
    let mut long = commit_report(&commit, &workflow.tree());
    let tasks: Vec<Value> = (0..600)
        .map(|index| json!({"name": format!("task-number-{index:04}"), "state": "passed", "attempts": []}))
        .collect();
    long["runs"][0]["tasks"] = json!(tasks);
    workflow.says("sykli", &long.to_string(), 0);
    let (reply, proof) = workflow.commit_proof(short);
    assert_eq!(
        reply["view"]["partial"],
        "Kajo cut 1 row that did not fit; each says where."
    );
    assert!(
        proof.iter().any(|row| row.2.ends_with("[cut at 8 KiB]")),
        "{proof:?}"
    );
    // A missing receipt list alone is unknown, and the view partial.
    for (key, name) in [("current", "current"), ("historical", "historical")] {
        let mut report = commit_report(&commit, &workflow.tree());
        report.as_object_mut().unwrap().remove(key);
        workflow.says("sykli", &report.to_string(), 0);
        let (reply, proof) = workflow.commit_proof(short);
        let why = format!("sykli's report has no list of {name} receipts");
        assert_eq!(reply["view"]["partial"], why.as_str());
        assert_eq!(proof[0], row(PROOF, "Unknown", &why));
    }
    // Missing fields are unknown, never none or zero.
    for key in ["verdict", "runs", "current", "unreadable_runs", "contract"] {
        report.as_object_mut().unwrap().remove(key);
    }
    workflow.says("sykli", &report.to_string(), 0);
    let (reply, proof) = workflow.commit_proof(short);
    assert_eq!(reply["view"]["partial"], "sykli's report has no verdict");
    assert_eq!(
        proof[..6],
        [
            row(PROOF, "Unknown", "sykli's report has no verdict"),
            row(PROOF, "Unknown", "sykli's report has no list of runs"),
            row(
                PROOF,
                "Unknown",
                "sykli's report has no list of runs it could not read"
            ),
            row(
                PROOF,
                "Unknown",
                "sykli's report has no list of current receipts"
            ),
            row(PROOF, "Commit", &commit),
            row(PROOF, "Verdict", "unknown · contract unknown"),
        ],
        "{proof:?}"
    );
    assert!(
        proof.contains(&row(PROOF, "Receipts", "unknown current · 1 historical")),
        "{proof:?}"
    );
}

/// A checkout for the Work view: main at a base commit (origin/main, which
/// origin/HEAD names), `first` with two commits and `second` stacked on it,
/// and `aside` from the base. `second` is checked out.
struct WorkRepo {
    base: String,
    first: String,
    second: String,
    aside: String,
}

fn work_repo(workflow: &Workflow) -> WorkRepo {
    // Each commit has its own message: two empty commits with one parent,
    // message and second would be the same commit.
    let commit = |message: &str| {
        workflow.git(&["commit", "--allow-empty", "-qm", message]);
        workflow.git(&["rev-parse", "HEAD"])
    };
    workflow.git(&["checkout", "-qb", "main"]);
    let base = commit("base");
    workflow.git(&["update-ref", "refs/remotes/origin/main", &base]);
    workflow.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    workflow.git(&["switch", "-qc", "first"]);
    commit("first, part one");
    let first = commit("first, part two");
    workflow.git(&["switch", "-qc", "second"]);
    let second = commit("second");
    workflow.git(&["switch", "-qc", "aside", &base]);
    let aside = commit("aside");
    workflow.git(&["switch", "-q", "second"]);
    WorkRepo {
        base,
        first,
        second,
        aside,
    }
}

/// `toimija graph --json` for `work_repo`: second (proven, blocking, a
/// session, waiting for a person), aside (not proven), first (proof
/// unknown, stale review), and the base.
fn graph_report(repo: &WorkRepo) -> Value {
    json!({"schema": "toimija-graph.v1", "base": "origin/main", "warnings": [], "lines": [
        {"graph": "* ", "tip": {"commit": repo.second, "branches": ["second"], "subject": "Second change",
            "proof": {"state": "passed"}, "review": "blocking",
            "sessions": [{"agent": "claude", "liveness": "active", "intent": "Fix the parser", "worktree": "/work/kajo"}],
            "approval": {"state": "needed", "waits": ["CLAUDE.md"]}}},
        {"graph": "| * ", "tip": {"commit": repo.aside, "branches": ["aside"], "subject": "Aside",
            "proof": {"state": "not_run"}, "review": "none", "sessions": []}},
        {"graph": "|/ "},
        {"graph": "* ", "tip": {"commit": repo.first, "branches": ["first"], "subject": "First change",
            "proof": {"state": "unknown", "detail": "sykli is not installed"}, "review": "stale", "sessions": []}},
        {"graph": "base", "tip": {"commit": repo.base, "branches": ["origin/main"], "subject": "Base",
            "proof": {"state": "passed"}, "review": "none", "sessions": []}}
    ]})
}

/// A row's marks as `text/tone`.
fn mark_words(row: &Value) -> Vec<String> {
    row["marks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|mark| {
            format!(
                "{}/{}",
                mark["text"].as_str().unwrap(),
                mark["tone"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn the_work_view_shows_each_branch_in_progress_with_who_works_there_and_what_waits() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    workflow.says("toimija", &graph_report(&repo).to_string(), 0);
    let reply = workflow.reply("work");
    let view = &reply["view"];
    assert_eq!(view["title"], "Toimija: Work", "{reply}");
    assert!(
        workflow
            .tool_runs()
            .contains("toimija graph --json --base origin/main\n"),
        "{}",
        workflow.tool_runs()
    );
    let rows = view["rows"].as_array().unwrap();
    let labels: Vec<_> = rows
        .iter()
        .map(|row| row["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["Second change", "Aside", "First change", "Base"]);
    assert_eq!(
        mark_words(&rows[0]),
        [
            "second/accent",
            "1 working/accent",
            "proven/good",
            "blocking/bad",
            "needs you/warn"
        ]
    );
    assert_eq!(
        mark_words(&rows[1]),
        ["aside/plain", "not proven/warn", "no review/quiet"]
    );
    assert_eq!(
        mark_words(&rows[2]),
        ["first/plain", "proof unknown/quiet", "review stale/warn"]
    );
    assert_eq!(mark_words(&rows[3]), ["origin/main/quiet", "base/quiet"]);
    let detail = rows[0]["detail"].as_str().unwrap();
    assert!(
        detail.contains("claude · active · /work/kajo · Fix the parser"),
        "{detail}"
    );
    assert!(detail.contains("waits for a person: CLAUDE.md"), "{detail}");
    assert!(rows[2]["detail"]
        .as_str()
        .unwrap()
        .contains("sykli is not installed"));
    // The graph of the tips: second is stacked on first, aside and first
    // come from the base.
    assert_eq!(rows[0]["graph"]["down"], json!([{"col": 0, "tone": 0}]));
    assert_eq!(rows[1]["graph"]["node"]["col"], 1);
    assert_eq!(rows[2]["graph"]["up"], json!([{"col": 0, "tone": 0}]));
    assert_eq!(
        rows[3]["graph"]["up"].as_array().unwrap().len(),
        2,
        "{}",
        rows[3]
    );
    // It opens on the branch checked out here, and can ask Sykli about it.
    assert_eq!(view["focus"], 0);
    assert_eq!(rows[0]["actions"][0]["command"], "commit-proof");
    assert_eq!(rows[0]["actions"][0]["input"], repo.second.as_str());
    assert!(rows[3]["actions"].as_array().unwrap().is_empty());
    assert_eq!(
        view["text"],
        format!(
            "Worktree: {}\n3 branches in progress against origin/main · someone working at 1 tip · 1 tip waiting for you",
            workflow.worktree.display()
        )
    );
    assert!(view["partial"].is_null(), "{reply}");
}

#[test]
fn the_work_view_never_shows_a_failed_or_partial_report_as_nothing_in_progress() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    // Toimija failed.
    workflow.says("toimija", "", 1);
    workflow.says_on_stderr("toimija", "error: not a git repository\n");
    let reply = workflow.reply("work");
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{reply}");
    assert_eq!(rows[0]["label"], "Unknown");
    assert!(rows[0]["detail"]
        .as_str()
        .unwrap()
        .contains("not a git repository"));
    assert!(!reply["view"]["partial"].is_null());
    workflow.says_on_stderr("toimija", "");
    // Toimija's own warnings make it partial, and are kept.
    let mut report = graph_report(&repo);
    report["warnings"] = json!(["whether a person's approval is needed is unknown for: aside"]);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    assert_eq!(
        reply["view"]["partial"],
        "toimija could not read everything: whether a person's approval is needed is unknown for: aside"
    );
    // No lines at all is said, not shown as an empty success.
    let mut report = graph_report(&repo);
    report["lines"] = json!([]);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    assert!(
        reply["view"]["text"]
            .as_str()
            .unwrap()
            .ends_with("Nothing in progress against origin/main."),
        "{reply}"
    );
    assert!(reply["view"]["partial"].is_null());
    // A report without lines is unknown.
    report.as_object_mut().unwrap().remove("lines");
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    assert_eq!(reply["view"]["rows"][0]["label"], "Unknown", "{reply}");
}

#[test]
fn the_work_view_draws_the_base_when_toimija_leaves_it_out() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    let mut report = graph_report(&repo);
    report["lines"].as_array_mut().unwrap().pop();
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{reply}");
    let base = &rows[3];
    assert_eq!(
        base["label"], "base",
        "the base commit's own subject: {base}"
    );
    assert_eq!(mark_words(base), ["origin/main/quiet", "base/quiet"]);
    assert!(base["detail"]
        .as_str()
        .unwrap()
        .starts_with(&repo.base[..12]));
    // aside and first meet there.
    assert_eq!(base["graph"]["up"].as_array().unwrap().len(), 2, "{base}");
}

#[test]
fn the_work_view_knows_the_base_by_its_commit_and_counts_branches() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    let mut report = graph_report(&repo);
    // The installed Toimija can list the base as an ordinary tip.
    report["lines"][4]["graph"] = json!("* ");
    // Branches that share a commit are one tip: three here, with a session
    // and an approval asked, so a status mark must not be crowded out.
    report["lines"][0]["tip"]["branches"] = json!(["second", "second-copy", "second-backup"]);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "the base once: {reply}");
    assert_eq!(mark_words(&rows[3]), ["origin/main/quiet", "base/quiet"]);
    assert_eq!(
        mark_words(&rows[0]),
        [
            "second/accent",
            "+2 more/quiet",
            "1 working/accent",
            "proven/good",
            "blocking/bad",
            "needs you/warn"
        ]
    );
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(
        text.ends_with("5 branches in progress against origin/main, at 3 tips · someone working at 1 tip · 1 tip waiting for you"),
        "{text}"
    );
}

#[test]
fn the_base_comes_last_wherever_toimija_lists_it() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    let mut report = graph_report(&repo);
    // The base listed before a branch that diverges from it.
    let lines = report["lines"].as_array_mut().unwrap();
    let base = lines.pop().unwrap();
    lines.insert(1, base);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let rows = reply["view"]["rows"].as_array().unwrap();
    let labels: Vec<_> = rows
        .iter()
        .map(|row| row["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["Second change", "Aside", "First change", "Base"]);
    // Every lane ends at the base: nothing runs past the last row.
    assert!(rows[3]["graph"].get("down").is_none(), "{}", rows[3]);
    assert!(rows[3]["graph"].get("pass").is_none(), "{}", rows[3]);
    assert_eq!(
        rows[3]["graph"]["up"].as_array().unwrap().len(),
        2,
        "{}",
        rows[3]
    );
}

#[test]
fn the_work_view_says_when_its_walk_of_the_branches_was_cut() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    // A branch of 5001 commits from the base: more than the walk reads.
    let mut stream = String::new();
    for index in 1..=5001 {
        let message = format!("long {index}");
        stream.push_str(&format!(
            "commit refs/heads/long\nmark :{index}\ncommitter Demo <demo@example.invalid> {} +0000\ndata {}\n{message}\n",
            1_900_000_000 + index,
            message.len()
        ));
        if index == 1 {
            stream.push_str(&format!("from {}\n", repo.base));
        }
    }
    let mut import = Command::new("/usr/bin/git")
        .current_dir(&workflow.worktree)
        .args(["fast-import", "--quiet"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut import.stdin.take().unwrap(), stream.as_bytes()).unwrap();
    assert!(import.wait().unwrap().success());
    let long = workflow.git(&["rev-parse", "long"]);
    let mut report = graph_report(&repo);
    report["lines"].as_array_mut().unwrap().insert(
        0,
        json!({"graph": "* ", "tip": {"commit": long, "branches": ["long"],
        "subject": "Long", "proof": {"state": "not_run"}, "review": "none", "sessions": []}}),
    );
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let partial = reply["view"]["partial"].as_str().unwrap_or_default();
    assert!(partial.contains("first 5000 commits"), "{reply}");
    // With Toimija's own warnings too, both are kept, Toimija's first.
    report["warnings"] = json!(["approval unknown for: long"]);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let partial = reply["view"]["partial"].as_str().unwrap_or_default();
    assert!(
        partial.starts_with("toimija could not read everything: approval unknown for: long")
            && partial.contains("first 5000 commits"),
        "{partial}"
    );
}

#[test]
fn the_work_view_keeps_each_branch_on_its_own_line_down_to_the_base() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    let mut report = graph_report(&repo);
    // aside and first, both from the base, and nobody working or waiting.
    let lines = report["lines"].as_array_mut().unwrap();
    lines.remove(0);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let rows = reply["view"]["rows"].as_array().unwrap();
    let labels: Vec<_> = rows
        .iter()
        .map(|row| row["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["Aside", "First change", "Base"]);
    // first does not bend into aside's line: it keeps its own column.
    assert_eq!(rows[1]["graph"]["node"]["col"], 1, "{}", rows[1]);
    assert_eq!(
        rows[1]["graph"]["down"],
        json!([{"col": 1, "tone": 1}]),
        "{}",
        rows[1]
    );
    assert_eq!(rows[2]["graph"]["up"].as_array().unwrap().len(), 2);
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(
        text.ends_with("2 branches in progress against origin/main · nobody working there now · nothing waiting for you"),
        "{text}"
    );
}

#[test]
fn a_partial_report_never_says_nobody_works_or_nothing_waits() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    let mut report = graph_report(&repo);
    report["lines"].as_array_mut().unwrap().remove(0);
    report["warnings"] = json!(["sessions could not be read"]);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(
        text.ends_with(
            "· nobody working that toimija could see · nothing waiting that toimija could see"
        ),
        "{text}"
    );
}

#[test]
fn a_partial_report_without_tips_is_not_nothing_in_progress() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    let mut report = graph_report(&repo);
    report["lines"] = json!([]);
    report["warnings"] = json!(["git log failed"]);
    workflow.says("toimija", &report.to_string(), 0);
    let reply = workflow.reply("work");
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(!text.contains("Nothing in progress"), "{text}");
    assert!(
        text.ends_with("No branch in progress that toimija could read."),
        "{text}"
    );
    assert!(!reply["view"]["partial"].is_null());
}

#[test]
fn the_work_view_says_when_it_used_toimijas_default_base() {
    let workflow = Workflow::new();
    let repo = work_repo(&workflow);
    workflow.git(&["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"]);
    workflow.says("toimija", &graph_report(&repo).to_string(), 0);
    let reply = workflow.reply("work");
    assert!(
        workflow.tool_runs().contains("toimija graph --json\n"),
        "{}",
        workflow.tool_runs()
    );
    assert!(
        reply["view"]["text"]
            .as_str()
            .unwrap()
            .contains("origin has no default branch here; toimija's own base"),
        "{reply}"
    );
}

#[test]
fn toimija_sessions_carry_their_agent_and_liveness_as_marks() {
    let workflow = Workflow::new();
    let reply = workflow.reply("sessions");
    assert_ne!(reply["view"]["compact"], true, "session details can wrap");
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert_eq!(mark_words(&rows[0]), ["codex/accent", "active/good"]);
}

#[test]
fn sykli_proof_status_marks_each_branch_and_offers_its_proof_and_findings() {
    let workflow = Workflow::new();
    let mut report = branch_report(&["main", "feature"]);
    report["branches"][0]["tree"] = json!("a".repeat(40));
    report["branches"][1]["tree"] = json!("b".repeat(40));
    report["branches"][1]["review"] = json!("blocking");
    // As sykli writes it: the approval's state, and the person patterns.
    report["branches"][1]["land"] = json!({"approval": "needed", "person": ["CLAUDE.md"], "review": "on",
        "needs": {"review": true, "person": true, "touched": ["CLAUDE.md"], "changes_land": false}, "approved_by": null});
    workflow.says("sykli", &report.to_string(), 0);
    let reply = workflow.reply("proof");
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert_eq!(
        mark_words(&rows[0]),
        ["checked out/accent", "proven/good", "no review/quiet"]
    );
    assert_eq!(
        mark_words(&rows[1]),
        ["proof unknown/quiet", "blocking/bad", "needs you/warn"]
    );
    assert_eq!(reply["view"]["compact"], true);
    let actions = rows[1]["actions"].as_array().unwrap();
    assert_eq!(actions[0]["command"], "commit-proof");
    assert_eq!(
        actions[0]["input"],
        "fedcba9876543210fedcba9876543210fedcba98"
    );
    assert_eq!(actions[1]["command"], "review-findings");
    assert_eq!(
        actions[1]["input"],
        json!({"tree": "b".repeat(40), "branch": "feature"})
    );
    assert_eq!(rows[1]["label"], "feature");
    assert_eq!(rows[1]["detail"], "fedcba987654 · 2 ahead, unknown behind");
    // Sykli's warnings about one branch go with it; others stay rows.
    let mut report = branch_report(&["main", "feature"]);
    report["warnings"] = json!([
        "feature: the proof is unknown: commit fedcba987654 has no sykli.json",
        "proof store unreadable"
    ]);
    workflow.says("sykli", &report.to_string(), 0);
    let proof = workflow.rows_of(PROOF);
    assert_eq!(
        proof,
        [
            row(PROOF, "Warning", "proof store unreadable"),
            row(PROOF, "main", "fedcba987654 · 0 ahead, 0 behind"),
            row(
                PROOF,
                "feature",
                "fedcba987654 · 2 ahead, unknown behind · sykli: the proof is unknown: commit fedcba987654 has no sykli.json"
            ),
        ]
    );
}

#[test]
fn review_findings_lists_the_kept_review_by_severity() {
    let workflow = Workflow::new();
    let commit = workflow.commit();
    let tree = workflow.tree();
    let note = |overruled: Value| {
        json!({"schema": "sykli-review.v1", "tree": tree, "head": commit, "base": "0123456789abcdef0123456789abcdef01234567",
               "level": "blocking", "reviewer": "codex", "authors": ["claude"], "independent": "yes", "at": 1,
               "overruled": overruled, "follows": "abcdef0123456789abcdef0123456789abcdef01",
               "findings": [{"level": "blocking", "text": "src/a.rs:1 says the wrong thing"},
                            {"level": "look", "text": "docs/a.md:3 is stale"}]})
    };
    let keep = |note: &Value| {
        workflow.git(&[
            "notes",
            "--ref",
            "refs/notes/sykli/review",
            "add",
            "-f",
            "-m",
            &note.to_string(),
            &tree,
        ]);
    };
    keep(&note(Value::Null));
    let input = json!({"tree": tree, "branch": "main"});
    let reply = workflow.act("review-findings", &input);
    let view = &reply["view"];
    assert_eq!(view["title"], "Sykli: Review Findings");
    let text = view["text"].as_str().unwrap();
    assert!(
        text.contains("main · blocking · by codex · against 0123456789ab · follows abcdef012345"),
        "{text}"
    );
    let rows = view["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (
            rows[0]["group"].as_str().unwrap(),
            rows[0]["label"].as_str().unwrap()
        ),
        ("Blocking", "src/a.rs:1 says the wrong thing")
    );
    assert_eq!(mark_words(&rows[0]), ["blocking/bad"]);
    assert_eq!(
        (
            rows[1]["group"].as_str().unwrap(),
            rows[1]["label"].as_str().unwrap()
        ),
        ("To look at", "docs/a.md:3 is stale")
    );
    assert_eq!(mark_words(&rows[1]), ["look/warn"]);
    // An overruled review says so, with the person's reason.
    keep(&note(json!({"why": "accepted for now", "at": 2})));
    let text = workflow.act("review-findings", &input)["view"]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        text.contains("overruled by a person: accepted for now"),
        "{text}"
    );
    // No review kept: said, not an error and not a clean review.
    workflow.git(&["notes", "--ref", "refs/notes/sykli/review", "remove", &tree]);
    let reply = workflow.act("review-findings", &input);
    assert!(
        reply["view"]["text"]
            .as_str()
            .unwrap()
            .ends_with("No review is kept for this tree."),
        "{reply}"
    );
    assert!(reply["view"]["rows"].as_array().unwrap().is_empty());
    // A note that is not a review is unknown, and partial.
    keep(&json!("not a review"));
    let reply = workflow.act("review-findings", &input);
    assert_eq!(reply["view"]["rows"][0]["label"], "Unknown", "{reply}");
    assert!(!reply["view"]["partial"].is_null());
    // The tree comes from a row action, but is still checked.
    let error = workflow.kajo(&[
        "plugin",
        "run",
        "kajo.workflow",
        "review-findings",
        "--input",
        r#"{"tree": "HEAD", "branch": "main"}"#,
    ]);
    assert!(
        String::from_utf8_lossy(&error.stderr).contains("not a tree ID"),
        "{error:?}"
    );
}

/// RUSTSEC-2026-0650: before 1.0.157, serde_json with `raw_value` parsed the
/// string under its private RawValue key again with a fresh depth limit, so a
/// note nesting that key ran the plugin out of stack. A review note is
/// repository data anyone with push access can write. 300 layers overflow the
/// release build too, whose frames are smaller than the debug build's.
#[test]
fn review_findings_reads_a_note_built_to_exhaust_the_stack_as_unknown() {
    let workflow = Workflow::new();
    workflow.commit();
    let tree = workflow.tree();
    let mut note = "1".to_string();
    for _ in 0..300 {
        let text = format!("{}{note}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        note = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    // Under the reply limit, so git's output reaches the parser whole.
    assert!(note.len() < 1024 * 1024, "{}", note.len());
    let file = workflow.scratch.0.join("deep-note");
    fs::write(&file, &note).unwrap();
    workflow.git(&[
        "notes",
        "--ref",
        "refs/notes/sykli/review",
        "add",
        "-F",
        file.to_str().unwrap(),
        &tree,
    ]);
    let reply = workflow.act("review-findings", &json!({"tree": tree, "branch": "main"}));
    assert_eq!(reply["view"]["rows"][0]["label"], "Unknown", "{reply}");
    assert!(
        reply["view"]["rows"][0]["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("not a review sykli wrote")),
        "{reply}"
    );
}

const OHJAA_LIST: &str = "repo     current    decision  build-small                      2026-12-01  Build the smallest thing that works.
mine     current    taste     plain-words                      2026-11-20  Answer first, in plain English.
mine     current    decision  prove-it                         2026-12-02  Verify locally first.
a line the table does not hold
";

#[test]
fn ohjaa_knowledge_groups_nodes_by_kind_and_shows_what_waits() {
    let workflow = Workflow::new();
    workflow.says_to("ohjaa", "list", OHJAA_LIST, 0);
    // `ohjaa review --list` as Ohjaa prints it: each item's label, its body
    // and reasons indented under it, and a count.
    workflow.says_to(
        "ohjaa",
        "review",
        "\nkajo-graphs  [decision · repo · kajo]\n    Lay out graphs in the core.\n    why: Git Graph broke on wide graphs\n\n1 waiting; decide with `ohjaa review` at a terminal\n",
        0,
    );
    let reply = workflow.reply("knowledge");
    let view = &reply["view"];
    assert_eq!(view["title"], "Ohjaa: Knowledge");
    let rows = view["rows"].as_array().unwrap();
    let seen: Vec<(String, String)> = rows
        .iter()
        .map(|row| {
            (
                row["group"].as_str().unwrap().to_string(),
                row["label"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                "Waiting for you".to_string(),
                "kajo-graphs  [decision · repo · kajo]".to_string()
            ),
            ("Decisions".to_string(), "build-small".to_string()),
            ("Decisions".to_string(), "prove-it".to_string()),
            ("Tastes".to_string(), "plain-words".to_string()),
            (
                "Not read".to_string(),
                "a line the table does not hold".to_string()
            ),
        ]
    );
    assert_eq!(mark_words(&rows[0]), ["waiting/warn"]);
    assert_eq!(
        rows[0]["detail"],
        "Lay out graphs in the core. · why: Git Graph broke on wide graphs"
    );
    assert_eq!(
        mark_words(&rows[1]),
        ["repo/quiet", "as of 2026-12-01/quiet"]
    );
    assert_eq!(rows[1]["detail"], "Build the smallest thing that works.");
    assert_eq!(
        view["text"],
        format!(
            "Worktree: {}\n3 current nodes · 1 waiting for you",
            workflow.worktree.display()
        )
    );
    assert_eq!(
        view["partial"],
        "ohjaa list printed 1 line Kajo could not read; it is shown as it is."
    );
    // Nothing waiting is no row; exit 4 is partial with ohjaa's words.
    workflow.says_to("ohjaa", "review", "nothing is waiting for a decision\n", 0);
    workflow.says_to(
        "ohjaa",
        "list",
        "mine     current    lesson    one-lesson                       2026-12-01  A lesson.\n",
        4,
    );
    workflow.says_on_stderr("ohjaa", "a node file could not be read: x.md\n");
    let reply = workflow.reply("knowledge");
    assert!(
        reply["view"]["text"]
            .as_str()
            .unwrap()
            .ends_with("1 current node · nothing waiting for you"),
        "{reply}"
    );
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert!(
        rows.iter().all(|row| row["group"] != "Waiting for you"),
        "{reply}"
    );
    assert!(
        reply["view"]["partial"]
            .as_str()
            .unwrap()
            .contains("exit 4"),
        "{reply}"
    );
    assert!(
        rows.iter()
            .any(|row| row["detail"] == "a node file could not be read: x.md"),
        "{reply}"
    );
    // What waits, read in part (exit 4): the readable items are kept.
    workflow.says_on_stderr("ohjaa", "ohjaa: unreadable proposal x.md: not a node\n");
    workflow.says_to(
        "ohjaa",
        "review",
        "\nkajo-graphs  [decision · repo · kajo]\n    Lay out graphs in the core.\n\n1 waiting; decide with `ohjaa review` at a terminal\n",
        4,
    );
    let reply = workflow.reply("knowledge");
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert_eq!(
        rows[0]["label"], "kajo-graphs  [decision · repo · kajo]",
        "{reply}"
    );
    let partial = reply["view"]["partial"].as_str().unwrap();
    assert!(
        partial.contains("could read only part of what waits"),
        "{partial}"
    );
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(
        text.ends_with("at least 1 waiting for you; more could not be read"),
        "{text}"
    );
    // When what waits cannot be read, its count is unknown, not 0.
    workflow.says_to("ohjaa", "review", "", 1);
    let reply = workflow.reply("knowledge");
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(text.ends_with("what waits for you is unknown"), "{text}");
    // A list longer than Kajo reads is partial, not complete.
    workflow.says_to("ohjaa", "review", "nothing is waiting for a decision\n", 0);
    let long =
        "mine     current    lesson    one-lesson                       2026-12-01  A lesson.\n"
            .repeat(20_000);
    workflow.says_to("ohjaa", "list", &long, 0);
    workflow.says_on_stderr("ohjaa", "");
    let reply = workflow.reply("knowledge");
    let partial = reply["view"]["partial"].as_str().unwrap_or_default();
    assert!(
        partial.contains("ohjaa printed more than Kajo reads"),
        "{reply}"
    );
}

fn digest_report() -> Value {
    json!({"schema": "vessa-digest.v1", "since": "2026-12-02T00:00:00Z", "snapshot_age_seconds": 5400,
        "collect_pending": false, "collect_unfinished": null, "collected_at": "2026-12-03T00:00:00Z",
        "live": ["claude in kajo · feat/graph-engine"],
        "now": {"pull_requests": [{"author": "someone", "draft": true, "number": 37, "repository": "kajo",
            "title": "Graph engine", "updated_at": "2026-12-03T01:00:00Z", "url": "https://example.invalid/pr/37"}],
            "total": 1, "more": false, "owners": ["someone"], "warning": null},
        "repos": [{"name": "kajo", "branch": "feat/graph-engine", "ahead": 2, "behind": 0, "commit": "abc",
            "proof": "passed", "reason": "", "remote": "origin", "root": "/w/kajo", "warning": null}],
        "sessions": [{"agent": "claude", "id": "s1", "cwd": "/w/kajo", "started_at": "2026-12-03T00:10:00Z",
            "last_at": "2026-12-03T01:10:00Z", "input_tokens": 100, "output_tokens": 50, "cache_read_tokens": 1000,
            "cache_write_tokens": 10, "subagents": 2, "limitations": 1}],
        "by_agent": [{"agent": "claude", "sessions": 1, "input_tokens": 100, "output_tokens": 50,
            "cache_read_tokens": 1000, "cache_write_tokens": 10}],
        "unplaced": 0, "waiting": 0, "waiting_unread": null, "work_unread": null, "warnings": []})
}

#[test]
fn vessa_digest_shows_who_is_live_what_is_open_and_the_snapshots_age() {
    let workflow = Workflow::new();
    workflow.says_to("vessa", "digest", &digest_report().to_string(), 0);
    let reply = workflow.reply("digest");
    let view = &reply["view"];
    assert_eq!(view["title"], "Vessa: Digest");
    assert!(
        workflow
            .tool_runs()
            .contains("vessa digest --json --no-collect\n"),
        "Kajo never refreshes it"
    );
    let groups: Vec<&str> = view["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["group"].as_str().unwrap())
        .collect();
    assert_eq!(
        groups,
        [
            "Live now",
            "Open pull requests",
            "Repositories",
            "Sessions",
            "By agent"
        ]
    );
    let rows = view["rows"].as_array().unwrap();
    assert_eq!(rows[1]["label"], "Graph engine");
    assert_eq!(
        rows[1]["detail"],
        "someone · updated 2026-12-03 01:00 UTC · https://example.invalid/pr/37"
    );
    assert_eq!(
        mark_words(&rows[1]),
        ["kajo/plain", "#37/accent", "draft/quiet"]
    );
    assert_eq!(
        mark_words(&rows[2]),
        ["feat/graph-engine/accent", "proven/good", "2 ahead/quiet"]
    );
    assert_eq!(
        mark_words(&rows[3]),
        ["claude/accent", "2 subagents/quiet", "1 limitation/warn"]
    );
    let tokens = rows[3]["detail"].as_str().unwrap();
    assert!(
        tokens.contains("input 100 · output 50 · cache read 1000 · cache write 10"),
        "{tokens}"
    );
    let text = view["text"].as_str().unwrap();
    assert!(
        text.contains("Since 2026-12-02T00:00:00Z · snapshot 1 h 30 min old"),
        "{text}"
    );
    assert!(
        text.contains("run `vessa digest` in a shell to refresh it"),
        "{text}"
    );
    assert!(view["partial"].is_null());
    // Missing numbers are unknown, never zero; Vessa's warnings are partial.
    let mut report = digest_report();
    report["sessions"][0]
        .as_object_mut()
        .unwrap()
        .remove("output_tokens");
    report["warnings"] = json!(["opencode store unreadable"]);
    report["unplaced"] = json!(2);
    workflow.says_to("vessa", "digest", &report.to_string(), 0);
    let reply = workflow.reply("digest");
    let tokens = reply["view"]["rows"][3]["detail"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(tokens.contains("output unknown"), "{tokens}");
    let partial = reply["view"]["partial"].as_str().unwrap();
    assert!(
        partial.contains("opencode store unreadable")
            && partial.contains("2 sessions vessa could not place"),
        "{partial}"
    );
    // A capped pull request list is not shown as all of them.
    let mut report = digest_report();
    report["now"]["more"] = json!(true);
    report["now"]["total"] = json!(120);
    workflow.says_to("vessa", "digest", &report.to_string(), 0);
    let reply = workflow.reply("digest");
    let partial = reply["view"]["partial"].as_str().unwrap_or_default();
    assert!(
        partial.contains("the first 1 of 120 open pull requests"),
        "{reply}"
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
    // Full coverage: nothing is partial.
    assert!(workflow.reply("sessions")["view"]["partial"].is_null());
    workflow.says("toimija", &sessions_report().to_string(), 4);
    let (reply, sessions) = workflow.run("sessions");
    assert_eq!(reply["view"]["partial"], "toimija gave no reason (exit 4)");
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    let mut degraded = sessions_report();
    degraded["coverage"] =
        json!({"status": "degraded", "reason": "1 marker unreadable", "source": "scan"});
    workflow.says("toimija", &degraded.to_string(), 0);
    assert_eq!(
        workflow.reply("sessions")["view"]["partial"],
        "1 marker unreadable (exit 0)"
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
    // Cut to fit: the view is partial, and plugin run exits 4.
    assert!(
        reply["view"]["partial"]
            .as_str()
            .unwrap()
            .starts_with("Kajo shows the first rows only"),
        "{}",
        reply["view"]["partial"]
    );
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
    let (reply, rows) = workflow.run("sessions");
    assert_eq!(reply["view"]["partial"], "1 marker unreadable (exit 4)");
    assert_eq!(
        rows,
        [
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
    let reply = workflow.reply("sessions");
    let partial = reply["view"]["partial"].as_str().unwrap();
    assert!(
        partial.ends_with("rrr (exit 4)"),
        "{}",
        &partial[partial.len() - 20..]
    );
    assert!(partial.len() <= 8192);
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
            "kajo: Use a plugin ID of 1–80 lowercase ASCII letters, digits, dots or hyphens, starting with a letter or digit.\n",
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
        !data.join("plugins").exists(),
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
    let (reply, rows) = workflow.run("sessions");
    assert_eq!(reply["view"]["partial"], "1 marker unreadable (exit 0)");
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
fn the_workflow_plugin_says_why_a_tool_failed() {
    let workflow = Workflow::new();
    workflow.says("sykli", "", 2);
    workflow.says_on_stderr("sykli", "\nerror: not inside a git repository\n\n");
    // What a tool could not give leaves the view partial.
    let reply = workflow.reply("proof");
    assert!(
        reply["view"]["partial"]
            .as_str()
            .unwrap()
            .starts_with("sykli printed no JSON (exit 2)"),
        "{reply}"
    );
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
    assert_eq!(
        reply["view"]["partial"],
        "vessa could see only part of what it reports (exit 4); its messages come first."
    );
    let text = reply["view"]["text"].as_str().unwrap();
    assert!(
        text.starts_with("Local recorded usage, grouped by UTC day\nExit: 4\n\n"),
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
    assert!(reply["view"]["partial"].is_null());
    workflow.says("ohjaa", "Knowledge (ohjaa): build small.\n", 4);
    workflow.says_on_stderr("ohjaa", "ohjaa: 1 knowledge file could not be read\n");
    let reply = workflow.reply("briefing");
    assert_eq!(
        reply["view"]["partial"],
        "ohjaa could see only part of what it reports (exit 4); its messages come first."
    );
    assert_eq!(
        reply["view"]["text"],
        format!(
            "Worktree: {worktree}\nExit: 4\n\n\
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
    assert!(
        !data.join("plugins").exists(),
        "a reserved ID was registered"
    );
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
    let reply = workflow.reply("sessions");
    assert!(
        reply["view"]["partial"]
            .as_str()
            .unwrap()
            .starts_with("More on stderr than Kajo keeps"),
        "{}",
        reply["view"]["partial"]
    );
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

#[test]
fn a_manifest_kajo_cannot_use_is_named_and_skipped_until_removed() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let echo = echo_plugin(&scratch);
    let import = ["plugin", "import", echo.to_str().unwrap(), "--apply"];
    assert!(kajo(&data, &scratch.0, &import).status.success());
    let folder = data.join("plugins");
    let reserved = "That plugin ID is reserved by Kajo.";
    for (file, id, why) in [
        (
            "old.json.json",
            "old.json",
            "A plugin ID cannot end in .json: kajo plugin run reads that as a manifest file.",
        ),
        ("kajo.git.json", "kajo.git", reserved),
        ("kajo.workflow.json", "kajo.workflow", reserved),
        (
            "named.json",
            "other",
            "It declares the ID other; its file must be named other.json.",
        ),
    ] {
        // Written by hand, or by a tool's installer.
        let manifest = json!({"version": 1, "id": id, "label": "Mine", "executable": "/bin/cat",
                              "commands": [{"id": "show", "label": "Show"}]});
        fs::write(folder.join(file), manifest.to_string()).unwrap();
        let stem = file.strip_suffix(".json").unwrap();
        // Every other plugin still runs.
        let reply = stdout_json(&kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]));
        assert_eq!(reply["view"]["title"], "Echo", "{file}");
        // The list names it and says it is partial.
        let list = kajo(&data, &scratch.0, &["plugin", "list"]);
        assert_eq!(list.status.code(), Some(4), "{file}");
        // What it could read is listed; what it could not, named on stderr.
        assert_eq!(
            String::from_utf8_lossy(&list.stderr),
            format!("kajo: plugins/{file}: {why} Fix it, or remove it with kajo plugin remove {stem}.\n")
        );
        assert!(
            String::from_utf8_lossy(&list.stdout).contains("example.echo\tEcho\tyours\ton"),
            "{file}"
        );
        if id == "kajo.git" {
            // The bundled Git it collides with still runs, and keeps its switch.
            let checkout = scratch.worktree("checkout");
            let path = checkout.to_str().unwrap();
            let review = ["plugin", "run", "kajo.git", "review", "--worktree", path];
            let reply = stdout_json(&kajo(&data, &scratch.0, &review));
            assert_eq!(reply["view"]["title"], "Git: Review Worktree");
            assert!(kajo(&data, &scratch.0, &["plugin", "disable", "kajo.git"])
                .status
                .success());
        }
        assert!(
            kajo(&data, &scratch.0, &["plugin", "remove", stem])
                .status
                .success(),
            "{file}"
        );
        assert!(!folder.join(file).exists(), "{file}");
        if id == "kajo.git" {
            let switches = fs::read_to_string(data.join("disabled-plugins.json")).unwrap();
            assert!(
                switches.contains("kajo.git"),
                "removing the file switched Git on"
            );
            assert!(kajo(&data, &scratch.0, &["plugin", "enable", "kajo.git"])
                .status
                .success());
        }
    }
}

/// The repository root, found by walking up from the current folder.
fn repository_root() -> PathBuf {
    let cwd = std::env::current_dir().unwrap();
    cwd.ancestors()
        .find(|folder| folder.join("plugins/git.json").is_file())
        .unwrap_or_else(|| panic!("no repository above {}", cwd.display()))
        .to_path_buf()
}

/// `kajo` run from `directory` with `bin` first on PATH and a scratch HOME,
/// so only the tools a test gives are found.
fn kajo_with_tools(
    data: &Path,
    directory: &Path,
    bin: &Path,
    env: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kajo"));
    command
        .env("KAJO_DATA_DIR", data)
        .env("HOME", directory)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .current_dir(directory)
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().unwrap()
}

#[test]
fn a_command_is_offered_only_with_the_tools_it_requires_and_gets_their_paths() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let bin = private_folder(scratch.0.join("bin"));
    // Echoes its request as the view's text.
    let echo: Value =
        serde_json::from_str(&fs::read_to_string(echo_plugin(&scratch)).unwrap()).unwrap();
    let mut manifest = echo.clone();
    manifest["id"] = json!("example.tools");
    manifest["commands"] = json!([
        {"id": "show", "label": "Show", "requires": ["toolx"]},
        {"id": "plain", "label": "Plain"}
    ]);
    let path = scratch.0.join("tools.json");
    fs::write(&path, manifest.to_string()).unwrap();
    let run = |args: &[&str]| kajo_with_tools(&data, &scratch.0, &bin, &[], args);
    assert!(
        run(&["plugin", "import", path.to_str().unwrap(), "--apply"])
            .status
            .success()
    );
    // Without toolx, Show is not offered, and the list says why.
    let list = String::from_utf8(run(&["plugin", "list"]).stdout).unwrap();
    let line = list
        .lines()
        .find(|line| line.starts_with("example.tools\t"))
        .unwrap();
    assert_eq!(
        line,
        "example.tools\tEcho\tyours\ton\tcommands: Plain\tnot found: toolx"
    );
    let missing = run(&["plugin", "run", "example.tools", "show"]);
    assert_eq!(
        stderr_text(&missing),
        "kajo: Show needs toolx, which Kajo could not find.\n"
    );
    // With toolx on PATH, Show runs and its request names toolx's path.
    let tool = bin.join("toolx");
    fs::write(&tool, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let reply = stdout_json(&run(&["plugin", "run", "example.tools", "show"]));
    let request: Value = serde_json::from_str(reply["view"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(request["tools"], json!({"toolx": tool}));
    // A command that requires nothing gets no `tools`.
    let reply = stdout_json(&run(&["plugin", "run", "example.tools", "plain"]));
    let request: Value = serde_json::from_str(reply["view"]["text"].as_str().unwrap()).unwrap();
    assert!(request.get("tools").is_none(), "{request}");
}

#[test]
fn a_text_plugin_gets_its_commands_arguments_and_only_the_variables_it_names() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let bin = private_folder(scratch.0.join("bin"));
    let script = scratch.script(
        "say",
        "printf '%s|%s|%s\\n' \"$*\" \"${NAMED:-unset}\" \"${UNNAMED:-unset}\"\nexit \"${CODE:-0}\"\n",
    );
    let manifest = json!({"version": 1, "id": "example.say", "label": "Say", "executable": script,
                          "arguments": ["first"], "output": "text", "environment": ["NAMED", "CODE"],
                          "commands": [{"id": "show", "label": "Show", "arguments": ["second"]}]});
    let path = scratch.0.join("say.json");
    fs::write(&path, manifest.to_string()).unwrap();
    let env = [("NAMED", "named"), ("UNNAMED", "secret")];
    let run = |env: &[(&str, &str)]| {
        kajo_with_tools(
            &data,
            &scratch.0,
            &bin,
            env,
            &["plugin", "run", path.to_str().unwrap()],
        )
    };
    let reply = stdout_json(&run(&env));
    assert_eq!(reply["view"]["text"], "first second|named|unset\n");
    assert!(reply["view"]["partial"].is_null());
    // Exit 4 is a result in part: shown, marked partial, and plugin run
    // exits 4 too.
    let partial = run(&[("NAMED", "named"), ("CODE", "4")]);
    assert_eq!(partial.status.code(), Some(4));
    let reply = stdout_json(&partial);
    assert_eq!(reply["view"]["text"], "first second|named|unset\n");
    assert_eq!(
        reply["view"]["partial"],
        "Say gave a partial result (exit 4)."
    );
    // Any other failure is an error.
    let failed = run(&[("CODE", "3")]);
    assert!(stderr_text(&failed).starts_with("kajo: Say exited with exit status: 3"));
}

#[test]
fn a_plugin_switched_off_is_not_offered_until_switched_on() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let echo = echo_plugin(&scratch);
    let import = ["plugin", "import", echo.to_str().unwrap(), "--apply"];
    assert!(kajo(&data, &scratch.0, &import).status.success());
    for id in ["kajo.git", "example.echo"] {
        assert!(kajo(&data, &scratch.0, &["plugin", "disable", id])
            .status
            .success());
        let list = String::from_utf8(kajo(&data, &scratch.0, &["plugin", "list"]).stdout).unwrap();
        let line = list
            .lines()
            .find(|line| line.starts_with(&format!("{id}\t")))
            .unwrap();
        assert_eq!(line.split('\t').nth(3), Some("off"), "{line}");
        let off = kajo(&data, &scratch.0, &["plugin", "run", id]);
        assert_eq!(
            stderr_text(&off),
            format!(
                "kajo: {id} is off, or Kajo could not find what it needs. See kajo plugin list.\n"
            )
        );
        assert!(kajo(&data, &scratch.0, &["plugin", "enable", id])
            .status
            .success());
    }
    let reply = stdout_json(&kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]));
    assert_eq!(reply["view"]["title"], "Echo");
    // Removing a plugin forgets it was off: registered again, it is on.
    assert!(
        kajo(&data, &scratch.0, &["plugin", "disable", "example.echo"])
            .status
            .success()
    );
    assert!(
        kajo(&data, &scratch.0, &["plugin", "remove", "example.echo"])
            .status
            .success()
    );
    let switches = fs::read_to_string(data.join("disabled-plugins.json")).unwrap();
    assert!(!switches.contains("example.echo"), "{switches}");
    assert!(kajo(&data, &scratch.0, &import).status.success());
    let reply = stdout_json(&kajo(&data, &scratch.0, &["plugin", "run", "example.echo"]));
    assert_eq!(reply["view"]["title"], "Echo");
    for action in ["disable", "enable"] {
        let unknown = kajo(&data, &scratch.0, &["plugin", action, "example.none"]);
        assert_eq!(
            stderr_text(&unknown),
            "kajo: No plugin has the ID example.none.\n",
            "{action}"
        );
    }
}

#[test]
fn kajo_names_no_plugin_in_its_own_code() {
    let root = repository_root();
    // The bundled plugins' own programs, and tests, may name them.
    let own = [
        "git_workbench.rs",
        "git_plugin_main.rs",
        "workflow.rs",
        "workflow_plugin_main.rs",
        "tests.rs",
    ];
    let mut named = Vec::new();
    for folder in ["rust", "Sources"] {
        for entry in fs::read_dir(root.join(folder)).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            if own.contains(&name.as_str()) || name.ends_with("Probe.swift") {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            for id in ["kajo.git", "kajo.workflow"] {
                if text.contains(id) {
                    named.push(format!("{folder}/{name} names {id}"));
                }
            }
        }
    }
    assert!(named.is_empty(), "{named:#?}");
}

#[test]
fn a_bundled_plugins_program_is_found_only_beside_kajo() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let bin = private_folder(scratch.0.join("bin"));
    // A copy of Kajo with no bundled program beside it, and a kajo-git on
    // PATH that is not the one it came with.
    let app = private_folder(scratch.0.join("app"));
    fs::copy(env!("CARGO_BIN_EXE_kajo"), app.join("kajo")).unwrap();
    scratch.script("bin/kajo-git", "exit 0\n");
    let list = Command::new(app.join("kajo"))
        .env("KAJO_DATA_DIR", &data)
        .env("HOME", &scratch.0)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .args(["plugin", "list"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    let list = String::from_utf8(list.stdout).unwrap();
    let git = list
        .lines()
        .find(|line| line.starts_with("kajo.git\t"))
        .unwrap();
    assert_eq!(git, "kajo.git\tGit\tbundled\ton\tnot found: kajo-git");
}

#[test]
fn every_registration_shows_what_it_runs_and_can_be_found_again() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let import = |manifest: &Value| {
        let path = scratch.0.join("import.json");
        fs::write(&path, manifest.to_string()).unwrap();
        let preview = kajo(
            &data,
            &scratch.0,
            &["plugin", "import", path.to_str().unwrap()],
        );
        let applied = kajo(
            &data,
            &scratch.0,
            &["plugin", "import", path.to_str().unwrap(), "--apply"],
        );
        (preview, applied)
    };
    // The preview names every argument, tool and variable it would get.
    let manifest = json!({"version": 1, "id": "example.full", "label": "Full", "executable": "/bin/cat",
        "arguments": ["first"], "requires": ["git"], "environment": ["NAMED"],
        "commands": [{"id": "show", "label": "Show", "arguments": ["second"], "requires": ["sykli"], "pinned": true}]});
    let (preview, applied) = import(&manifest);
    let summary = String::from_utf8(preview.stdout).unwrap();
    for shown in [
        "Program found: /bin/cat",
        "[\"first\"]",
        "Requires: git",
        "Environment: NAMED",
        "[\"second\"]",
        "requires sykli",
        "Pinned",
    ] {
        assert!(summary.contains(shown), "{shown} missing from:\n{summary}");
    }
    assert!(applied.status.success());
    // An ID starting with a dot would be a hidden file Kajo never reads.
    let mut hidden = manifest.clone();
    hidden["id"] = json!(".hidden");
    let (preview, _) = import(&hidden);
    assert_eq!(
        stderr_text(&preview),
        "kajo: Use a plugin ID of 1–80 lowercase ASCII letters, digits, dots or hyphens, starting with a letter or digit.\n"
    );
    // A manifest Kajo could read is saved so it can read it again.
    let mut long = manifest.clone();
    long["id"] = json!("example.long");
    long["commands"] = (0..64)
        .map(|index| json!({"id": format!("c{index}"), "label": "L".repeat(150), "arguments": ["a".repeat(700)]}))
        .collect();
    let compact = long.to_string().len();
    assert!(compact < 64 * 1024, "{compact}");
    let (_, applied) = import(&long);
    if applied.status.success() {
        let list = kajo(&data, &scratch.0, &["plugin", "list"]);
        assert_eq!(
            list.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&list.stderr)
        );
    } else {
        assert_eq!(
            stderr_text(&applied),
            "kajo: Plugin manifest exceeds 64 KiB.\n"
        );
    }
}

#[test]
fn the_workflow_plugin_counts_its_partial_reason_when_fitting_rows() {
    let workflow = Workflow::new();
    let mut sessions = sessions_report();
    sessions["coverage"] =
        json!({"status": "degraded", "reason": "r".repeat(9000), "source": "scan"});
    let session = sessions["sessions"][0].clone();
    sessions["sessions"] = (0..1000)
        .map(|index| {
            let mut session = session.clone();
            session["intent"] = json!(format!("{index:04} {}", "i".repeat(1100)));
            session
        })
        .collect();
    workflow.says("toimija", &sessions.to_string(), 4);
    // Kajo read the reply, so the rows left room for the reason.
    let reply = workflow.reply("sessions");
    assert!(reply["view"]["partial"]
        .as_str()
        .unwrap()
        .ends_with("(exit 4)"));
    let rows = reply["view"]["rows"].as_array().unwrap();
    assert_eq!(rows.last().unwrap()["label"], "More rows");
}

#[test]
fn the_workflow_plugin_keeps_a_partial_sykli_report() {
    let workflow = Workflow::new();
    workflow.says("sykli", &branch_report(&["main", "feature"]).to_string(), 4);
    let (reply, rows) = workflow.run("proof");
    assert_eq!(
        reply["view"]["partial"],
        "sykli could see only part of the proof (exit 4)."
    );
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].1, "main");
    assert_eq!(
        mark_words(&reply["view"]["rows"][0])[0],
        "checked out/accent"
    );
}

#[test]
fn the_workflow_plugin_passes_only_the_settings_its_manifest_names() {
    let workflow = Workflow::new();
    workflow.reply("sessions");
    let seen = fs::read_to_string(workflow.scratch.0.join("tool-env")).unwrap();
    assert_eq!(seen, "/state|/xdg-data|unset\n");
}

#[test]
fn the_workflow_plugin_says_where_it_cut_a_long_warning() {
    let workflow = Workflow::new();
    let mut report = sessions_report();
    report["warnings"] = json!([{"message": "w".repeat(9000)}]);
    workflow.says("toimija", &report.to_string(), 0);
    let warning = workflow
        .rows_of(SESSIONS)
        .into_iter()
        .find(|row| row.1 == "Warning")
        .unwrap();
    assert!(
        warning.2.ends_with("w … [cut at 8 KiB]"),
        "{}",
        &warning.2[warning.2.len() - 30..]
    );
    assert!(warning.2.len() <= 8192);
}

#[test]
fn the_workflow_plugin_marks_a_failed_text_report_partial() {
    let workflow = Workflow::new();
    workflow.says("ohjaa", "", 1);
    workflow.says_on_stderr("ohjaa", "ohjaa: cannot read the knowledge\n");
    let output = workflow.kajo(&["plugin", "run", "kajo.workflow", "briefing"]);
    assert_eq!(output.status.code(), Some(4));
    let reply = stdout_json(&output);
    assert_eq!(
        reply["view"]["partial"],
        "ohjaa exited with 1; its messages come first."
    );
    assert!(reply["view"]["text"]
        .as_str()
        .unwrap()
        .contains("cannot read the knowledge"));
}

#[test]
fn kajo_stops_a_workflow_tool_and_what_it_started_at_the_deadline() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let bin = private_folder(scratch.0.join("bin"));
    let checkout = scratch.worktree("checkout");
    let pid_file = scratch.0.join("helper.pid");
    // Like a tool that starts Git and waits for it.
    scratch.script(
        "bin/toimija",
        &format!(
            "/bin/sleep 30 &\necho $! > '{}'\nwait\n",
            pid_file.display()
        ),
    );
    // The Workflow program with a short deadline.
    let manifest = json!({"version": 1, "id": "example.flow", "label": "Flow",
        "executable": env!("CARGO_BIN_EXE_kajo-workflow"),
        "commands": [{"id": "sessions", "label": "Sessions", "context": "worktree",
                      "requires": ["toimija"], "timeout_seconds": 1}]});
    let path = scratch.0.join("flow.json");
    fs::write(&path, manifest.to_string()).unwrap();
    let path = path.to_str().unwrap();
    let started = std::time::Instant::now();
    let run = kajo_with_tools(&data, &checkout, &bin, &[], &["plugin", "run", path]);
    assert!(!run.status.success(), "{run:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let helper: i32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Stopped: gone, or a zombie its new parent has yet to reap.
    let gone = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let state = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", &helper.to_string()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&state.stdout);
        state.trim().is_empty() || state.trim_start().starts_with('Z')
    });
    assert!(gone, "the tool's helper {helper} is still running");
}

#[test]
fn an_action_to_a_command_missing_its_tool_fails_alone() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let bin = private_folder(scratch.0.join("bin"));
    let plugin = scratch.script(
        "follow-plugin",
        r#"/bin/cat > /dev/null
echo '{"version":1,"view":{"title":"Rows","rows":[{"label":"Row","actions":[{"command":"follow","label":"Follow"}]}]}}'
"#,
    );
    let manifest = json!({"version": 1, "id": "example.follow", "label": "Follow", "executable": plugin,
        "commands": [{"id": "show", "label": "Show"},
                     {"id": "follow", "label": "Follow Up", "requires": ["toolx"]}]});
    let path = scratch.0.join("follow.json");
    fs::write(&path, manifest.to_string()).unwrap();
    let run = |args: &[&str]| kajo_with_tools(&data, &scratch.0, &bin, &[], args);
    assert!(
        run(&["plugin", "import", path.to_str().unwrap(), "--apply"])
            .status
            .success()
    );
    // Follow Up is not offered without its tool.
    let list = String::from_utf8(run(&["plugin", "list"]).stdout).unwrap();
    assert!(
        list.contains("example.follow\tFollow\tyours\ton\tcommands: Show\tnot found: toolx"),
        "{list}"
    );
    // The view that offers the action still shows.
    let reply = stdout_json(&run(&["plugin", "run", "example.follow", "show"]));
    assert_eq!(reply["view"]["rows"][0]["actions"][0]["command"], "follow");
    // Running the action says what is missing.
    let follow = run(&["plugin", "run", "example.follow", "follow"]);
    assert_eq!(
        stderr_text(&follow),
        "kajo: Follow Up needs toolx, which Kajo could not find.\n"
    );
}

#[test]
fn removing_a_plugin_again_clears_a_switch_left_behind() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let echo = echo_plugin(&scratch);
    let import = ["plugin", "import", echo.to_str().unwrap(), "--apply"];
    assert!(kajo(&data, &scratch.0, &import).status.success());
    assert!(
        kajo(&data, &scratch.0, &["plugin", "disable", "example.echo"])
            .status
            .success()
    );
    // As if removal deleted the file but could not save the switches.
    fs::remove_file(data.join("plugins/example.echo.json")).unwrap();
    assert!(
        kajo(&data, &scratch.0, &["plugin", "remove", "example.echo"])
            .status
            .success()
    );
    let switches = fs::read_to_string(data.join("disabled-plugins.json")).unwrap();
    assert!(!switches.contains("example.echo"), "{switches}");
    // Nothing left to remove now.
    let again = kajo(&data, &scratch.0, &["plugin", "remove", "example.echo"]);
    assert_eq!(stderr_text(&again), "kajo: No user plugin has that ID.\n");
}

#[test]
fn a_text_report_cut_to_fit_is_partial() {
    let workflow = Workflow::new();
    let lines: String = (0..4000)
        .map(|day| format!("day {day:05} · {}\n", "x".repeat(60)))
        .collect();
    workflow.says("vessa", &lines, 0);
    let output = workflow.kajo(&["plugin", "run", "kajo.workflow", "usage"]);
    assert_eq!(output.status.code(), Some(4));
    let reply = stdout_json(&output);
    assert_eq!(
        reply["view"]["partial"],
        "Kajo shows only part of vessa's output: more than 128 KiB."
    );
}

#[test]
fn plugin_run_without_a_command_runs_the_first_one_kajo_offers() {
    let scratch = Scratch::new();
    let data = private_folder(scratch.0.join("data"));
    let bin = private_folder(scratch.0.join("bin"));
    let checkout = scratch.worktree("checkout");
    // Only sykli: Toimija: Sessions, Workflow's first command, is not offered.
    let report = scratch.0.join("branches.json");
    fs::write(&report, branch_report(&["main"]).to_string()).unwrap();
    scratch.script("bin/sykli", &format!("/bin/cat '{}'\n", report.display()));
    let run = kajo_with_tools(
        &data,
        &checkout,
        &bin,
        &[],
        &["plugin", "run", "kajo.workflow"],
    );
    assert_eq!(stdout_json(&run)["view"]["title"], "Sykli: Proof Status");
}

#[test]
fn the_workflow_program_refuses_a_request_version_it_does_not_know() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_kajo-workflow"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"version": 2, "command": "usage", "worktree": null, "input": null,
                         "tools": {"vessa": "/usr/bin/false"}});
    std::io::Write::write_all(
        child.stdin.as_mut().unwrap(),
        request.to_string().as_bytes(),
    )
    .unwrap();
    drop(child.stdin.take());
    let output = child.wait_with_output().unwrap();
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["error"], "Unsupported Workflow plugin protocol.");
}
