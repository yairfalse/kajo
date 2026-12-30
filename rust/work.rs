//! The open work on this machine: what runs in front in each of this user's terminals, in
//! any terminal program. Toimija adds what a piece of work is for, where it is installed.
//! Program names, folders and stated intents leave here. Arguments never do: they can hold
//! secrets.

use crate::workbench::{capture, Keep, Watch, WorkSession, PREVIEW_LIMIT};
use crate::{plugin, Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const FOLDER_LIMIT: usize = 1024;
const INTENT_LIMIT: usize = 200;
const WHO_LIMIT: usize = 40;
const SHOWN: usize = 100;
const REMARKS: usize = 100;
/// Folders in which toimija is asked, and how long all of them may take.
const ASKED: usize = 32;
const PATIENCE: Duration = Duration::from_secs(2);
/// Longer than `kajo-host` waits for a machine.
pub const ANSWER: Duration = Duration::from_secs(40);
/// What starts a desktop after a login, by the 15 letters that Linux keeps of a name.
/// One that is missing here shows its desktop as work, which hides nothing.
const DESKTOP_LOGINS: &[&str] = &[
    "gdm-session-wor",
    "lightdm",
    "plasmalogin-hel",
    "sddm-helper",
];
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "ksh", "dash", "tcsh", "csh", "nu",
];
/// Those that can leave the line to the terminal while they wait at their prompt.
const PLAIN_SHELLS: &[&str] = &["sh", "dash", "csh"];
/// All that a shell which comes to a prompt is started with. Another short option takes a word
/// in one shell and none in the next, so it does not say where a script begins. One that is
/// missing here shows an idle shell as work, which hides nothing.
const TO_A_PROMPT: &[&str] = &[
    "-i",
    "-l",
    "-il",
    "-li",
    "--interactive",
    "--login",
    "--norc",
    "--noprofile",
];
/// The same, for those that are followed by a word of their own.
const TO_A_PROMPT_WITH: &[&str] = &[
    "--rcfile",
    "--init-file",
    "--init-command",
    "--config",
    "--env-config",
];

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Work {
    /// What someone said it is for.
    pub intent: Option<String>,
    /// `None` for a program of another user, such as one under `sudo` on a Mac.
    pub program: Option<String>,
    pub directory: Option<String>,
    /// When it started, in seconds since 1970. Neither this nor `pid` is known of a program
    /// that this user may not see.
    pub since: Option<u64>,
    pub pid: Option<i32>,
    /// The system's number for the terminal's session: its first process, usually the shell.
    /// `None` when it runs outside any terminal.
    pub session: Option<i32>,
    /// The `session` of the work that opened this terminal, as an agent does for its commands
    /// and a terminal app for its tabs.
    #[serde(default)]
    pub within: Option<i32>,
}

/// One machine's answer.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Open {
    pub work: Vec<Work>,
    /// Terminals at a prompt.
    pub idle: usize,
    pub home: Option<String>,
    /// The name of the account whose work this is. A Kajo from before this field says none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who: Option<String>,
    /// Something may be missing; `warnings` says what.
    pub partial: bool,
    pub warnings: Vec<String>,
    /// What toimija remarks on its sessions, as where two of them overlap.
    #[serde(default)]
    pub remarks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Process {
    pid: i32,
    parent: i32,
    group: i32,
    session: i32,
    /// The terminal it belongs to, and the process group in front there.
    terminal: Option<(u64, i32)>,
    since: u64,
    name: String,
    mine: bool,
}

/// One terminal with something in front that is not a shell at its prompt.
struct Seat<'a> {
    session: i32,
    within: Option<i32>,
    /// The process that leads the group in front, if this user may see it.
    front: Option<&'a Process>,
    /// Everything in the terminal, the oldest first.
    all: Vec<&'a Process>,
}

/// The name of a program without what an installation or a login adds: some shells are
/// installed as zsh-5.9, and a login shell can be called -zsh.
fn plain_name(name: &str) -> &str {
    let name = name.trim_start_matches('-');
    name.split_once('-').map_or(name, |(name, _)| name)
}

fn is_shell(name: &str) -> bool {
    SHELLS.contains(&plain_name(name))
}

/// Whether a shell started with these arguments, its own name first, was given nothing to run
/// and so comes to a prompt.
fn comes_to_a_prompt(arguments: &[String]) -> bool {
    let mut left = arguments.iter().skip(1);
    while let Some(argument) = left.next() {
        if TO_A_PROMPT_WITH.contains(&argument.as_str()) {
            left.next();
        } else if !TO_A_PROMPT.contains(&argument.as_str()) {
            return false;
        }
    }
    true
}

/// Whether a shell that is alone in front waits at its prompt, by what it was started with
/// and by whether a line is being edited in its terminal. It can also run a script or a loop
/// of its own commands, for which it starts no other program. What is not known is listed.
fn at_prompt(name: &str, arguments: Option<&[String]>, edits: Option<bool>) -> bool {
    arguments.is_some_and(comes_to_a_prompt)
        && (edits == Some(true) || PLAIN_SHELLS.contains(&plain_name(name)))
}

/// The session of the work that opened the terminal of `process`: of its nearest forebear
/// that is in front in another terminal and not just a shell there.
fn opened_by(process: &Process, processes: &HashMap<i32, &Process>) -> Option<i32> {
    let mut at = process;
    // Longer chains do not occur; a list taken while processes come and go could loop.
    for _ in 0..64 {
        at = processes.get(&at.parent)?;
        if let Some((terminal, front)) = at.terminal {
            let own = process.terminal.is_some_and(|(own, _)| own == terminal);
            if !own && at.group == front && !is_shell(&at.name) {
                return Some(at.session);
            }
        }
    }
    None
}

/// The terminals of this user with work in them, and how many are at a prompt. The one in
/// which `asking`, a process group, is in front is neither: it only asks.
fn seats<'a>(
    processes: &'a [Process],
    asking: i32,
    by_pid: &HashMap<i32, &Process>,
    waits: impl Fn(&Process) -> bool,
) -> (Vec<Seat<'a>>, usize) {
    let mut terminals = BTreeMap::<u64, (i32, Vec<&Process>)>::new();
    for process in processes {
        if let Some((terminal, front)) = process.terminal {
            let seat = terminals.entry(terminal).or_insert((front, Vec::new()));
            seat.1.push(process);
        }
    }
    let mut idle = 0;
    let mut seats = Vec::new();
    for (front, mut all) in terminals.into_values() {
        if front == asking || !all.iter().any(|process| process.mine) {
            continue;
        }
        // The screen that a desktop runs on is a terminal of its own.
        let leader = all.iter().find(|process| process.pid == process.session);
        let opener = leader.and_then(|leader| by_pid.get(&leader.parent));
        if opener.is_some_and(|opener| DESKTOP_LOGINS.contains(&opener.name.as_str())) {
            continue;
        }
        all.sort_by_key(|process| (process.since, process.pid));
        let mut before = all.iter().filter(|process| process.group == front);
        let leader = before
            .clone()
            .find(|process| process.pid == front)
            .or_else(|| before.clone().next())
            .copied();
        if before.all(|process| is_shell(&process.name)) && leader.is_some_and(&waits) {
            idle += 1;
            continue;
        }
        seats.push(Seat {
            session: all[0].session,
            within: opened_by(all[0], by_pid),
            front: leader,
            all,
        });
    }
    (seats, idle)
}

