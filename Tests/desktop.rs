#![cfg(target_os = "linux")]

use kajo::{context, Workspace};
use std::{
    fs::{self, DirBuilder},
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct App(Child);

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn git(path: &Path, args: &[&str]) -> String {
    let result = Command::new("/usr/bin/git")
        .args(["-c", "core.hooksPath=/dev/null", "-C"])
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "Git: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn publish(directory: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut process = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", directory)
        .env_remove(kajo::PANE_TOKEN_ENV)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process.stdin.take().unwrap().write_all(input).unwrap();
    process.wait_with_output().unwrap()
}

fn require_success(output: Output, kind: &str) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("Opened {kind} in Kajo.\n")
    );
}

#[test]
fn direct_marked_launch_refuses_before_gtk_registration_or_display_setup() {
    // Where `make` put the terminal engine: Cargo's own copy of the app does not know.
    let engine = std::env::var_os("LD_LIBRARY_PATH").map(|path| ("LD_LIBRARY_PATH", path));
    let output = Command::new(env!("CARGO_BIN_EXE_kajo-desktop"))
        .env_clear()
        .envs(engine)
        .env("GDK_BACKEND", "x11")
        .env("CLAUDECODE", "private-test-value")
        .output()
        .unwrap();
    let message = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{message}");
    assert!(message.contains("CLAUDECODE is set"), "{message}");
    assert!(!message.contains("private-test-value"));
}

