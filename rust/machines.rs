//! The other machines that this one asks what is open there. A machine is a name that `ssh`
//! knows, or `user@address`: how to reach it, and who may, stays the person's own SSH setup.
//! Kajo keeps the names, and each machine's last answer, so that one which is asleep still
//! shows what was open when it was last seen. No machine tells another about a third.

use crate::plugin::{
    clip, Mark, Row, Tone, View, DETAIL_BYTES, GROUP_BYTES, PARTIAL_BYTES, REPLY_LIMIT,
    ROW_LABEL_BYTES, ROW_LIMIT, VERSION,
};
use crate::work::{age, Open};
use crate::workflow::size;
use crate::{Error, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const NAMES: &str = "machines.json";
const SEEN: &str = "machines-seen.json";
/// All of them are asked side by side, each over a connection of its own.
const MOST: usize = 16;
const NAME_LIMIT: usize = 128;
/// Every machine's last answer, each with at most a hundred pieces of work.
const FILE_LIMIT: u64 = 4 << 20;
/// How long the page waits for a machine. One that is asleep must not keep the others.
const PAGE: Duration = Duration::from_secs(6);

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Names {
    version: u32,
    machines: Vec<String>,
}

/// What a machine answered, and when, in seconds since 1970.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Seen {
    pub at: u64,
    /// The part of a second after `at`: two windows can ask within one.
    #[serde(default)]
    pub nanos: u32,
    pub open: Open,
}

impl Seen {
    fn time(&self) -> Duration {
        Duration::new(self.at, self.nanos)
    }
}

pub struct Answer {
    /// `None` for this machine.
    pub machine: Option<String>,
    pub open: Result<Open>,
    /// When it answered, or did not, since 1970: one machine can take much longer than another.
    pub at: Duration,
    /// What it answered before, if it does not now.
    pub before: Option<Seen>,
}

/// Kajo's data folder, to read the list there. Nothing is created for it.
pub fn folder() -> Result<PathBuf> {
    let data = crate::Locations::data_path()?;
    if data.exists() {
        crate::check_private_dir(&data)?;
    }
    Ok(data)
}

/// Since 1970.
fn clock() -> Duration {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default()
}

/// Seconds since 1970.
pub fn now() -> u64 {
    clock().as_secs()
}

/// What `ssh` takes as one machine and never as an option or a command.
fn check(name: &str) -> Result<()> {
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && (part.bytes()).all(|it| it.is_ascii_alphanumeric() || b"._-".contains(&it))
    };
    let (user, address) = name.split_once('@').unwrap_or(("me", name));
    if name.len() <= NAME_LIMIT && plain(user) && plain(address) {
        return Ok(());
    }
    Err(Error::new(
        "A machine is a name from your SSH settings, or user@address.",
    ))
}

fn read<T: Default + DeserializeOwned>(path: &Path) -> Result<T> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(error) => return Err(error.into()),
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(Error::new(format!("{name} is too large.")));
    }
    serde_json::from_slice(&bytes).map_err(|error| Error::new(format!("{name}: {error}.")))
}

/// The machines to ask, in the order they were added.
pub fn list(data: &Path) -> Result<Vec<String>> {
    let names: Names = read(&data.join(NAMES))?;
    if !matches!(names.version, 0 | VERSION) {
        return Err(Error::new(format!("{NAMES}: unsupported version.")));
    }
    names.machines.iter().try_for_each(|name| check(name))?;
    Ok(names.machines)
}

