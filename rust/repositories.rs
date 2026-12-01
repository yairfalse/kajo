//! The Git repositories a person is working in.
//!
//! Git Graph offers these when the focused shell is not inside a checkout,
//! instead of a file browser. The list comes only from places Kajo already
//! knows about: the directories of live shells, saved and recent workspaces,
//! and Workshop registrations. Nothing is scanned or watched.

use crate::{core::git_command, navigation, process, Workspace};
use serde::Serialize;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

/// Resolving is one short Git call per folder; keep the chooser bounded.
const CANDIDATE_LIMIT: usize = 64;
const RESULT_LIMIT: usize = 40;
const WORKERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A shell open in Kajo right now is inside this repository.
    Live,
    /// A named workspace.
    Saved,
    /// A recently opened folder.
    Recent,
    /// Registered in Workshop.
    Registered,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Repository {
    /// The worktree's top-level directory, as Git reports it.
    pub root: String,
    /// A saved workspace name, or the folder name.
    pub name: String,
    /// The checked-out branch; `None` when detached, unborn or unreadable.
    pub branch: Option<String>,
    pub source: Source,
}

/// Repositories in order of relevance: live shells first (in the order given,
/// so the caller can put the active pane first), then saved and recent
/// workspaces by recency, then Workshop registrations. Missing folders and
/// non-Git folders are left out; a repository appears once, under its most
/// relevant source.
pub fn gather(data: &Path, live: &[String]) -> Vec<Repository> {
    let mut candidates: Vec<(PathBuf, Source, Option<String>)> = live
        .iter()
        .map(|directory| (PathBuf::from(directory), Source::Live, None))
        .collect();
    // An unreadable store narrows the list instead of hiding it.
    for entry in navigation::load(data).unwrap_or_default() {
        let source = if entry.name.is_some() {
            Source::Saved
        } else {
            Source::Recent
        };
        candidates.push((entry.root.into(), source, entry.name));
    }
    if let Ok(workshop) = Workspace::load(&data.join("workspace.json")) {
        for project in workshop.projects {
            for root in project.repositories {
                candidates.push((root.into(), Source::Registered, None));
            }
        }
    }
    let mut seen = HashSet::new();
    candidates
        .retain(|(path, ..)| path.is_absolute() && path.is_dir() && seen.insert(path.clone()));
    candidates.truncate(CANDIDATE_LIMIT);

    let resolved = resolve_all(candidates.iter().map(|(path, ..)| path.as_path()));
    let mut roots = HashSet::new();
    let mut repositories = Vec::new();
    for ((_, source, saved_name), found) in candidates.into_iter().zip(resolved) {
        let Some((root, branch)) = found else {
            continue;
        };
        if !roots.insert(root.clone()) {
            continue;
        }
        let name = saved_name.unwrap_or_else(|| {
            Path::new(&root)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.clone())
        });
        repositories.push(Repository {
            root,
            name,
            branch,
            source,
        });
        if repositories.len() == RESULT_LIMIT {
            break;
        }
    }
    repositories
}

/// Resolve folders concurrently; each result keeps its input position.
fn resolve_all<'a>(paths: impl Iterator<Item = &'a Path>) -> Vec<Option<(String, Option<String>)>> {
    let paths: Vec<&Path> = paths.collect();
    let mut results = vec![None; paths.len()];
    let chunk = paths.len().div_ceil(WORKERS).max(1);
    thread::scope(|scope| {
        for (paths, results) in paths.chunks(chunk).zip(results.chunks_mut(chunk)) {
            scope.spawn(move || {
                for (path, result) in paths.iter().zip(results) {
                    *result = resolve(path);
                }
            });
        }
    });
    results
}

