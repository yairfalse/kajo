//! Shells that keep running when their window closes. `kajo-host`, an optional
//! program beside Kajo, owns them; this module starts, lists and forgets them
//! for either desktop. A desktop only draws one, by its handle.

use crate::workbench::{run, Keep, ToolOutput, Watch};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const LIST_LIMIT: usize = 4 << 20;
const NAME_LIMIT: usize = 96;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    /// Its program exited; the last screen is still there to read.
    Ended,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Shell {
    /// Names this one execution. A new shell never answers to an old handle.
    pub handle: String,
    pub name: String,
    pub directory: String,
    pub state: State,
    /// Some window has control of it now.
    pub in_use: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Shells {
    pub shells: Vec<Shell>,
    /// Entries the host could not vouch for. They may still be running.
    pub unclear: usize,
}

#[derive(Deserialize)]
struct Listed {
    terminals: Vec<Row>,
    warnings: Vec<String>,
}

#[derive(Deserialize)]
struct Row {
    handle: String,
    name: String,
    cwd: String,
    state: String,
    observed: Option<String>,
}

/// The host program beside this one, if this build has it.
pub fn host() -> Result<PathBuf> {
    let host = std::env::current_exe()?.with_file_name("kajo-host");
    if host.is_file() {
        Ok(host)
    } else {
        Err(Error::new("This build of Kajo has no kajo-host."))
    }
}

/// The name a shell started in `directory` gets.
pub fn name_for(directory: &str) -> String {
    let name = Path::new(directory)
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(crate::deck::clean_title)
        .unwrap_or_default();
    let name = match name.as_str() {
        "" => "shell",
        // The helper would take it for its option.
        name if name == "--lines" || name.starts_with("--lines=") => &name[2..],
        name => name,
    };
    let end = (0..=name.len().min(NAME_LIMIT))
        .rev()
        .find(|end| name.is_char_boundary(*end))
        .unwrap_or(0);
    name[..end].into()
}

/// Start `program`, a shell without the variables in `unset`, and keep this many lines of its
/// earlier output. Returns its handle. A failure can leave one running, so never retry; `list`
/// shows what is there.
pub fn create(
    host: &Path,
    program: &str,
    name: &str,
    directory: &str,
    lines: u32,
    unset: &[String],
) -> Result<String> {
    let lines = lines.to_string();
    let args = ["create", name, directory, "--lines", &lines];
    let output = ask_with(host, &args, Some(program), unset)?;
    let handle = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !is_handle(&handle) {
        return Err(Error::new("kajo-host did not name the shell it started."));
    }
    Ok(handle)
}

/// Every shell that can be opened again, by name.
pub fn list(host: &Path) -> Result<Shells> {
    let output = ask(host, &["list"])?;
    if output.truncated {
        return Err(Error::new("kajo-host listed too many shells."));
    }
    let listed: Listed = serde_json::from_slice(&output.stdout)?;
    let mut found = Shells {
        unclear: listed.warnings.len(),
        ..Shells::default()
    };
    for row in listed.terminals {
        let state = match row.state.as_str() {
            "running" => State::Running,
            "child-exited" => State::Ended,
            "stopped" => continue,
            _ => {
                found.unclear += 1;
                continue;
            }
        };
        if !is_handle(&row.handle) {
            found.unclear += 1;
            continue;
        }
        let in_use = row
            .observed
            .is_some_and(|seen| seen.split(' ').any(|word| word == "controller_active=true"));
        found.shells.push(Shell {
            handle: row.handle,
            name: row.name,
            directory: row.cwd,
            state,
            in_use,
        });
    }
    found
        .shells
        .sort_by(|a, b| (&a.name, &a.handle).cmp(&(&b.name, &b.handle)));
    Ok(found)
}

/// Clear away a shell whose program has exited. One that still runs is left
/// alone, with an error.
pub fn forget(host: &Path, handle: &str) -> Result<()> {
    let found = list(host)?;
    match found.shells.iter().find(|shell| shell.handle == handle) {
        Some(shell) if shell.state == State::Running => {
            return Err(Error::new("That shell is still running."));
        }
        Some(_) => drop(ask(host, &["stop", handle])?),
        None => (),
    }
    ask(host, &["remove", handle]).map(drop)
}

fn is_handle(text: &str) -> bool {
    let mut parts = 0;
    text.split(':').all(|part| {
        parts += 1;
        part.len() == 32 && part.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) && parts == 3
}

fn ask(host: &Path, args: &[&str]) -> Result<ToolOutput> {
    ask_with(host, args, None, &[])
}

/// A new shell gets the environment that the host gets here, so nothing is set for reading
/// the answer, such as `NO_COLOR`. The host starts the program that `SHELL` names.
fn ask_with(
    host: &Path,
    args: &[&str],
    program: Option<&str>,
    unset: &[String],
) -> Result<ToolOutput> {
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut command = Command::new(host);
    command.args(args).current_dir("/");
    for name in unset {
        command.env_remove(name);
    }
    if let Some(program) = program {
        command.env("SHELL", program);
    }
    let output = run(command, Keep::First, LIST_LIMIT, Watch::Until(deadline))?;
    // 4 is a list with entries the host could not read; its warnings say so.
    if output.code == Some(0) || (args == ["list"] && output.code == Some(4)) {
        return Ok(output);
    }
    let said: String = String::from_utf8_lossy(&output.stderr)
        .chars()
        .filter(|ch| !ch.is_control())
        .take(256)
        .collect();
    Err(Error::new(format!("kajo-host {}: {said}", args[0])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fake(PathBuf);

    impl Fake {
        /// A host that logs its arguments and then runs `script`.
        fn new(name: &str, script: &str) -> Self {
            let root = std::env::temp_dir().join(format!("kajo-{name}-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            let host = root.join("kajo-host");
            let log = root.join("log");
            let text = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{script}\n", log.display());
            // Another test can start a process while this one has a file open
            // for writing, and Linux will not run a file that anything can
            // still write. So let a finished process write the program.
            let draft = root.join("draft");
            std::fs::write(&draft, text).unwrap();
            std::fs::set_permissions(&draft, std::fs::Permissions::from_mode(0o700)).unwrap();
            let copied = std::process::Command::new("cp")
                .args([&draft, &host])
                .status();
            assert!(copied.unwrap().success());
            Self(root)
        }

        fn host(&self) -> PathBuf {
            self.0.join("kajo-host")
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.0.join("log")).unwrap()
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn handle(last: char) -> String {
        let part = |ch: char| ch.to_string().repeat(32);
        format!("{}:{}:{}", part('a'), part('b'), part(last))
    }

    fn listing(rows: &[(&str, &str, char, &str)]) -> String {
        let rows: Vec<_> = rows
            .iter()
            .map(|(name, state, last, seen)| {
                serde_json::json!({"handle": handle(*last), "name": name, "cwd": "/work",
                    "project": null, "state": state, "observed": seen})
            })
            .collect();
        serde_json::json!({"host": "a", "terminals": rows, "partial": true, "warnings": ["odd"]})
            .to_string()
    }

    #[test]
    fn a_list_offers_what_can_be_opened_and_counts_what_is_unclear() {
        let rows = listing(&[
            ("web", "running", '1', "pid=4 controller_active=true"),
            ("api", "child-exited", '2', "controller_active=false"),
            ("old", "stopped", '3', ""),
            ("lost", "unknown", '4', ""),
        ]);
        let fake = Fake::new("lasting-list", &format!("echo '{rows}'; exit 4"));
        let found = list(&fake.host()).unwrap();
        let seen: Vec<_> = found
            .shells
            .iter()
            .map(|shell| (shell.name.as_str(), shell.state, shell.in_use))
            .collect();
        assert_eq!(
            seen,
            [("api", State::Ended, false), ("web", State::Running, true)]
        );
        assert_eq!(found.unclear, 2);
    }

    #[test]
    fn a_new_shell_needs_a_real_handle_and_is_started_once() {
        let tell = "echo \"$SHELL ${NO_COLOR-unset} ${GIT_NO_REPLACE_OBJECTS-unset}\" > \"$0.env\"";
        let fake = Fake::new("lasting-new", &format!("{tell}; echo '{}'", handle('1')));
        let made = create(&fake.host(), "/opt/fish", "a b", "/", 500, &[]);
        assert_eq!(made.unwrap(), handle('1'));
        // The shell gets what this process has, and nothing that is only for reading a tool.
        let ours = |name| std::env::var(name).unwrap_or_else(|_| "unset".into());
        let given = std::fs::read_to_string(format!("{}.env", fake.host().display())).unwrap();
        let [color, git] = ["NO_COLOR", "GIT_NO_REPLACE_OBJECTS"].map(ours);
        // One of them can be there and empty.
        assert_eq!(given, format!("/opt/fish {color} {git}\n"));
        assert_eq!(fake.log(), "create a b / --lines 500\n");
        let odd = Fake::new("lasting-odd", "echo started");
        assert!(create(&odd.host(), "/bin/sh", "a", "/", 500, &[]).is_err());
        let busy = Fake::new("lasting-busy", "echo 'catalogue full' >&2; exit 1");
        let error = create(&busy.host(), "/bin/sh", "a", "/", 500, &[]);
        let error = error.unwrap_err().to_string();
        assert!(error.contains("catalogue full"), "{error}");
        assert_eq!(busy.log(), "create a / --lines 500\n");
    }

    #[test]
    fn a_new_shell_does_not_get_the_variables_that_the_settings_leave_out() {
        let tell =
            "echo \"${CARGO_MANIFEST_DIR-unset} ${CARGO_PKG_NAME-unset} $SHELL\" > \"$0.env\"";
        let fake = Fake::new("lasting-unset", &format!("{tell}; echo '{}'", handle('1')));
        let given = |unset: &[String]| {
            create(&fake.host(), "/bin/sh", "a", "/", 500, unset).unwrap();
            std::fs::read_to_string(format!("{}.env", fake.host().display())).unwrap()
        };
        let name = env!("CARGO_PKG_NAME");
        let here = env!("CARGO_MANIFEST_DIR");
        assert_eq!(given(&[]).trim(), format!("{here} {name} /bin/sh"));
        let unset = ["CARGO_MANIFEST_DIR".into(), "NOT_THERE".into()];
        assert_eq!(given(&unset).trim(), format!("unset {name} /bin/sh"));
    }

    #[test]
    fn only_an_ended_shell_is_forgotten() {
        let rows = listing(&[
            ("web", "running", '1', ""),
            ("api", "child-exited", '2', ""),
        ]);
        let fake = Fake::new("lasting-forget", &format!("echo '{rows}'"));
        assert!(forget(&fake.host(), &handle('1')).is_err());
        assert_eq!(fake.log(), "list\n");
        forget(&fake.host(), &handle('2')).unwrap();
        let ended = handle('2');
        assert_eq!(
            fake.log(),
            format!("list\nlist\nstop {ended}\nremove {ended}\n")
        );
    }

    #[test]
    fn names_come_from_the_folder_and_fit_the_host() {
        assert_eq!(name_for("/work/kajo"), "kajo");
        assert_eq!(name_for("/"), "shell");
        assert_eq!(name_for("/work/--lines"), "lines");
        assert_eq!(name_for("/work/--lines=5"), "lines=5");
        assert_eq!(name_for("/work/--lines-demo"), "--lines-demo");
        assert_eq!(name_for("/work/-work"), "-work");
        let long = name_for(&format!("/{}", "é".repeat(80)));
        assert!(long.len() <= NAME_LIMIT && long.starts_with('é'));
    }
}
