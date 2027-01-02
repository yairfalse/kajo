//! The Git repositories a person is working in.
//!
//! Sources for the repository chooser and Git Graph's Projects view. The
//! chooser uses known checkouts; Projects can also look one level down in
//! a declared workspace and show local activity and attention.

use crate::{
    core::{git_command, resolve_worktree_by, save_json},
    navigation,
    paths::read_optional,
    process, Result, Workspace,
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};

/// Keep chooser discovery bounded.
const CANDIDATE_LIMIT: usize = 64;
const RESULT_LIMIT: usize = 40;
const WORKSPACE_ENTRIES: usize = 512;
const WORKERS: usize = 8;
const LAST_GRAPH: &str = "graph.json";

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
    /// An immediate checkout in the current Projects folder.
    Project,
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

#[derive(Debug, Serialize)]
pub struct Projects {
    pub repositories: Vec<ProjectRepository>,
    pub attention_partial: bool,
    pub inventory_partial: bool,
}

#[derive(Debug, Serialize)]
pub struct ProjectRepository {
    #[serde(flatten)]
    pub repository: Repository,
    pub live_agent: bool,
    pub attention: bool,
    /// The name of the repository's main checkout, also when this is another copy of it.
    pub project: String,
    /// Other known working copies of the same repository. Git Graph draws the branches of
    /// all of them together, so they need no row of their own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub copies: Vec<ProjectRepository>,
}

impl Projects {
    /// Every working copy in a row of its own, those of one repository together.
    pub fn flat(mut self) -> Self {
        self.repositories = (self.repositories.into_iter())
            .flat_map(|mut row| {
                let copies = std::mem::take(&mut row.copies);
                std::iter::once(row).chain(copies)
            })
            .collect();
        self
    }
}

/// Projects uses the sources of the repository chooser, plus immediate
/// checkouts beneath a declared workspace. No recursive scan, and no
/// dependency on the workspace manifest's format or on a Toimija binary.
pub fn projects(
    data: &Path,
    directory: Option<&Path>,
    live: &[String],
    agents: &[String],
) -> Projects {
    let workspace = directory
        .filter(|path| path.is_absolute())
        .and_then(|path| {
            path.ancestors()
                .find(|parent| parent.join(".toimija/workspace.yaml").is_file())
        });
    let mut children = Vec::new();
    let mut inventory_partial = false;
    if let Some(workspace) = workspace {
        match fs::read_dir(workspace) {
            Ok(entries) => {
                for (index, entry) in entries.enumerate() {
                    if index == WORKSPACE_ENTRIES {
                        inventory_partial = true;
                        break;
                    }
                    match entry.and_then(|entry| entry.file_type().map(|kind| (kind, entry.path())))
                    {
                        Ok((kind, path)) if kind.is_dir() => {
                            let git = path.join(".git");
                            if git.is_dir() || git.is_file() {
                                children.push(path);
                            }
                        }
                        Err(_) => inventory_partial = true,
                        _ => {}
                    }
                }
            }
            Err(_) => inventory_partial = true,
        }
        // Only so many are looked at, so those of recent work come first, and a main
        // checkout before its copies.
        let mut seen = HashMap::new();
        children.sort_by_cached_key(|path| {
            let common = common_dir(path);
            let copy = !path.join(".git").is_dir();
            let worked = *(seen.entry(common)).or_insert_with_key(|common| last_work(common));
            (Reverse(worked), copy, path.clone())
        });
    }

    let attention = crate::context::attention_roots(data);
    let attention_partial = attention
        .as_ref()
        .map_or(true, |roots| roots.len() > CANDIDATE_LIMIT);
    let attention: HashSet<_> = resolve_all(
        attention
            .as_deref()
            .unwrap_or_default()
            .iter()
            .take(CANDIDATE_LIMIT)
            .map(Path::new),
    )
    .into_iter()
    .flatten()
    .map(|(root, _)| root)
    .collect();
    let agents: HashSet<_> = resolve_all(agents.iter().take(CANDIDATE_LIMIT).map(Path::new))
        .into_iter()
        .flatten()
        .map(|(root, _)| root)
        .collect();
    let (found, sources_partial) = gather_from(data, live, children, CANDIDATE_LIMIT);
    let mut groups: Vec<(PathBuf, Vec<ProjectRepository>)> = Vec::new();
    for repository in found {
        let common = common_dir(Path::new(&repository.root));
        let main = common.parent().filter(|_| common.ends_with(".git"));
        let project = (main.and_then(Path::file_name)).map_or_else(
            || repository.name.clone(),
            |name| name.to_string_lossy().into(),
        );
        let row = ProjectRepository {
            live_agent: agents.contains(&repository.root),
            attention: attention.contains(&repository.root),
            project,
            copies: Vec::new(),
            repository,
        };
        match groups.iter_mut().find(|(known, _)| *known == common) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((common, vec![row])),
        }
    }
    // What asks for the person comes first, then agents, open shells and the latest work.
    let mut repositories: Vec<_> = (groups.into_iter())
        .map(|(common, mut rows)| {
            // Keep the source ordering within each priority band.
            rows.sort_by_key(|row| (!row.attention, !row.live_agent));
            let quiet = !rows[0].attention;
            let alone = !rows.iter().any(|row| row.live_agent);
            let closed = !(rows.iter()).any(|row| row.repository.source == Source::Live);
            let mut first = rows.remove(0);
            first.copies = rows;
            ((quiet, alone, closed, Reverse(last_work(&common))), first)
        })
        .collect();
    repositories.sort_by_key(|(order, _)| *order);
    let repositories = repositories.into_iter().map(|(_, row)| row).collect();
    Projects {
        repositories,
        attention_partial,
        inventory_partial: inventory_partial || sources_partial,
    }
}

