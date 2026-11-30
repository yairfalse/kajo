use crate::{
    agent_context, inspect,
    transport::{self, Server},
    worktree_changes, AgentTool, Request, Selection, Workspace, VERSION,
};
use std::{
    fs::{self, DirBuilder},
    io::Write,
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

#[test]
fn file_reference_reads_only_bounded_text_inside_its_worktree() {
    use crate::workbench::preview_file;
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let tree = fixture.0.join("worktree");
    fs::create_dir(&tree).unwrap();
    let text = tree.join("code.txt");
    fs::write(&text, "first\nsecond\nthird\n").unwrap();
    let view = preview_file(&tree, Some("code.txt:2")).unwrap();
    assert!(view.title.ends_with("code.txt:2") && view.text.contains(">     2  second"));
    let diagnostic = preview_file(&tree, Some("code.txt:2:4")).unwrap();
    assert!(
        diagnostic.title.ends_with("code.txt:2:4") && diagnostic.text.contains(">     2  second")
    );
    assert!(preview_file(&tree, Some("code.txt:2:0")).is_err());
    assert!(preview_file(&tree, Some("code.txt:900")).is_err());
    fs::write(fixture.0.join("outside"), "do not preview").unwrap();
    symlink(fixture.0.join("outside"), tree.join("link")).unwrap();
    assert!(preview_file(&tree, Some("link")).is_err());
    assert!(preview_file(&tree, Some("../outside")).is_err());
    fs::write(tree.join("binary"), [0, 1]).unwrap();
    assert!(preview_file(&tree, Some("binary")).is_err());
    fs::write(tree.join("large"), vec![b'x'; 128 * 1024 + 1]).unwrap();
    assert!(preview_file(&tree, Some("large")).is_err());
    assert_eq!(
        preview_file(&text, None).unwrap().text,
        "first\nsecond\nthird\n"
    );
}

#[test]
fn workbench_tool_preserves_nonzero_exit_and_explicit_worktree() {
    use crate::workbench::ToolView;
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    assert!(Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&fixture.0)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let command = fixture.0.join("sykli");
    symlink("/usr/bin/false", &command).unwrap();
    let view = ToolView::Sykli.read(&command, &fixture.0).unwrap();
    assert_eq!(view.title, "sykli status");
    assert!(view.text.contains("Exit: 1") && view.text.contains("Worktree: "));
    assert!(ToolView::Vessa.read(&command, &fixture.0).is_err());
}

#[test]
fn failed_toimija_lookup_does_not_report_an_empty_complete_roster() {
    use crate::workbench::work_sessions;
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    assert!(Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&fixture.0)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let command = fixture.0.join("toimija");
    symlink("/usr/bin/false", &command).unwrap();
    let report = work_sessions(
        &command,
        &[
            fixture.0.to_string_lossy().into_owned(),
            fixture.0.join("missing").to_string_lossy().into_owned(),
        ],
    )
    .unwrap();
    assert!(report.partial && report.sessions.is_empty());
    assert_eq!(report.notices.len(), 2);
    assert!(report.notices[0].contains("Toimija exited with 1"));
    assert!(report.notices[1].contains("/missing:"));
}

#[test]
fn agent_launch_and_review_use_the_verified_worktree() {
    let fixture = Fixture::new();
    let repo = fixture.0.join("worktree with spaces");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .args(["-c", "core.hooksPath=/dev/null", "-C"])
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-qb", "testing"]);
    fs::write(repo.join("checked.txt"), b"base\n").unwrap();
    git(&["add", "checked.txt"]);
    git(&[
        "-c",
        "user.name=Kajo",
        "-c",
        "user.email=kajo@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "fixture",
    ]);
    fs::write(repo.join("checked.txt"), b"staged\n").unwrap();
    git(&["add", "checked.txt"]);
    fs::write(repo.join("checked.txt"), b"working\n").unwrap();
    fs::write(repo.join("untracked.txt"), b"not retained by Kajo\n").unwrap();
    let context = agent_context(&repo).unwrap();
    assert_eq!(context.branch, "testing");
    assert_eq!(
        context.worktree,
        repo.canonicalize().unwrap().to_str().unwrap()
    );
    let prompt = "--review $(literal)\nPreserve the second line.";
    let args = AgentTool::Codex.launch_args(&context, prompt).unwrap();
    assert_eq!(
        args,
        [
            "toimija".into(),
            "run".into(),
            format!("--scope={}", context.worktree),
            "--intent=--review $(literal)".into(),
            format!("--task={prompt}"),
            "--".into(),
            "codex".into(),
        ]
    );
    assert!(AgentTool::Claude.launch_args(&context, " ").is_err());
    assert!(AgentTool::Claude
        .launch_args(&context, &"x".repeat(4097))
        .is_err());
    let changes = worktree_changes(&repo).unwrap();
    assert!(changes.text.contains("+staged") && changes.text.contains("+working"));
    assert!(
        changes.text.contains("?? untracked.txt") && !changes.text.contains("not retained by Kajo")
    );
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        let path = PathBuf::from("/tmp").join(format!(
            "kajo-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn persists_project_identity_and_rejects_corruption() {
    let fixture = Fixture::new();
    let path = fixture.0.join("workspace.json");
    let mut workspace = Workspace::load(&path).unwrap();
    assert!(workspace.add_project("   ").is_err());
    let id = workspace.add_project(" workshop ").unwrap();
    workspace.save(&path).unwrap();
    let loaded = Workspace::load(&path).unwrap();
    assert_eq!(loaded.projects[0].id, id);
    assert_eq!(loaded.projects[0].name, "workshop");
    fs::write(&path, br#"{ "version": 2, "projects": [] }"#).unwrap();
    assert!(Workspace::load(&path).is_err());
    fs::write(&path, b"{").unwrap();
    assert!(Workspace::load(&path).is_err());
}

#[test]
fn unavailable_paths_and_invalid_json_fail_without_default_data() {
    let result = inspect(&Request::new(
        Selection::Json,
        r#"{"payload":[42,true,null]}"#.into(),
        None,
    ))
    .unwrap();
    let root = result.tree.unwrap();
    assert_eq!(
        root.children[0]
            .children
            .iter()
            .map(|child| child.value.as_str())
            .collect::<Vec<_>>(),
        ["42", "true", "null"]
    );
    let integer = "123456789012345678901234567890";
    assert_eq!(
        inspect(&Request::new(Selection::Json, integer.into(), None))
            .unwrap()
            .tree
            .unwrap()
            .value,
        integer
    );
    let object = inspect(&Request::new(
        Selection::Json,
        r#"{"$serde_json::private::Number":"99"}"#.into(),
        None,
    ))
    .unwrap()
    .tree
    .unwrap();
    assert_eq!(object.children[0].key, "$serde_json::private::Number");
    assert_eq!(object.children[0].value, "99");
    for json in [
        String::from("{"),
        format!("{}0{}", "[".repeat(65), "]".repeat(65)),
        format!("[{}0]", "0,".repeat(10_000)),
    ] {
        assert!(inspect(&Request::new(Selection::Json, json, None)).is_err());
    }
    assert!(inspect(&Request::new(Selection::Path, "relative.txt".into(), None)).is_err());
    assert!(inspect(&Request {
        version: VERSION + 1,
        kind: Selection::Json,
        value: "null".into(),
        directory: None,
        pane: None,
    })
    .is_err());
}

#[test]
fn real_socket_authenticates_applies_and_rejects_bad_publications() {
    let fixture = Fixture::new();
    let server = Server::bind(&fixture.0).unwrap();
    assert!(Server::bind(&fixture.0).is_err());
    let (installed, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        server
            .serve(|request| {
                let view = inspect(&request)?;
                installed.send(view).unwrap();
                Ok(())
            })
            .unwrap()
    });
    transport::publish(
        &fixture.0,
        &Request::new(Selection::Json, "[\n42\n]".into(), None),
    )
    .unwrap();
    assert_eq!(
        received.recv().unwrap().tree.unwrap().children[0].value,
        "42"
    );
    assert!(
        transport::publish(&fixture.0, &Request::new(Selection::Json, "{".into(), None)).is_err()
    );
    assert!(received.try_recv().is_err());

    let mut disconnected = UnixStream::connect(fixture.0.join("socket")).unwrap();
    disconnected.write_all(b"{").unwrap();
    drop(disconnected);
    transport::publish(
        &fixture.0,
        &Request::new(Selection::Json, "true".into(), None),
    )
    .unwrap();
}
