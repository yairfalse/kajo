#![cfg(target_os = "linux")]

use kajo::Workspace;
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

    for _ in 0..2 {
        let mut app = App(Command::new(env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_DATA_DIR", &fixture.0)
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
    }
    assert_eq!(
        Workspace::load(&workspace_file).unwrap().projects[0].repositories,
        [repo.to_str().unwrap()]
    );
}
