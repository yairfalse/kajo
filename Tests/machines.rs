//! The list of machines, `kajo work --all` and the Machines page, by the real programs. In
//! place of `kajo-host`, which would use SSH, a script answers for each machine.

mod program;

use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};

struct Kajo(PathBuf);

impl Kajo {
    fn new(name: &str) -> Self {
        let folder = format!("kajo-machines-{}-{name}", std::process::id());
        let folder = std::env::temp_dir().join(folder);
        fs::create_dir_all(&folder).unwrap();
        for (program, name) in [
            (env!("CARGO_BIN_EXE_kajo"), "kajo"),
            (env!("CARGO_BIN_EXE_kajo-workflow"), "kajo-workflow"),
        ] {
            program::copy(program, folder.join(name)).unwrap();
        }
        let kajo = Self(folder.canonicalize().unwrap());
        kajo.hosts("exit 1");
        kajo
    }

    /// What answers for the machine `$2`.
    fn hosts(&self, script: &str) {
        program::write(
            self.0.join("kajo-host"),
            format!("#!/bin/sh\n[ \"$1 $3\" = \"--ssh work\" ] || exit 9\n{script}\n"),
        )
        .unwrap();
    }

    fn run(&self, arguments: &[&str]) -> Output {
        Command::new(self.0.join("kajo"))
            .args(arguments)
            .env("KAJO_DATA_DIR", self.0.join("data"))
            .output()
            .unwrap()
    }

    fn json(&self, arguments: &[&str]) -> (Value, Option<i32>) {
        let output = self.run(arguments);
        let said = String::from_utf8_lossy(&output.stderr);
        let answer = serde_json::from_slice(&output.stdout);
        let answer = answer.unwrap_or_else(|error| panic!("{arguments:?}: {error}: {said}"));
        (answer, output.status.code())
    }

    /// The answer of `kajo work`, which ends with 4 if a machine lacks something. What the
    /// machine that runs this test has open is its own, and may be more than is listed.
    fn work(&self, arguments: &[&str], others_answer: bool) -> Value {
        let (answer, code) = self.json(arguments);
        let here = answer["machines"][0]["open"]["partial"] == false;
        let wanted = if here && others_answer { 0 } else { 4 };
        assert_eq!(code, Some(wanted), "{arguments:?}: {answer}");
        answer
    }
}

impl Drop for Kajo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const DESK: &str = r#"printf '%s' '{"work":[{"intent":"fix the shop","program":"claude","directory":"/home/me/shop","since":5,"pid":1,"session":1}],"idle":0,"home":"/home/me","who":"me","partial":false,"warnings":[]}'"#;

#[test]
fn every_machine_in_the_list_is_asked_and_one_that_sleeps_is_remembered() {
    let kajo = Kajo::new("all");
    assert!(kajo.run(&["machine", "add", "desk"]).status.success());
    kajo.hosts(DESK);
    // The list made Kajo's data folder, and only its owner may look into it.
    let mode = fs::metadata(kajo.0.join("data")).unwrap().permissions();
    assert_eq!(mode.mode() & 0o777, 0o700);
    let machine = |answer: &Value| answer["machines"][1].clone();
    let desk = machine(&kajo.work(&["work", "--all", "--json"], true));
    assert_eq!(desk["machine"], "desk");
    assert_eq!(desk["open"]["who"], "me");
    assert_eq!(desk["open"]["work"][0]["intent"], "fix the shop");

    kajo.hosts("echo 'kajo terminal: no connection to desk: timed out' >&2; exit 1");
    let desk = machine(&kajo.work(&["work", "--all", "--json"], false));
    assert_eq!(desk["error"], "no connection to desk: timed out");
    assert_eq!(desk["before"]["open"]["work"][0]["program"], "claude");
    let text = String::from_utf8(kajo.run(&["work", "--all"]).stdout).unwrap();
    let there = &text[text.find("\ndesk · me\n").expect(&text)..];
    assert!(
        there.contains("Not known: no connection to desk: timed out.\n  When it was last seen "),
        "{there}"
    );
    assert!(there.contains("\n    fix the shop\n"), "{there}");

    // A reason that brings its own full stop gets no second one.
    fs::remove_file(kajo.0.join("kajo-host")).unwrap();
    let text = String::from_utf8(kajo.run(&["work", "--all"]).stdout).unwrap();
    assert!(text.contains("has no kajo-host.\n"), "{text}");
}

