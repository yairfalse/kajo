use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Repository(PathBuf);

impl Repository {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "kajo-git-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let repo = Self(path.canonicalize().unwrap());
        repo.git(&["init", "-q", "-b", "main"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let result = Command::new("/usr/bin/git")
            .current_dir(&self.0)
            .args([
                "-c",
                "user.name=Kajo",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }

    fn run(&self, command: &str, input: Value) -> Value {
        let reply = self.reply(command, input);
        assert!(reply.get("error").is_none(), "{reply}");
        reply["view"].clone()
    }

    fn reply(&self, command: &str, input: Value) -> Value {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kajo-git"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start bundled Git plugin");
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            json!({"version":1,"command":command,"worktree":self.0,"input":input})
        )
        .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

#[test]
fn unborn_worktree_stages_one_nested_file_and_rejects_filters() {
    let repo = Repository::new();
    fs::create_dir(repo.0.join("new")).unwrap();
    fs::write(repo.0.join("new/one"), "one").unwrap();
    fs::write(repo.0.join("new/two"), "two").unwrap();
    assert!(repo.run("history", Value::Null)["rows"]
        .as_array()
        .unwrap()
        .is_empty());
    let review = repo.run("review", Value::Null);
    let first = review["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["label"] == "new/one")
        .unwrap();
    let stage = &first["actions"][1];
    let staged = repo.run("stage", stage["input"].clone());
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "new/one\n");
    fs::write(repo.0.join("new/one"), "working version").unwrap();
    let unstage = &staged["rows"][0]["actions"][1];
    repo.run("unstage", unstage["input"].clone());
    assert!(repo.git(&["diff", "--cached", "--name-only"]).is_empty());
    assert_eq!(
        fs::read_to_string(repo.0.join("new/one")).unwrap(),
        "working version"
    );
    fs::write(repo.0.join(".gitattributes"), "new/one filter=driver\n").unwrap();
    assert!(repo.reply("stage", stage["input"].clone())["error"]
        .as_str()
        .unwrap()
        .contains("uses a Git filter"));
    repo.git(&["config", "filter.driver.clean", "false"]);
    assert!(repo.reply("review", Value::Null)["error"]
        .as_str()
        .unwrap()
        .contains("external Git filters"));
}

#[test]
fn history_starts_at_the_linked_worktrees_own_head() {
    let repo = Repository::new();
    repo.git(&["commit", "--allow-empty", "-qm", "common ancestor"]);
    let linked_path = repo.0.join("linked checkout");
    repo.git(&[
        "worktree",
        "add",
        "-qb",
        "linked",
        linked_path.to_str().unwrap(),
    ]);
    let linked = Repository(linked_path);
    linked.git(&["commit", "--allow-empty", "-qm", "linked tip"]);
    let head = linked.git(&["rev-parse", "HEAD"]);
    repo.git(&["commit", "--allow-empty", "-qm", "unrelated main tip"]);

    let history = linked.run("history", Value::Null);
    let rows = history["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{history}");
    assert_eq!(rows[0]["actions"][0]["input"], head.trim());
    assert!(history["text"].as_str().unwrap().contains("Branch: linked"));
}

#[test]
fn history_keeps_commit_actions_when_git_lanes_exceed_the_wire_limit() {
    let repo = Repository::new();
    let tree = repo.git(&["mktree"]);
    let tree = tree.trim();
    let parents: Vec<_> = (0..85)
        .map(|i| repo.git(&["commit-tree", tree, "-m", &format!("Parent {i}")]))
        .collect();
    let mut args = vec!["commit-tree", tree, "-m", "Wide merge"];
    for parent in &parents {
        args.extend(["-p", parent.trim()]);
    }
    let head = repo.git(&args);
    repo.git(&["update-ref", "HEAD", head.trim()]);

    let history = repo.run("history", Value::Null);
    let rows = history["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 80);
    assert_eq!(rows[0]["actions"][0]["input"], head.trim());
    assert!(rows.iter().all(|row| row.get("lanes").is_none()));
    assert!(history["text"].as_str().unwrap().contains("too complex"));
}

#[test]
fn history_uses_real_merge_connectors_and_detached_commit_ids() {
    let repo = Repository::new();
    repo.git(&["commit", "--allow-empty", "-qm", "root"]);
    repo.git(&["switch", "-qc", "topic"]);
    repo.git(&["commit", "--allow-empty", "-qm", "topic"]);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["commit", "--allow-empty", "-qm", "main"]);
    repo.git(&["merge", "--no-ff", "-qm", "merge", "topic"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let parents = repo.git(&["show", "-s", "--format=%P", "HEAD"]);
    repo.git(&["switch", "-q", "--detach", "HEAD"]);
    let history = repo.run("history", Value::Null);
    let merge = &history["rows"][0];
    assert_eq!(merge["actions"][0]["input"], head.trim());
    assert!(merge["label"].as_str().unwrap().contains("merge"));
    assert!(!merge["label"].as_str().unwrap().contains('●'));
    let lanes = merge["lanes"].as_array().expect("native graph data");
    assert!(lanes
        .iter()
        .any(|line| line.as_str().unwrap().contains('\\')));
    for parent in parents.split_ascii_whitespace() {
        assert!(merge["detail"].as_str().unwrap().contains(&parent[..12]));
    }
    assert!(repo.run("review", Value::Null)["text"]
        .as_str()
        .unwrap()
        .contains("(detached)"));
}

#[test]
fn independent_manifest_runs_without_git_context_and_can_be_cancelled() {
    use kajo::plugin::{self, Context, Manifest, PluginCommand};
    use std::{
        thread,
        time::{Duration, Instant},
    };

    let repo = Repository::new();
    let source = repo.0.join("provider.rs");
    let executable = repo.0.join("provider");
    fs::write(&source, r#"
use std::io::Read;
fn main() {
    let mut request = String::new();
    std::io::stdin().read_to_string(&mut request).unwrap();
    assert!(request.contains("\"worktree\":null"));
    if request.contains("\"command\":\"slow\"") {
        std::fs::write(std::env::current_exe().unwrap().with_extension("started"), "started").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
    println!("{{\"version\":1,\"view\":{{\"title\":\"Independent tool\",\"text\":\"Provider reply\"}}}}");
}

"#).unwrap();
    let compilation = Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .output()
        .unwrap();
    assert!(
        compilation.status.success(),
        "{}",
        String::from_utf8_lossy(&compilation.stderr)
    );
    let manifest = Manifest {
        version: 1,
        id: "test.independent".into(),
        label: "Independent provider".into(),
        executable: executable.clone(),
        arguments: vec![],
        output: plugin::OutputFormat::Json,
        requires: vec![],
        environment: vec![],
        commands: ["show", "slow"]
            .into_iter()
            .map(|id| PluginCommand {
                id: id.into(),
                label: id.into(),
                context: Context::None,
                hidden: false,
                confirm: false,
                timeout_seconds: None,
                arguments: vec![],
                requires: vec![],
                pinned: false,
            })
            .collect(),
    };
    fs::create_dir(repo.0.join("plugins")).unwrap();
    fs::write(
        repo.0.join("plugins/test.independent.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    // No bundled program sits beside this "Kajo": only the registration loads.
    let providers = plugin::load(&repo.0, &repo.0.join("missing"))
        .unwrap()
        .plugins;
    assert_eq!(
        providers[0]
            .invoke("show", Some("/irrelevant"), Value::Null, false, "show-test")
            .unwrap()
            .text,
        "Provider reply"
    );
    let provider = providers[0].clone();
    let worker =
        thread::spawn(move || provider.invoke("slow", None, Value::Null, false, "cancel-test"));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !executable.with_extension("started").exists() {
        assert!(Instant::now() < deadline, "Provider did not start");
        thread::sleep(Duration::from_millis(10));
    }
    plugin::cancel("cancel-test");
    assert!(worker
        .join()
        .unwrap()
        .unwrap_err()
        .to_string()
        .contains("cancelled"));
    assert!(
        Instant::now() < deadline,
        "Cancellation waited for the plugin deadline"
    );
}

impl Drop for Repository {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[cfg(target_os = "macos")]
#[test]
fn cli_open_refuses_a_running_isolated_workshop() {
    use std::{
        fs::OpenOptions,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    let repo = Repository::new();
    let directory = repo.0.join("workshop");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let lock = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(directory.join("socket.lock"))
        .unwrap();
    lock.lock().unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", &directory)
        .arg("open")
        .output()
        .unwrap();
    assert!(!result.status.success());
    let error = String::from_utf8(result.stderr).unwrap();
    assert!(error.contains("Kajo is already using"), "{error}");
    assert!(error.contains(directory.to_str().unwrap()), "{error}");
}

#[test]
fn cli_registers_ordinary_commands_without_a_json_adapter() {
    use std::os::unix::fs::DirBuilderExt;
    let repo = Repository::new();
    let directory = repo.0.join("settings");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_DATA_DIR", &directory)
            .args(args)
            .output()
            .unwrap()
    };
    // Your plugins as `kajo plugin list` shows them: ID and name.
    let list = || {
        let result = cli(&["plugin", "list"]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout)
            .unwrap()
            .lines()
            .filter(|line| line.split('\t').nth(2) == Some("yours"))
            .map(|line| line.split('\t').take(2).collect::<Vec<_>>().join("\t") + "\n")
            .collect::<String>()
    };
    let config = directory.join("plugins");
    assert_eq!(list(), "");
    assert!(!config.exists(), "listing should not write configuration");

    let add = [
        "plugin",
        "add",
        "example.selection",
        "Selected text",
        "--selection",
        "--",
        "/bin/cat",
    ];
    let added = cli(&add);
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    assert!(
        !cli(&add).status.success(),
        "Registration silently overwrote a provider"
    );
    let providers = kajo::plugin::load(&directory, &repo.0.join("no-bundle"))
        .unwrap()
        .plugins;
    let input = "literal $HOME and spaces\n";
    let view = providers[0]
        .invoke("run", None, json!(input), false, "text-provider-cli")
        .unwrap();
    assert_eq!(view.text, input);
    let added = cli(&[
        "plugin",
        "add",
        "example.status",
        "Short Git status",
        "--worktree",
        "--",
        "/usr/bin/git",
        "status",
        "--short",
    ]);
    assert!(added.status.success());
    let files = || {
        let mut names: Vec<_> = fs::read_dir(&config)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before_list = files();
    assert_eq!(
        list(),
        "example.selection\tSelected text\nexample.status\tShort Git status\n"
    );
    assert_eq!(files(), before_list, "listing changed the plugins folder");
    let providers = kajo::plugin::load(&directory, &repo.0.join("no-bundle"))
        .unwrap()
        .plugins;
    let status = providers[1]
        .invoke(
            "run",
            repo.0.to_str(),
            Value::Null,
            false,
            "text-command-worktree",
        )
        .unwrap();
    assert_eq!(status.text, repo.git(&["status", "--short"]));
    assert!(cli(&["plugin", "remove", "example.selection"])
        .status
        .success());
    assert_eq!(list(), "example.status\tShort Git status\n");
    let remaining = kajo::plugin::load(&directory, &repo.0.join("no-bundle"))
        .unwrap()
        .plugins;
    assert_eq!(
        remaining
            .iter()
            .map(|manifest| manifest.id.as_str())
            .collect::<Vec<_>>(),
        ["example.status"]
    );
    // A broken manifest is named and skipped: the list is partial, exit 4.
    fs::write(config.join("example.status.json"), "{").unwrap();
    let invalid = cli(&["plugin", "list"]);
    assert_eq!(invalid.status.code(), Some(4), "{invalid:?}");
    let said = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        said.starts_with("kajo: plugins/example.status.json: "),
        "{said}"
    );
    assert!(
        said.contains("remove it with kajo plugin remove example.status"),
        "{said}"
    );
    assert!(!String::from_utf8_lossy(&invalid.stdout).contains("example.status"));
}

#[test]
fn manifest_import_previews_without_running_or_overwriting() {
    let repo = Repository::new();
    let data = repo.0.join("data");
    let path = repo.0.join("provider.json");
    let marker = repo.0.join("ran");
    let manifest = json!({
        "version": 1, "id": "example.preview", "label": "Example preview",
        "executable": "/usr/bin/touch", "arguments": [marker], "output": "text",
        "commands": [{"id": "show", "label": "Show preview", "context": "selection", "confirm": true}]
    });
    fs::write(&path, manifest.to_string()).unwrap();
    let import = |apply: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kajo"));
        command
            .env("KAJO_DATA_DIR", &data)
            .args(["plugin", "import"])
            .arg(&path);
        if apply {
            command.arg("--apply");
        }
        command.output().unwrap()
    };
    let preview = import(false);
    assert!(preview.status.success(), "{preview:?}");
    let summary = String::from_utf8(preview.stdout).unwrap();
    assert!(summary.contains("Show preview") && summary.contains("Terminal selection"));
    let config = data.join("plugins/example.preview.json");
    assert!(!config.exists() && !marker.exists());
    assert!(import(true).status.success());
    let original = fs::read(&config).unwrap();
    assert!(!marker.exists());
    assert!(!import(true).status.success());
    let mut invalid = manifest;
    invalid["executable"] = json!("/no/such/executable");
    fs::write(&path, invalid.to_string()).unwrap();
    assert!(!import(false).status.success());
    assert_eq!(fs::read(&config).unwrap(), original);
}

#[test]
fn public_plugin_keeps_index_worktree_and_commit_views_distinct() {
    let repo = Repository::new();
    let path = ":(glob)*.txt";
    fs::write(repo.0.join(path), "original\n").unwrap();
    repo.git(&["--literal-pathspecs", "add", "--", path]);
    repo.git(&["commit", "-qm", "baseline"]);
    fs::write(repo.0.join(path), "index only\n").unwrap();
    repo.git(&["--literal-pathspecs", "add", "--", path]);
    fs::write(repo.0.join(path), "worktree only\n").unwrap();
    fs::write(repo.0.join("other.txt"), "do not stage\n").unwrap();
    let view = repo.run("review", Value::Null);
    let rows = view["rows"].as_array().unwrap();
    for (side, expected, forbidden) in [
        ("Staged", "+index only", "+worktree only"),
        ("Unstaged", "+worktree only", "+index only"),
    ] {
        let row = rows
            .iter()
            .find(|r| r["group"] == side && r["label"] == path)
            .unwrap();
        let action = &row["actions"][0];
        let diff = repo.run(action["command"].as_str().unwrap(), action["input"].clone());
        let patch = diff["text"].as_str().unwrap();
        assert!(
            patch.contains(expected) && !patch.contains(forbidden),
            "{patch}"
        );
    }
    let stage = rows.iter().find(|r| r["group"] == "Unstaged").unwrap()["actions"][1].clone();
    repo.run(stage["command"].as_str().unwrap(), stage["input"].clone());
    assert_eq!(
        repo.git(&["diff", "--cached", "--name-only"]),
        format!("{path}\n")
    );
    let view = repo.run("review", Value::Null);
    let row = view["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["group"] == "Staged")
        .unwrap();
    let unstage = &row["actions"][1];
    repo.run(
        unstage["command"].as_str().unwrap(),
        unstage["input"].clone(),
    );
    assert!(repo.git(&["diff", "--cached", "--name-only"]).is_empty());
    assert_eq!(
        fs::read_to_string(repo.0.join(path)).unwrap(),
        "worktree only\n"
    );
    let history = repo.run("history", Value::Null);
    let action = &history["rows"][0]["actions"][0];
    let detail = repo.run(action["command"].as_str().unwrap(), action["input"].clone());
    assert!(detail["text"].as_str().unwrap().contains("baseline"));
}
