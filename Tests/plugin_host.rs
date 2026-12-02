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
        fs::create_dir(&path).unwrap();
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
