//! What a word in a terminal is, when it is no web address: a file, a folder or a commit of
//! this computer. Output can be written to deceive. So only what is there counts, the whole
//! path is told before a click, and a click shows it and never runs it.
use kajo::{resolve_commit, workbench::preview_file, Result, ViewData};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    File(PathBuf, Option<(usize, Option<usize>)>),
    Folder(PathBuf),
    Commit { id: String, directory: String },
}

/// Programs whose output is about another computer, or about files that are not this one's.
const ELSEWHERE: [&str; 9] = [
    "ssh",
    "mosh-client",
    "telnet",
    "docker",
    "podman",
    "kubectl",
    "toolbox",
    "distrobox",
    "kajo",
];

/// Whether the program in front in this shell shows another machine.
pub fn elsewhere(shell: i32) -> bool {
    let front = fs::read_to_string(format!("/proc/{shell}/stat"))
        .ok()
        .and_then(|stat| {
            let rest = stat.rsplit_once(')')?.1;
            rest.split_whitespace().nth(5)?.parse::<i32>().ok()
        });
    front
        .and_then(|group| fs::read_to_string(format!("/proc/{group}/comm")).ok())
        .is_some_and(|name| ELSEWHERE.contains(&name.trim()))
}

/// What `word` leads to for a shell in `directory`, and the words that tell it. It looks at
/// the disk and can ask Git, so not on the main thread.
pub fn find(word: &str, directory: &Path, home: Option<&Path>) -> Option<(String, Place)> {
    if word.starts_with("file:") {
        let (path, host) = gtk::glib::filename_from_uri(word).ok()?;
        let here = host.is_none_or(|host| {
            host.is_empty() || host == "localhost" || host == gtk::glib::host_name()
        });
        return here.then(|| file(&path, None)).flatten();
    }
    // A dot or a slash alone is punctuation more often than a place.
    if word.chars().all(|c| "./~".contains(c)) {
        return None;
    }
    let whole = paths(word, directory, home);
    let place = whole.iter().find_map(|path| file(path, None)).or_else(|| {
        let (name, at) = located(word)?;
        (paths(name, directory, home).iter()).find_map(|path| file(path, Some(at)))
    });
    place.or_else(|| {
        let id = resolve_commit(directory, word).ok()?;
        let directory = directory.to_str().filter(|path| plain(path))?.to_owned();
        // Enough of it to compare, so that the folder fits beside it.
        let told = format!("commit {} in {directory}", &id[..12]);
        Some((told, Place::Commit { id, directory }))
    })
}

/// The file as text, at its line if it has that one.
pub fn preview(path: &Path, at: Option<(usize, Option<usize>)>) -> Result<ViewData> {
    let line = at.and_then(|(line, _)| {
        let name = path.file_name()?.to_str()?;
        preview_file(path.parent()?, Some(&format!("{name}:{line}"))).ok()
    });
    line.map_or_else(|| preview_file(path, None), Ok)
}

fn paths(name: &str, directory: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    if let Some(rest) = name.strip_prefix("~/") {
        return home.map(|home| home.join(rest)).into_iter().collect();
    }
    let mut paths = vec![directory.join(name)];
    // Git writes `a/` and `b/` before the names in a diff.
    if let Some(rest) = name.strip_prefix("a/").or(name.strip_prefix("b/")) {
        if !rest.starts_with('/') {
            paths.push(directory.join(rest));
        }
    }
    paths
}

/// `name:line`, `name:line:column`, and with more after it, as `grep -n` writes.
fn located(word: &str) -> Option<(&str, (usize, Option<usize>))> {
    let number = |part: &str| part.parse::<usize>().ok().filter(|n| *n > 0);
    word.match_indices(':').find_map(|(at, _)| {
        let mut rest = word[at + 1..].split(':');
        let line = rest.next().and_then(number)?;
        let name = &word[..at];
        (!name.is_empty()).then(|| (name, (line, rest.next().and_then(number))))
    })
}

fn file(path: &Path, at: Option<(usize, Option<usize>)>) -> Option<(String, Place)> {
    // Links in it are followed, so what is told is what opens.
    let path = path.canonicalize().ok()?;
    let told = path.to_str().filter(|path| plain(path))?.to_owned();
    let about = fs::metadata(&path).ok()?;
    if about.is_dir() {
        return at.is_none().then_some((told, Place::Folder(path)));
    }
    let place = at.map_or_else(String::new, |(line, column)| {
        column.map_or(format!(":{line}"), |column| format!(":{line}:{column}"))
    });
    about
        .is_file()
        .then(|| (told + &place, Place::File(path, at)))
}