/// One Git call: the top-level directory and, when on a branch, its name.
fn resolve(directory: &Path) -> Option<(String, Option<String>)> {
    let mut command = git_command(directory).ok()?;
    command.args([
        "rev-parse",
        "--show-toplevel",
        "--symbolic-full-name",
        "HEAD",
    ]);
    let output = process::run(&mut command, &[], 8192, Duration::from_secs(2), None, false).ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines = text.lines();
    let root = lines.next().filter(|root| Path::new(root).is_absolute())?;
    if output.truncated {
        return None;
    }
    if !output.status.success() {
        // An unborn branch fails on HEAD but still names the worktree.
        let root = crate::resolve_worktree(directory).ok()?;
        return Some((root, None));
    }
    let branch = lines
        .next()
        .and_then(|reference| reference.strip_prefix("refs/heads/"))
        .map(str::to_owned);
    Some((root.to_owned(), branch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, DirBuilder},
        os::unix::fs::DirBuilderExt,
        process::Command,
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "kajo-repositories-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn repository(&self, name: &str, commit: bool) -> String {
            let path = self.0.join(name);
            fs::create_dir_all(path.join("src/deep")).unwrap();
            let git = |args: &[&str]| {
                let status = Command::new("/usr/bin/git")
                    .current_dir(&path)
                    .args([
                        "-c",
                        "user.name=Kajo",
                        "-c",
                        "user.email=test@example.invalid",
                    ])
                    .args(["-c", "commit.gpgsign=false"])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(status.status.success(), "{status:?}");
            };
            git(&["init", "-q", "-b", "main"]);
            if commit {
                git(&["commit", "-q", "--allow-empty", "-m", "start"]);
            }
            path.to_string_lossy().into_owned()
        }

        fn data(&self) -> PathBuf {
            let data = self.0.join("data");
            DirBuilder::new().mode(0o700).create(&data).unwrap();
            data
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn live_shells_come_first_and_resolve_to_their_repository_root() {
        let fixture = Fixture::new();
        let data = fixture.data();
        let alpha = fixture.repository("alpha", true);
        let beta = fixture.repository("beta", true);
        let plain = fixture.0.join("plain");
        fs::create_dir(&plain).unwrap();
        navigation::remember(&data, &alpha).unwrap();
        navigation::save(&data, &beta, "Beta work", Vec::new()).unwrap();

        let live = [
            format!("{beta}/src/deep"),
            plain.to_string_lossy().into_owned(),
            format!("{alpha}/src"),
        ];
        let found = gather(&data, &live);

        let summary: Vec<_> = found
            .iter()
            .map(|r| (r.root.as_str(), r.source, r.branch.as_deref()))
            .collect();
        assert_eq!(
            summary,
            [
                (beta.as_str(), Source::Live, Some("main")),
                (alpha.as_str(), Source::Live, Some("main")),
            ],
            "a plain folder is skipped and each repository appears once"
        );
        assert_eq!(found[0].name, "beta", "a live shell is named by its folder");
    }

    #[test]
    fn workspaces_and_registrations_follow_live_shells_by_recency() {
        let fixture = Fixture::new();
        let data = fixture.data();
        let registered = fixture.repository("registered", true);
        let saved = fixture.repository("saved", true);
        let recent = fixture.repository("recent", false);
        let missing = fixture.0.join("gone").to_string_lossy().into_owned();
        navigation::save(&data, &saved, "Saved name", Vec::new()).unwrap();
        navigation::remember(&data, &missing).unwrap();
        navigation::remember(&data, &recent).unwrap();
        let mut workshop = Workspace::default();
        workshop.projects.push(crate::Project {
            id: "00000000-0000-0000-0000-000000000000".into(),
            name: "Project".into(),
            repositories: vec![registered.clone(), saved.clone()],
        });
        workshop.save(&data.join("workspace.json")).unwrap();

        let found = gather(&data, &[]);

        let summary: Vec<_> = found
            .iter()
            .map(|r| (r.name.as_str(), r.source, r.branch.as_deref()))
            .collect();
        assert_eq!(
            summary,
            [
                ("recent", Source::Recent, None),
                ("Saved name", Source::Saved, Some("main")),
                ("registered", Source::Registered, Some("main")),
            ],
            "most recent first, missing folders skipped, an unborn branch has no name"
        );
    }

    #[test]
    fn unreadable_stores_and_relative_paths_leave_live_shells_available() {
        let fixture = Fixture::new();
        let data = fixture.data();
        let live = fixture.repository("live", true);
        fs::write(data.join("navigation.json"), b"not json").unwrap();
        fs::write(data.join("workspace.json"), b"{").unwrap();

        let found = gather(&data, &["relative/path".into(), live.clone()]);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].root, live);
    }
}