/// The Git folder that all working copies of a repository share, read without starting Git.
/// A checkout that says none is a repository of its own.
fn common_dir(root: &Path) -> PathBuf {
    let text = |path: &Path| {
        let small = fs::metadata(path).is_ok_and(|info| info.is_file() && info.len() <= 8192);
        small.then(|| fs::read_to_string(path).ok()).flatten()
    };
    let dot = root.join(".git");
    let common = if dot.is_dir() {
        Some(dot.clone())
    } else {
        text(&dot).and_then(|link| {
            let own = root.join(link.strip_prefix("gitdir: ")?.trim_end_matches('\n'));
            let common = text(&own.join("commondir"));
            Some(common.map_or(own.clone(), |path| own.join(path.trim_end_matches('\n'))))
        })
    };
    common
        .and_then(|path| path.canonicalize().ok())
        .unwrap_or(dot)
}

/// When someone last committed, switched branches or the like in any working copy of a
/// repository, also in one that is not listed. Git writes these moments to its logs.
fn last_work(common: &Path) -> Option<SystemTime> {
    let moved = |dir: &Path| {
        let time = |name: &str| fs::metadata(dir.join(name)).ok()?.modified().ok();
        time("logs/HEAD").or_else(|| time("HEAD"))
    };
    let copies = fs::read_dir(common.join("worktrees"));
    (copies.into_iter().flatten().take(WORKSPACE_ENTRIES))
        .filter_map(|copy| moved(&copy.ok()?.path()))
        .chain(moved(common))
        .max()
}

#[derive(Serialize, Deserialize)]
struct LastGraph {
    root: String,
}

/// Keep the checkout that Git Graph shows, for when the shell is not in one.
pub fn remember_graph(data: &Path, root: &str) -> Result<()> {
    save_json(&data.join(LAST_GRAPH), &LastGraph { root: root.into() })
}

/// The checkout that Git Graph showed last, if it is still one.
pub fn last_graph(data: &Path) -> Option<String> {
    let bytes = read_optional(&data.join(LAST_GRAPH), 8192).ok()??;
    let last: LastGraph = serde_json::from_slice(&bytes).ok()?;
    let root = Path::new(&last.root);
    let deadline = Instant::now() + Duration::from_secs(2);
    (root.is_absolute() && resolve_worktree_by(root, deadline).ok()? == last.root)
        .then_some(last.root)
}

/// Repositories in order of relevance: live shells first (in the order given,
/// so the caller can put the active pane first), then saved and recent
/// workspaces by recency, then Workshop registrations. Missing folders and
/// non-Git folders are left out; a repository appears once, under its most
/// relevant source.
pub fn gather(data: &Path, live: &[String]) -> Vec<Repository> {
    gather_from(data, live, vec![], RESULT_LIMIT).0
}