#[test]
fn marked_terminal_launch_with_a_display_exits_without_waiting_for_a_dialog() {
    use std::io::IsTerminal;

    // Keep the test display available: with no display GTK would decline
    // to show the dialog even if terminal detection were broken.
    let terminal = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/ptmx")
        .unwrap();
    assert!(terminal.is_terminal());
    let root = std::env::temp_dir().join(format!("kajo-refusal-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let log = fixture.0.join("error");
    let mut command = Command::new(env!("CARGO_BIN_EXE_kajo-desktop"));
    // Resolve the compositor socket before isolating Kajo's runtime.
    // Relative display names are interpreted under XDG_RUNTIME_DIR.
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        let display = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
        command.env("WAYLAND_DISPLAY", PathBuf::from(runtime).join(display));
    }
    let mut app = App(command
        .env_remove("KAJO_DATA_DIR")
        .env("CLAUDECODE", "kajo-fixture")
        .env("XDG_DATA_HOME", &fixture.0)
        .env("XDG_RUNTIME_DIR", &fixture.0)
        .env("ZDOTDIR", &fixture.0)
        .stdout(Stdio::null())
        .stderr(fs::File::create(&log).unwrap())
        .stdin(terminal)
        .spawn()
        .unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.0.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "Refusal waited for a dialog");
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(app.0.wait().unwrap().code(), Some(1));
    assert!(fs::read_to_string(log)
        .unwrap()
        .contains("CLAUDECODE is set"));
    assert!(!fixture.0.join("kajo").exists());
}

#[test]
fn desktop_accepts_publications_then_restores_workspace() {
    let root = std::env::temp_dir().join(format!("kajo-desktop-test-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let repo = fixture.0.join("a real worktree");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("local.txt"), "Evidence\n").unwrap();
    git(&repo, &["add", "local.txt"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Kajo",
            "-c",
            "user.email=kajo@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "Smoke test",
        ],
    );
    let oid = git(&repo, &["rev-parse", "HEAD"]);
    let mut workspace = Workspace::default();
    let id = workspace.add_project("Workshop").unwrap();
    workspace.add_worktree(&id, &repo).unwrap();
    let workspace_file = fixture.0.join("workspace.json");
    workspace.save(&workspace_file).unwrap();
    let saved = publish(
        &fixture.0,
        &[
            "result",
            "save",
            "local.txt:1",
            "Test diagnostic",
            repo.to_str().unwrap(),
        ],
        b"",
    );
    assert!(saved.status.success(), "{saved:?}");
    let reference = String::from_utf8(saved.stdout).unwrap();
    fs::write(repo.join("local.txt"), "Updated after saving\n").unwrap();
    fs::write(
        fixture.0.join(".zshrc"),
        r#"if [[ -t 0 && -t 1 ]]; then
    [[ $CLAUDECODE == kajo-fixture ]] && print -r -- inherited > "$KAJO_DATA_DIR/agent-marker"
    print -r -- '{"source":"real-pty"}' | "$KAJO_TEST_CLI" view json &&
        (cd -- "$KAJO_TEST_REVIEW_TARGET" && "$KAJO_TEST_CLI" review 'Two checks passed' "$KAJO_TEST_REVIEW_REF") &&
        print -r -- "$PWD" > "$KAJO_DATA_DIR/return-ready"
fi
"#,
    )
    .unwrap();

    for run in 1..=2 {
        let marker = fixture.0.join("agent-marker");
        let ready = fixture.0.join("return-ready");
        if ready.exists() {
            fs::remove_file(&ready).unwrap();
        }
        let mut app = App(Command::new(env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_DATA_DIR", &fixture.0)
            .env("XDG_DATA_HOME", "/dev/null")
            .env("CLAUDECODE", "kajo-fixture")
            .env("SHELL", "/usr/bin/zsh")
            .env("ZDOTDIR", &fixture.0)
            .env("KAJO_TEST_CLI", env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_TEST_REVIEW_TARGET", &repo)
            .env("KAJO_TEST_REVIEW_REF", reference.trim())
            .spawn()
            .unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if fixture.0.join("socket").exists() {
                let output = publish(&fixture.0, &["view", "json"], br#"{"runs":[1,2]}"#);
                if output.status.success() {
                    break;
                }
            }
            assert!(
                app.0.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "GTK app exited or did not acknowledge a real publication"
            );
            thread::sleep(Duration::from_millis(25));
        }
        let invalid = publish(&fixture.0, &["view", "json"], b"{");
        assert_eq!(invalid.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("line 1"));
        let mut duplicate = App(Command::new(env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_DATA_DIR", &fixture.0)
            .arg("open")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        let rejected = loop {
            if let Some(status) = duplicate.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "A second launch kept running on the same profile"
            );
            thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(rejected.code(), Some(1));
        let error = std::io::read_to_string(duplicate.0.stderr.take().unwrap()).unwrap();
        assert!(error.contains("already running"), "{error}");
        require_success(
            publish(
                &fixture.0,
                &["inspect", "commit", &oid[..8], repo.to_str().unwrap()],
                b"",
            ),
            "commit",
        );
        require_success(
            publish(
                &fixture.0,
                &["inspect", "path", "local.txt", repo.to_str().unwrap()],
                b"",
            ),
            "path",
        );
        // Save once; reopen the same reference even after the app restarts.
        require_success(
            publish(&fixture.0, &["result", "open", reference.trim()], b""),
            "saved result",
        );
        let repo_snapshot =
            context::snapshot(&fixture.0, repo.canonicalize().unwrap().to_str().unwrap()).unwrap();
        assert_eq!(
            repo_snapshot.records.len(),
            1,
            "opening a result must not publish it again"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let directory = loop {
            if let Ok(value) = fs::read_to_string(&ready) {
                if !value.trim().is_empty() {
                    break value.trim().to_owned();
                }
            }
            assert!(
                Instant::now() < deadline,
                "The real shell did not publish to Return"
            );
            thread::sleep(Duration::from_millis(25));
        };
        assert_eq!(fs::read_to_string(&marker).unwrap(), "inherited\n");
        fs::remove_file(marker).unwrap();
        let returned = context::snapshot(&fixture.0, &directory).unwrap();
        assert_eq!(
            returned.records.len(),
            run * 2,
            "Only matching live panes should file results"
        );
        assert_eq!(
            returned
                .records
                .iter()
                .filter(|record| record.outstanding)
                .count(),
            run,
            "Requests from the previous launch must remain outstanding"
        );
        let review = returned
            .records
            .iter()
            .find(|record| record.review.is_some())
            .unwrap();
        assert_eq!(review.text, "Two checks passed");
        assert!(review.source.is_some());
        let handoff = review.review.as_ref().unwrap();
        assert_eq!(Path::new(&handoff.worktree), repo.canonicalize().unwrap());
        let saved = context::review_view(
            &fixture.0,
            &directory,
            review.id,
            context::ReviewAction::Diagnostic,
        )
        .unwrap();
        assert!(saved.text.contains("Evidence") && !saved.text.contains("Updated after saving"));
        let diff = context::review_view(
            &fixture.0,
            &directory,
            review.id,
            context::ReviewAction::Diff,
        )
        .unwrap();
        assert!(diff.text.contains("+Updated after saving") && diff.text.contains("-Evidence"));
        let item = returned
            .records
            .iter()
            .find(|record| record.has_evidence)
            .unwrap();
        let view = context::evidence(&fixture.0, &directory, item.id).unwrap();
        let tree = view.tree.unwrap();
        assert_eq!(tree.children.len(), 1);
        assert_eq!(tree.children[0].key, "source");
        assert_eq!(tree.children[0].value, "real-pty");
    }
    assert_eq!(
        Workspace::load(&workspace_file).unwrap().projects[0].repositories,
        [repo.to_str().unwrap()]
    );
}
