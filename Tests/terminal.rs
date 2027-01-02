#![cfg(target_os = "linux")]

use kajo::Workspace;
use std::{
    fs::{self, DirBuilder},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

// These probes interact with the same X11 display and must not race for focus.
static DISPLAY: Mutex<()> = Mutex::new(());

/// The display, for one probe at a time. Kajo's window must fit on it: a click beside it is
/// lost, and the probe then fails far from the reason. Under Wayland the window would open on
/// the desktop instead. `make test-terminal` sets both.
fn display() -> MutexGuard<'static, ()> {
    let display = DISPLAY.lock().unwrap_or_else(|error| error.into_inner());
    assert!(
        std::env::var("GDK_BACKEND").as_deref() == Ok("x11"),
        "Kajo's window has to open on the X11 display: use make test-terminal"
    );
    let size = xdo(&["getdisplaygeometry"]);
    let size = String::from_utf8_lossy(&size.stdout).trim().to_owned();
    let mut sides = size.split(' ').map(|side| side.parse::<u32>().unwrap_or(0));
    let (width, height) = (sides.next().unwrap_or(0), sides.next().unwrap_or(0));
    assert!(
        width >= 1024 && height >= 768,
        "The display is {size:?}, too small for Kajo's window: use make test-terminal"
    );
    display
}

/// Report each new shell once its line editor is reading input. Keys typed
/// while zsh still runs its startup files can be lost: a probe that typed
/// right after a startup-file marker saw its first character dropped.
const READY_ZSHRC: &str = r#"_kajo_ready() {
    [[ -n $_kajo_reported ]] && return
    _kajo_reported=1
    print -r -- $$ > "$KAJO_TERMINAL_TEST_STATE/newest"
    print -r -- "$PWD" >> "$KAJO_TERMINAL_TEST_STATE/ready"
}
zle -N zle-line-init _kajo_ready
_kajo_answer() { print -r -- $$ > "$KAJO_TERMINAL_TEST_STATE/answered" }
zle -N _kajo_answer
bindkey "\e[20~" _kajo_answer
bindkey "^G" _kajo_answer
"#;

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

fn wait_for<T>(description: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(Instant::now() < deadline, "Timed out: {description}");
        thread::sleep(Duration::from_millis(35));
    }
}

fn xdo(args: &[&str]) -> Output {
    Command::new("xdotool")
        .args(args)
        .output()
        .expect("install xdotool and use a test X11 display")
}

fn visible_window(title: &str) -> Option<String> {
    // On Fedora, xdotool search can see a stale WM_NAME when GTK sets
    // a title containing an em dash. getwindowname reads _NET_WM_NAME.
    // Probes use literal titles (^title$) or literal prefixes (^prefix).
    let expected = title.strip_prefix('^').expect("anchored window title");
    wait_for("readable X11 window titles", || {
        let windows = xdo(&["search", "--onlyvisible", "--name", ".*"]);
        if !windows.status.success() || windows.stdout.is_empty() {
            return None;
        }
        for id in std::str::from_utf8(&windows.stdout).ok()?.lines() {
            let name = xdo(&["getwindowname", id]);
            if !name.status.success() {
                // A window can disappear mid-query. Enumerate again
                // rather than treating an unreadable title as absence.
                return None;
            }
            let text = std::str::from_utf8(&name.stdout).ok()?;
            let actual = text.trim_end_matches('\n');
            let matches = match expected.strip_suffix('$') {
                Some(exact) => actual == exact,
                None => actual.starts_with(expected),
            };
            if matches {
                return Some(Some(id.to_owned()));
            }
        }
        Some(None)
    })
}

