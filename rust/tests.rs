use crate::{
    inspect,
    transport::{self, Server},
    Request, Selection, Workspace, VERSION,
};
use std::{
    fs::{self, DirBuilder},
    io::Write,
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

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
        directory: None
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
