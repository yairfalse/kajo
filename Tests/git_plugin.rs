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

/// The marks of a history row, as `text/tone` words.
fn marks(row: &Value) -> Vec<String> {
    row["marks"]
        .as_array()
        .map(|marks| {
            marks
                .iter()
                .map(|mark| {
                    format!(
                        "{}/{}",
                        mark["text"].as_str().unwrap(),
                        mark["tone"].as_str().unwrap()
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The row whose commit is `id`.
fn row_of<'a>(history: &'a Value, id: &str) -> &'a Value {
    history["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["actions"][0]["input"] == id.trim())
        .unwrap_or_else(|| panic!("no row for {id}: {history}"))
}

#[test]
fn history_shows_every_branch_and_worktree_and_marks_where_you_are() {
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
    let linked_tip = linked.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-qc", "topic"]);
    repo.git(&["commit", "--allow-empty", "-qm", "topic tip"]);
    let topic_tip = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["commit", "--allow-empty", "-qm", "main tip"]);
    let main_tip = repo.git(&["rev-parse", "HEAD"]);

    // From the linked worktree: its own head first, in column 0, and every
    // other branch beside it.
    let history = linked.run("history", Value::Null);
    let rows = history["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{history}");
    let here = row_of(&history, &linked_tip);
    assert_eq!(marks(here), ["HEAD/accent", "linked/accent"]);
    assert_eq!(here["graph"]["node"]["col"], 0, "{here}");
    assert_eq!(here["graph"]["node"]["tone"], 0, "{here}");
    // main is checked out in the other worktree, topic nowhere.
    assert_eq!(
        marks(row_of(&history, &main_tip)),
        [
            "main/plain".to_string(),
            format!(
                "worktree {}/plain",
                repo.0.file_name().unwrap().to_str().unwrap()
            )
        ]
    );
    assert_eq!(marks(row_of(&history, &topic_tip)), ["topic/plain"]);
    let text = history["text"].as_str().unwrap();
    assert!(text.contains("Branch: linked"), "{text}");
    assert!(text.contains("every local branch and worktree"), "{text}");
    assert!(
        !text.contains("newest first"),
        "topological order is not by date: {text}"
    );
    // Every row has a laid-out cell and no ASCII lanes.
    assert!(rows
        .iter()
        .all(|row| row.get("graph").is_some() && row.get("lanes").is_none()));
    // The other tips are not on HEAD's lane.
    assert_ne!(row_of(&history, &topic_tip)["graph"]["node"]["col"], 0);
    // From the main checkout, newer tips elsewhere come first, but the view
    // opens with this worktree's HEAD selected.
    let history = repo.run("history", Value::Null);
    let focus = history["focus"].as_u64().expect("a row to select first") as usize;
    assert_eq!(
        history["rows"][focus]["actions"][0]["input"],
        main_tip.trim()
    );
    linked.git(&["commit", "--allow-empty", "-qm", "newer elsewhere"]);
    let history = repo.run("history", Value::Null);
    let focus = history["focus"].as_u64().unwrap() as usize;
    assert!(focus > 0, "the newer linked commit comes first: {history}");
    assert_eq!(
        history["rows"][focus]["actions"][0]["input"],
        main_tip.trim()
    );
}

#[test]
fn a_remotes_head_alias_is_not_a_mark() {
    let repo = Repository::new();
    repo.git(&["commit", "--allow-empty", "-qm", "root"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    // A real remote branch whose name ends in HEAD is still a mark.
    repo.git(&["update-ref", "refs/remotes/origin/topic/HEAD", "HEAD"]);
    let history = repo.run("history", Value::Null);
    assert_eq!(
        marks(&history["rows"][0]),
        // In the order git decorates the commit.
        [
            "HEAD/accent",
            "main/accent",
            "origin/topic/HEAD/quiet",
            "origin/main/quiet"
        ]
    );
}

#[test]
fn history_loads_older_commits_on_request() {
    let repo = Repository::new();
    for index in 0..5 {
        repo.git(&["commit", "--allow-empty", "-qm", &format!("commit {index}")]);
    }
    let history = repo.run("history", json!({"limit": 2}));
    let rows = history["rows"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        3,
        "two commits and a row for the rest: {history}"
    );
    let more = &rows[2];
    assert_eq!(more["label"], "Show older commits");
    assert!(more.get("graph").is_none());
    assert_eq!(more["actions"][0]["command"], "history");
    assert_eq!(more["actions"][0]["input"], json!({"limit": 4}));
    assert!(history["text"]
        .as_str()
        .unwrap()
        .contains("First 2 commits"));
    // Asking for it shows them all, and no row for more.
    let all = repo.run("history", json!({"limit": 4}));
    assert_eq!(all["rows"].as_array().unwrap().len(), 5);
    assert_eq!(
        repo.run("history", Value::Null)["rows"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    // A limit outside 1–900 is refused, not guessed.
    for limit in [json!(0), json!(901), json!("ten")] {
        let error = repo.reply("history", json!({"limit": limit}))["error"].clone();
        assert_eq!(error, "Show between 1 and 900 commits.", "{limit}");
    }
}

#[test]
fn history_reaches_this_worktrees_head_past_busier_branches() {
    let repo = Repository::new();
    repo.git(&["commit", "--allow-empty", "-qm", "root"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    // A busier branch, newer than HEAD, with more commits than the window.
    repo.git(&["switch", "-qc", "busy"]);
    for index in 0..6 {
        repo.git(&["commit", "--allow-empty", "-qm", &format!("busy {index}")]);
    }
    repo.git(&["switch", "-q", "main"]);
    let history = repo.run("history", json!({"limit": 2}));
    let focus = history["focus"].as_u64().expect("HEAD is shown") as usize;
    assert_eq!(
        history["rows"][focus]["actions"][0]["input"],
        head.trim(),
        "{history}"
    );
    assert!(
        history["text"]
            .as_str()
            .unwrap()
            .contains("widened to reach this worktree's HEAD"),
        "{history}"
    );
    // A worktree on an unborn branch has no commit to show, and does no harm.
    let unborn = repo.0.join("unborn");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "--orphan",
        "-b",
        "empty",
        unborn.to_str().unwrap(),
    ]);
    let history = repo.run("history", Value::Null);
    assert_eq!(history["rows"].as_array().unwrap().len(), 7, "{history}");
}

/// 905 commits on a branch `busy` built on HEAD, so HEAD comes after them.
fn bury_head(repo: &Repository, head: &str) {
    let mut stream = String::new();
    for index in 1..=905 {
        let message = format!("busy {index}");
        stream.push_str(&format!(
            "commit refs/heads/busy\nmark :{index}\ncommitter Demo <demo@example.invalid> {} +0000\ndata {}\n{message}\n",
            1_900_000_000 + index,
            message.len()
        ));
        if index == 1 {
            stream.push_str(&format!("from {}\n", head.trim()));
        }
    }
    let mut import = Command::new("/usr/bin/git")
        .current_dir(&repo.0)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    import
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(import.wait().unwrap().success());
}

#[test]
fn a_buried_head_that_cannot_be_read_is_said_so_once() {
    let repo = Repository::new();
    repo.git(&["commit", "--allow-empty", "-qm", "root"]);
    // A HEAD whose record is larger than Kajo reads for one commit.
    let message = repo.0.join("message.txt");
    fs::write(&message, "y".repeat(70 * 1024)).unwrap();
    repo.git(&[
        "commit",
        "--allow-empty",
        "-q",
        "-F",
        message.to_str().unwrap(),
    ]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    bury_head(&repo, &head);
    let history = repo.run("history", Value::Null);
    let text = history["text"].as_str().unwrap();
    assert!(text.contains("could not be read"), "{text}");
    assert!(!text.contains("widened to reach"), "{text}");
    assert!(history.get("focus").is_none(), "{history}");
}

#[test]
fn history_shows_this_worktrees_head_last_when_it_is_past_every_window() {
    let repo = Repository::new();
    repo.git(&["commit", "--allow-empty", "-qm", "root"]);
    repo.git(&["commit", "--allow-empty", "-qm", "here"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    bury_head(&repo, &head);

    let history = repo.run("history", Value::Null);
    let rows = history["rows"].as_array().unwrap();
    let focus = history["focus"].as_u64().expect("HEAD is shown") as usize;
    assert_eq!(rows[focus]["actions"][0]["input"], head.trim());
    assert_eq!(focus, rows.len() - 1, "HEAD comes last");
    assert_eq!(rows.len(), 901, "900 commits and HEAD: {}", rows.len());
    // HEAD's child is not among the commits shown, so no line comes into
    // HEAD: the busy branch's line passes it, down to its parent outside
    // the view, and HEAD keeps column 0.
    let cell = &rows[focus]["graph"];
    assert_eq!(cell["node"]["col"], 0, "{cell}");
    assert!(cell.get("up").is_none(), "{cell}");
    assert!(!cell["pass"].as_array().unwrap().is_empty(), "{cell}");
    assert!(
        rows[focus]["detail"]
            .as_str()
            .unwrap()
            .contains("parent outside view"),
        "{}",
        rows[focus]
    );
    assert!(
        !history["text"]
            .as_str()
            .unwrap()
            .contains("widened to reach"),
        "HEAD was added, not reached: {}",
        history["text"]
    );
    assert!(
        history["text"].as_str().unwrap().contains("shown last"),
        "{}",
        history["text"]
    );
}

#[test]
fn history_cut_by_size_says_so_and_offers_no_older_commits() {
    let repo = Repository::new();
    // Six commits whose subjects together pass the 768 KiB Kajo reads. The
    // message goes through a file: Linux caps one argument at 128 KiB.
    let long = "x".repeat(200 * 1024);
    let message = repo.0.join("message.txt");
    for index in 0..6 {
        fs::write(&message, format!("{index} {long}")).unwrap();
        repo.git(&[
            "commit",
            "--allow-empty",
            "-q",
            "-F",
            message.to_str().unwrap(),
        ]);
    }
    let history = repo.run("history", Value::Null);
    let rows = history["rows"].as_array().unwrap();
    assert!(rows.len() < 6, "{}", rows.len());
    assert!(rows.iter().all(|row| row["label"] != "Show older commits"));
    assert!(history["partial"]
        .as_str()
        .unwrap()
        .contains("older commits are not shown"));
}

#[test]
fn a_very_wide_merge_narrows_its_graph_and_says_how_many_lanes_it_left_out() {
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
    assert_eq!(rows.len(), 86);
    assert_eq!(rows[0]["actions"][0]["input"], head.trim());
    let merge = &rows[0]["graph"];
    assert_eq!(merge["down"].as_array().unwrap().len(), 16, "{merge}");
    assert_eq!(merge["more"], 85 - 16, "{merge}");
    assert!(rows.iter().all(|row| row.get("graph").is_some()));
    assert!(!history["text"].as_str().unwrap().contains("too complex"));
}

#[test]
fn history_draws_a_merge_into_both_parents_and_detached_commit_ids() {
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
    // Detached: HEAD is marked, and the branches still at this commit.
    assert_eq!(marks(merge), ["HEAD/accent", "main/plain"]);
    let down = merge["graph"]["down"].as_array().expect("a laid-out cell");
    assert_eq!(down.len(), 2, "{merge}");
    assert_ne!(down[0]["col"], down[1]["col"]);
    assert_ne!(down[0]["tone"], down[1]["tone"]);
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

    for marked_without_home in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kajo"));
        command.env("KAJO_DATA_DIR", &directory);
        if marked_without_home {
            command.env_remove("HOME").env("CLAUDECODE", "kajo-fixture");
        }
        let result = command.arg("open").output().unwrap();
        assert!(!result.status.success());
        let error = String::from_utf8(result.stderr).unwrap();
        assert!(error.contains("Kajo is already using"), "{error}");
        assert!(error.contains(directory.to_str().unwrap()), "{error}");
    }
    // When HOME is explicitly malformed, the account fallback cannot
    // establish whether an override aliases the default profile.
    let result = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", &directory)
        .env("HOME", "relative")
        .env("CLAUDECODE", "kajo-fixture")
        .arg("open")
        .output()
        .unwrap();
    assert!(!result.status.success());
    let message = String::from_utf8(result.stderr).unwrap();
    assert!(message.contains("absolute home directory"), "{message}");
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