fn keys(args: &[&str]) {
    let output = xdo(args);
    assert!(
        output.status.success(),
        "xdotool {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A Russian keyboard, with a U.S. one set up behind it, until this is dropped.
/// Press its keys by number: xdotool changes the layout to find a letter.
/// Keeps the layout and variant to put back.
struct RussianKeyboard([String; 2]);

impl RussianKeyboard {
    fn new() -> Self {
        let guard = Self(keyboard());
        set_keyboard(["ru,us", ""]);
        // An X server without other clients forgets it at once, and says nothing.
        assert_eq!(keyboard(), ["ru,us", ""], "the display kept its keyboard");
        guard
    }
}

impl Drop for RussianKeyboard {
    fn drop(&mut self) {
        set_keyboard([&self.0[0], &self.0[1]]);
    }
}

fn keyboard() -> [String; 2] {
    ["layout:", "variant:"].map(keyboard_setting)
}

fn keyboard_setting(name: &str) -> String {
    let query = Command::new("setxkbmap").arg("-query").output();
    let text = String::from_utf8(query.expect("install setxkbmap").stdout).unwrap();
    let value = text.lines().find_map(|line| line.strip_prefix(name));
    value.unwrap_or_default().trim().to_owned()
}

fn set_keyboard([layout, variant]: [&str; 2]) {
    let set = Command::new("setxkbmap")
        .args(["-layout", layout, "-variant", variant])
        .status();
    // A second panic would hide the first one.
    assert!(
        thread::panicking() || set.is_ok_and(|status| status.success()),
        "could not set the {layout} keyboard"
    );
}

/// Type text and press Return. Not `--clearmodifiers`: it restores the
/// modifiers it saw held, and right after a chord such as Ctrl+Shift+K it
/// can still see the chord's own keys and press them again, turning Return
/// into Ctrl+Shift+Return. Each chord here releases its own modifiers.
fn send(command: &str) {
    keys(&["type", "--delay", "7", command]);
    keys(&["key", "Return"]);
}

fn observed(fixture: &Path, marker: &str) -> String {
    wait_for(marker, || {
        fs::read_to_string(fixture.join(marker))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    })
}

/// Press F9 until the focused shell answers. A key typed as a window or pane
/// opens can be lost, and losing the first letter of an assignment shows up
/// only much later. `READY_ZSHRC` binds F9 and Ctrl+G to answer and do nothing else.
fn await_prompt(fixture: &Path) {
    await_answer(fixture, "F9");
}

fn await_answer(fixture: &Path, key: &str) {
    let answers = fixture.join("answered");
    let _ = fs::remove_file(&answers);
    wait_for("a shell that answers keys", || {
        keys(&["key", key]);
        thread::sleep(Duration::from_millis(65));
        answers.exists().then_some(())
    });
}

/// Press F9 until the shell that opened last answers. Before that, keys can still
/// go to the pane it was opened from.
fn await_new_shell(fixture: &Path) {
    let read = |name| fs::read_to_string(fixture.join(name)).unwrap_or_default();
    wait_for("the new shell answers keys", || {
        keys(&["key", "F9"]);
        thread::sleep(Duration::from_millis(65));
        let answered = read("answered");
        (!answered.is_empty() && answered == read("newest")).then_some(())
    });
}

fn start(fixture: &Path, home: &Path, data: &Path) -> (App, String) {
    let path = std::env::join_paths(
        std::iter::once(fixture.join("bin"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut app = App(Command::new(env!("CARGO_BIN_EXE_kajo-desktop"))
        .env("HOME", home)
        .env("ZDOTDIR", home)
        .env("SHELL", "/usr/bin/zsh")
        .env("KAJO_DATA_DIR", data)
        .env("KAJO_TERMINAL_TEST_STATE", fixture)
        .env("KAJO_TERMINAL_TEST_CLI", env!("CARGO_BIN_EXE_kajo"))
        .env("PATH", path)
        .stdin(Stdio::null())
        .spawn()
        .unwrap());
    let pid = app.0.id().to_string();
    let window = wait_for("Kajo window", || {
        assert!(
            app.0.try_wait().unwrap().is_none(),
            "Kajo exited at startup"
        );
        let output = xdo(&[
            "search",
            "--onlyvisible",
            "--all",
            "--pid",
            &pid,
            "--name",
            "^Kajo( — .*)?$",
        ]);
        if output.status.success() {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .next()
                .map(str::to_owned)
        } else {
            None
        }
    });
    keys(&["windowfocus", "--sync", &window]);
    await_prompt(fixture);
    (app, window)
}

fn build_toimija_fixture(fixture: &Path) {
    let bin = fixture.join("bin");
    fs::create_dir(&bin).unwrap();
    let source = fixture.join("fixture.rs");
    fs::write(
        &source,
        r##"
fn main() {
    let root = std::path::PathBuf::from(std::env::var_os("KAJO_TERMINAL_TEST_STATE").unwrap());
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["sessions", "--json"] {
        print!("{}", std::fs::read_to_string(root.join("session-report")).unwrap());
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let pid = std::process::id();
    let cwd = std::env::current_dir().unwrap();
    std::fs::write(root.join("session-report"), format!(
        r#"{{"sessions":[{{"id":"{now}-{pid}","pid":{pid},"agent":["codex"],"worktree":{:?},"branch":"test","intent":"Review fixture","scope":[],"started_at":{now},"liveness":"active","pid_check":"alive"}}],"warnings":[],"coverage":{{"status":"available"}}}}"#,
        cwd.to_str().unwrap()
    )).unwrap();
    let mut proof = format!("{}\n", std::env::current_dir().unwrap().display());
    for argument in args {
        proof.push_str(&argument);
        proof.push('\n');
    }
    std::fs::write(root.join("agent-args"), proof).unwrap();
    let sent = std::process::Command::new(std::env::var_os("KAJO_TERMINAL_TEST_CLI").unwrap())
        .args(["attention", "Review ready"]).output().unwrap();
    let result = if sent.status.success() {
        sent.stdout
    } else {
        format!("Attention failed ({}): {}", sent.status, String::from_utf8_lossy(&sent.stderr))
            .into_bytes()
    };
    std::fs::write(root.join("attention-sent"), result).unwrap();
    let mut reply = String::new();
    std::io::stdin().read_line(&mut reply).unwrap();
    std::fs::write(root.join("agent-session-jump"), reply.trim()).unwrap();
    reply.clear();
    std::io::stdin().read_line(&mut reply).unwrap();
    std::fs::write(root.join("agent-reply"), reply).unwrap();
}
"##,
    )
    .unwrap();
    assert!(Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(bin.join("toimija"))
        .status()
        .unwrap()
        .success());
}

#[test]
fn git_graph_follows_cd_and_projects_opens_a_review_without_moving_the_shell() {
    let _display = display();
    let root = PathBuf::from("/tmp").join(format!("kajo-projects-test-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let home = &fixture.0;
    let data = fixture.0.join("data");
    DirBuilder::new().mode(0o700).create(&data).unwrap();
    fs::write(
        home.join(".zshrc"),
        format!(
            r#"{READY_ZSHRC}
precmd() {{ print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/cwd"; }}
preexec() {{ print -r -- "$1" > "$KAJO_TERMINAL_TEST_STATE/command"; }}
"#
        ),
    )
    .unwrap();
    fs::create_dir(home.join(".toimija")).unwrap();
    fs::write(home.join(".toimija/workspace.yaml"), "").unwrap();
    let repo = home.join("primary");
    let other = home.join("linked");
    let git = |directory: &Path, args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(directory)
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
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "Start graph"]);
    git(
        &repo,
        &["worktree", "add", "-qb", "other", other.to_str().unwrap()],
    );
    git(&other, &["commit", "--allow-empty", "-qm", "Other HEAD"]);
    fs::write(
        other.join("linked-only.txt"),
        "A review in the other worktree.",
    )
    .unwrap();
    let (_app, window) = start(home, home, &data);
    assert_eq!(observed(home, "ready"), home.to_str().unwrap());
    let cwd = |directory: &Path| {
        wait_for(
            &format!(
                "shell cwd {} (last command: {:?})",
                directory.display(),
                fs::read_to_string(home.join("command"))
            ),
            || {
                fs::read_to_string(home.join("cwd"))
                    .ok()
                    .filter(|cwd| Path::new(cwd.trim()) == directory)
            },
        );
    };
    send("cd linked");
    cwd(&other);
    let repo_head = git(&repo, &["rev-parse", "HEAD"]);
    let commit = |head: &str| format!("^Kajo Workbench — Commit {}$", head.trim());
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+k"]);
    send("Git Graph");
    let graph = wait_for("history of the linked checkout", || {
        visible_window("^Kajo Workbench — Git: History$")
    });
    keys(&["windowfocus", "--sync", &window]);
    send("cd ../primary");
    cwd(&repo);
    // Typing after the context sample must still reach the terminal.
    thread::sleep(Duration::from_millis(850));
    send("pwd");
    wait_for("typing reached the shell after following", || {
        fs::read_to_string(home.join("command"))
            .ok()
            .filter(|command| command.trim() == "pwd")
    });
    keys(&["windowfocus", "--sync", &graph]);
    keys(&["key", "Return"]);
    let switched = wait_for("the graph followed the shell to the other HEAD", || {
        visible_window(&commit(&repo_head))
    });
    assert_eq!(switched, graph);
    keys(&["windowfocus", "--sync", &window]);
    send("cd ..");
    cwd(home);
    // Leaving the repository takes nothing away; Projects is one key further.
    thread::sleep(Duration::from_millis(850));
    assert_eq!(visible_window(&commit(&repo_head)).as_ref(), Some(&graph));
    keys(&["windowfocus", "--sync", &graph]);
    keys(&["key", "alt+p"]);
    assert_eq!(
        wait_for("Projects opens beside the kept graph outside Git", || {
            visible_window("^Kajo Workbench — Projects$")
        }),
        graph
    );
    keys(&["windowfocus", "--sync", &graph]);
    // The search field has the keyboard already.
    keys(&["type", "--", "linked"]);
    thread::sleep(Duration::from_millis(550));
    keys(&["key", "shift+Return"]);
    assert_eq!(
        wait_for("Projects opens the other checkout's review", || {
            visible_window("^Kajo Workbench — Git: Review Worktree$")
        }),
        graph
    );
    keys(&["key", "Return"]);
    assert_eq!(
        wait_for(
            "Review opens the file found only in the linked checkout",
            || { visible_window("^Kajo Workbench — File Preview$") }
        ),
        graph
    );
    keys(&["key", "Escape"]);
    wait_for("Escape closes the Projects review", || {
        visible_window("^Kajo Workbench").is_none().then_some(())
    });
    send("pwd");
    cwd(home);
    wait_for("typing reached the shell after closing Projects", || {
        fs::read_to_string(home.join("command"))
            .ok()
            .filter(|command| command.trim() == "pwd")
    });
    println!(
        "PASS Git Graph followed cd without taking the keyboard; Projects opened another review without moving the shell"
    );

    // Other worktree commands keep their chooser and in-place switch.
    // Seed both targets as known; discovery in Projects itself doesn't
    // register or open a shell in either checkout.
    kajo::navigation::remember(&data, repo.to_str().unwrap()).unwrap();
    kajo::navigation::remember(&data, other.to_str().unwrap()).unwrap();
    keys(&["key", "ctrl+shift+k"]);
    send("Git: Review Worktree");
    thread::sleep(Duration::from_millis(450));
    send("primary");
    let review = wait_for("ordinary Git Review chooser opened", || {
        visible_window("^Kajo Workbench — Git: Review Worktree$")
    });
    keys(&["windowfocus", "--sync", &review]);
    keys(&["key", "alt+r"]);
    keys(&["type", "--", "linked"]);
    thread::sleep(Duration::from_millis(400));
    keys(&["key", "Return"]);
    thread::sleep(Duration::from_millis(400));
    keys(&["key", "Return"]);
    assert_eq!(
        wait_for("ordinary Git Review switches repositories in place", || {
            visible_window("^Kajo Workbench — File Preview$")
        }),
        review
    );

    keys(&["key", "Escape"]);
    wait_for("ordinary review closed", || {
        visible_window("^Kajo Workbench").is_none().then_some(())
    });
    let stationary = home.join("stationary");
    fs::create_dir(&stationary).unwrap();
    keys(&["windowfocus", "--sync", &window]);
    send("cd stationary");
    cwd(&stationary);
    keys(&["key", "ctrl+shift+k"]);
    send("Git Graph");
    let last = wait_for("the last graph comes back outside Git", || {
        visible_window("^Kajo Workbench — Git: History$")
    });
    git(&stationary, &["init", "-q", "-b", "main"]);
    git(&stationary, &["commit", "--allow-empty", "-qm", "New"]);
    let new_head = git(&stationary, &["rev-parse", "HEAD"]);
    // The shell's directory is asked again every few seconds.
    thread::sleep(Duration::from_secs(4));
    keys(&["windowfocus", "--sync", &last]);
    keys(&["key", "Return"]);
    assert_eq!(
        wait_for("Git Graph recovers without a directory change", || {
            visible_window(&commit(&new_head))
        }),
        last
    );
    cwd(&stationary);
    println!(
        "PASS Git Graph kept the last graph and noticed git init without a shell directory change"
    );
}

#[test]
fn real_keyboard_pty_vim_resize_and_worktree_switch() {
    let _display = display();
    let root = PathBuf::from("/tmp").join(format!("kajo-terminal-test-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let home = fixture.0.join("home");
    let data = fixture.0.join("data");
    let repo = fixture.0.join("my worktree");
    build_toimija_fixture(&fixture.0);
    fs::create_dir(&home).unwrap();
    fs::write(home.join(".zshrc"), READY_ZSHRC).unwrap();
    DirBuilder::new().mode(0o700).create(&data).unwrap();
    fs::create_dir(&repo).unwrap();
    assert!(Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&repo)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let mut workspace = Workspace::default();
    let project = workspace.add_project("Test project").unwrap();
    workspace.add_worktree(&project, &repo).unwrap();
    let workspace_file = data.join("workspace.json");
    workspace.save(&workspace_file).unwrap();

    // Hold provider loading until after the toolbar is visible: loading
    // reads the list of plugins switched off first.
    let config = data.join("disabled-plugins.json");
    assert!(Command::new("mkfifo")
        .arg(&config)
        .status()
        .unwrap()
        .success());
    let (mut app, window) = start(&fixture.0, &home, &data);
    assert_eq!(observed(&fixture.0, "ready"), home.to_str().unwrap());
    // Plugins stays unavailable while providers load: the click must leave
    // the shell with the keyboard instead of opening the palette.
    keys(&["mousemove", "--window", &window, "42", "23", "click", "1"]);
    send(r#"print -r -- shell > "$KAJO_TERMINAL_TEST_STATE/plugins-loading""#);
    assert_eq!(
        observed(&fixture.0, "plugins-loading"),
        "shell",
        "Plugins opened before the provider load finished"
    );
    // The palette lives in the window: it takes the next key at once, and
    // Escape hands focus back to the shell without leaking the query.
    keys(&["key", "ctrl+shift+k"]);
    keys(&["type", "--delay", "7", "palette query "]);
    keys(&["key", "Escape"]);
    send(r#"print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/palette-escaped""#);
    assert_eq!(
        observed(&fixture.0, "palette-escaped"),
        home.to_str().unwrap(),
        "Escape did not return focus to the shell"
    );
    println!(
        "PASS the in-window palette took the keyboard at once and Escape returned it to the shell"
    );
    keys(&["key", "ctrl+shift+k"]);
    send("Next Attention");
    let mut config_writer = wait_for("plugin loader opened its manifest", || {
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&config)
            .ok()
    });
    std::io::Write::write_all(&mut config_writer, br#"{"version":1}"#).unwrap();
    drop(config_writer);
    fs::remove_file(&config).unwrap();
    fs::write(&config, br#"{"version":1}"#).unwrap();
    send(
        r#"[[ -t 0 && -t 1 && $ZSH_NAME == zsh ]] && print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/home-cwd""#,
    );
    assert_eq!(observed(&fixture.0, "home-cwd"), home.to_str().unwrap());
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/before""#);
    let before = observed(&fixture.0, "before");
    send(r#"print -n -- $'\e]2;Kajo live title\a'"#);
    wait_for("shell title reaches the app window", || {
        let output = xdo(&["getwindowname", &window]);
        (String::from_utf8_lossy(&output.stdout).trim() == "Kajo — Kajo live title").then_some(())
    });
    let cols = |grid: &str| {
        grid.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    let rows = |grid: &str| {
        grid.split_whitespace()
            .next()
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    keys(&["key", "ctrl+equal"]);
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/zoomed""#);
    let zoomed = observed(&fixture.0, "zoomed");
    assert!(
        rows(&zoomed) < rows(&before) && cols(&zoomed) <= cols(&before),
        "Zoom did not shrink the grid: {before} -> {zoomed}"
    );
    keys(&["key", "ctrl+0"]);
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/reset""#);
    assert_eq!(observed(&fixture.0, "reset"), before);
    println!("PASS live shell title and keyboard zoom propagated to the real PTY grid");
    keys(&["key", "ctrl+shift+f"]);
    send(r#"print -r escaped > "$KAJO_TERMINAL_TEST_STATE/find-escaped""#);
    keys(&["key", "Escape"]);
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/find-closed""#);
    assert_eq!(observed(&fixture.0, "find-closed"), before);
    assert!(
        !fixture.0.join("find-escaped").exists(),
        "The Find query reached the shell"
    );
    println!(
        "PASS the Find shortcut took keyboard focus and Escape returned it without resizing the PTY"
    );
    keys(&["windowsize", &window, "1140", "680"]);
    thread::sleep(Duration::from_millis(220));
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/after""#);
    let after = observed(&fixture.0, "after");
    assert!(
        cols(&after) > cols(&before),
        "PTY grid did not widen: {before} -> {after}"
    );
    println!("PASS real zsh PTY in Kajo; grid {before} -> {after}");

    send(r#"vim -Nu NONE -n -c 'call writefile([&term], $KAJO_TERMINAL_TEST_STATE . "/vim")'"#);
    let terminfo = observed(&fixture.0, "vim");
    assert!(
        terminfo.starts_with("xterm"),
        "Vim saw unexpected TERM: {terminfo}"
    );
    keys(&["key", "Escape", "colon", "q", "exclam", "Return"]);

    keys(&["key", "ctrl+shift+k"]);
    send("Open Selected Worktree");
    wait_for("worktree shell ready", || {
        fs::read_to_string(fixture.0.join("ready"))
            .ok()
            .filter(|text| text.lines().last() == repo.to_str())
    });
    await_new_shell(&fixture.0);
    send(r#"print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/worktree-cwd""#);
    assert_eq!(observed(&fixture.0, "worktree-cwd"), repo.to_str().unwrap());
    println!("PASS Vim ran in Kajo; a second shell opened in the registered worktree");

    fs::write(
        repo.join("plugin-probe.txt"),
        "fixture for the Git workbench\n",
    )
    .unwrap();
    let staged = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&repo)
        .args(["add", "--", "plugin-probe.txt"])
        .status()
        .unwrap();
    assert!(staged.success());
    let cli = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_DATA_DIR", &data)
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    };
    keys(&["mousemove", "--window", &window, "42", "23", "click", "1"]);
    send("Add Command");
    let add_command = wait_for("open the Add Command form", || {
        visible_window("^Add Command$")
    });
    keys(&["windowfocus", "--sync", &add_command]);
    keys(&["type", "Setup Echo"]);
    keys(&["key", "Tab"]);
    keys(&["type", "--clearmodifiers", "/bin/echo"]);
    keys(&["key", "Return"]);
    wait_for("register the plugin from its native form", || {
        kajo::plugin::registered_plugins(&data)
            .ok()?
            .iter()
            .any(|manifest| manifest.id == "setup-echo")
            .then_some(())
    });
    wait_for("close the Add Command form", || {
        visible_window("^Add Command$").is_none().then_some(())
    });
    // Kajo reopens Plugins after a registration; typing goes straight to it.
    keys(&["windowfocus", "--sync", &window]);
    keys(&["type", "Setup Echo"]);
    keys(&["key", "Return"]);
    wait_for(
        "run a newly registered command without restarting Kajo",
        || visible_window("^Kajo Workbench — Setup Echo$"),
    );
    keys(&["key", "Escape"]);
    wait_for("close the setup fixture command", || {
        visible_window("^Kajo Workbench").is_none().then_some(())
    });
    cli(&["plugin", "remove", "setup-echo"]);
    keys(&["windowfocus", "--sync", &window]);
    keys(&["mousemove", "--window", &window, "42", "23", "click", "1"]);
    keys(&["type", "Setup Echo"]);
    keys(&["key", "Return"]);
    thread::sleep(Duration::from_millis(600));
    assert!(
        visible_window("^Kajo Workbench").is_none(),
        "removed plugin remained runnable"
    );
    keys(&["key", "ctrl+a", "BackSpace"]);
    println!(
        "PASS registered a command from Plugins and picked up CLI removal without restarting Kajo"
    );
    let shells = || {
        fs::read_to_string(fixture.0.join("ready"))
            .unwrap()
            .lines()
            .count()
    };
    let before = shells();
    keys(&["type", "New Shell"]);
    keys(&["key", "Return"]);
    thread::sleep(Duration::from_millis(600));
    assert_eq!(shells(), before, "plugin browser ran a built-in command");
    keys(&["key", "ctrl+a", "BackSpace"]);
    keys(&["type", "Git: Review Worktree"]);
    // Set Shortcut appears on the selected row only; Alt+S presses it. The
    // palette must still be open with this query for the dialog to appear.
    keys(&["key", "alt+s"]);
    let record = wait_for("shortcut recording dialog", || {
        visible_window("^Set Shortcut$")
    });
    keys(&["windowfocus", "--sync", &record]);
    keys(&["key", "ctrl+shift+j"]);
    wait_for(
        "new Git shortcut persisted under the plugin command ID",
        || {
            kajo::plugin::load_bindings(&data).ok().filter(|bindings| {
                bindings
                    .get("kajo.git.review")
                    .is_some_and(|chord| chord == "primary+shift+j")
            })
        },
    );
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+j"]);
    let workbench = wait_for("native Git status returned by plugin", || {
        visible_window("^Kajo Workbench — Git: Review Worktree$")
    });
    keys(&["windowfocus", "--sync", &workbench]);
    keys(&["key", "Return"]);
    wait_for("native Git diff returned by row action", || {
        visible_window("^Kajo Workbench — Git: Staged Diff$")
    });
    keys(&["key", "Escape"]);
    wait_for("Escape closes Git workbench", || {
        visible_window("^Kajo Workbench").is_none().then_some(())
    });
    send(r#"print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/after-git""#);
    assert_eq!(observed(&fixture.0, "after-git"), repo.to_str().unwrap());
    println!(
        "PASS recorded Git shortcut opened the native staged diff and Escape focused the originating shell"
    );

    let commit = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&repo)
        .args([
            "-c",
            "user.name=Kajo",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Workbench graph fixture",
        ])
        .status()
        .unwrap();
    assert!(commit.success());
    let linked = fixture.0.join("history checkout");
    let git = |directory: &std::path::Path, args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(directory)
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
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-qb",
            "history-probe",
            linked.to_str().unwrap(),
        ],
    );
    git(
        &linked,
        &["commit", "--allow-empty", "-qm", "Linked worktree tip"],
    );
    let linked_head = git(&linked, &["rev-parse", "HEAD"]);
    send(
        r#"cd "$KAJO_TERMINAL_TEST_STATE/history checkout" && print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/linked-ready""#,
    );
    assert_eq!(
        observed(&fixture.0, "linked-ready"),
        linked.to_str().unwrap()
    );
    keys(&["windowfocus", "--sync", &window]);
    keys(&["mousemove", "--window", &window, "192", "23", "click", "1"]);
    let history = wait_for("native history view", || {
        visible_window("^Kajo Workbench — Git: History$")
    });
    keys(&["windowfocus", "--sync", &history]);
    keys(&["key", "Return"]);
    wait_for("history opens the linked worktree's HEAD", || {
        visible_window(&format!("^Kajo Workbench — Commit {}$", linked_head.trim()))
    });
    keys(&["key", "Escape"]);
    wait_for("Escape closes history", || {
        visible_window("^Kajo Workbench").is_none().then_some(())
    });
    println!("PASS native history followed the shell into a linked checkout and opened its HEAD");

    keys(&["windowfocus", "--sync", &window]);
    send(r#"cd - >/dev/null"#);
    let rename_tab = || {
        keys(&["key", "ctrl+shift+k"]);
        send("Rename Tab");
        let rename = wait_for("Rename Tab dialog", || visible_window("^Rename Tab$"));
        keys(&["windowfocus", "--sync", &rename]);
    };
    rename_tab();
    send("Release notes");
    wait_for("the active tab uses its custom name", || {
        visible_window("^Kajo — Release notes$")
    });
    send(r#"printf '\033]2;Shell task running\007'"#);
    send(
        r#"pane_side=left; print -r -- "$$:${PWD}:$KAJO_PANE_TOKEN" > "$KAJO_TERMINAL_TEST_STATE/left-pane""#,
    );
    let left = observed(&fixture.0, "left-pane");
    keys(&["key", "ctrl+shift+d"]);
    await_prompt(&fixture.0);
    send(
        r#"pane_side=right; print -r -- "$$:${PWD}:$KAJO_PANE_TOKEN" > "$KAJO_TERMINAL_TEST_STATE/right-pane"; stty size > "$KAJO_TERMINAL_TEST_STATE/split-before""#,
    );
    let right = observed(&fixture.0, "right-pane");
    let identity = |record: &str| {
        let values: Vec<_> = record.splitn(3, ':').map(str::to_owned).collect();
        assert_eq!(values.len(), 3);
        assert_eq!(values[1], repo.to_str().unwrap());
        assert_eq!(values[2].len(), 32);
        (values[0].parse::<i32>().unwrap(), values[2].clone())
    };
    let left = identity(&left);
    let right = identity(&right);
    assert_ne!(left.0, right.0);
    assert_ne!(left.1, right.1);
    wait_for("custom name still labels the split tab", || {
        visible_window("^Kajo — Release notes$")
    });
    let columns = |size: &str| {
        size.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    let before = columns(&observed(&fixture.0, "split-before"));
    keys(&["key", "ctrl+alt+equal"]);
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/split-after""#);
    assert!(
        columns(&observed(&fixture.0, "split-after")) > before,
        "widening did not resize the right PTY"
    );

    // Publish from the right shell only after the left shell receives focus.
    send(
        r#"( while [[ ! -f "$KAJO_TERMINAL_TEST_STATE/left-ready" ]]; do sleep .05; done; print -r -- '{"pane":"right"}' | "$KAJO_TERMINAL_TEST_CLI" view json > "$KAJO_TERMINAL_TEST_STATE/published" ) &"#,
    );
    keys(&["key", "ctrl+shift+o"]);
    send(r#"print -r -- "$pane_side" > "$KAJO_TERMINAL_TEST_STATE/left-ready""#);
    assert_eq!(observed(&fixture.0, "left-ready"), "left");
    assert_eq!(observed(&fixture.0, "published"), "Opened json in Kajo.");
    send(r#"print -r -- "$pane_side" > "$KAJO_TERMINAL_TEST_STATE/after-publish""#);
    assert_eq!(observed(&fixture.0, "after-publish"), "left");
    keys(&["key", "ctrl+shift+k"]);
    send("Back to Terminal");
    send(r#"print -r -- "$pane_side" > "$KAJO_TERMINAL_TEST_STATE/after-inspector""#);
    assert_eq!(observed(&fixture.0, "after-inspector"), "right");

    keys(&["key", "ctrl+shift+j"]);
    let split_git = wait_for("open Git review from the right pane", || {
        visible_window("^Kajo Workbench — Git: Review Worktree$")
    });
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+o"]);
    send(r#"print -r -- "$pane_side" > "$KAJO_TERMINAL_TEST_STATE/while-git""#);
    assert_eq!(observed(&fixture.0, "while-git"), "left");
    keys(&["windowfocus", "--sync", &split_git]);
    keys(&["key", "Escape"]);
    wait_for("close the Git review in the split tab", || {
        visible_window("^Kajo Workbench").is_none().then_some(())
    });
    send(r#"print -r -- "$pane_side" > "$KAJO_TERMINAL_TEST_STATE/after-split-git""#);
    assert_eq!(observed(&fixture.0, "after-split-git"), "right");
    keys(&["key", "ctrl+shift+j"]);
    wait_for(
        "reopen Git review before closing its source terminal",
        || visible_window("^Kajo Workbench — Git: Review Worktree$"),
    );
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+w"]);
    let confirm_close = wait_for("close confirmation for a live terminal", || {
        visible_window("^Close Terminal$")
    });
    keys(&["windowfocus", "--sync", &confirm_close]);
    keys(&["key", "alt+c"]);
    wait_for("close confirmation accepted", || {
        visible_window("^Close Terminal$").is_none().then_some(())
    });
    wait_for("right shell exits even with its Git result open", || {
        let status = app.0.try_wait().unwrap();
        assert!(
            status.is_none(),
            "Closing one pane terminated the GTK app: {status:?}"
        );
        (unsafe { libc::kill(right.0, 0) } != 0).then_some(())
    });
    if let Some(result) = visible_window("^Kajo Workbench — Git: Review Worktree$") {
        if xdo(&["windowfocus", "--sync", &result]).status.success() {
            keys(&["key", "Escape"]);
        }
    }
    wait_for("close the orphaned Git result", || {
        visible_window("^Kajo Workbench").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    send(r#"print -r -- "${pane_side}:$$" > "$KAJO_TERMINAL_TEST_STATE/after-close-pane""#);
    assert_eq!(
        observed(&fixture.0, "after-close-pane"),
        format!("left:{}", left.0)
    );
    wait_for("custom name survives closing one pane", || {
        visible_window("^Kajo — Release notes$")
    });
    rename_tab();
    keys(&["key", "ctrl+a", "BackSpace", "Return"]);
    wait_for("clearing the name restores the shell title", || {
        visible_window("^Kajo — Shell task running$")
    });
    println!(
        "PASS tab name survives a shell title update, split and pane close; clearing restores the automatic title"
    );
    println!(
        "PASS split PTYs share the worktree but have distinct state, resize by keyboard, and restore the publishing pane without stealing focus"
    );
    println!(
        "PASS closing a live pane hangs up its shell even with its Git result open; the other shell survives"
    );

    // Xvfb supplies a private clipboard. Capture the exact bytes delivered to the live PTY.
    gtk::init().unwrap();
    use gtk::gdk::prelude::*;
    let clipboard = gtk::gdk::Display::default().unwrap().clipboard();
    let sample = "e\u{301} · 日本語 · 🚀";
    let expected = format!("\u{1b}[200~{sample}\u{1b}[201~");
    send(&format!(
        r#"stty raw -echo; printf '\033[?2004h'; print -r -- ready > "$KAJO_TERMINAL_TEST_STATE/paste-ready"; dd bs=1 count={} of="$KAJO_TERMINAL_TEST_STATE/pasted" 2>/dev/null; stty sane; printf '\033[?2004l'"#,
        expected.len(),
    ));
    assert_eq!(observed(&fixture.0, "paste-ready"), "ready");
    clipboard.set_text(sample);
    // The V key of a Russian keyboard types no Latin letter, with Shift either.
    let russian = RussianKeyboard::new();
    keys(&["key", "ctrl+shift+55"]);
    drop(russian);
    let pasted = wait_for("clipboard reached the PTY", || {
        while gtk::glib::MainContext::default().iteration(false) {}
        fs::read(fixture.0.join("pasted"))
            .ok()
            .filter(|bytes| bytes.len() >= expected.len())
    });
    assert_eq!(pasted, expected.as_bytes());
    println!(
        "PASS native clipboard paste preserved combining text, CJK and emoji inside bracketed-paste markers"
    );

    if std::env::var_os("KAJO_TMUX_PROBE").is_some() {
        let socket = fixture.0.join("tmux.sock");
        send(
            r#"tmux -S "$KAJO_TERMINAL_TEST_STATE/tmux.sock" -f /dev/null new-session -s kajo /usr/bin/zsh -dfi"#,
        );
        wait_for("isolated tmux session starts", || {
            Command::new("tmux")
                .arg("-S")
                .arg(&socket)
                .args(["has-session", "-t", "kajo"])
                .output()
                .ok()
                .filter(|result| result.status.success())
        });
        send(r#"[[ -n "$TMUX" ]] && print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/in-tmux""#);
        assert_eq!(observed(&fixture.0, "in-tmux"), repo.to_str().unwrap());
        keys(&["key", "ctrl+b", "d"]);
        send(r#"[[ -z "$TMUX" ]] && print -r -- "$$" > "$KAJO_TERMINAL_TEST_STATE/tmux-detached""#);
        assert_eq!(observed(&fixture.0, "tmux-detached"), left.0.to_string());
        let status = Command::new("tmux")
            .arg("-S")
            .arg(&socket)
            .arg("kill-server")
            .status()
            .unwrap();
        assert!(status.success());
        println!(
            "PASS an isolated tmux session ran in the worktree and detached to the original shell"
        );
    }

    keys(&["key", "ctrl+shift+a"]);
    let dialog = wait_for("reviewable agent launch dialog", || {
        visible_window("^Start an agent$")
    });
    keys(&["windowfocus", "--sync", &dialog]);
    keys(&["mousemove", "--window", &dialog, "110", "155", "click", "1"]);
    let task = "--review $(literal task)";
    keys(&["type", "--clearmodifiers", "--delay", "7", "--", task]);
    let bounds = xdo(&["getwindowgeometry", "--shell", &dialog]);
    let bounds = String::from_utf8(bounds.stdout).unwrap();
    let dimension = |name: &str| {
        bounds
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    let right = (dimension("WIDTH=") - 45).to_string();
    let bottom = (dimension("HEIGHT=") - 20).to_string();
    keys(&[
        "mousemove",
        "--window",
        &dialog,
        &right,
        &bottom,
        "click",
        "1",
    ]);
    let args = observed(&fixture.0, "agent-args");
    assert_eq!(
        args,
        format!(
            "{}\nrun\n--scope={}\n--intent={task}\n--task={task}\n--\ncodex",
            repo.display(),
            repo.display()
        )
    );
    println!("PASS agent launch handed the exact worktree and literal task to the Toimija fixture");
    assert_eq!(
        observed(&fixture.0, "attention-sent"),
        "Requested attention in Kajo."
    );
    let forged = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", &data)
        .env("KAJO_ATTENTION_TOKEN", "0".repeat(32))
        .args(["attention", "Spoofed"])
        .output()
        .unwrap();
    assert!(!forged.status.success());
    assert!(String::from_utf8_lossy(&forged.stderr).contains("No open Kajo terminal matches"));
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+Page_Up"]);
    send(r#"print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/before-attention""#);
    assert_eq!(
        observed(&fixture.0, "before-attention"),
        repo.to_str().unwrap()
    );
    keys(&["key", "ctrl+shift+s"]);
    let sessions = wait_for("Agent Sessions dialog", || {
        visible_window("^Agent Sessions$")
    });
    keys(&["windowfocus", "--sync", &sessions]);
    keys(&["key", "Return"]);
    wait_for("jump closes the Agent Sessions dialog", || {
        visible_window("^Agent Sessions$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    send("session picker jump");
    assert_eq!(
        observed(&fixture.0, "agent-session-jump"),
        "session picker jump"
    );
    println!("PASS Agent Sessions resolved the reported launcher and focused its terminal");
    keys(&["key", "ctrl+shift+d"]);
    await_prompt(&fixture.0);
    send(r#"print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/beside-agent""#);
    assert_eq!(observed(&fixture.0, "beside-agent"), repo.to_str().unwrap());
    keys(&["key", "ctrl+shift+n"]);
    send("human decision");
    assert_eq!(observed(&fixture.0, "agent-reply"), "human decision");
    println!(
        "PASS a shell ran beside the agent in its worktree; attention returned to the waiting agent only on request"
    );
    drop(app);

    fs::write(&workspace_file, b"{bad workspace").unwrap();
    fs::remove_file(fixture.0.join("ready")).unwrap();
    let (_app, _window) = start(&fixture.0, &home, &data);
    assert_eq!(observed(&fixture.0, "ready"), home.to_str().unwrap());
    send(r#"print -r -- "$PWD" > "$KAJO_TERMINAL_TEST_STATE/degraded-cwd""#);
    assert_eq!(observed(&fixture.0, "degraded-cwd"), home.to_str().unwrap());
    assert_eq!(fs::read(&workspace_file).unwrap(), b"{bad workspace");
    println!("PASS broken workspace storage did not prevent shell input or overwrite data");
}

#[test]
fn a_corrupt_shortcuts_file_keeps_every_default_key_and_is_never_overwritten() {
    let _display = display();
    let root =
        PathBuf::from("/tmp").join(format!("kajo-gtk-corrupt-shortcuts-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let home = fixture.0.join("home");
    let data = fixture.0.join("data");
    fs::create_dir(&home).unwrap();
    DirBuilder::new().mode(0o700).create(&data).unwrap();
    fs::write(home.join(".zshrc"), READY_ZSHRC).unwrap();
    let shortcuts = data.join("shortcuts.json");
    let corrupt = br#"{"builtin.new-shell": "#;
    fs::write(&shortcuts, corrupt).unwrap();

    let (_app, window) = start(&fixture.0, &home, &data);
    observed(&fixture.0, "ready");
    let shells =
        || fs::read_to_string(fixture.0.join("ready")).map_or(0, |text| text.lines().count());
    // Give a key a moment to do something it must not do.
    let settle = || thread::sleep(Duration::from_millis(600));
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+t"]);
    wait_for(
        "the default New Shell key with a corrupt shortcuts file",
        || (shells() == 2).then_some(()),
    );

    // Set Shortcut must refuse rather than save over a file it cannot read.
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+k"]);
    keys(&["type", "--delay", "7", "New Shell"]);
    keys(&["key", "alt+s"]);
    let dialog = wait_for("shortcut recording dialog", || {
        visible_window("^Set Shortcut$")
    });
    keys(&["windowfocus", "--sync", &dialog]);
    keys(&["key", "ctrl+shift+y"]);
    wait_for("the recording dialog closes", || {
        visible_window("^Set Shortcut$").is_none().then_some(())
    });
    settle();
    assert_eq!(
        fs::read(&shortcuts).unwrap(),
        corrupt,
        "an unreadable shortcuts file was overwritten"
    );
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+y"]);
    settle();
    assert_eq!(shells(), 2, "a refused binding ran its command");
    keys(&["key", "ctrl+shift+t"]);
    wait_for("the default key after the refused binding", || {
        (shells() == 3).then_some(())
    });
    println!(
        "PASS a corrupt shortcuts file kept every default key, refused a new binding and was never overwritten"
    );
}

#[test]
fn native_return_preserves_the_starting_workspace_after_cd_and_split() {
    use kajo::context::{snapshot, RecordKind};
    let _display = display();

    let root = PathBuf::from("/tmp").join(format!("kajo-gtk-return-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let home = fixture.0.join("home");
    let data = fixture.0.join("data");
    let first = fixture.0.join("current dir");
    let second = fixture.0.join("split dir");
    for path in [&home, &first, &second] {
        fs::create_dir(path).unwrap();
    }
    DirBuilder::new().mode(0o700).create(&data).unwrap();
    fs::write(home.join(".zshrc"), READY_ZSHRC).unwrap();
    let (_app, window) = start(&fixture.0, &home, &data);
    assert_eq!(observed(&fixture.0, "ready"), home.to_str().unwrap());
    send(&format!(
        "cd '{}' && pwd > \"$KAJO_TERMINAL_TEST_STATE/first-cwd\"",
        first.display()
    ));
    assert_eq!(observed(&fixture.0, "first-cwd"), first.to_str().unwrap());
    keys(&["key", "ctrl+shift+t"]);
    wait_for("new tab inherits live cwd", || {
        fs::read_to_string(fixture.0.join("ready"))
            .ok()
            .filter(|s| s.lines().last() == first.to_str())
    });
    await_new_shell(&fixture.0);
    send(&format!(
        "cd '{}' && pwd > \"$KAJO_TERMINAL_TEST_STATE/second-cwd\"",
        second.display()
    ));
    assert_eq!(observed(&fixture.0, "second-cwd"), second.to_str().unwrap());
    keys(&["key", "ctrl+shift+d"]);
    wait_for("split inherits live cwd", || {
        fs::read_to_string(fixture.0.join("ready"))
            .ok()
            .filter(|s| s.lines().last() == second.to_str())
    });
    await_new_shell(&fixture.0);
    send(
        r#"printf '{"round":"gtk"}\n' | "$KAJO_TERMINAL_TEST_CLI" view json && "$KAJO_TERMINAL_TEST_CLI" attention 'GTK review ready' && pwd > "$KAJO_TERMINAL_TEST_STATE/returned""#,
    );
    assert_eq!(observed(&fixture.0, "returned"), second.to_str().unwrap());
    let report = snapshot(&data, home.to_str().unwrap()).unwrap();
    assert_eq!(report.records.len(), 2);
    assert_eq!(report.records[0].kind, RecordKind::Attention);
    assert!(report.records[0].outstanding);
    assert_eq!(report.records[1].kind, RecordKind::Publication);
    assert!(report.records[1].has_evidence);
    let request_source = report.records[0].source.as_ref().unwrap();
    let result_source = report.records[1].source.as_ref().unwrap();
    assert_eq!(request_source.terminal, result_source.terminal);
    assert_ne!(
        request_source.receipt.as_deref().unwrap(),
        result_source.terminal
    );
    assert!(result_source.receipt.is_none());
    for unexpected in [&first, &second] {
        assert!(snapshot(&data, unexpected.to_str().unwrap())
            .unwrap()
            .records
            .is_empty());
    }
    println!(
        "PASS new tab and split each inherited the live cwd, and socket publications and attention used the original workspace"
    );

    let outside = fixture.0.join("outside.json");
    fs::write(&outside, r#"{ "unattributed": true }"#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", &data)
        .env_remove("KAJO_PANE_TOKEN")
        .args(["view", "json"])
        .stdin(fs::File::open(outside).unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        snapshot(&data, home.to_str().unwrap())
            .unwrap()
            .records
            .len(),
        2
    );
    println!(
        "PASS a publication without a pane token displayed without being attributed to the active workspace"
    );

    let command = |title: &str| {
        keys(&["windowfocus", "--sync", &window]);
        keys(&["key", "ctrl+shift+k"]);
        send(title);
    };
    command("Return");
    let return_window = wait_for("native Return window", || visible_window("^Return$"));
    keys(&["windowfocus", "--sync", &return_window]);
    keys(&["key", "Escape"]);
    wait_for("Escape closes Return", || {
        visible_window("^Return$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    send(r#"pwd > "$KAJO_TERMINAL_TEST_STATE/focus""#);
    assert_eq!(observed(&fixture.0, "focus"), second.to_str().unwrap());
    command("Terminal Settings");
    let settings = wait_for("native settings dialog", || {
        visible_window("^Terminal Settings$")
    });
    keys(&["windowfocus", "--sync", &settings]);
    keys(&["key", "Escape"]);
    wait_for("Escape closes settings", || {
        visible_window("^Terminal Settings$")
            .is_none()
            .then_some(())
    });
    println!(
        "PASS keyboard opened and closed native Return and settings, and Return restored its originating split"
    );
    keys(&["windowfocus", "--sync", &window]);
    send("exit 37");
    let ended = wait_for(
        "natural shell exit recorded in its starting workspace",
        || {
            snapshot(&data, home.to_str().unwrap())
                .unwrap()
                .records
                .into_iter()
                .find(|item| item.kind == RecordKind::TerminalExit)
        },
    );
    assert_eq!(ended.text, "Terminal process exited with status 37.");
    assert!(!ended.outstanding && ended.source.is_none());
    println!("PASS real VTE shell exit was recorded as historical, non-attention evidence");
}

#[test]
fn native_workspaces_reuse_live_shells_restore_layout_and_forget_without_closing() {
    let _display = display();
    let root = PathBuf::from("/tmp").join(format!("kajo-gtk-layout-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let home = fixture.0.join("home");
    let data = fixture.0.join("data");
    let workspace = fixture.0.join("workspace");
    let outside = fixture.0.join("outside");
    let split = fixture.0.join("split");
    for path in [&home, &data, &workspace, &outside, &split] {
        DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    assert!(Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&workspace)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let mut registered = Workspace::default();
    let project = registered.add_project("Probe project").unwrap();
    registered.add_worktree(&project, &workspace).unwrap();
    registered.save(&data.join("workspace.json")).unwrap();
    fs::write(home.join(".zshrc"), READY_ZSHRC).unwrap();

    let command = |window: &str, title: &str| {
        keys(&["windowfocus", "--sync", window]);
        keys(&["key", "ctrl+shift+k"]);
        send(title);
    };
    let dialog = |title: &str| {
        let pattern = format!("^{title}$");
        let selected = wait_for(title, || visible_window(&pattern));
        keys(&["windowfocus", "--sync", &selected]);
        selected
    };
    let open_named = |window: &str| {
        command(window, "Workspaces");
        dialog("Workspaces");
        send("Probe Layout");
        wait_for("navigator activated the selection", || {
            visible_window("^Workspaces$").is_none().then_some(())
        });
        keys(&["windowfocus", "--sync", window]);
    };
    let shell_state = |marker: &str| {
        send(&format!(
            r#"print -r -- "$PWD|${{KAJO_PROBE_STATE-unset}}" > "$KAJO_TERMINAL_TEST_STATE/{marker}""#
        ));
        observed(&fixture.0, marker)
    };

    let (app, window) = start(&fixture.0, &home, &data);
    assert_eq!(observed(&fixture.0, "ready"), home.to_str().unwrap());
    let navigation_file = data.join("navigation.json");
    assert!(
        !navigation_file.exists(),
        "startup should not remember a workspace"
    );
    command(&window, "Open Selected Worktree");
    wait_for("worktree shell started", || {
        fs::read_to_string(fixture.0.join("ready"))
            .ok()
            .filter(|text| text.lines().nth(1) == workspace.to_str())
    });
    command(&window, "Workspaces");
    dialog("Workspaces");
    send("no such workspace");
    assert!(visible_window("^Workspaces$").is_some());
    keys(&["key", "ctrl+a"]);
    send(workspace.to_str().unwrap());
    wait_for("recent workspace selected by path", || {
        visible_window("^Workspaces$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    assert_eq!(
        shell_state("recent"),
        format!("{}|unset", workspace.display())
    );
    send(&format!("cd '{}'", outside.display()));
    command(&window, "Rename Tab");
    dialog("Rename Tab");
    send("Outside tab");
    wait_for("tab renamed", || {
        visible_window("^Rename Tab$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    keys(&["key", "ctrl+shift+t"]);
    wait_for("second workspace tab", || {
        fs::read_to_string(fixture.0.join("ready"))
            .ok()
            .filter(|text| text.lines().nth(2) == outside.to_str())
    });
    await_new_shell(&fixture.0);
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/unsplit-layout-grid""#);
    let unsplit = observed(&fixture.0, "unsplit-layout-grid");
    command(&window, "Split Terminal Below");
    wait_for("split workspace tab", || {
        fs::read_to_string(fixture.0.join("ready"))
            .ok()
            .filter(|text| text.lines().nth(3) == outside.to_str())
    });
    await_new_shell(&fixture.0);
    send(&format!(
        "cd '{}' && KAJO_PROBE_STATE=live",
        split.display()
    ));
    assert_eq!(
        shell_state("before-save"),
        format!("{}|live", split.display())
    );
    send(r#"stty size > "$KAJO_TERMINAL_TEST_STATE/stacked-layout-grid""#);
    let dimension = |grid: &str, axis| {
        grid.split_whitespace()
            .nth(axis)
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    let stacked = observed(&fixture.0, "stacked-layout-grid");
    let (rows, full_rows) = (dimension(&stacked, 0), dimension(&unsplit, 0));
    assert!(
        (full_rows / 3..=full_rows * 2 / 3).contains(&rows),
        "Stacked split should give the new pane roughly half the rows: {rows}/{full_rows}"
    );
    assert_eq!(
        dimension(&stacked, 1),
        dimension(&unsplit, 1),
        "Stacked split should not split columns"
    );
    command(&window, "Move Tab Left");
    keys(&["key", "ctrl+shift+Page_Down"]);
    assert_eq!(
        shell_state("after-move"),
        format!("{}|unset", outside.display())
    );
    keys(&["key", "ctrl+shift+Page_Up"]);
    assert_eq!(
        shell_state("before-move-back"),
        format!("{}|live", split.display())
    );
    command(&window, "Move Tab Right");
    command(&window, "Save Workspace");
    dialog("Save Workspace");
    let recent: serde_json::Value =
        serde_json::from_slice(&fs::read(&navigation_file).unwrap()).unwrap();
    assert_eq!(recent["entries"][0]["root"], workspace.to_str().unwrap());
    assert!(recent["entries"][0]["name"].is_null());
    send("Probe Layout");
    wait_for("workspace saved", || {
        visible_window("^Save Workspace$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    let layout: serde_json::Value =
        serde_json::from_slice(&fs::read(&navigation_file).unwrap()).unwrap();
    assert_eq!(layout["entries"][0]["root"], workspace.to_str().unwrap());
    assert_eq!(layout["entries"][0]["tabs"][0]["title"], "Outside tab");
    assert_eq!(
        layout["entries"][0]["tabs"][1]["split_directory"],
        split.to_str().unwrap()
    );
    assert_eq!(layout["entries"][0]["tabs"][1]["stacked"], true);
    keys(&["key", "ctrl+shift+Page_Down"]);
    assert_eq!(shell_state("away"), format!("{}|unset", home.display()));
    open_named(&window);
    assert_eq!(shell_state("reused"), format!("{}|live", split.display()));
    command(&window, "Previous Workspace");
    keys(&["windowfocus", "--sync", &window]);
    assert_eq!(shell_state("previous"), format!("{}|unset", home.display()));
    assert_eq!(observed(&fixture.0, "ready").lines().count(), 4);
    println!("PASS named workspace and Previous Workspace reused live shells");
    command(&window, "Return");
    let old_return = wait_for("Return for the first workspace", || {
        visible_window("^Return$")
    });
    command(&window, "Previous Workspace");
    keys(&["windowfocus", "--sync", &window]);
    assert_eq!(
        shell_state("other-with-return"),
        format!("{}|live", split.display())
    );
    command(&window, "Return");
    let new_return = wait_for("Return retargets to the active workspace", || {
        visible_window("^Return$").filter(|id| id != &old_return)
    });
    keys(&["windowfocus", "--sync", &new_return]);
    keys(&["key", "Escape"]);
    wait_for("Return closes after switching", || {
        visible_window("^Return$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    assert_eq!(
        shell_state("return-kept-current"),
        format!("{}|live", split.display())
    );
    println!(
        "PASS a Return window reopens for the current workspace and closes without jumping back"
    );
    drop(app);

    fs::remove_file(fixture.0.join("ready")).unwrap();
    let (app, window) = start(&fixture.0, &home, &data);
    assert_eq!(observed(&fixture.0, "ready"), home.to_str().unwrap());
    assert_eq!(shell_state("startup"), format!("{}|unset", home.display()));
    command(&window, "Open Selected Worktree");
    let restored = wait_for("restored workspace shells", || {
        fs::read_to_string(fixture.0.join("ready"))
            .ok()
            .filter(|text| text.lines().count() == 4)
    });
    assert_eq!(
        restored
            .lines()
            .filter(|line| Some(*line) == outside.to_str())
            .count(),
        2
    );
    assert_eq!(shell_state("fresh"), format!("{}|unset", split.display()));
    keys(&["key", "ctrl+shift+o"]);
    // Restored shells carry the saved workspace key, not their starting directory.
    send(
        r#"printf '{"restored":true}\n' | "$KAJO_TERMINAL_TEST_CLI" view json && pwd > "$KAJO_TERMINAL_TEST_STATE/attributed""#,
    );
    assert_eq!(
        observed(&fixture.0, "attributed"),
        outside.to_str().unwrap()
    );
    assert_eq!(
        kajo::context::snapshot(&data, workspace.to_str().unwrap())
            .unwrap()
            .records
            .len(),
        1
    );
    println!(
        "PASS restart opened only the initial shell; explicit restore created three fresh shells in saved directories with the original Return key"
    );
    drop(app);

    fs::remove_file(fixture.0.join("ready")).unwrap();
    fs::remove_dir(&outside).unwrap();
    let (_app, window) = start(&fixture.0, &home, &data);
    assert_eq!(observed(&fixture.0, "ready"), home.to_str().unwrap());
    open_named(&window);
    wait_for(
        "surviving split was restored without the missing tabs",
        || {
            fs::read_to_string(fixture.0.join("ready"))
                .ok()
                .filter(|s| {
                    s.lines()
                        .eq([home.to_str().unwrap(), split.to_str().unwrap()])
                })
        },
    );
    assert_eq!(shell_state("partial"), format!("{}|unset", split.display()));
    println!("PASS a surviving split opened when its sibling directory was missing");

    command(&window, "Workspaces");
    dialog("Workspaces");
    keys(&["type", "--clearmodifiers", "Probe Layout"]);
    keys(&["key", "--clearmodifiers", "alt+f"]);
    dialog("Forget Workspace");
    keys(&["key", "--clearmodifiers", "alt+f"]);
    dialog("Workspaces");
    keys(&["key", "Escape"]);
    wait_for("navigator closed after forgetting", || {
        visible_window("^Workspaces$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    assert_eq!(
        shell_state("after-forget"),
        format!("{}|unset", split.display())
    );
    let remaining: serde_json::Value =
        serde_json::from_slice(&fs::read(&navigation_file).unwrap()).unwrap();
    let entries = remaining["entries"].as_array().unwrap();
    assert!(entries.is_empty());
    assert_eq!(
        kajo::context::snapshot(&data, workspace.to_str().unwrap())
            .unwrap()
            .records
            .len(),
        1
    );
    println!("PASS Forget Workspace left the live shells and Return context intact");

    send("KAJO_PROBE_STATE=kept");
    let corrupt = b"invalid navigation";
    fs::write(&navigation_file, corrupt).unwrap();
    command(&window, "Previous Workspace");
    keys(&["windowfocus", "--sync", &window]);
    assert_eq!(
        shell_state("before-corrupt-picker"),
        format!("{}|unset", home.display())
    );
    command(&window, "Workspaces");
    dialog("Workspaces");
    send(workspace.to_str().unwrap());
    wait_for("live-only picker closed", || {
        visible_window("^Workspaces$").is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    assert_eq!(
        shell_state("after-corrupt-picker"),
        format!("{}|kept", split.display())
    );
    assert_eq!(fs::read(&navigation_file).unwrap(), corrupt);
    println!(
        "PASS Workspaces switched to an existing zsh with unreadable saved navigation, leaving that file untouched"
    );
}

/// A browser for this home that only writes down what it is asked to open.
#[cfg(feature = "ghostty-pane")]
fn browser(home: &Path, visited: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let program = home.join("browser");
    let visited = visited.display();
    let script =
        format!("#!/bin/sh\nprintf %s \"$1\" > '{visited}.new'; mv '{visited}.new' '{visited}'\n");
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let (applications, config) = (home.join(".local/share/applications"), home.join(".config"));
    fs::create_dir_all(&applications).unwrap();
    fs::create_dir_all(&config).unwrap();
    let scheme = "x-scheme-handler/https";
    let program = program.display();
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Browser\nExec={program} %u\nMimeType={scheme};\n"
    );
    fs::write(applications.join("kajo-test-browser.desktop"), entry).unwrap();
    let default = format!("[Default Applications]\n{scheme}=kajo-test-browser.desktop\n");
    fs::write(config.join("mimeapps.list"), default).unwrap();
}

#[cfg(feature = "ghostty-pane")]
#[test]
fn a_ghostty_shell_takes_keys_beside_a_vte_tab_and_reports_its_directory_title_and_exit() {
    let _display = display();
    // The Ghostty pane sends no function keys yet, so ask with Ctrl+G.
    let root = PathBuf::from("/tmp").join(format!("kajo-ghostty-test-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let home = fixture.0.join("home");
    let data = fixture.0.join("data");
    let place = fixture.0.join("a place");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&place).unwrap();
    DirBuilder::new().mode(0o700).create(&data).unwrap();
    fs::write(home.join(".zshrc"), READY_ZSHRC).unwrap();
    browser(&home, &fixture.0.join("visited"));
    let (_app, window) = start(&fixture.0, &home, &data);
    let ready = || {
        fs::read_to_string(fixture.0.join("ready"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let opened = |count: usize| {
        wait_for("another shell", || (ready().len() == count).then_some(()));
        await_answer(&fixture.0, "ctrl+g");
        ready().last().unwrap().clone()
    };
    // Which engine a shell runs in, by what its environment says.
    let engine = |marker: &str| {
        send(&format!(
            r#"print -r -- "${{VTE_VERSION:-ghostty}} $COLORTERM $TERM_PROGRAM $#KAJO_PANE_TOKEN" > "$KAJO_TERMINAL_TEST_STATE/{marker}""#
        ));
        observed(&fixture.0, marker)
    };
    assert_eq!(engine("first"), "ghostty truecolor Kajo 32");

    // A new shell is a Ghostty one too, in the active shell's directory.
    send(&format!("cd '{}'", place.display()));
    await_answer(&fixture.0, "ctrl+g");
    keys(&["key", "ctrl+shift+t"]);
    assert_eq!(opened(2), place.to_str().unwrap());
    assert_eq!(engine("second"), "ghostty truecolor Kajo 32");
    // Ctrl+C from a key without a Latin letter.
    send(
        r#"stty raw -echo; print on > "$KAJO_TERMINAL_TEST_STATE/raw"; head -c 1 > "$KAJO_TERMINAL_TEST_STATE/byte"; stty sane"#,
    );
    observed(&fixture.0, "raw");
    let russian = RussianKeyboard::new();
    keys(&["key", "ctrl+54"]);
    wait_for("Ctrl+C from a Russian keyboard", || {
        (fs::read(fixture.0.join("byte")).ok()? == [3]).then_some(())
    });
    drop(russian);
    await_answer(&fixture.0, "ctrl+g");
    // Whole keys for a program that asks for them, and only until it stops.
    let asked = |name: &str, flags: &str, sent: &[u8], press: &dyn Fn()| {
        send(&format!(
            r#"stty raw -echo; printf '\033[>{flags}u\033]2;{name} on\007'; {{ head -c {}; timeout --foreground 0.3 cat; }} > "$KAJO_TERMINAL_TEST_STATE/{name}"; printf '\033[<u'; stty sane; printf '\033]2;{name} off\007'"#,
            sent.len()
        ));
        wait_for("a program that asks for keys", || {
            visible_window(&format!("^Kajo — {name} on$"))
        });
        press();
        // On a timeout, say what did arrive.
        let until = Instant::now() + Duration::from_secs(10);
        let read = || fs::read(fixture.0.join(name)).unwrap_or_default();
        while read().len() < sent.len() && Instant::now() < until {
            thread::sleep(Duration::from_millis(20));
        }
        keys(&["keyup", "Up"]);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let first = read();
        let first = &first[..sent.len().min(first.len())];
        assert_eq!(text(first), text(sent), "{name}");
        wait_for("the end of that program", || {
            visible_window(&format!("^Kajo — {name} off$"))
        });
        await_answer(&fixture.0, "ctrl+g");
        // What else came, in the moment after.
        text(&read()[sent.len()..])
    };
    let more = asked(
        "told-apart",
        "1",
        b"\x1b[13;2u\ra\x1b[27u\x1b[A\x1b[105;5u",
        &|| {
            keys(&[
                "key",
                "shift+Return",
                "Return",
                "a",
                "Escape",
                "Up",
                "ctrl+i",
            ])
        },
    );
    assert_eq!(more, "");
    // Return, Tab and Backspace have no release here, so that a shell stays usable.
    let more = asked(
        "releases",
        "3",
        b"\x1b[13;2ub\x1b[98;1:3u\x1b[1;1:1A\x1b[1;1:3A",
        &|| keys(&["key", "shift+Return", "b", "Up"]),
    );
    assert_eq!(more, "");
    let more = asked(
        "repeats",
        "3",
        b"\x1b[1;1:1A\x1b[1;1:2A\x1b[1;1:2A",
        &|| keys(&["keydown", "Up"]),
    );
    assert_eq!(more.trim_start_matches("\x1b[1;1:2A"), "\x1b[1;1:3A");
    // Two keys made this letter, so it is text and neither of them.
    let more = asked("composed", "9", "é".as_bytes(), &|| {
        keys(&["key", "dead_acute", "e"]);
    });
    assert_eq!(more, "");
    // Programs know Ctrl+C by its Latin letter, whatever the key types.
    let more = asked("cyrillic", "1", b"\x1b[99;5u", &|| {
        let _russian = RussianKeyboard::new();
        keys(&["key", "ctrl+54"]);
    });
    assert_eq!(more, "");
    /// A keyboard with Escape and Caps Lock swapped, until this is dropped. Keeps the
    /// options to put back.
    struct SwappedEscape(String);

    impl SwappedEscape {
        fn new() -> Self {
            let guard = Self(keyboard_setting("options:"));
            set_options("caps:swapescape");
            assert_eq!(keyboard_setting("options:"), "caps:swapescape");
            guard
        }
    }

    impl Drop for SwappedEscape {
        fn drop(&mut self) {
            set_options(&self.0);
        }
    }

    /// Exactly these options, with commas between them.
    fn set_options(options: &str) {
        let mut set = Command::new("setxkbmap");
        set.args(["-option", ""]);
        for option in options.split(',').filter(|option| !option.is_empty()) {
            set.args(["-option", option]);
        }
        let set = set.status();
        assert!(
            thread::panicking() || set.is_ok_and(|status| status.success()),
            "could not set {options}"
        );
    }
    // Escape is where Caps Lock was, also when it goes up.
    let more = asked("swapped", "11", b"\x1b[27u\x1b[27;1:3u", &|| {
        let _swapped = SwappedEscape::new();
        keys(&["key", "66"]);
    });
    assert_eq!(more, "");
    send(
        r#"printf '\033]2;Ghostty title\007'; read answer; print -r -- "$answer" > "$KAJO_TERMINAL_TEST_STATE/answer""#,
    );
    wait_for("the program's title", || {
        visible_window("^Kajo — Ghostty title$")
    });
    send("typed");
    assert_eq!(observed(&fixture.0, "answer"), "typed");

    // An address opens in the browser with Ctrl and a click, whole. It fills many rows. The
    // desktop knows what opens `https`, in small letters.
    let address = format!("https://a.example/{}", "0".repeat(1500));
    send("clear; printf 'HTTPS://a.example/%01500d\\n' 0");
    await_answer(&fixture.0, "ctrl+g");
    keys(&["mousemove", "--window", &window, "300", "180", "click", "1"]);
    keys(&["keydown", "ctrl"]);
    thread::sleep(Duration::from_millis(500));
    assert!(!fixture.0.join("visited").exists(), "opened without Ctrl");
    keys(&["click", "1"]);
    keys(&["keyup", "ctrl"]);
    assert_eq!(observed(&fixture.0, "visited"), address);
    await_answer(&fixture.0, "ctrl+g");

    // The app's own keys work from it, and the way back to VTE inherits from it.
    send("cd /");
    await_answer(&fixture.0, "ctrl+g");
    keys(&["key", "ctrl+shift+k"]);
    send("New VTE Shell");
    assert_eq!(opened(3), "/");
    // VTE has its own version there, and both say that this is Kajo.
    let third = engine("third");
    let (version, rest) = third.split_once(' ').unwrap();
    assert!(version.parse::<u32>().is_ok(), "{third}");
    assert_eq!(rest, "truecolor Kajo 32");
    let grid = |marker: &str| {
        send(&format!(
            r#"stty size > "$KAJO_TERMINAL_TEST_STATE/{marker}""#
        ));
        let size = observed(&fixture.0, marker);
        let (rows, cols) = size.split_once(' ').unwrap();
        (rows.parse::<u32>().unwrap(), cols.parse::<u32>().unwrap())
    };
    let vte = grid("vte-grid");
    keys(&["key", "ctrl+shift+Page_Up"]);
    await_answer(&fixture.0, "ctrl+g");
    assert_eq!(engine("back"), "ghostty truecolor Kajo 32");

    // Zoom changes the grid its shell sees, and Ctrl+0 brings it back.
    let before = grid("grid");
    assert_eq!(before, vte, "the same settings give the same grid");
    keys(&["key", "ctrl+equal", "ctrl+equal", "ctrl+equal"]);
    let zoomed = grid("grid-zoomed");
    assert!(
        zoomed.0 < before.0 && zoomed.1 < before.1,
        "{before:?} {zoomed:?}"
    );
    keys(&["key", "ctrl+0"]);
    assert_eq!(grid("grid-reset"), before);

    // Its exit is recorded, and closing it then needs no confirmation.
    send("exit 7");
    wait_for("the recorded exit", || {
        kajo::context::snapshot(&data, home.to_str().unwrap())
            .ok()?
            .records
            .iter()
            .any(|record| record.kind == kajo::context::RecordKind::TerminalExit)
            .then_some(())
    });
    keys(&["key", "ctrl+shift+w"]);
    await_answer(&fixture.0, "ctrl+g");
    assert_ne!(engine("last"), "ghostty truecolor Kajo 32");
}

/// A dialog over `window`. Some have no title to look for, and GTK keeps
/// windows of one pixel that nobody sees.
fn dialog(app: &App, window: &str) -> Option<String> {
    let pid = app.0.id().to_string();
    let search = ["search", "--all", "--onlyvisible", "--pid", &pid];
    let found = xdo(&[&search[..], &["--name", ".*"]].concat());
    let ids = String::from_utf8(found.stdout).unwrap();
    ids.lines()
        .filter(|id| *id != window)
        .find(|id| {
            let size = String::from_utf8(xdo(&["getwindowgeometry", id]).stdout).unwrap();
            size.contains("Geometry: ") && !size.contains("Geometry: 1x1\n")
        })
        .map(str::to_owned)
}

#[test]
fn commands_are_described_rebound_and_reset_by_keyboard_and_other_ctrl_keys_reach_a_program() {
    let _display = display();
    let root = PathBuf::from("/tmp").join(format!("kajo-command-test-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let (home, data) = (fixture.0.join("home"), fixture.0.join("data"));
    fs::create_dir(&home).unwrap();
    DirBuilder::new().mode(0o700).create(&data).unwrap();
    fs::write(home.join(".zshrc"), READY_ZSHRC).unwrap();
    let added = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", &data)
        .args(["plugin", "add", "probe-echo", "Probe Echo", "--"])
        .args(["/bin/echo", "from the probe"])
        .output()
        .unwrap();
    assert!(added.status.success(), "{added:?}");

    let (app, window) = start(&fixture.0, &home, &data);
    let shells =
        || fs::read_to_string(fixture.0.join("ready")).map_or(0, |text| text.lines().count());

    // Kajo takes no plain Ctrl+letter from a program that reads every key.
    send(
        r#"stty raw -echo; print on > "$KAJO_TERMINAL_TEST_STATE/raw"; head -c 26 > "$KAJO_TERMINAL_TEST_STATE/bytes"; stty sane"#,
    );
    observed(&fixture.0, "raw");
    for letter in 'a'..='z' {
        keys(&["key", &format!("ctrl+{letter}")]);
    }
    wait_for("26 control characters", || {
        let bytes = fs::read(fixture.0.join("bytes")).ok()?;
        (bytes.len() == 26).then_some(bytes)
    });
    assert_eq!(
        fs::read(fixture.0.join("bytes")).unwrap(),
        (1..=26).collect::<Vec<u8>>()
    );
    println!("PASS every Ctrl+letter reached a program in raw mode");

    // Opens a command's dialog from the palette and gives it the keyboard.
    let choose = |command: &str, action: &str| {
        keys(&["windowfocus", "--sync", &window]);
        await_prompt(&fixture.0);
        keys(&["key", "ctrl+shift+k"]);
        keys(&["type", "--delay", "7", command]);
        keys(&["key", action]);
        let opened = wait_for("the command's dialog", || dialog(&app, &window));
        keys(&["windowfocus", "--sync", &opened]);
        opened
    };
    let closed = |opened: &str| {
        wait_for("the dialog closes", || {
            (dialog(&app, &window).as_deref() != Some(opened)).then_some(())
        });
    };
    let describe = choose("Probe Echo", "alt+d");
    assert_eq!(visible_window("^Describe Command$"), Some(describe.clone()));
    keys(&["key", "Escape"]);
    closed(&describe);
    keys(&["windowfocus", "--sync", &window]);
    await_prompt(&fixture.0);

    let bindings = || kajo::plugin::load_bindings(&data).unwrap();
    let new_shell_key = || {
        let before = shells();
        keys(&["windowfocus", "--sync", &window]);
        keys(&["key", "ctrl+shift+t"]);
        wait_for("New Shell's own key", || {
            (shells() == before + 1).then_some(())
        });
    };
    // New Shell has this key. Kajo asks first, and Escape keeps both as they were.
    let ask = |to: &[&str]| {
        let record = choose("Probe Echo", "alt+s");
        keys(&["key", "ctrl+shift+t"]);
        closed(&record);
        let replace = wait_for("the question before replacing", || dialog(&app, &window));
        keys(&["windowfocus", "--sync", &replace]);
        keys(to);
        closed(&replace);
    };
    ask(&["key", "Escape"]);
    assert!(bindings().is_empty(), "{:?}", bindings());
    new_shell_key();
    println!(
        "PASS Describe and the question before replacing a key close with Escape and change nothing"
    );

    ask(&["key", "Tab", "Return"]);
    let moved = wait_for("the moved key", || {
        Some(bindings()).filter(|now| !now.is_empty())
    });
    assert_eq!(moved.get("probe-echo.run").unwrap(), "primary+shift+t");
    assert_eq!(moved.get("builtin.new-shell").unwrap(), "");
    let before = shells();
    keys(&["windowfocus", "--sync", &window]);
    await_prompt(&fixture.0);
    keys(&["key", "ctrl+shift+t"]);
    let view = wait_for("the plugin's view", || {
        visible_window("^Kajo Workbench — Probe Echo$")
    });
    keys(&["windowfocus", "--sync", &view]);
    keys(&["key", "Escape"]);
    closed(&view);
    assert_eq!(shells(), before, "the key still opens a shell too");

    // Use Default gives each command back what it came with.
    for command in ["New Shell", "Probe Echo"] {
        let record = choose(command, "alt+s");
        keys(&["key", "Tab", "Tab", "Return"]);
        closed(&record);
    }
    wait_for("the first keys", || bindings().is_empty().then_some(()));
    new_shell_key();
    println!("PASS a key moved to a plugin command ran it, and Use Default gave it back");

    // The Y key of a Russian keyboard is recorded as Y, and runs the command.
    let record = choose("Probe Echo", "alt+s");
    let russian = RussianKeyboard::new();
    keys(&["key", "ctrl+shift+29"]);
    closed(&record);
    wait_for("the recorded key", || {
        (bindings().get("probe-echo.run")? == "primary+shift+y").then_some(())
    });
    drop(russian);
    keys(&["windowfocus", "--sync", &window]);
    await_prompt(&fixture.0);
    let russian = RussianKeyboard::new();
    keys(&["key", "ctrl+shift+29"]);
    wait_for("the plugin's view", || {
        visible_window("^Kajo Workbench — Probe Echo$")
    });
    drop(russian);
    println!("PASS a shortcut was recorded and used on a Russian keyboard");
}

#[test]
fn a_commit_is_inspected_in_its_own_worktree_and_slow_or_failing_plugins_leave_a_draft_alone() {
    let _display = display();
    let root = PathBuf::from("/tmp").join(format!("kajo-inspect-test-{}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    let fixture = Fixture(root);
    let (home, data) = (fixture.0.join("home"), fixture.0.join("data"));
    fs::create_dir(&home).unwrap();
    DirBuilder::new().mode(0o700).create(&data).unwrap();
    // The shell says how large it is whenever that changes, without a command.
    let sizes =
        r#"TRAPWINCH() { print -r -- "$COLUMNS $PWD" >> "$KAJO_TERMINAL_TEST_STATE/widths" }"#;
    fs::write(home.join(".zshrc"), format!("{READY_ZSHRC}{sizes}\n")).unwrap();
    // Plugins get no variable of ours, so this one is told where to leave its mark.
    let failed = fixture.0.join("failed");
    let failing = format!("echo no > '{}'; exit 1", failed.display());
    for (id, label, command) in [
        ("slow", "Slow Probe", &["/bin/sleep", "4"][..]),
        ("failing", "Failing Probe", &["/bin/sh", "-c", &failing][..]),
    ] {
        let added = Command::new(env!("CARGO_BIN_EXE_kajo"))
            .env("KAJO_DATA_DIR", &data)
            .args(["plugin", "add", id, label, "--"])
            .args(command)
            .output()
            .unwrap();
        assert!(added.status.success(), "{added:?}");
    }
    let git = |directory: &Path, args: &[&str]| {
        let output = Command::new("/usr/bin/git")
            .arg("-C")
            .arg(directory)
            .args(["-c", "user.name=Kajo", "-c", "commit.gpgsign=false"])
            .args(["-c", "user.email=test@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let mut registered = Workspace::default();
    let project = registered.add_project("Two checkouts").unwrap();
    for name in ["one", "two"] {
        let repo = fixture.0.join(name);
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let subject = format!("only in {name}");
        git(&repo, &["commit", "-q", "--allow-empty", "-m", &subject]);
        registered.add_worktree(&project, &repo).unwrap();
    }
    registered.save(&data.join("workspace.json")).unwrap();
    let commit = git(&fixture.0.join("one"), &["rev-parse", "HEAD"]);

    let (app, window) = start(&fixture.0, &home, &data);
    // The last width the shell in `repo` was told, if any.
    let width = |repo: &Path| -> Option<u32> {
        let widths = fs::read_to_string(fixture.0.join("widths")).ok()?;
        let mut lines = widths.lines().rev().filter_map(|line| line.split_once(' '));
        let (columns, _) = lines.find(|(_, at)| Some(*at) == repo.to_str())?;
        columns.parse().ok()
    };
    let palette = |command: &str| {
        keys(&["windowfocus", "--sync", &window]);
        keys(&["key", "ctrl+shift+k"]);
        send(command);
    };
    // Finish the line that was begun, and see that nothing of it is missing.
    let finish = |name: &str| {
        keys(&["windowfocus", "--sync", &window]);
        send(&format!(
            r#"'; print -r -- "$draft in $PWD" > "$KAJO_TERMINAL_TEST_STATE/{name}-draft""#
        ));
        let place = fixture.0.join(name.split('-').next().unwrap());
        let whole = format!("half written {name} in {}", place.display());
        assert_eq!(observed(&fixture.0, &format!("{name}-draft")), whole);
    };
    let begin = |name: &str| {
        keys(&[
            "type",
            "--delay",
            "7",
            &format!("draft='half written {name}"),
        ]);
    };

    for name in ["one", "two"] {
        let repo = fixture.0.join(name);
        palette("Workshop");
        if name == "two" {
            // The panel may not be drawn yet, and a second click would close the list.
            wait_for("the list of worktrees", || {
                keys(&["mousemove", "--window", &window, "755", "157", "click", "1"]);
                thread::sleep(Duration::from_millis(250));
                dialog(&app, &window)
            });
            keys(&["key", "Down", "Return"]);
            wait_for("the list closes", || {
                dialog(&app, &window).is_none().then_some(())
            });
        }
        palette("Open Selected Worktree");
        wait_for("a shell in the worktree", || {
            let ready = fs::read_to_string(fixture.0.join("ready")).ok()?;
            (ready.lines().last() == repo.to_str()).then_some(())
        });
        palette("Back to Terminal");
        let full = wait_for("the panel closes", || width(&repo).filter(|now| *now > 70));
        await_prompt(&fixture.0);
        send(&format!("clear; repeat 12 print {commit}"));
        await_prompt(&fixture.0);
        begin(name);
        // A double click selects one of the IDs.
        keys(&["mousemove", "--window", &window, "90", "180"]);
        keys(&["click", "--repeat", "2", "--delay", "60", "1"]);
        palette("Inspect Commit");
        let question = wait_for("the question before inspecting", || dialog(&app, &window));
        keys(&["windowfocus", "--sync", &question]);
        keys(&["key", "Tab", "Return"]);
        if name == "one" {
            wait_for("the commit beside the shell", || {
                width(&repo).filter(|now| *now < full)
            });
            palette("Back to Terminal");
            wait_for("the result closes", || {
                width(&repo).filter(|now| *now == full)
            });
        } else {
            // Kajo asks again only once it has shown what the first answer led to.
            wait_for("the end of the first inspection", || {
                palette("Inspect Commit");
                thread::sleep(Duration::from_millis(250));
                dialog(&app, &window)
            });
            assert_eq!(
                width(&repo),
                Some(full),
                "a commit of another worktree opened"
            );
            keys(&["windowfocus", "--sync", &dialog(&app, &window).unwrap()]);
            keys(&["key", "Escape"]);
            wait_for("the second question closes", || {
                dialog(&app, &window).is_none().then_some(())
            });
        }
        finish(name);
    }
    println!("PASS a selected commit opened from its own worktree and not from another");

    send(r#"print $$ > "$KAJO_TERMINAL_TEST_STATE/pid""#);
    let pid = observed(&fixture.0, "pid");
    begin("two-slow");
    let started = Instant::now();
    palette("Slow Probe");
    let slow = wait_for("the slow plugin's view", || dialog(&app, &window));
    for (tab, name) in [("Page_Up", "one"), ("Page_Down", "two")] {
        keys(&["windowfocus", "--sync", &window]);
        keys(&["key", &format!("ctrl+shift+{tab}")]);
        if name == "one" {
            await_prompt(&fixture.0);
        }
    }
    finish("two-slow");
    // The view gets the command's name with its answer.
    let took = started.elapsed();
    assert!(
        visible_window("^Kajo Workbench — Slow Probe$").is_none(),
        "the shell waited for the plugin: {took:?}"
    );
    keys(&["windowfocus", "--sync", &slow]);
    keys(&["key", "Escape"]);
    wait_for("the slow plugin's view closes", || {
        dialog(&app, &window).is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    begin("two-failing");
    palette("Failing Probe");
    wait_for("the failing plugin's view", || dialog(&app, &window));
    observed(&fixture.0, "failed");
    // It has ended. Leave Kajo a moment to say so.
    thread::sleep(Duration::from_millis(300));
    finish("two-failing");
    send(r#"print $$ > "$KAJO_TERMINAL_TEST_STATE/pid-after""#);
    assert_eq!(observed(&fixture.0, "pid-after"), pid);
    println!("PASS a half-written line and its shell outlived a slow and a failing plugin");

    keys(&["windowfocus", "--sync", &window]);
    let view = dialog(&app, &window).unwrap();
    keys(&["windowfocus", "--sync", &view]);
    keys(&["key", "Escape"]);
    wait_for("the failing plugin's view closes", || {
        dialog(&app, &window).is_none().then_some(())
    });
    keys(&["windowfocus", "--sync", &window]);
    let repo = fixture.0.join("two");
    let full = width(&repo).unwrap();
    begin("two-");
    let report = fixture.0.join("report.json");
    fs::write(&report, r#"{"tests":"green"}"#).unwrap();
    let published = Command::new(env!("CARGO_BIN_EXE_kajo"))
        .env("KAJO_DATA_DIR", &data)
        .env_remove("KAJO_PANE_TOKEN")
        .args(["view", "json"])
        .stdin(fs::File::open(&report).unwrap())
        .output()
        .unwrap();
    assert!(published.status.success(), "{published:?}");
    wait_for("the JSON beside the shell", || {
        width(&repo).filter(|now| *now < full)
    });
    // Nothing gave the keyboard back, so this only arrives if it never left.
    keys(&["type", "--delay", "7", "json"]);
    // Go into the result and leave it by keyboard. The click must hit the list:
    // above it, the gaps between the buttons move with the font.
    keys(&["mousemove", "--window", &window, "720", "470", "click", "1"]);
    keys(&["key", "Escape"]);
    wait_for("Escape closes the JSON", || {
        width(&repo).filter(|now| *now == full)
    });
    finish("two-json");
    send(r#"print $$ > "$KAJO_TERMINAL_TEST_STATE/pid-last""#);
    assert_eq!(observed(&fixture.0, "pid-last"), pid);
    println!(
        "PASS published JSON left a half-written line and the keyboard alone, and Escape went back"
    );

    // A Ghostty tab, in the worktree of the tab it was opened from.
    #[cfg(feature = "ghostty-pane")]
    {
        let commit = git(&repo, &["rev-parse", "HEAD"]);
        let shells = || {
            let ready = fs::read_to_string(fixture.0.join("ready")).unwrap();
            ready.lines().count()
        };
        let before = shells();
        palette("New Shell");
        wait_for("a Ghostty shell", || (shells() > before).then_some(()));
        await_answer(&fixture.0, "ctrl+g");
        send(&format!("clear; repeat 12 print {commit}"));
        await_answer(&fixture.0, "ctrl+g");
        let full = width(&repo).unwrap();
        begin("two-ghostty");
        palette("Inspect Commit");
        thread::sleep(Duration::from_millis(250));
        assert!(dialog(&app, &window).is_none(), "nothing is selected yet");
        keys(&["windowfocus", "--sync", &window]);
        keys(&["mousemove", "--window", &window, "90", "180"]);
        keys(&["click", "--repeat", "2", "--delay", "60", "1"]);
        palette("Inspect Commit");
        let question = wait_for("the question from a Ghostty tab", || dialog(&app, &window));
        keys(&["windowfocus", "--sync", &question]);
        keys(&["key", "Tab", "Return"]);
        wait_for("the commit beside the Ghostty shell", || {
            width(&repo).filter(|now| *now < full)
        });
        palette("Back to Terminal");
        wait_for("the result closes beside Ghostty", || {
            width(&repo).filter(|now| *now == full)
        });
        finish("two-ghostty");
        println!("PASS a commit selected in a Ghostty tab opened beside its half-written line");
    }
}