#[test]
fn a_question_from_another_machine_asks_nobody_else() {
    // Else two machines that know each other would ask back and forth.
    let kajo = Kajo::new("here");
    assert!(kajo.run(&["machine", "add", "desk"]).status.success());
    kajo.hosts("touch \"${0%/*}/asked\"; exit 1");
    let here = kajo.work(&["work", "--json"], true);
    assert_eq!(here["machines"].as_array().unwrap().len(), 1, "{here}");
    assert!(!kajo.0.join("asked").exists());
    // It says whose work it is.
    let me = Command::new("/usr/bin/id").arg("-un").output().unwrap();
    let me = String::from_utf8(me.stdout).unwrap();
    assert_eq!(here["machines"][0]["open"]["who"], me.trim());
}

#[test]
fn the_page_shows_the_same_and_reads_the_same_list() {
    let kajo = Kajo::new("page");
    assert!(kajo.run(&["machine", "add", "desk"]).status.success());
    kajo.hosts(DESK);
    let (mut page, code) = kajo.json(&["plugin", "run", "kajo.machines", "machines"]);
    let page = page["view"].take();
    // The same here: only what this machine lacks may be missing.
    let partial = page["partial"].as_str();
    let wanted = if partial.is_none() { 0 } else { 4 };
    assert_eq!(code, Some(wanted), "{page}");
    assert!(!partial.unwrap_or_default().contains("desk"), "{page}");
    assert_eq!(page["title"], "Open Work");
    let rows = page["rows"].as_array().unwrap();
    let desk = (rows.iter()).find(|row| row["group"] == "desk · me");
    let desk = desk.unwrap_or_else(|| panic!("{page}"));
    assert_eq!(desk["label"], "fix the shop");
    let facts = desk["detail"].as_str().unwrap();
    assert!(facts.starts_with("claude · ~/shop · "), "{facts}");
}

#[test]
fn the_page_finds_what_sessions_are_for_where_the_command_finds_it() {
    // Toimija keeps its sessions where these say, and `kajo work` passes them on as they are.
    let bundled = kajo::plugin::bundled();
    let told = |id: &str| {
        let plugin = bundled.iter().find(|it| it.id == id).unwrap();
        plugin.environment.clone()
    };
    let machines = told("kajo.machines");
    for name in told("kajo.workflow") {
        assert!(machines.contains(&name), "{name}");
    }
    assert!(machines.contains(&"SSH_AUTH_SOCK".to_string()));
}

#[test]
fn the_page_takes_no_button_from_a_plugin_of_your_own() {
    let folder = std::env::temp_dir().join(format!("kajo-machines-{}-pins", std::process::id()));
    fs::create_dir_all(folder.join("plugins")).unwrap();
    for id in ["one", "two", "three"] {
        let manifest = serde_json::json!({
            "version": 1, "id": id, "label": id, "executable": "/bin/echo",
            "commands": [{"id": "say", "label": id, "context": "none", "pinned": true}],
        });
        let path = folder.join("plugins").join(format!("{id}.json"));
        fs::write(path, manifest.to_string()).unwrap();
    }
    let kajo = std::path::Path::new(env!("CARGO_BIN_EXE_kajo"));
    let buttons = || -> Vec<String> {
        let loaded = kajo::plugin::load(&folder, kajo).unwrap();
        assert!(loaded.plugins.iter().any(|it| it.id == "kajo.machines"));
        let pinned = |it: &&kajo::plugin::Manifest| it.commands.iter().any(|it| it.pinned);
        (loaded.plugins.iter().filter(pinned))
            .map(|it| it.id.clone())
            .collect()
    };
    assert!(!buttons().contains(&"kajo.machines".to_string()));
    for id in ["one", "two", "three"] {
        fs::remove_file(folder.join("plugins").join(format!("{id}.json"))).unwrap();
    }
    assert!(buttons().contains(&"kajo.machines".to_string()));
    fs::remove_dir_all(folder).unwrap();
}