/// Whether a path reads as what it is: nothing in it is hidden or turns the rest around.
fn plain(path: &str) -> bool {
    !path.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{61c}' | '\u{ad}')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    struct Folder(PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("kajo-places-{name}-{}", std::process::id()));
        fs::create_dir_all(path.join("src")).unwrap();
        fs::write(path.join("src/main.rs"), "one\ntwo\nthree\n").unwrap();
        Folder(path.canonicalize().unwrap())
    }

    #[test]
    fn a_word_leads_to_the_file_that_is_there_and_says_all_of_its_path() {
        let folder = folder("files");
        let root = &folder.0;
        let told = |word: &str| find(word, root, Some(root)).map(|found| found.0);
        let main = format!("{}/src/main.rs", root.display());
        for word in [
            "src/main.rs",
            "./src/main.rs",
            "~/src/main.rs",
            "a/src/main.rs",
            &main,
        ] {
            assert_eq!(told(word).as_deref(), Some(&*main), "{word}");
        }
        for (word, place) in [
            ("src/main.rs:2", ":2"),
            ("src/main.rs:2:5", ":2:5"),
            ("src/main.rs:2:let", ":2"),
            ("src/main.rs:2:5:", ":2:5"),
        ] {
            assert_eq!(told(word), Some(format!("{main}{place}")), "{word}");
        }
        assert_eq!(told("src"), Some(format!("{}/src", root.display())));
        for word in [
            "src/other.rs",
            "src:2",
            "src/main.rs:0",
            "..",
            "/",
            "~/",
            "https://a@b",
            "-",
        ] {
            assert_eq!(told(word), None, "{word}");
        }
        // It is shown at its line, and from the top if it has no such line.
        let main_rs = root.join("src/main.rs");
        assert!(preview(&main_rs, Some((2, None))).is_ok());
        assert!(preview(&main_rs, Some((99, Some(1)))).is_ok());
        // A link tells where it goes, and a pipe is nothing to read.
        std::os::unix::fs::symlink(&main, root.join("notes.txt")).unwrap();
        assert_eq!(told("notes.txt").as_deref(), Some(&*main));
        assert!(Command::new("mkfifo")
            .arg(root.join("pipe"))
            .status()
            .unwrap()
            .success());
        assert_eq!(told("pipe"), None);
        // A name that would turn the rest around, or hide some of it.
        fs::write(root.join("a\u{202e}txt.sh"), "").unwrap();
        assert_eq!(told("a\u{202e}txt.sh"), None);
    }

    #[test]
    fn a_file_address_counts_only_for_this_computer() {
        let folder = folder("address");
        let main = format!("{}/src/main.rs", folder.0.display());
        let told = |word: String| find(&word, Path::new("/"), None).map(|found| found.0);
        let here = gtk::glib::host_name();
        for host in ["", "localhost", &here] {
            assert_eq!(told(format!("file://{host}{main}")).as_ref(), Some(&main));
        }
        assert_eq!(told(format!("file://elsewhere.example{main}")), None);
        assert_eq!(told("file:///etc/%0Apasswd".into()), None);
    }

    #[test]
    fn a_commit_is_told_with_its_repository_and_only_if_the_repository_has_it() {
        let folder = folder("commit");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&folder.0)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@b",
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "-m",
            "one",
        ]);
        let id = git(&["rev-parse", "HEAD"]);
        let root = folder.0.to_str().unwrap();
        let (told, place) = find(&id[..8], &folder.0, None).unwrap();
        assert_eq!(told, format!("commit {} in {root}", &id[..12]));
        assert_eq!(
            place,
            Place::Commit {
                id,
                directory: root.into()
            }
        );
        for word in ["HEAD", "master", "0000000", "abcdef"] {
            assert_eq!(find(word, &folder.0, None), None, "{word}");
        }
    }

    #[test]
    fn a_shell_that_shows_another_machine_has_no_files_here() {
        // The name of a process is that of its file.
        let folder = folder("front");
        for (name, away) in [("ssh", true), ("sleeper", false)] {
            let program = folder.0.join(name);
            fs::copy("/usr/bin/sleep", &program).unwrap();
            let shell = Command::new("script")
                .args(["-qec", &format!("{} 5", program.display()), "/dev/null"])
                .spawn();
            let mut shell = shell.unwrap();
            let started = std::time::Instant::now();
            let seen = loop {
                let children = format!("/proc/{0}/task/{0}/children", shell.id());
                let child = fs::read_to_string(children).unwrap_or_default();
                let named = |pid: i32| {
                    let comm = fs::read_to_string(format!("/proc/{pid}/comm"));
                    comm.is_ok_and(|comm| comm.trim() == name).then_some(pid)
                };
                let child = child
                    .split_whitespace()
                    .next()
                    .and_then(|pid| pid.parse().ok());
                if let Some(pid) = child.and_then(named) {
                    break elsewhere(pid);
                }
                assert!(started.elapsed().as_secs() < 4, "{name} did not start");
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            shell.kill().unwrap();
            shell.wait().unwrap();
            assert_eq!(seen, away, "{name}");
        }
    }
}