/// Held while the list or what was seen is changed.
fn lock(data: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(data.join(".machines.lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Changes the list, one change at a time.
fn change(data: &Path, change: impl FnOnce(&mut Vec<String>) -> Result<()>) -> Result<()> {
    let _lock = lock(data)?;
    let mut machines = list(data)?;
    change(&mut machines)?;
    let version = VERSION;
    crate::core::save_json(&data.join(NAMES), &Names { version, machines })
}

pub fn add(data: &Path, name: &str) -> Result<()> {
    check(name)?;
    change(data, |machines| {
        if machines.iter().any(|it| it == name) {
            return Err(Error::new(format!("{name} is in the list already.")));
        }
        if machines.len() == MOST {
            return Err(Error::new(format!(
                "The list has room for {MOST} machines."
            )));
        }
        machines.push(name.into());
        Ok(())
    })
}

/// Forgets a machine, and what was seen on it.
pub fn remove(data: &Path, name: &str) -> Result<()> {
    change(data, |machines| {
        let before = machines.len();
        machines.retain(|it| it != name);
        if machines.len() == before {
            return Err(Error::new(format!("{name} is not in the list.")));
        }
        let mut seen: BTreeMap<String, Seen> = read(&data.join(SEEN)).unwrap_or_default();
        seen.remove(name);
        crate::core::save_json(&data.join(SEEN), &seen)
    })
}

/// Asks this machine and each of these, side by side. One that does not answer hides none
/// of the others.
pub fn ask(machines: &[String], patience: Duration) -> Vec<Answer> {
    std::thread::scope(|scope| {
        let asked: Vec<_> = machines
            .iter()
            .map(|machine| {
                let ask = move || crate::work::open_on(&crate::lasting::host()?, machine, patience);
                (machine, scope.spawn(move || (ask(), clock())))
            })
            .collect();
        let answer = |machine, (open, at)| Answer {
            machine,
            open,
            at,
            before: None,
        };
        let mut answers = vec![answer(None, (crate::work::open(), clock()))];
        answers.extend(asked.into_iter().map(|(machine, asked)| {
            let gone = |_| (Err(Error::new("Kajo failed while it asked")), clock());
            answer(Some(machine.clone()), asked.join().unwrap_or_else(gone))
        }));
        answers
    })
}

/// Asks every machine in the list. What they answer is kept for when they do not.
pub fn ask_all(data: &Path, patience: Duration) -> Result<Vec<Answer>> {
    let mut answers = ask(&list(data)?, patience);
    keep(data, &mut answers, clock());
    Ok(answers)
}

fn keep(data: &Path, answers: &mut [Answer], now: Duration) {
    if answers.iter().all(|answer| answer.machine.is_none()) {
        return;
    }
    // A machine can be removed while it is asked: nothing of it is kept then.
    let Ok((_lock, names)) = lock(data).and_then(|lock| Ok((lock, list(data)?))) else {
        return;
    };
    let path = data.join(SEEN);
    // Only a memory: one that cannot be read is begun again, and one that cannot be
    // written leaves the answers as they are.
    let mut seen: BTreeMap<String, Seen> = read(&path).unwrap_or_default();
    let mut news = false;
    for answer in answers {
        let Some(machine) = answer.machine.as_ref().filter(|it| names.contains(it)) else {
            continue;
        };
        match &answer.open {
            Ok(open) => {
                // Another window can have asked later and heard sooner. A time that is still
                // to come is of a clock that was set back since, and says nothing.
                let newer = |it: &Seen| it.time() > answer.at && it.time() <= now;
                if seen.get(machine).is_some_and(newer) {
                    continue;
                }
                let (at, nanos) = (answer.at.as_secs(), answer.at.subsec_nanos());
                let open = open.clone();
                seen.insert(machine.clone(), Seen { at, nanos, open });
                news = true;
            }
            Err(_) => answer.before = seen.get(machine).cloned(),
        }
    }
    if news {
        let _ = crate::core::save_json(&path, &seen);
    }
}

impl Answer {
    /// The machine, and whose work it is.
    pub fn title(&self) -> String {
        let name = self.machine.as_deref().unwrap_or("This machine");
        let open = (self.open.as_ref().ok()).or(self.before.as_ref().map(|seen| &seen.open));
        match open.and_then(|open| open.who.as_deref()) {
            // `user@address` says it already.
            Some(who) if !name.starts_with(&format!("{who}@")) => format!("{name} · {who}"),
            _ => name.into(),
        }
    }

    /// When it was last seen, for one that does not answer now.
    pub fn last_seen(&self, now: u64) -> Option<String> {
        let at = self.before.as_ref()?.at;
        Some(match age(at, now) {
            now if now == "just now" => "last seen just now".into(),
            age => format!("last seen {age} ago"),
        })
    }
}

/// The page of every machine, for either desktop.
pub fn page(data: &Path) -> Result<View> {
    Ok(view(&ask_all(data, PAGE)?, now()))
}

fn view(answers: &[Answer], now: u64) -> View {
    let mark = |text: &str, tone| Mark {
        text: text.into(),
        tone,
    };
    let (mut rows, mut lacking, mut running) = (Vec::new(), Vec::new(), 0);
    for answer in answers {
        let group = match answer.open.as_ref().map_or(0, |open| open.idle) {
            0 => answer.title(),
            idle => format!("{} · {idle} at a prompt", answer.title()),
        };
        let row = |label: String, detail: String, marks| Row {
            group: clip(&group, GROUP_BYTES),
            label: clip(&label, ROW_LABEL_BYTES),
            detail: clip(&detail, DETAIL_BYTES),
            lanes: Vec::new(),
            graph: None,
            marks,
            actions: Vec::new(),
        };
        let remarks = |open: &Open, marks| {
            let label = match open.remarks.len() {
                0 => return None,
                1 => "Toimija has a remark".into(),
                many => format!("Toimija has {many} remarks"),
            };
            Some(row(label, open.remarks.join(" · "), marks))
        };
        let name = answer.machine.as_deref().unwrap_or("This machine");
        match &answer.open {
            Ok(open) => {
                let entries = open.entries(now);
                running += entries.len();
                rows.extend((entries.into_iter()).map(|it| row(it.label, it.facts, Vec::new())));
                if open.work.is_empty() {
                    rows.push(row("Nothing is running".into(), String::new(), Vec::new()));
                }
                rows.extend(remarks(open, Vec::new()));
                lacking.extend((open.lacks().iter()).map(|why| format!("{name}: {why}")));
            }
            Err(error) => {
                // Not an empty machine: what ran there may run on.
                let seen = answer.last_seen(now);
                let seen = seen.unwrap_or_else(|| "never seen".into());
                let marks = vec![mark(&seen, Tone::Warn)];
                rows.push(row("Not reached".into(), error.sentence(), marks));
                lacking.push(format!("{name} did not answer."));
                if let Some(before) = &answer.before {
                    let entries = before.open.entries(before.at).into_iter();
                    let then = || vec![mark("then", Tone::Quiet)];
                    rows.extend(entries.map(|it| row(it.label, it.facts, then())));
                    rows.extend(remarks(&before.open, then()));
                    let lacks = before.open.lacks().into_iter();
                    lacking.extend(lacks.map(|why| format!("{name}, when last seen: {why}")));
                }
            }
        }
    }
    // As many as one reply takes, with room for what stands beside them.
    let mut room = REPLY_LIMIT - REPLY_LIMIT / 8;
    let fits = |row: &&Row| {
        let left = room.checked_sub(size(row));
        room = left.unwrap_or(0);
        left.is_some()
    };
    let shown = rows.iter().take(ROW_LIMIT).take_while(fits).count();
    if shown < rows.len() {
        let more = rows.len() - shown;
        lacking.insert(0, format!("{more} more rows are not shown."));
        rows.truncate(shown);
    }
    let machines = match answers.len() {
        1 => "This machine only. Add one that you reach with ssh: kajo machine add NAME".into(),
        many => format!("{many} machines"),
    };
    View {
        title: "Open Work".into(),
        text: format!("{running} running · {machines}"),
        rows,
        partial: (!lacking.is_empty()).then(|| clip(&lacking.join(" "), PARTIAL_BYTES)),
        compact: true,
        focus: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::Work;

    fn folder() -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("kajo-{}", crate::new_id().unwrap()));
        std::fs::create_dir(&folder).unwrap();
        folder
    }

    fn open(who: &str, programs: &[&str]) -> Open {
        let work = |program: &&str| Work {
            intent: None,
            program: Some(program.to_string()),
            directory: Some("/home/me/store".into()),
            since: Some(1_000),
            pid: None,
            session: None,
            within: None,
        };
        Open {
            work: programs.iter().map(work).collect(),
            home: Some("/home/me".into()),
            who: Some(who.into()),
            ..Open::default()
        }
    }

    fn answer(machine: Option<&str>, open: Result<Open>) -> Answer {
        Answer {
            machine: machine.map(Into::into),
            open,
            at: Duration::ZERO,
            before: None,
        }
    }

    fn answered(machine: &str, programs: &[&str], at: f64) -> Answer {
        let at = Duration::from_secs_f64(at);
        let answer = answer(Some(machine), Ok(open("me", programs)));
        Answer { at, ..answer }
    }

    #[test]
    fn an_older_answer_never_takes_the_place_of_a_newer_one() {
        let data = folder();
        add(&data, "desk").unwrap();
        let kept = || {
            let seen: BTreeMap<String, Seen> = read(&data.join(SEEN)).unwrap();
            let seen = &seen["desk"];
            (seen.at, seen.open.work[0].program.clone().unwrap())
        };
        let keep = |programs: &[&str], at, now| {
            let answers = &mut [answered("desk", programs, at)];
            keep(&data, answers, Duration::from_secs(now));
        };
        // One window asks first and waits for another machine; the next one is done before it.
        keep(&["new"], 20.0, 21);
        keep(&["old"], 10.0, 30);
        assert_eq!(kept(), (20, "new".into()));
        // Also within one second.
        keep(&["later"], 20.75, 30);
        keep(&["sooner"], 20.25, 30);
        assert_eq!(kept(), (20, "later".into()));
        keep(&["newer"], 40.0, 41);
        assert_eq!(kept(), (40, "newer".into()));
        // The clock was set back: what is kept is from a time that has not come.
        keep(&["now"], 5.0, 6);
        assert_eq!(kept(), (5, "now".into()));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn what_was_missing_when_a_machine_was_last_seen_is_said_with_it() {
        let mut then = open("me", &["cargo"]);
        then.partial = true;
        let page = |open: &Open| {
            let mut desk = answer(Some("desk"), Err(Error::new("no connection to desk")));
            desk.before = Some(Seen {
                at: 5,
                nanos: 0,
                open: open.clone(),
            });
            view(&[desk], 9).partial.unwrap()
        };
        assert_eq!(
            page(&then),
            "desk did not answer. desk, when last seen: Something may be missing; it did not say what."
        );
        then.warnings = vec!["Two sessions could not be read.".into()];
        assert_eq!(
            page(&then),
            "desk did not answer. desk, when last seen: Two sessions could not be read."
        );
        // The same for one that answers.
        then.warnings.clear();
        let now = view(&[answer(None, Ok(then))], 9).partial.unwrap();
        assert!(now.starts_with("This machine: Something may be"), "{now}");
    }

    #[test]
    fn a_machine_is_added_once_and_forgotten_whole() {
        let data = folder();
        assert_eq!(list(&data).unwrap(), Vec::<String>::new());
        add(&data, "desk").unwrap();
        add(&data, "me@server.example").unwrap();
        assert!(add(&data, "desk").is_err());
        assert_eq!(list(&data).unwrap(), ["desk", "me@server.example"]);
        keep(
            &data,
            &mut [answer(Some("desk"), Ok(open("me", &["cargo"])))],
            Duration::from_secs(5),
        );
        let kept = std::fs::read_to_string(data.join(SEEN)).unwrap();
        assert!(kept.contains("cargo"), "{kept}");
        remove(&data, "desk").unwrap();
        // One that was being asked when it was removed.
        keep(
            &data,
            &mut [answer(Some("desk"), Ok(open("me", &["cargo"])))],
            Duration::from_secs(6),
        );
        assert!(remove(&data, "desk").is_err());
        assert_eq!(list(&data).unwrap(), ["me@server.example"]);
        let kept = std::fs::read_to_string(data.join(SEEN)).unwrap();
        assert!(!kept.contains("cargo"), "{kept}");
        for at in 1..MOST {
            add(&data, &format!("m{at}")).unwrap();
        }
        assert!(add(&data, "one-more").is_err());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_machine_is_never_an_option_or_a_command() {
        let data = folder();
        for name in [
            "",
            "-oProxyCommand=x",
            "me@-oProxyCommand=x",
            "-me@desk",
            "a b",
            "a;b",
            "$(x)",
            "me@you@desk",
            "@desk",
            "me@",
            "desk\n",
        ] {
            assert!(add(&data, name).is_err(), "{name:?}");
        }
        // Nor in a file that something else wrote.
        std::fs::write(
            data.join(NAMES),
            r#"{"version":1,"machines":["desk","-oProxyCommand=x"]}"#,
        )
        .unwrap();
        assert!(list(&data).is_err());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_damaged_list_is_said_and_left_as_it_is() {
        let data = folder();
        for bad in ["{", r#"{"version":2,"machines":[]}"#] {
            std::fs::write(data.join(NAMES), bad).unwrap();
            assert!(list(&data).is_err() && add(&data, "desk").is_err(), "{bad}");
            assert_eq!(std::fs::read_to_string(data.join(NAMES)).unwrap(), bad);
        }
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_machine_that_is_asleep_shows_what_was_open_when_it_was_last_seen() {
        let data = folder();
        add(&data, "desk").unwrap();
        let mut answers = [answered("desk", &["cargo"], 4_600.0)];
        keep(&data, &mut answers, Duration::from_secs(4_600));
        assert_eq!(answers[0].before, None);
        let mut answers = [
            answer(None, Ok(open("yair", &["vim", "claude"]))),
            answer(Some("desk"), Err(Error::new("no connection to desk"))),
            answer(Some("new"), Err(Error::new("no connection to new"))),
        ];
        keep(&data, &mut answers, Duration::from_secs(11_800));
        let page = view(&answers, 11_800);
        let rows: Vec<_> = (page.rows.iter())
            .map(|row| {
                let marks: Vec<_> = row.marks.iter().map(|mark| mark.text.as_str()).collect();
                (
                    row.group.as_str(),
                    row.label.as_str(),
                    row.detail.as_str(),
                    marks,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("This machine · yair", "vim", "~/store · 3 hours", vec![]),
                ("This machine · yair", "claude", "~/store · 3 hours", vec![]),
                (
                    "desk · me",
                    "Not reached",
                    "no connection to desk.",
                    vec!["last seen 2 hours ago"]
                ),
                // Its age then, not one that grew while nobody could see it.
                ("desk · me", "cargo", "~/store · 1 hour", vec!["then"]),
                (
                    "new",
                    "Not reached",
                    "no connection to new.",
                    vec!["never seen"]
                ),
            ]
        );
        assert_eq!(page.text, "2 running · 3 machines");
        let partial = page.partial.unwrap();
        assert_eq!(partial, "desk did not answer. new did not answer.");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_reason_that_brings_its_full_stop_gets_no_second_one() {
        for why in ["The tool timed out.", "The tool timed out"] {
            let page = view(&[answer(Some("desk"), Err(Error::new(why)))], 9);
            assert_eq!(page.rows[0].detail, "The tool timed out.");
        }
    }

    #[test]
    fn terminals_at_a_prompt_are_counted_beside_the_name_and_are_no_work() {
        let mut quiet = open("me", &[]);
        quiet.idle = 3;
        quiet.remarks = vec!["two share a folder".into(), "one is old".into()];
        let page = view(&[answer(None, Ok(quiet))], 9);
        let rows: Vec<_> = (page.rows.iter())
            .map(|row| (row.group.as_str(), row.label.as_str(), row.detail.as_str()))
            .collect();
        let group = "This machine · me · 3 at a prompt";
        let remarks = "two share a folder · one is old";
        assert_eq!(
            rows,
            [
                (group, "Nothing is running", ""),
                (group, "Toimija has 2 remarks", remarks)
            ]
        );
        assert_eq!(page.partial, None);
        assert!(page.text.starts_with("0 running") && page.text.contains("kajo machine add"));
    }

    #[test]
    fn a_page_keeps_the_limits_of_a_plugin() {
        let mut full = open("me", &["x".repeat(5_000).as_str(); 100]);
        full.warnings = vec!["w".repeat(400); 100];
        let answers: Vec<_> = (0..=MOST)
            .map(|at| answer((at > 0).then_some("desk"), Ok(full.clone())))
            .collect();
        let page = view(&answers, 5_000);
        let plugins = crate::plugin::bundled();
        let machines = plugins.iter().find(|it| it.id == "kajo.machines").unwrap();
        machines.validate_view(&page).unwrap();
        let bytes = serde_json::to_vec(&page).unwrap().len();
        assert!((REPLY_LIMIT / 2..REPLY_LIMIT).contains(&bytes), "{bytes}");
        assert!(page.partial.unwrap().contains("not shown"));
        // Short ones only meet the limit of rows.
        let answers = [0; MOST].map(|_| answer(Some("desk"), Ok(open("me", &["x"; 100]))));
        let page = view(&answers, 5_000);
        assert_eq!(page.rows.len(), ROW_LIMIT);
        assert!(page.partial.unwrap().starts_with("600 more rows"));
    }

    #[test]
    fn an_address_with_its_user_does_not_name_them_twice() {
        let title = |machine, who| answer(Some(machine), Ok(open(who, &[]))).title();
        assert_eq!(title("me@desk", "me"), "me@desk");
        assert_eq!(title("me@desk", "you"), "me@desk · you");
        assert_eq!(title("desk", "me"), "desk · me");
    }
}