fn gather_from(
    data: &Path,
    live: &[String],
    projects: Vec<PathBuf>,
    limit: usize,
) -> (Vec<Repository>, bool) {
    let mut candidates: Vec<(PathBuf, Source, Option<String>)> = live
        .iter()
        .map(|directory| (PathBuf::from(directory), Source::Live, None))
        .collect();
    // Missing stores return an empty result. Failed reads leave the other
    // sources usable, but cannot establish a complete inventory.
    let mut partial = false;
    match navigation::load(data) {
        Ok(entries) => {
            for entry in entries {
                let source = if entry.name.is_some() {
                    Source::Saved
                } else {
                    Source::Recent
                };
                candidates.push((entry.root.into(), source, entry.name));
            }
        }
        Err(_) => partial = true,
    }
    match Workspace::load(&data.join("workspace.json")) {
        Ok(workshop) => {
            for project in workshop.projects {
                for root in project.repositories {
                    candidates.push((root.into(), Source::Registered, None));
                }
            }
        }
        Err(_) => partial = true,
    }
    candidates.extend(
        projects
            .into_iter()
            .map(|path| (path, Source::Project, None)),
    );
    let mut seen = HashSet::new();
    candidates
        .retain(|(path, ..)| path.is_absolute() && path.is_dir() && seen.insert(path.clone()));
    partial |= candidates.len() > CANDIDATE_LIMIT;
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
        if repositories.len() == limit {
            break;
        }
    }
    (repositories, partial)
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