/// A folder as it is named, spaces and all, without what could move a cursor.
fn folder_name(text: &str) -> Option<String> {
    let name: String = text
        .chars()
        .filter(|ch| crate::deck::is_plain(*ch))
        .collect();
    if name.chars().count() <= FOLDER_LIMIT {
        return (!name.is_empty()).then_some(name);
    }
    let cut: String = name.chars().take(FOLDER_LIMIT - 1).collect();
    Some(format!("{cut}…"))
}

/// Text that someone wrote, on one line and without anything that could draw elsewhere.
fn one_line(text: &str, limit: usize) -> Option<String> {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|ch| crate::deck::is_plain(*ch))
                .collect()
        })
        .filter(|word: &String| !word.is_empty())
        .collect();
    let line = words.join(" ");
    if line.chars().count() <= limit {
        return (!line.is_empty()).then_some(line);
    }
    let cut: String = line.chars().take(limit - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

fn intent(session: &WorkSession) -> Option<String> {
    let said = one_line(session.intent.as_deref()?, INTENT_LIMIT)?;
    // Toimija's word for a session that has not said.
    (said != "unknown").then_some(said)
}

fn agent(session: &WorkSession) -> Option<String> {
    let name = Path::new(session.agent.first()?).file_name()?.to_str()?;
    one_line(name, 40)
}

/// Whether `process` is the one that opened `session`. A number outlives its process and is
/// given to another one, which a session left behind must not name.
fn opened(session: &WorkSession, process: &Process) -> bool {
    // A second for each of the two clocks that are read in whole ones.
    let before = process.since <= session.started_at.saturating_add(2);
    session.pid == process.pid
        && process.name == "toimija"
        && (session.pid_start.is_some() || before)
}

/// The work in `processes`, with what `sessions` say about it. A session whose process is
/// not in front, stopped or started by another program, is work of its own. `waits` says
/// whether a shell is at its prompt.
fn put_together(
    processes: &[Process],
    asking: i32,
    sessions: &[WorkSession],
    folder: impl Fn(i32) -> Option<String>,
    waits: impl Fn(&Process) -> bool,
) -> (Vec<Work>, usize) {
    let by_pid: HashMap<_, _> = processes.iter().map(|it| (it.pid, it)).collect();
    let (seats, idle) = seats(processes, asking, &by_pid, waits);
    let mut told = HashSet::new();
    let mut work = Vec::new();
    for seat in &seats {
        let front = seat.front;
        // The oldest: an agent can start another one in its own terminal.
        let session = front.and_then(|front| {
            seat.all
                .iter()
                .filter(|process| process.group == front.group)
                .find_map(|process| sessions.iter().find(|session| opened(session, process)))
        });
        told.extend(session.map(|session| session.id.as_str()));
        let shell = seat.all.iter().find(|process| process.mine);
        work.push(Work {
            intent: session.and_then(intent),
            program: session
                .and_then(agent)
                .or_else(|| front.and_then(|front| one_line(&front.name, 40))),
            directory: front
                .and_then(|front| folder(front.pid))
                .or_else(|| shell.and_then(|shell| folder(shell.pid))),
            since: front.map(|front| front.since),
            pid: front.map(|front| front.pid),
            session: Some(seat.session),
            within: seat.within,
        });
    }
    for session in sessions {
        let Some(process) = processes.iter().find(|process| opened(session, process)) else {
            continue;
        };
        if !told.insert(&session.id) {
            continue;
        }
        work.push(Work {
            intent: intent(session),
            program: agent(session),
            directory: folder(process.pid),
            since: Some(process.since),
            pid: Some(process.pid),
            session: process.terminal.map(|_| process.session),
            within: opened_by(process, &by_pid),
        });
    }
    // What says its purpose, then the rest, the newest of each first.
    let newest = std::cmp::Reverse;
    work.sort_by_key(|work| (work.intent.is_none(), newest(work.since), work.pid));
    (work, idle)
}

#[derive(Deserialize)]
struct Report {
    sessions: Vec<WorkSession>,
    #[serde(default)]
    elsewhere: Vec<WorkSession>,
    #[serde(default)]
    warnings: Vec<Remark>,
    coverage: Coverage,
}

#[derive(Deserialize)]
struct Remark {
    message: String,
}

#[derive(Deserialize)]
struct Coverage {
    status: String,
    reason: Option<String>,
}

/// What toimija answers in `directory`, and whether it saw everything. What it writes beside
/// its answer is among the warnings of the report.
fn ask_toimija(toimija: &Path, directory: &Path, deadline: Instant) -> Result<(Report, bool)> {
    let output = capture(
        toimija,
        &["sessions", "--json"],
        directory,
        Keep::First,
        PREVIEW_LIMIT * 8,
        Watch::Until(deadline),
    )?;
    let said = String::from_utf8_lossy(&output.stderr);
    if output.truncated || !matches!(output.code, Some(0 | 4)) {
        let why = one_line(&said, INTENT_LIMIT).map(|said| format!(": {said}"));
        let why = why.unwrap_or_default();
        return Err(Error::new(format!("toimija gave no complete answer{why}")));
    }
    let mut report: Report = serde_json::from_slice(&output.stdout)
        .map_err(|error| Error::new(format!("toimija's answer could not be read: {error}")))?;
    report.warnings.extend(said.lines().map(|line| Remark {
        message: line.into(),
    }));
    if output.stderr_truncated {
        let message = "Toimija wrote more warnings than are kept here.".into();
        report.warnings.push(Remark { message });
    }
    let partial =
        output.code == Some(4) || output.stderr_truncated || report.coverage.status != "available";
    Ok((report, partial))
}

/// Toimija's sessions in every folder where one runs. Without a running one it is not asked.
fn sessions(folders: BTreeMap<PathBuf, Vec<i32>>, open: &mut Open) -> Vec<WorkSession> {
    let mut found = Vec::new();
    if folders.is_empty() {
        return found;
    }
    let mut unclear = |why: String| {
        open.partial = true;
        open.warnings.push(why);
    };
    let Some(toimija) = plugin::find_program(Path::new("toimija"), None) else {
        unclear("Sessions of toimija run here, but its program was not found.".into());
        return found;
    };
    if folders.len() > ASKED {
        unclear("Toimija runs in too many folders to ask about all of them.".into());
    }
    let deadline = Instant::now() + PATIENCE;
    let mut remarks = Vec::new();
    let mut seen = HashSet::new();
    for (folder, asked) in folders.iter().take(ASKED) {
        match ask_toimija(&toimija, folder, deadline) {
            Ok((report, partial)) => {
                if partial {
                    let why = report.coverage.reason;
                    let why = why.and_then(|why| one_line(&why, INTENT_LIMIT));
                    unclear(why.unwrap_or_else(|| "Toimija could not see everything.".into()));
                }
                for remark in report.warnings {
                    let remark = one_line(&remark.message, 400);
                    remarks.extend(remark.filter(|remark| !remarks.contains(remark)));
                }
                let rows = report.sessions.into_iter().chain(report.elsewhere);
                found.extend(rows.filter(|session| seen.insert(session.id.clone())));
            }
            // One that ended since the list was taken has nothing left to say.
            Err(_) if !asked.iter().any(|pid| runs(*pid)) => {}
            Err(error) => {
                let folder = one_line(&folder.to_string_lossy(), 300).unwrap_or_default();
                unclear(format!(
                    "What the work in {folder} is for is not known: {}",
                    error.sentence()
                ));
            }
        }
    }
    keep(remarks, open);
    found
}

/// Takes toimija's remarks, and says how many there were too many.
fn keep(mut remarks: Vec<String>, open: &mut Open) {
    if remarks.len() > REMARKS {
        let more = remarks.len() - REMARKS;
        remarks.truncate(REMARKS);
        open.partial = true;
        let why = "more remarks of toimija are not kept. `toimija sessions` shows them.";
        open.warnings.push(format!("{more} {why}"));
    }
    open.remarks = remarks;
}

/// Whether a program edits a line in this terminal, as a shell does at its prompt. It then
/// takes single keys and shows them itself. `None` where this user may not ask the terminal.
/// Nothing is read from it or changed in it.
fn edits_a_line(terminal: u64) -> Option<bool> {
    system::names(terminal).iter().find_map(|name| {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(name)
            .ok()?;
        if file.metadata().ok()?.rdev() != terminal {
            return None;
        }
        // SAFETY: the record is plain numbers, for which zeros are a value.
        let mut modes: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: the file is open, and the call writes one record.
        let read = unsafe { libc::tcgetattr(file.as_raw_fd(), &raw mut modes) };
        (read == 0).then_some(modes.c_lflag & (libc::ICANON | libc::ECHO) == 0)
    })
}

/// The arguments in what a Mac tells of a program: how many there are, the path of its file,
/// zeros up to a round number, the arguments, and its environment, which is left alone.
#[cfg(any(test, target_os = "macos"))]
fn arguments_among(bytes: &[u8]) -> Option<Vec<String>> {
    let (count, rest) = bytes.split_first_chunk()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let rest = &rest[rest.iter().position(|byte| *byte == 0)?..];
    let rest = &rest[rest.iter().position(|byte| *byte != 0)?..];
    let words: Vec<_> = rest.split(|byte| *byte == 0).take(count).collect();
    (count > 0 && words.len() == count).then(|| {
        let text = |word: &&[u8]| String::from_utf8_lossy(word).into_owned();
        words.iter().map(text).collect()
    })
}

/// Whether a process still runs, whoever's it is.
fn runs(pid: i32) -> bool {
    // SAFETY: signal 0 is never sent; the call only says whether it could be.
    let answer = unsafe { libc::kill(pid, 0) };
    answer == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The folders in which this user's sessions of toimija run, and the processes in each.
fn where_toimija_runs(processes: &[Process], open: &mut Open) -> BTreeMap<PathBuf, Vec<i32>> {
    let mut folders = BTreeMap::<_, Vec<i32>>::new();
    let mut lost = 0;
    for process in processes {
        if process.mine && process.name == "toimija" {
            match system::directory(process.pid) {
                Some(folder) => folders.entry(folder).or_default().push(process.pid),
                None if runs(process.pid) => lost += 1,
                None => {}
            }
        }
    }
    if lost > 0 {
        open.partial = true;
        let why = "of toimija's sessions could not be asked what they are for: their folder is not known.";
        open.warnings.push(format!("{lost} {why}"));
    }
    folders
}

/// The name this user logs in with.
fn account() -> Option<String> {
    let mut space = vec![0; 16 * 1024];
    // SAFETY: a record of numbers and pointers, for which zeros are a value.
    let mut record: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: the record, the space for its texts with its size, and the result are ours.
    let failed = unsafe {
        let user = libc::geteuid();
        libc::getpwuid_r(
            user,
            &mut record,
            space.as_mut_ptr(),
            space.len(),
            &mut found,
        )
    };
    if failed != 0 || found.is_null() {
        return None;
    }
    // SAFETY: after a success this points to a text with an end, inside `space`.
    let name = unsafe { std::ffi::CStr::from_ptr(record.pw_name) };
    one_line(&name.to_string_lossy(), WHO_LIMIT)
}

/// Everything open on this machine now.
pub fn open() -> Result<Open> {
    let processes = system::processes()?;
    let mut open = Open {
        home: std::env::var("HOME")
            .ok()
            .and_then(|home| folder_name(&home)),
        who: account(),
        ..Open::default()
    };
    let sessions = sessions(where_toimija_runs(&processes, &mut open), &mut open);
    // SAFETY: getpgrp has no failure and touches no memory.
    let asking = unsafe { libc::getpgrp() };
    let folder = |pid| {
        let path = system::directory(pid)?;
        folder_name(&path.to_string_lossy())
    };
    let waits = |shell: &Process| {
        let arguments = system::arguments(shell.pid);
        let edits = shell.terminal.and_then(|(it, _)| edits_a_line(it));
        at_prompt(&shell.name, arguments.as_deref(), edits)
    };
    (open.work, open.idle) = put_together(&processes, asking, &sessions, folder, waits);
    if open.work.len() > SHOWN {
        open.partial = true;
        let more = open.work.len() - SHOWN;
        open.warnings.push(format!("{more} more are not listed."));
        open.work.truncate(SHOWN);
    }
    Ok(open)
}

/// What is open on another machine, asked over the person's own SSH by `host`, the
/// `kajo-host` beside this program. Its text is not trusted any more than a program's.
pub fn open_on(host: &Path, machine: &str, patience: Duration) -> Result<Open> {
    let output = capture(
        host,
        &["--ssh", machine, "work"],
        Path::new("/"),
        Keep::First,
        PREVIEW_LIMIT * 8,
        Watch::Until(Instant::now() + patience),
    )?;
    if output.truncated || !matches!(output.code, Some(0 | 4)) {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim().trim_start_matches("kajo terminal: ");
        if said.contains("expected create, list") {
            return Err(Error::new(
                "its Kajo is too old to say what is open. Update Kajo there",
            ));
        }
        let said = one_line(said, 400).unwrap_or_else(|| "it gave no reason".into());
        return Err(Error::new(said));
    }
    let unread = |error| Error::new(format!("its answer could not be read: {error}"));
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(unread)?;
    if answer["work"].is_null() {
        let why = answer["warnings"][0].as_str();
        let why = why.and_then(|why| one_line(why, 400));
        return Err(Error::new(
            why.unwrap_or_else(|| "it did not say what is open".into()),
        ));
    }
    let mut open: Open = serde_json::from_value(answer).map_err(unread)?;
    open.home = open.home.and_then(|home| folder_name(&home));
    open.who = open.who.and_then(|who| one_line(&who, WHO_LIMIT));
    for said in [&mut open.warnings, &mut open.remarks] {
        *said = said.iter().filter_map(|why| one_line(why, 400)).collect();
    }
    for work in &mut open.work {
        work.intent = work
            .intent
            .take()
            .and_then(|it| one_line(&it, INTENT_LIMIT));
        work.program = work.program.take().and_then(|it| one_line(&it, 40));
        work.directory = work.directory.take().and_then(|it| folder_name(&it));
    }
    Ok(open)
}

/// How long ago something started, in the largest unit that fits.
pub fn age(since: u64, now: u64) -> String {
    let seconds = now.saturating_sub(since);
    let (count, unit) = match seconds {
        0..60 => return "just now".into(),
        60..3600 => (seconds / 60, "minute"),
        3600..86400 => (seconds / 3600, "hour"),
        _ => (seconds / 86400, "day"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// One piece of work as a person reads it: what it is for, or else its program, and the
/// rest that is known of it.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub label: String,
    pub facts: String,
}

impl Open {
    pub fn entries(&self, now: u64) -> Vec<Entry> {
        let mut entries = Vec::new();
        // What a listed piece of work opened for itself is named with it, unless it says
        // itself what it is for.
        let owner = |it: &Work| {
            let session = it.within.filter(|_| it.intent.is_none())?;
            self.work.iter().position(|it| it.session == Some(session))
        };
        // The one that is listed: what opened this can itself be named with another.
        let part_of = |it: &Work| {
            let mut found = owner(it)?;
            for _ in &self.work {
                match owner(&self.work[found]) {
                    Some(next) => found = next,
                    None => return Some(found),
                }
            }
            None
        };
        let name = |it: &Work| {
            let name = it.program.as_deref();
            name.unwrap_or("a program of another user").to_string()
        };
        for (at, work) in self.work.iter().enumerate() {
            if part_of(work).is_some() {
                continue;
            }
            let program = name(work);
            let folder = work.directory.as_deref().map(|path| {
                let home = self.home.as_deref().filter(|home| *home != "/");
                match home.and_then(|home| path.strip_prefix(home)) {
                    Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
                    _ => path.to_string(),
                }
            });
            let mut facts: Vec<String> = folder.into_iter().collect();
            facts.extend(work.since.map(|since| age(since, now)));
            let label = match &work.intent {
                Some(intent) => {
                    facts.insert(0, program);
                    intent.clone()
                }
                None => program,
            };
            let opened: Vec<String> = (self.work.iter())
                .filter(|it| part_of(it) == Some(at))
                .map(name)
                .collect();
            if !opened.is_empty() {
                facts.push(format!("opened {}", opened.join(", ")));
            }
            let facts = facts.join(" · ");
            entries.push(Entry { label, facts });
        }
        entries
    }

    /// What there is to say about the terminals that are not in the list.
    pub fn quiet(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.work.is_empty() {
            lines.push("Nothing is running in front in a terminal.".into());
        }
        match self.idle {
            0 => {}
            1 => lines.push("1 terminal waits at its prompt.".into()),
            idle => lines.push(format!("{idle} terminals wait at their prompt.")),
        }
        lines
    }

    /// The list as lines of text, for a person.
    /// What it says that it lacks.
    pub fn lacks(&self) -> Vec<String> {
        match self.warnings.as_slice() {
            [] if self.partial => vec!["Something may be missing; it did not say what.".into()],
            warnings => warnings.to_vec(),
        }
    }

    pub fn lines(&self, now: u64) -> Vec<String> {
        let mut lines: Vec<String> = (self.entries(now).into_iter())
            .flat_map(|entry| [entry.label, format!("  {}", entry.facts)])
            .collect();
        lines.extend(self.quiet());
        lines.extend((self.lacks().iter()).map(|why| format!("Not complete: {why}")));
        match self.remarks.len() {
            0 => {}
            1 => lines.push(format!("Toimija remarks: {}", self.remarks[0])),
            many => lines.push(format!("Toimija has {many} remarks. --json shows them.")),
        }
        lines
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::Process;
    use crate::{Error, Result};
    use std::ffi::{c_void, CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    /// One of the kernel's records about a process, or `None` where it gives none: the
    /// process is gone, or another user's.
    fn about<T>(pid: i32, kind: i32) -> Option<T> {
        // SAFETY: both records are plain numbers and bytes, for which zeros are a value.
        let mut record: T = unsafe { std::mem::zeroed() };
        let size = size_of::<T>() as i32;
        // SAFETY: the kernel writes at most `size` bytes, the size of the record.
        let written =
            unsafe { libc::proc_pidinfo(pid, kind, 0, (&raw mut record).cast::<c_void>(), size) };
        (written == size).then_some(record)
    }

    fn text(bytes: &[libc::c_char]) -> String {
        // SAFETY: c_char and u8 have one size and alignment.
        let bytes = unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast(), bytes.len()) };
        CStr::from_bytes_until_nul(bytes)
            .map(|text| text.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    pub fn processes() -> Result<Vec<Process>> {
        // SAFETY: without a buffer it only counts.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        // Some more can start before the second call.
        let mut pids = vec![0i32; usize::try_from(count).unwrap_or(0) + 256];
        let size = i32::try_from(size_of_val(&pids[..])).unwrap_or(i32::MAX);
        // SAFETY: the buffer holds `size` bytes.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        if count <= 0 {
            return Err(Error::new("This Mac did not list its programs."));
        }
        pids.truncate(usize::try_from(count).unwrap_or(0));
        // SAFETY: getuid has no failure and touches no memory.
        let me = unsafe { libc::getuid() };
        let found = pids.into_iter().filter(|pid| *pid > 0).filter_map(|pid| {
            let it: libc::proc_bsdinfo = about(pid, libc::PROC_PIDTBSDINFO)?;
            if it.pbi_status == libc::SZOMB {
                return None;
            }
            let name = Some(text(&it.pbi_name)).filter(|name| !name.is_empty());
            Some(Process {
                pid,
                parent: it.pbi_ppid as i32,
                group: it.pbi_pgid as i32,
                // SAFETY: getsid only reads.
                session: unsafe { libc::getsid(pid) },
                terminal: (it.e_tdev != u32::MAX && it.e_tdev != 0)
                    .then_some((it.e_tdev.into(), it.e_tpgid as i32)),
                since: it.pbi_start_tvsec,
                name: name.unwrap_or_else(|| text(&it.pbi_comm)),
                mine: it.pbi_uid == me,
            })
        });
        Ok(found.collect())
    }

    /// What a program was started with. It stays in here: see the top of this file.
    pub fn arguments(pid: i32) -> Option<Vec<String>> {
        let mut which = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut ask = |into: *mut c_void, size: &mut usize| {
            let (new, none) = (std::ptr::null_mut(), 0);
            // SAFETY: the kernel reads three numbers and writes at most `size` bytes.
            unsafe { libc::sysctl(which.as_mut_ptr(), 3, into, size, new, none) == 0 }
        };
        let mut size = 0;
        if !ask(std::ptr::null_mut(), &mut size) {
            return None;
        }
        let mut bytes = vec![0u8; size];
        if !ask(bytes.as_mut_ptr().cast(), &mut size) {
            return None;
        }
        bytes.truncate(size);
        super::arguments_among(&bytes)
    }

    /// What a terminal with this number can be called. Its file says whether it is that one.
    pub fn names(terminal: u64) -> Vec<String> {
        let number = libc::minor(terminal as libc::dev_t);
        vec![format!("/dev/ttys{number:03}")]
    }

    pub fn directory(pid: i32) -> Option<PathBuf> {
        let it: libc::proc_vnodepathinfo = about(pid, libc::PROC_PIDVNODEPATHINFO)?;
        let path: Vec<u8> = it
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .map(|b| *b as u8)
            .collect();
        let end = path.iter().position(|byte| *byte == 0)?;
        (end > 0).then(|| PathBuf::from(OsStr::from_bytes(&path[..end])))
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::Process;
    use crate::{Error, Result};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    /// `/proc/PID/stat`. The name stands in parentheses and can hold any other character.
    pub(super) fn read(stat: &str, booted: u64, ticks: u64, mine: bool) -> Option<Process> {
        let (start, end) = (stat.find('(')?, stat.rfind(')')?);
        let rest: Vec<&str> = stat.get(end + 1..)?.split_whitespace().collect();
        let number = |at: usize| rest.get(at)?.parse::<i64>().ok();
        if matches!(rest.first(), Some(&("Z" | "X"))) {
            return None;
        }
        let terminal = number(4)?;
        Some(Process {
            pid: stat[..start].trim().parse().ok()?,
            parent: number(1)? as i32,
            group: number(2)? as i32,
            session: number(3)? as i32,
            terminal: (terminal != 0).then_some((terminal as u64, number(5)? as i32)),
            since: booted + number(19)? as u64 / ticks.max(1),
            name: stat.get(start + 1..end)?.into(),
            mine,
        })
    }

    pub fn processes() -> Result<Vec<Process>> {
        let booted = fs::read_to_string("/proc/stat")?
            .lines()
            .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
            .ok_or_else(|| Error::new("This machine does not say when it started."))?;
        // SAFETY: neither touches memory.
        let (me, ticks) = unsafe { (libc::getuid(), libc::sysconf(libc::_SC_CLK_TCK)) };
        let mut found = Vec::new();
        for entry in fs::read_dir("/proc")? {
            let entry = entry?;
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|name| name.parse::<i32>().is_ok())
            {
                continue;
            }
            // One that ends meanwhile is simply not there any more.
            let (Ok(about), Ok(stat)) = (entry.metadata(), fs::read(entry.path().join("stat")))
            else {
                continue;
            };
            let stat = String::from_utf8_lossy(&stat);
            found.extend(read(&stat, booted, ticks as u64, about.uid() == me));
        }
        Ok(found)
    }

    /// What a program was started with. It stays in here: see the top of this file.
    pub fn arguments(pid: i32) -> Option<Vec<String>> {
        let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let line = bytes.strip_suffix(&[0]).filter(|line| !line.is_empty())?;
        let words = line.split(|byte| *byte == 0);
        Some(
            words
                .map(|word| String::from_utf8_lossy(word).into_owned())
                .collect(),
        )
    }

    /// What a terminal with this number can be called. Its file says whether it is that one.
    pub fn names(terminal: u64) -> Vec<String> {
        let number = libc::minor(terminal);
        vec![format!("/dev/pts/{number}"), format!("/dev/tty{number}")]
    }

    pub fn directory(pid: i32) -> Option<PathBuf> {
        fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process of this user in terminal 1, where the group `front` is in front.
    fn process(pid: i32, parent: i32, group: i32, front: i32, name: &str) -> Process {
        Process {
            pid,
            parent,
            group,
            session: 10,
            terminal: Some((1, front)),
            since: pid as u64,
            name: name.into(),
            mine: true,
        }
    }

    fn elsewhere(mut process: Process, terminal: u64, session: i32) -> Process {
        process.terminal = process.terminal.map(|(_, front)| (terminal, front));
        process.session = session;
        process
    }

    fn session(pid: i32, agent: &str, intent: Option<&str>) -> WorkSession {
        serde_json::from_value(serde_json::json!({
            "id": format!("1-{pid}"), "pid": pid, "agent": [agent, "--key", "secret"],
            "worktree": "/w", "branch": null, "intent": intent, "scope": [],
            "started_at": pid, "liveness": "active", "pid_check": "alive",
        }))
        .unwrap()
    }

    fn folder(pid: i32) -> Option<String> {
        (pid != 99).then(|| format!("/folder/of/{pid}"))
    }

    /// Every shell that is alone in front is at its prompt.
    fn waiting(_: &Process) -> bool {
        true
    }

    #[test]
    fn a_shell_that_runs_something_of_its_own_is_not_at_its_prompt() {
        let words = |line: &str| -> Vec<String> { line.split(' ').map(Into::into).collect() };
        let waits = |line: &str, edits| {
            let words = words(line);
            let name = words[0].rsplit('/').next().unwrap().to_string();
            at_prompt(&name, Some(&words), edits)
        };
        for shell in [
            "-zsh",
            "/bin/zsh -i",
            "bash --init-file /code/start.sh -i",
            "bash --norc --noprofile",
            "zsh -il",
            "fish --init-command x",
        ] {
            assert!(waits(shell, Some(true)), "{shell}");
            // A loop typed there, or one key that it waits for.
            assert!(!waits(shell, Some(false)) && !waits(shell, None), "{shell}");
        }
        // A script edits no line, but one that waits for a secret key looks like it.
        for script in [
            "bash loop.sh",
            "sh -e loop.sh a",
            "zsh -c x",
            "bash -lc x",
            "bash -- x",
            // An option that takes a word in one shell takes none in another.
            "sh -C loop.sh",
            "dash -O loop.sh",
            "csh -o loop.sh",
            "fish --command=x",
        ] {
            assert!(
                !waits(script, Some(true)) && !waits(script, Some(false)),
                "{script}"
            );
        }
        // These leave the line to the terminal, which then says the same at their prompt.
        assert!(waits("dash -i", Some(false)) && waits("-sh", None));
        assert!(!waits("dash loop.sh", Some(false)));
        // Another user's program does not say what it was started with.
        assert!(!at_prompt("zsh", None, Some(true)));

        let busy = [process(10, 1, 10, 10, "zsh")];
        let (work, idle) = put_together(&busy, 0, &[], folder, |_| false);
        assert_eq!((work[0].program.as_deref(), idle), (Some("zsh"), 0));
    }

    #[test]
    fn work_with_a_purpose_comes_first_and_then_the_newest() {
        // Programs in terminals of their own; `process` makes the higher number the newer.
        let processes: Vec<_> = [10, 30, 50]
            .into_iter()
            .flat_map(|shell| {
                let front = process(shell + 1, shell, shell + 1, shell + 1, "toimija");
                [process(shell, 1, shell, shell + 1, "zsh"), front]
                    .map(|it| elsewhere(it, shell as u64, shell))
            })
            .collect();
        let said = [session(11, "claude", Some("Old work"))];
        let (work, _) = put_together(&processes, 0, &said, folder, waiting);
        let order: Vec<_> = work.iter().filter_map(|work| work.pid).collect();
        assert_eq!(order, [11, 51, 31]);
    }

    #[test]
    fn the_arguments_of_a_program_are_told_from_its_path_and_its_environment() {
        let told = |count: i32, rest: &str| {
            let bytes = [&count.to_ne_bytes(), rest.as_bytes()].concat();
            arguments_among(&bytes)
        };
        let rest = "/bin/bash\0\0\0\0bash\0-i\0HOME=/x\0";
        assert_eq!(told(2, rest).unwrap(), ["bash", "-i"]);
        assert_eq!(told(0, rest), None);
        assert_eq!(told(-1, rest), None);
        assert_eq!(told(9, "/bin/bash\0\0bash"), None);
        assert_eq!(arguments_among(b"xy"), None);
        let me = std::process::id() as i32;
        let mine: Vec<_> = std::env::args().collect();
        assert_eq!(system::arguments(me).unwrap(), mine);
        assert_eq!(system::arguments(i32::MAX), None);
    }

    #[test]
    fn a_terminal_says_whether_a_line_is_edited_in_it() {
        let (mut ours, mut theirs) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: the call writes two numbers; it takes no name, modes or size.
        let made = unsafe { libc::openpty(&mut ours, &mut theirs, none, none.cast(), none.cast()) };
        assert_eq!(made, 0);
        // SAFETY: both are open, and owned by nothing else.
        let (_ours, theirs) = unsafe {
            use std::os::fd::FromRawFd;
            (
                std::fs::File::from_raw_fd(ours),
                std::fs::File::from_raw_fd(theirs),
            )
        };
        let number = theirs.metadata().unwrap().rdev();
        // At a prompt, while something waits for one key or a password, and while a program runs.
        for (on, edits) in [
            (0, true),
            (libc::ECHO, false),
            (libc::ICANON, false),
            (libc::ECHO | libc::ICANON, false),
        ] {
            // SAFETY: the file is open, and both calls work on one whole record.
            unsafe {
                let mut modes: libc::termios = std::mem::zeroed();
                assert_eq!(libc::tcgetattr(theirs.as_raw_fd(), &mut modes), 0);
                modes.c_lflag = modes.c_lflag & !(libc::ECHO | libc::ICANON) | on;
                assert_eq!(
                    libc::tcsetattr(theirs.as_raw_fd(), libc::TCSANOW, &modes),
                    0
                );
            }
            assert_eq!(edits_a_line(number), Some(edits));
        }
        assert_eq!(edits_a_line(0), None);
    }

    #[test]
    fn a_session_left_behind_does_not_name_what_got_its_number() {
        let front = |name: &str| [process(10, 1, 10, 20, "zsh"), process(20, 10, 20, 20, name)];
        let told = |processes: &[Process], pid_start: Option<u64>, started_at: u64| {
            let mut left = session(20, "claude", Some("Old work"));
            (left.pid_start, left.started_at) = (pid_start, started_at);
            let (work, _) = put_together(processes, 0, &[left], folder, waiting);
            assert_eq!(work.len(), 1);
            work[0].intent.is_some()
        };
        // The process started 20 seconds after 1970. Toimija keeps the time after that.
        assert!(told(&front("toimija"), None, 20) && told(&front("toimija"), None, 19));
        // Another session of toimija has the number now, and then another program.
        assert!(!told(&front("toimija"), None, 5));
        assert!(!told(&front("make"), None, 20) && !told(&front("make"), Some(1), 20));
        // Toimija compared the times itself, by a clock that nobody sets.
        assert!(told(&front("toimija"), Some(1), 5));
    }

    #[test]
    fn a_terminal_is_open_work_only_while_something_else_than_a_shell_is_in_front() {
        let shell = process(10, 1, 10, 10, "zsh");
        assert_eq!(put_together(&[shell], 0, &[], folder, waiting), (vec![], 1));
        // A build in the background leaves the prompt in front.
        let behind = [
            process(10, 1, 10, 10, "-zsh"),
            process(20, 10, 20, 10, "make"),
        ];
        assert_eq!(put_together(&behind, 0, &[], folder, waiting), (vec![], 1));
        let front = [
            process(10, 1, 10, 20, "zsh-5.9"),
            process(20, 10, 20, 20, "make"),
            process(21, 20, 20, 20, "cc"),
        ];
        let (work, idle) = put_together(&front, 0, &[], folder, waiting);
        assert_eq!((work.len(), idle), (1, 0));
        assert_eq!(work[0].program.as_deref(), Some("make"));
        assert_eq!(work[0].directory.as_deref(), Some("/folder/of/20"));
        assert_eq!((work[0].since, work[0].session), (Some(20), Some(10)));
        // A script is run by a shell, and is work while it runs something.
        let script = [
            process(10, 1, 10, 20, "zsh"),
            process(20, 10, 20, 20, "bash"),
            process(21, 20, 20, 20, "sleep"),
        ];
        assert_eq!(put_together(&script, 0, &[], folder, waiting).0.len(), 1);
    }

    #[test]
    fn a_session_says_what_the_work_in_its_terminal_is_for_and_nothing_of_its_arguments() {
        let front = [
            process(10, 1, 10, 20, "zsh"),
            process(20, 10, 20, 20, "toimija"),
            process(21, 20, 20, 20, "node"),
        ];
        let said = session(20, "/opt/bin/claude", Some("Fix the\n redirect\u{202e}"));
        let (work, _) = put_together(&front, 0, &[said], folder, waiting);
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].intent.as_deref(), Some("Fix the redirect"));
        assert_eq!(work[0].program.as_deref(), Some("claude"));
        assert!(!format!("{work:?}").contains("secret"));
        for silent in [None, Some("unknown"), Some(" \n")] {
            let (work, _) =
                put_together(&front, 0, &[session(20, "claude", silent)], folder, waiting);
            assert_eq!(work[0].intent, None);
        }
    }

    #[test]
    fn a_session_that_is_not_in_front_is_still_work_and_one_that_is_gone_is_not() {
        let mut headless = process(40, 1, 40, 0, "toimija");
        headless.terminal = None;
        let stopped = [
            process(10, 1, 10, 10, "zsh"),
            process(20, 10, 20, 10, "toimija"),
            headless,
        ];
        let sessions = [
            session(20, "claude", Some("stopped")),
            session(40, "codex", Some("without a terminal")),
            session(50, "vibe", Some("gone")),
        ];
        let (work, idle) = put_together(&stopped, 0, &sessions, folder, waiting);
        let said: Vec<_> = work
            .iter()
            .map(|work| (work.intent.as_deref().unwrap(), work.session))
            .collect();
        assert_eq!(said, [("without a terminal", None), ("stopped", Some(10))]);
        assert_eq!(idle, 1);
    }

    #[test]
    fn what_a_piece_of_work_opens_is_listed_as_opened_by_it() {
        let processes = [
            process(10, 1, 10, 20, "zsh"),
            process(20, 10, 20, 20, "claude"),
            // Between the two is a program without a terminal.
            Process {
                terminal: None,
                ..process(25, 20, 25, 0, "helper")
            },
            elsewhere(process(30, 25, 30, 31, "zsh"), 2, 30),
            elsewhere(process(31, 30, 31, 31, "make"), 2, 30),
            elsewhere(process(35, 20, 35, 35, "zsh"), 3, 35),
        ];
        let (work, idle) = put_together(&processes, 0, &[], folder, waiting);
        let told: Vec<_> = work.iter().map(|it| (it.pid, it.within)).collect();
        assert_eq!(told, [(Some(31), Some(10)), (Some(20), None)]);
        assert_eq!(idle, 1);
        let mut open = Open {
            work,
            ..Open::default()
        };
        let facts = "  /folder/of/20 · just now · opened make";
        assert_eq!(open.lines(20), ["claude", facts]);
        // With words of its own, or without the one that opened it, it stands for itself.
        open.work[0].intent = Some("Review".into());
        assert_eq!(open.lines(20).len(), 4);
        open.work[0].intent = None;
        open.work.pop();
        assert_eq!(open.lines(31)[0], "make");
    }

    #[test]
    fn work_opened_by_work_that_was_opened_is_named_with_the_first() {
        let work = |program: &str, session, within| Work {
            intent: None,
            program: Some(program.into()),
            directory: None,
            since: None,
            pid: None,
            session: Some(session),
            within,
        };
        let mut open = Open {
            work: vec![
                work("make", 3, Some(2)),
                work("nvim", 2, Some(1)),
                work("xterm", 1, None),
            ],
            ..Open::default()
        };
        assert_eq!(open.lines(0), ["xterm", "  opened make, nvim"]);
        // One whose opener is not in the list, as one that ended since, stands for itself.
        open.work.push(work("top", 5, Some(99)));
        assert_eq!(open.lines(0)[2], "top");
        // An answer that makes no sense hides nothing either.
        open.work[2].within = Some(3);
        let lines = open.lines(0).join("\n");
        assert!(["make", "nvim", "xterm"]
            .iter()
            .all(|it| lines.contains(it)));
    }

    #[test]
    fn remarks_that_are_too_many_are_missed_aloud() {
        let mut open = Open::default();
        keep(vec!["one".into(); REMARKS], &mut open);
        assert_eq!((open.remarks.len(), open.partial), (REMARKS, false));
        keep(vec!["one".into(); REMARKS + 2], &mut open);
        assert_eq!((open.remarks.len(), open.partial), (REMARKS, true));
        assert!(open.warnings[0].starts_with("2 more remarks"));
    }

    #[test]
    fn a_terminal_app_started_from_a_shell_does_not_take_its_terminals_along() {
        let processes = [
            process(10, 1, 10, 10, "zsh"),
            process(20, 10, 20, 10, "xterm"),
            elsewhere(process(30, 20, 30, 31, "zsh"), 2, 30),
            elsewhere(process(31, 30, 31, 31, "vim"), 2, 30),
        ];
        let (work, idle) = put_together(&processes, 0, &[], folder, waiting);
        assert_eq!((work.len(), work[0].within, idle), (1, None, 1));
        assert_eq!(work[0].program.as_deref(), Some("vim"));
    }

    #[test]
    fn who_asks_and_terminals_of_other_users_are_left_out() {
        let mut other = elsewhere(process(30, 1, 30, 30, "vim"), 2, 30);
        other.mine = false;
        let processes = [
            process(10, 1, 10, 20, "zsh"),
            process(20, 10, 20, 20, "kajo"),
            other,
        ];
        assert_eq!(
            put_together(&processes, 20, &[], folder, waiting),
            (vec![], 0)
        );
    }

    #[test]
    fn a_program_that_may_not_be_seen_is_named_as_that_and_not_left_out() {
        // On a Mac `sudo` is not in the list; its group is in front all the same.
        let hidden = [process(10, 1, 10, 20, "zsh")];
        let (work, idle) = put_together(&hidden, 0, &[], folder, waiting);
        assert_eq!((work.len(), idle), (1, 0));
        assert_eq!(work[0].program, None);
        assert_eq!(work[0].directory.as_deref(), Some("/folder/of/10"));
        // Its shell's age and number are not its own.
        assert_eq!((work[0].since, work[0].pid), (None, None));
        // On Linux it is, but its folder is not.
        let mut sudo = process(99, 10, 99, 99, "sudo");
        sudo.mine = false;
        let (work, _) = put_together(
            &[process(10, 1, 10, 99, "zsh"), sudo],
            0,
            &[],
            folder,
            waiting,
        );
        assert_eq!(work[0].program.as_deref(), Some("sudo"));
        assert_eq!(work[0].directory.as_deref(), Some("/folder/of/10"));
    }

    #[test]
    fn a_desktop_is_no_work_and_a_program_on_the_same_screen_is() {
        let shown = |opener: &str, leader: &str| {
            let mut login = process(5, 1, 5, 5, opener);
            (login.terminal, login.session, login.mine) = (None, 5, false);
            let all = [
                login,
                process(10, 5, 10, 10, leader),
                process(11, 10, 10, 10, "gnome-session-i"),
            ];
            put_together(&all, 0, &[], folder, waiting).0.len()
        };
        assert_eq!(shown("gdm-session-wor", "gdm-wayland-ses"), 0);
        assert_eq!(shown("sddm-helper", "startplasma-way"), 0);
        // `exec vim` in a login shell, and a session nobody can be seen to have opened.
        assert_eq!(shown("login", "vim"), 1);
        let alone = [process(10, 5, 10, 10, "gdm-wayland-ses")];
        assert_eq!(put_together(&alone, 0, &[], folder, waiting).0.len(), 1);
    }

    #[test]
    fn a_long_intent_is_cut_and_says_so() {
        let long = "word ".repeat(100);
        let line = one_line(&long, INTENT_LIMIT).unwrap();
        assert!(line.chars().count() <= INTENT_LIMIT && line.ends_with('…'));
        assert_eq!(one_line("a\u{1b}[31mb\u{7}", 40).as_deref(), Some("a[31mb"));
    }

    #[test]
    fn a_folder_keeps_the_spaces_that_tell_it_from_another() {
        assert_eq!(folder_name("/a  b ").as_deref(), Some("/a  b "));
        assert_eq!(folder_name("/a\u{1b}[2J\nb").as_deref(), Some("/a[2Jb"));
        assert_eq!(folder_name(""), None);
        let long = folder_name(&"x".repeat(5000)).unwrap();
        assert!(long.chars().count() == FOLDER_LIMIT && long.ends_with('…'));
    }

    #[test]
    fn the_list_for_a_person_says_what_is_missing() {
        let work = Work {
            intent: Some("Fix it".into()),
            program: Some("claude".into()),
            directory: Some("/home/me/project".into()),
            since: Some(1000),
            pid: Some(1),
            session: Some(1),
            within: None,
        };
        let open = Open {
            work: vec![
                work.clone(),
                Work {
                    intent: None,
                    program: None,
                    directory: Some("/home/menu".into()),
                    since: None,
                    ..work
                },
            ],
            idle: 1,
            home: Some("/home/me".into()),
            partial: true,
            warnings: vec!["one could not be read".into()],
            remarks: vec!["two share a folder".into()],
            who: None,
        };
        assert_eq!(
            open.lines(1000 + 7200),
            [
                "Fix it",
                "  claude · ~/project · 2 hours",
                "a program of another user",
                "  /home/menu",
                "1 terminal waits at its prompt.",
                "Not complete: one could not be read",
                "Toimija remarks: two share a folder",
            ]
        );
        assert_eq!(
            Open::default().lines(0),
            ["Nothing is running in front in a terminal."]
        );
        assert_eq!(age(100, 90), "just now");
        assert_eq!(age(0, 86400), "1 day");
    }

    #[test]
    fn a_session_that_cannot_be_asked_is_missed_aloud_and_one_that_ended_is_not() {
        // The system's first process runs, and its folder is nobody else's to know.
        let hidden = process(1, 0, 1, 1, "toimija");
        // No process has the first number.
        let both = [process(i32::MAX, 1, 1, 1, "toimija"), hidden];
        let mut open = Open::default();
        assert!(where_toimija_runs(&both[..1], &mut open).is_empty());
        assert_eq!(open, Open::default());
        // SAFETY: getuid only reads.
        if unsafe { libc::getuid() } != 0 {
            assert!(where_toimija_runs(&both, &mut open).is_empty());
            assert!(open.partial && open.warnings[0].starts_with("1 of toimija's"));
        }
        let me = std::process::id() as i32;
        assert!(runs(me) && runs(1) && !runs(i32::MAX));
        let mine = where_toimija_runs(&[process(me, 1, 1, 1, "toimija")], &mut open);
        assert_eq!(mine.into_values().collect::<Vec<_>>(), [[me]]);
    }

    #[test]
    fn this_system_lists_this_test_with_its_folder() {
        let me = std::process::id() as i32;
        let listed = system::processes().unwrap();
        let it = listed.iter().find(|process| process.pid == me).unwrap();
        // SAFETY: neither touches memory.
        let (group, session) = unsafe { (libc::getpgrp(), libc::getsid(0)) };
        assert_eq!((it.group, it.session, it.mine), (group, session, true));
        assert_eq!(it.parent, std::os::unix::process::parent_id() as i32);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(it.since <= now + 1 && it.since + 3600 > now, "{it:?} {now}");
        assert_eq!(
            system::directory(me).unwrap().canonicalize().unwrap(),
            std::env::current_dir().unwrap().canonicalize().unwrap()
        );
    }

    /// A program that answers with `script`, in a folder of its own.
    fn stand_in(name: &str, script: &str) -> PathBuf {
        static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let at = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = std::env::temp_dir().join(format!("kajo-work-{}-{at}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        crate::tests::program::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        path
    }

    #[test]
    fn what_toimija_could_not_see_is_said_and_what_it_saw_is_kept() {
        let answer = |status: &str| {
            let one = serde_json::to_string(&session(20, "claude", Some("Fix it"))).unwrap();
            let two = serde_json::to_string(&session(30, "codex", None)).unwrap();
            format!(
                r#"[ "$*" = "sessions --json" ] || exit 1; printf 'one marker unreadable\nand another\n' >&2; echo '{{"sessions":[{one}],"elsewhere":[{two}],"warnings":[{{"message":"both"}}],"coverage":{{"status":"{status}","reason":null}}}}'"#
            )
        };
        let deadline = || Instant::now() + Duration::from_secs(20);
        let ask = |script: String| {
            let path = stand_in("toimija", &script);
            let answer = ask_toimija(&path, path.parent().unwrap(), deadline());
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
            answer.map(|(report, partial)| {
                assert_eq!(report.warnings[0].message, "both");
                let said: Vec<_> = report.warnings[1..].iter().map(|it| &it.message).collect();
                assert_eq!(said, ["one marker unreadable", "and another"]);
                (report.sessions.len(), report.elsewhere.len(), partial)
            })
        };
        assert_eq!(ask(answer("available")).unwrap(), (1, 1, false));
        assert_eq!(ask(answer("partial")).unwrap(), (1, 1, true));
        assert_eq!(ask(answer("available") + "; exit 4").unwrap(), (1, 1, true));
        let failed = ask(answer("available") + "; exit 2").unwrap_err();
        assert!(failed
            .to_string()
            .ends_with("answer: one marker unreadable and another"));
        // More than is kept is not lost in silence.
        let path = stand_in(
            "toimija",
            &(answer("available") + "; yes warning | head -n 40000 >&2"),
        );
        let (report, partial) = ask_toimija(&path, path.parent().unwrap(), deadline()).unwrap();
        assert!(partial);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        let last = &report.warnings.last().unwrap().message;
        assert_eq!(last, "Toimija wrote more warnings than are kept here.");
        assert!(ask("echo nonsense".into()).is_err());
    }

    #[test]
    fn another_machine_is_believed_about_its_work_and_not_about_how_to_draw_it() {
        let ask = |script: &str| {
            let path = stand_in("kajo-host", script);
            let open = open_on(&path, "desk", ANSWER);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
            open
        };
        let open = ask(
            r#"[ "$*" = "--ssh desk work" ] || exit 1
printf '%s' '{"work":[{"intent":"a\u202eb\nc","program":"make\u0007","directory":"/w","since":5,"pid":1,"session":1,"terminal":"h"}],"idle":2,"home":"/w","who":"me\u202e\nyou","partial":true,"warnings":["not\tall"],"host":"x","terminals":[]}'
exit 4"#,
        )
        .unwrap();
        assert_eq!(open.work[0].intent.as_deref(), Some("ab c"));
        assert_eq!(open.work[0].program.as_deref(), Some("make"));
        assert_eq!((open.idle, open.partial), (2, true));
        assert_eq!(open.who.as_deref(), Some("me you"));
        assert_eq!(open.warnings, ["not all"]);
        let old = "echo 'kajo terminal: expected create, list, inspect, attach' >&2; exit 1";
        assert!(ask(old).unwrap_err().to_string().contains("too old"));
        let gone = "echo 'kajo terminal: no connection to desk: timed out' >&2; exit 1";
        let said = ask(gone).unwrap_err().to_string();
        assert_eq!(said, "no connection to desk: timed out");
        assert!(ask("exit 1").unwrap_err().to_string().contains("no reason"));
        // One that stalls is not waited for longer than was asked.
        let path = stand_in("kajo-host", "exec sleep 30");
        let begun = Instant::now();
        assert!(open_on(&path, "desk", Duration::from_millis(300)).is_err());
        assert!(begun.elapsed() < Duration::from_secs(10));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert!(
            ask("echo '{}'").is_err(),
            "an empty answer is not an empty machine"
        );
        let alone = r#"echo '{"work":null,"terminals":[],"partial":true,"warnings":["no Kajo beside it"]}'; exit 4"#;
        let said = ask(alone).unwrap_err().to_string();
        assert_eq!(said, "no Kajo beside it");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_with_a_parenthesis_does_not_shift_the_numbers() {
        let stat = "7 (a) b (c) S 3 5 6 34816 8 4194304 1 2 3 4 5 6 7 8 20 0 1 0 500 9 9";
        let it = system::read(stat, 1000, 100, true).unwrap();
        assert_eq!((it.pid, it.parent, it.group, it.session), (7, 3, 5, 6));
        assert_eq!(it.terminal, Some((34816, 8)));
        assert_eq!((it.since, it.name.as_str()), (1005, "a) b (c"));
        assert!(system::read(&stat.replace(" S ", " Z "), 1000, 100, true).is_none());
    }
}
