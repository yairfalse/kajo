//! Runs the fixtures in `contract/` against the shared core. Both desktops and
//! the CLI use this code, so a fixture that passes here holds on every platform.
//! An expected error of `"*"` accepts any message; others must match exactly.

use kajo::{inspect, plugin::Manifest, transport::Server};
use serde_json::{json, Value};
use std::{
    fs::{self, DirBuilder},
    io::{BufRead, BufReader, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::PathBuf,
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