fn resolve(directory: &Path) -> Option<(String, Option<String>)> {
    // Git prints the root literally, including embedded newlines. Keep it
    // separate from the optional branch, which must not determine identity.
    let deadline = Instant::now() + Duration::from_secs(2);
    let root = resolve_worktree_by(directory, deadline).ok()?;
    let branch = (|| {
        let mut command = git_command(Path::new(&root)).ok()?;
        command.args(["rev-parse", "--symbolic-full-name", "HEAD"]);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let output = process::run(&mut command, &[], 8192, remaining, None, false).ok()?;
        if output.truncated || !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        Some(
            text.strip_suffix('\n')?
                .strip_prefix("refs/heads/")?
                .to_owned(),
        )
    })();
    Some((root, branch))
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
    fn projects_prioritizes_verified_signals_and_discovers_only_immediate_checkouts() {
        let fixture = Fixture::new();
        let data = fixture.data();
        let plain = fixture.repository("a-plain", true);
        let agent = fixture.repository("b-agent", true);
        let review = fixture.repository("c-attention", true);
        let nested = fixture.repository("unrelated/nested", true);
        let cwd = fixture.0.join("tools");
        fs::create_dir(&cwd).unwrap();
        fs::create_dir(fixture.0.join(".toimija")).unwrap();
        fs::write(fixture.0.join(".toimija/workspace.yaml"), "").unwrap();
        crate::context::record_attention(&data, &review, "Review this checkout", None).unwrap();
        let live = [plain.clone(), agent.clone()];
        let agents = [format!("{agent}/src/deep")];
        let report = projects(&data, Some(&cwd), &live, &agents);
        let roots: Vec<_> = report
            .repositories
            .iter()
            .map(|row| row.repository.root.as_str())
            .collect();
        assert_eq!(roots, [review.as_str(), agent.as_str(), plain.as_str()]);
        assert!(report.repositories[0].attention);
        assert!(report.repositories[1].live_agent);
        assert!(!report.repositories[2].live_agent);
        assert!(!roots.contains(&nested.as_str()));
        assert!(!report.attention_partial);
        assert!(!report.inventory_partial);

        fs::write(data.join("context.json"), "invalid").unwrap();
        let partial = projects(&data, Some(&cwd), &live, &agents);
        assert!(partial.attention_partial);
        assert_eq!(partial.repositories[0].repository.root, agent);
    }

    #[test]
    fn projects_has_one_row_for_a_repository_and_the_latest_work_first() {
        let fixture = Fixture::new();
        let data = fixture.data();
        fs::create_dir(fixture.0.join(".toimija")).unwrap();
        fs::write(fixture.0.join(".toimija/workspace.yaml"), "").unwrap();
        let old = fixture.repository("a-old", true);
        let main = fixture.repository("b-main", true);
        let fresh = fixture.repository("c-fresh", true);
        let add = |path: &Path| {
            let status = Command::new("/usr/bin/git")
                .args(["-C", &main, "worktree", "add", "-q", "--detach"])
                .arg(path)
                .status();
            assert!(status.unwrap().success());
            path.to_string_lossy().into_owned()
        };
        let copy = add(&fixture.0.join(".b-copy"));
        // Nobody lists this one, but work in it counts for its repository.
        let hidden = add(&fixture.0.join("elsewhere/deep"));
        let worked = |log: String, seconds: u64| {
            let log = fs::File::options().append(true).open(log).unwrap();
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            log.set_modified(time).unwrap();
        };
        worked(format!("{old}/.git/logs/HEAD"), 10);
        worked(format!("{main}/.git/logs/HEAD"), 20);
        let link = fs::read_to_string(format!("{copy}/.git")).unwrap();
        let own = link.trim_end().strip_prefix("gitdir: ").unwrap();
        worked(format!("{own}/logs/HEAD"), 20);
        worked(format!("{main}/.git/worktrees/deep/logs/HEAD"), 40);
        worked(format!("{fresh}/.git/logs/HEAD"), 30);
        let rows = |report: &Projects| -> Vec<_> {
            let row = |row: &ProjectRepository| {
                let copies = row.copies.iter().map(|copy| copy.repository.root.clone());
                (
                    row.project.clone(),
                    row.repository.root.clone(),
                    copies.collect::<Vec<_>>(),
                )
            };
            report.repositories.iter().map(row).collect()
        };

        let report = projects(&data, Some(&fixture.0), &[], &[]);
        let fresh_row = ("c-fresh".to_owned(), fresh.clone(), vec![]);
        let old_row = ("a-old".to_owned(), old.clone(), vec![]);
        let main_row = ("b-main".to_owned(), main.clone(), vec![copy.clone()]);
        assert_eq!(
            rows(&report),
            [main_row, fresh_row.clone(), old_row.clone()]
        );
        let flat = report.flat();
        let roots: Vec<_> = (flat.repositories.iter())
            .map(|row| &row.repository.root)
            .collect();
        assert_eq!(roots, [&main, &copy, &fresh, &old]);

        // A shell in a copy, or an agent, brings that copy to the front under the same name.
        let report = projects(
            &data,
            Some(&fixture.0),
            &[old, copy.clone()],
            std::slice::from_ref(&copy),
        );
        let copy_row = ("b-main".to_owned(), copy, vec![main.clone()]);
        assert_eq!(rows(&report), [copy_row, old_row, fresh_row]);

        // The last graph is kept while its checkout is there.
        assert_eq!(last_graph(&data), None);
        remember_graph(&data, &hidden).unwrap();
        assert_eq!(last_graph(&data).as_ref(), Some(&hidden));
        fs::remove_dir_all(&hidden).unwrap();
        assert_eq!(last_graph(&data), None);
    }

    #[test]
    fn projects_keeps_a_checkout_distinct_from_its_newline_prefix() {
        let fixture = Fixture::new();
        let data = fixture.data();
        let prefix = fixture.repository("other", true);
        let checkout = fixture.repository("other\ncheckout", true);
        fs::create_dir(fixture.0.join(".toimija")).unwrap();
        fs::write(fixture.0.join(".toimija/workspace.yaml"), "").unwrap();

        let report = projects(&data, Some(&fixture.0), &[], &[]);
        let mut targets: Vec<_> = report
            .repositories
            .iter()
            .map(|row| {
                (
                    row.repository.root.as_str(),
                    row.repository.branch.as_deref(),
                )
            })
            .collect();
        targets.sort_unstable();
        assert_eq!(
            targets,
            [
                (prefix.as_str(), Some("main")),
                (checkout.as_str(), Some("main"))
            ]
        );
    }

    #[test]
    fn projects_marks_a_failed_store_partial_without_losing_live_repositories() {
        let fixture = Fixture::new();
        let data = fixture.data();
        let live = [fixture.repository("live", true)];
        for file in ["navigation.json", "workspace.json"] {
            let path = data.join(file);
            fs::write(&path, "invalid").unwrap();
            let report = projects(&data, None, &live, &[]);
            assert!(report.inventory_partial, "{file} was unreadable");
            assert_eq!(report.repositories[0].repository.root, live[0]);
            fs::remove_file(path).unwrap();
        }
        assert!(!projects(&data, None, &live, &[]).inventory_partial);
    }

    #[test]
    fn projects_reports_when_a_workspace_scan_is_limited() {
        let fixture = Fixture::new();
        let data = fixture.data();
        fs::create_dir(fixture.0.join(".toimija")).unwrap();
        fs::write(fixture.0.join(".toimija/workspace.yaml"), "").unwrap();
        for index in 0..=WORKSPACE_ENTRIES {
            fs::File::create(fixture.0.join(format!("not-a-checkout-{index}"))).unwrap();
        }
        let report = projects(&data, Some(&fixture.0), &[], &[]);
        assert!(report.inventory_partial);
        assert!(!report.attention_partial);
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
