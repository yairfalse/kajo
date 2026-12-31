use crate::{PATIENCE, Req, bad, client, hex, io, protocol::*, rpc, rpc_within, serve};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Result, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::Duration,
};
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    name: String,
    cwd: PathBuf,
    project: Option<String>,
    context: Option<serde_json::Value>,
    inc: Option<String>,
}
// In a Mac bundle "kajo" is the GUI. Never launch it for CLI work,
// even if the packaged command is missing.
fn cli_path(host: &Path) -> PathBuf {
    if cfg!(target_os = "macos") && host.ends_with("Contents/MacOS/kajo-host") {
        host.with_file_name("kajo-cli")
    } else {
        host.with_file_name("kajo")
    }
}

fn mkdir(p: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(p)
}
fn store() -> Result<PathBuf> {
    let p = env::var_os("KAJO_HOST_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".kajo-host-v0")
        });
    if !p.is_absolute() {
        return Err(bad("host profile must be absolute"));
    }
    match mkdir(&p) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    io::validate_dir(&p)?;
    Ok(p)
}
pub(super) fn lock(p: &Path) -> Result<File> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p.join("lock"))?;
    f.try_lock()
        .map_err(|_| bad("catalogue busy; inspect before retry"))?;
    Ok(f)
}
/// The catalogue lock is held briefly; wait for it instead of failing a reader.
fn catalogue(p: &Path) -> Result<File> {
    lock_within(p, Duration::from_secs(5))
}
fn lock_within(p: &Path, patience: Duration) -> Result<File> {
    let deadline = std::time::Instant::now() + patience;
    loop {
        match lock(p) {
            Ok(f) => return Ok(f),
            // Only "someone holds it" is worth waiting for.
            Err(e)
                if e.to_string().contains("catalogue busy")
                    && std::time::Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5))
            }
            Err(e) => return Err(e),
        }
    }
}
fn staging(name: &str) -> bool {
    name.strip_prefix("creating-")
        .is_some_and(|s| io::unhex::<16>(s).is_ok())
}

// Inspect the whole directory before removing anything. An unexpected entry
// (including a lock, socket or writer) is evidence we cannot classify.
fn discard_unlaunched(d: &Path, staged: bool) -> Result<()> {
    let mut files = Vec::new();
    for file in fs::read_dir(d)? {
        let file = file?;
        let known = file.file_name().to_str().is_some_and(|s| {
            if staged {
                matches!(s, "record" | "incarnation" | "cwd" | "owner.log")
            } else {
                s.strip_prefix("pending-")
                    .is_some_and(|s| io::unhex::<16>(s).is_ok())
            }
        });
        if !known || !file.file_type()?.is_file() {
            return Err(bad("unrecognized catalogue leftover"));
        }
        files.push(file.path());
    }
    for file in files {
        fs::remove_file(file)?;
    }
    fs::remove_dir(d)
}

/// Finishes what an interrupted create or remove left behind. Caller holds the
/// catalogue lock, so nothing else is publishing.
fn sweep(root: &Path) -> Result<()> {
    for e in fs::read_dir(root)? {
        let d = e?.path();
        let Some(name) = d.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let retired = name
            .strip_prefix("removed-")
            .is_some_and(|s| io::unhex::<16>(s).is_ok());
        if io::validate_dir(&d).is_err() {
            continue;
        }
        if !retired {
            if staging(name) || io::unhex::<16>(name).is_ok() {
                let _ = discard_unlaunched(&d, staging(name));
            }
            continue;
        }
        // Best effort: one stubborn leftover must not fail every later create. It
        // stays visible as a partial list.
        let Ok(files) = fs::read_dir(&d) else {
            continue;
        };
        for f in files.flatten() {
            if f.file_type().is_ok_and(|t| !t.is_dir()) {
                let _ = fs::remove_file(f.path());
            }
        }
        // A directory holding anything unexpected is left for a person to look at.
        let _ = fs::remove_dir(&d);
    }
    Ok(())
}
fn host_id(p: &Path) -> Result<String> {
    let path = p.join("host");
    let read_id = || -> Result<String> {
        let s = String::from_utf8(io::private_read(&path, 32)?).map_err(|_| bad("host id"))?;
        io::unhex::<16>(&s)?;
        Ok(s)
    };
    match read_id() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        r => return r,
    }
    let _l = catalogue(p)?;
    match read_id() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        r => return r,
    }
    let id = hex(&io::random::<16>()?);
    let pending = p.join(format!("pending-host-{id}"));
    io::create(&pending, id.as_bytes())?;
    fs::rename(pending, path)?;
    File::open(p)?.sync_all()?;
    Ok(id)
}
const RECORD_LIMIT: usize = 8192;
fn rec(d: &Path) -> Result<Record> {
    io::validate_dir(d)?;
    let r: Record = serde_json::from_slice(&io::private_read(&d.join("record"), RECORD_LIMIT)?)?;
    if d.file_name().and_then(|x| x.to_str()) != Some(&r.id) {
        return Err(bad("registry id mismatch"));
    }
    Ok(r)
}
fn owner(d: &Path, inc: [u8; 16], op: u8, key: [u8; 32], data: Vec<u8>) -> Result<Vec<u8>> {
    rpc(d, Req { inc, op, key, data })
}
pub(super) fn secret(d: &Path) -> Result<[u8; 32]> {
    io::unhex(
        std::str::from_utf8(&io::private_read(&d.join("writer"), 64)?)
            .map_err(|_| bad("owner key"))?,
    )
}
const LOST: &str = "the Kajo that held this terminal stopped, as when the machine starts again; it cannot be opened any more";
fn label(s: &str) -> bool {
    !s.is_empty() && s.len() <= 96 && !s.chars().any(char::is_control)
}
/// How long a list waits for one owner. An owner answers in a few milliseconds, also
/// under a flood of output; `inspect` waits longer for a single terminal.
const LIST_PATIENCE: Duration = Duration::from_millis(400);
/// Owners a list asks at the same time.
const ASKED_AT_ONCE: usize = 16;
/// Every terminal in `found`, in that order. Owners are asked side by side, so one
/// that does not answer costs the list its patience and no other terminal its state.
fn inspect_all(found: &[(PathBuf, Record)], h: &str) -> Vec<serde_json::Value> {
    let next = Mutex::new(found.iter().enumerate());
    let ask = || {
        let mut rows = vec![];
        loop {
            let taken = next.lock().unwrap().next();
            let Some((i, (d, r))) = taken else {
                return rows;
            };
            rows.push((i, inspect(d, r, h, LIST_PATIENCE)));
        }
    };
    let mut rows: Vec<_> = thread::scope(|s| {
        let asking: Vec<_> = (0..found.len().min(ASKED_AT_ONCE))
            .map(|_| s.spawn(ask))
            .collect();
        asking.into_iter().flat_map(|a| a.join().unwrap()).collect()
    });
    rows.sort_by_key(|(i, _)| *i);
    rows.into_iter().map(|(_, row)| row).collect()
}
/// Whether nobody can open the terminal in `d` again, after its owner gave `why`: the owner
/// went without ending it, as when the machine starts again. Its socket is still there and
/// refuses, and the lock that it holds for its whole life is free. A busy owner can refuse as
/// well, one that starts has no socket yet, and one that ends takes its socket away before it
/// lets go of the lock. What ran in the terminal is not known: a program can outlive it.
fn lost(d: &Path, why: &std::io::Error) -> bool {
    why.kind() == ErrorKind::ConnectionRefused
        && OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(d.join("lock"))
            .is_ok_and(|life| {
                life.try_lock_shared().is_ok() && fs::symlink_metadata(d.join("socket")).is_ok()
            })
}
fn inspect(d: &Path, r: &Record, h: &str, patience: Duration) -> serde_json::Value {
    let f = format!("{h}:{}:{}", r.id, r.inc.as_deref().unwrap_or("unconfirmed"));
    let ended = r
        .inc
        .as_ref()
        .is_some_and(|i| io::private_read(&d.join("ended"), 32).is_ok_and(|b| b == i.as_bytes()));
    let answer = r.inc.as_ref().and_then(|s| io::unhex(s).ok()).map(|inc| {
        let ask = Req {
            inc,
            op: INSPECT,
            key: [0; 32],
            data: vec![],
        };
        rpc_within(d, ask, patience)
    });
    let lost = !ended && matches!(&answer, Some(Err(why)) if lost(d, why));
    let data = answer
        .and_then(Result::ok)
        .and_then(|b| String::from_utf8(b).ok());
    let state = if ended {
        "stopped"
    } else if data
        .as_ref()
        .is_some_and(|s| s.split_whitespace().any(|x| x == "running=true"))
    {
        "running"
    } else if data.is_some() {
        "child-exited"
    } else {
        "unknown"
    };
    let mut row = serde_json::json!({"handle":f,"name":r.name,"cwd":r.cwd,"project":r.project,"kajo_context_at_creation":r.context,"state":state,"observed":data});
    // Beside the state, which stays "unknown": what became of the program is.
    if lost {
        row["lost"] = true.into();
    }
    row
}
/// Every terminal in the catalogue, and what could not be read of it.
fn listing(root: &Path, h: &str) -> Result<(Vec<serde_json::Value>, Vec<String>)> {
    let mut found = vec![];
    let mut warnings = vec![];
    for e in fs::read_dir(root)? {
        let d = e?.path();
        if let Some(name) = d
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| staging(s))
        {
            warnings.push(format!("{name}: incomplete creation"));
            continue;
        }
        if d.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| io::unhex::<16>(s).is_ok())
        {
            match rec(&d) {
                Ok(r) => found.push((d, r)),
                Err(e) => {
                    warnings.push(format!("{}: {e}", d.file_name().unwrap().to_string_lossy()))
                }
            }
        }
    }
    Ok((inspect_all(&found, h), warnings))
}
/// What this machine calls itself, without the network that it is in.
fn machine() -> Option<String> {
    let mut name = [0; 256];
    // SAFETY: the buffer is longer than the length given, so its last byte stays zero.
    if unsafe { libc::gethostname(name.as_mut_ptr(), name.len() - 1) } != 0 {
        return None;
    }
    // SAFETY: as above, a zero ends it.
    let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
    short(name.to_str().ok()?).map(str::to_owned)
}
/// The first part of a name; none where every machine could be called that.
fn short(name: &str) -> Option<&str> {
    let first = name.split('.').next()?;
    (!first.is_empty() && first != "localhost").then_some(first)
}
/// What is open on this machine, in any terminal: the Kajo core beside this program finds
/// it. Work in a terminal of this catalogue gets its handle, so that it can be opened.
/// Where the core cannot say, `work` is null and the terminals are still there.
fn work(root: &Path, h: &str) -> Result<serde_json::Value> {
    let core = Command::new(cli_path(&env::current_exe()?))
        .args(["work", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let mut open = core
        .ok()
        .and_then(|out| serde_json::from_slice::<serde_json::Value>(&out.stdout).ok())
        .map(|mut answer| answer["machines"][0]["open"].take())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| {
            let why =
                "the Kajo beside this machine's helper does not say what is open; update both";
            serde_json::json!({"work": null, "partial": true, "warnings": [why]})
        });
    let (rows, warnings) = listing(root, h)?;
    for work in open["work"].as_array_mut().into_iter().flatten() {
        let shell = work["session"].as_i64().map(|pid| format!("pid={pid}"));
        let row = rows.iter().find(|row| {
            let seen = row["observed"].as_str().unwrap_or_default();
            row["state"] == "running" && seen.split(' ').any(|word| shell.as_deref() == Some(word))
        });
        work["terminal"] = row.map_or(serde_json::Value::Null, |row| row["handle"].clone());
    }
    open["host"] = h.into();
    open["machine"] = machine().into();
    open["terminals"] = rows.into();
    if !warnings.is_empty() {
        open["partial"] = true.into();
        if let Some(said) = open["warnings"].as_array_mut() {
            said.extend(warnings.into_iter().map(Into::into));
        }
    }
    Ok(open)
}
/// `create … --lines N`: how many lines of earlier output to keep, from 0.
fn lines(rest: &[String]) -> Result<(&[String], Option<u32>)> {
    let (names, lines) = match rest {
        [names @ .., flag, lines] if flag == "--lines" => match lines.parse() {
            Ok(lines) => (names, Some(lines)),
            Err(_) => (rest, None),
        },
        _ => (rest, None),
    };
    // One that is left has no number, or is not at the end. It is no name of anything.
    if (names.iter()).any(|word| word == "--lines" || word.starts_with("--lines=")) {
        return Err(bad("--lines needs a number of lines, from 0, at the end"));
    }
    Ok((names, lines))
}
fn manage(a: &[String], root: &Path, h: &str) -> Result<Vec<u8>> {
    match a {
        [cmd, rest @ ..] if cmd == "create" && (1..=5).contains(&rest.len()) => {
            let (rest, lines) = lines(rest)?;
            if !(1..=3).contains(&rest.len()) {
                return Err(bad(client::HELP));
            }
            if !label(&rest[0]) || rest.get(2).is_some_and(|x| !label(x)) {
                return Err(bad("invalid name or project"));
            }
            let cwd = rest
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| env::current_dir().unwrap_or_default())
                .canonicalize()?;
            if !cwd.is_dir()
                || cwd.starts_with(root)
                || cwd
                    .to_str()
                    .is_none_or(|p| p.len() > 4096 || p.chars().any(char::is_control))
            {
                return Err(bad("invalid host working directory"));
            }
            // Ask the installed Kajo core rather than reimplement project membership or Git.
            let context = Command::new(cli_path(&env::current_exe()?))
                .args(["terminal", "context"])
                .arg(&cwd)
                .output()
                .ok()
                .filter(|o| o.status.success() && o.stdout.len() <= 4096)
                .and_then(|o| serde_json::from_slice(&o.stdout).ok());
            let catalogue_lock = catalogue(root)?;
            sweep(root)?;
            let entries = fs::read_dir(root)?
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|s| io::unhex::<16>(s).is_ok())
                })
                .take(257)
                .count();
            if entries >= 256 {
                return Err(bad("host catalogue full"));
            }
            let id = hex(&io::random::<16>()?);
            let d = root.join(&id);
            if d.join("socket").as_os_str().as_encoded_bytes().len() > 100 {
                return Err(bad("host profile path too long for Unix socket"));
            }
            let fence = hex(&io::random::<16>()?);
            let r = Record {
                id,
                name: rest[0].clone(),
                cwd,
                project: rest.get(2).cloned(),
                context,
                inc: Some(fence.clone()),
            };
            let encoded = serde_json::to_vec(&r)?;
            if encoded.len() > RECORD_LIMIT {
                return Err(bad("terminal record exceeds catalogue limit"));
            }
            // Only the final directory name authorizes serve. A killed creator
            // leaves either disposable staging or an inspectable outcome.
            let stage = root.join(format!("creating-{}", r.id));
            mkdir(&stage)?;
            let publish = || -> Result<File> {
                io::create(&stage.join("record"), &encoded)?;
                io::create(&stage.join("incarnation"), fence.as_bytes())?;
                io::create(&stage.join("cwd"), r.cwd.as_os_str().as_encoded_bytes())?;
                let log = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(stage.join("owner.log"))?;
                File::open(&stage)?.sync_all()?;
                fs::rename(&stage, &d)?;
                Ok(log)
            };
            let log = publish().inspect_err(|_| {
                let _ = discard_unlaunched(&stage, true);
            })?;
            File::open(root)?.sync_all()?;
            // Held until the owner answers: a half-started entry must not be removable
            // as "lost". Other creates and removes wait for it; list, inspect and
            // attach never take this lock.
            let _catalogue_lock = catalogue_lock;
            let mut c = Command::new(env::current_exe()?);
            // Not in the record: an older Kajo refuses one with a field that it does not know.
            c.arg("serve")
                .arg(&d)
                .args(lines.map(|lines| lines.to_string()))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(log));
            unsafe {
                c.pre_exec(|| {
                    if libc::setsid() < 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            let mut child = c.spawn()?;
            for _ in 0..300 {
                if child.try_wait()?.is_some() {
                    return Err(bad("owner failed; unconfirmed resource retained"));
                }
                if let Ok(bytes) = owner(&d, [0; 16], ID, [0; 32], vec![]) {
                    let i = std::str::from_utf8(&bytes).map_err(|_| bad("invalid owner"))?;
                    io::unhex::<16>(i)?;
                    if i != fence {
                        return Err(bad("new owner fence mismatch"));
                    }
                    return Ok(format!("{h}:{}:{i}", r.id).into_bytes());
                }
                thread::sleep(Duration::from_millis(10))
            }
            Err(bad(
                "creation outcome unknown; list resources, do not retry blindly",
            ))
        }
        [cmd] if cmd == "list" => {
            let (rows, warnings) = listing(root, h)?;
            Ok(serde_json::to_vec(
                &serde_json::json!({"host":h,"terminals":rows,"partial":!warnings.is_empty(),"warnings":warnings}),
            )?)
        }
        [cmd] if cmd == "work" => Ok(serde_json::to_vec(&work(root, h)?)?),
        [cmd, handle, rest @ ..] => {
            let (d, i, r) = target(root, h, handle)?;
            match (cmd.as_str(), rest) {
                ("inspect", []) => Ok(serde_json::to_vec(&inspect(&d, &r, h, PATIENCE))?),
                ("stop", []) => {
                    let life = OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(d.join("lock"))?;
                    let ack = owner(&d, i, STOP, secret(&d)?, vec![])?;
                    // The owner drains its last reply and unlinks its socket before
                    // releasing this lock. Do not expose the earlier internal ACK.
                    let deadline = std::time::Instant::now() + Duration::from_secs(2);
                    loop {
                        match life.try_lock() {
                            Ok(()) => return Ok(ack),
                            Err(std::fs::TryLockError::WouldBlock)
                                if std::time::Instant::now() < deadline =>
                            {
                                thread::sleep(Duration::from_millis(5))
                            }
                            Err(_) => {
                                return Err(bad(
                                    "child stopped; owner cleanup unconfirmed; inspect before removing",
                                ));
                            }
                        }
                    }
                }
                ("remove", opt) if opt.is_empty() || opt == ["--lost"] => {
                    let _l = catalogue(root)?;
                    // A list that looks whether the owner is gone has it for a moment.
                    let _life = lock_within(&d, Duration::from_millis(250))
                        .map_err(|_| bad("execution owner is still active"))?;
                    if opt.is_empty()
                        && !io::private_read(&d.join("ended"), 32)
                            .is_ok_and(|b| b == hex(&i).as_bytes())
                    {
                        return Err(bad(
                            "remove requires confirmed stop; --lost forgets an unavailable owner without signalling anything",
                        ));
                    }
                    // With both locks held, an unfinished publication has no writer.
                    // Remove only our own scratch names, before hiding the catalogue entry.
                    for entry in fs::read_dir(&d)? {
                        let entry = entry?;
                        if entry
                            .file_name()
                            .to_str()
                            .and_then(|s| s.strip_prefix("pending-"))
                            .is_some_and(|s| io::unhex::<16>(s).is_ok())
                        {
                            fs::remove_file(entry.path())?;
                        }
                    }
                    let retired = root.join(format!("removed-{}", r.id));
                    fs::rename(&d, &retired)?;
                    File::open(root)?.sync_all()?;
                    let d = retired;
                    for path in [
                        "socket",
                        "owner.log",
                        "cwd",
                        "writer",
                        "ended",
                        "incarnation",
                        "lock",
                        "record",
                    ] {
                        match fs::remove_file(d.join(path)) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e),
                        }
                    }
                    fs::remove_dir(d)?;
                    File::open(root)?.sync_all()?;
                    Ok(b"removed".to_vec())
                }
                ("history", args) if args.len() <= 3 => {
                    let num = |n: usize, d: u64| -> Result<u64> {
                        args.get(n)
                            .map_or(Ok(d), |v| v.parse().map_err(|_| bad("invalid page number")))
                    };
                    let mut b = num(2, u64::MAX)?.to_le_bytes().to_vec();
                    b.extend(
                        u32::try_from(num(0, 0)?)
                            .map_err(|_| bad("start"))?
                            .to_le_bytes(),
                    );
                    b.extend(
                        u16::try_from(num(1, 24)?)
                            .map_err(|_| bad("limit"))?
                            .to_le_bytes(),
                    );
                    owner(&d, i, PAGE, [0; 32], b)
                }
                ("search", [term]) if label(term) => {
                    let mut found = vec![];
                    let mut start = 0u32;
                    let mut cut = u64::MAX;
                    loop {
                        let mut req = cut.to_le_bytes().to_vec();
                        req.extend(start.to_le_bytes());
                        req.extend(16u16.to_le_bytes());
                        let bytes = owner(&d, i, PAGE, [0; 32], req)?;
                        let v: serde_json::Value = serde_json::from_slice(&bytes)?;
                        cut = v["sequence"]
                            .as_u64()
                            .ok_or_else(|| bad("missing page cut"))?;
                        let total = v["total"]
                            .as_u64()
                            .ok_or_else(|| bad("missing row count"))?;
                        let lines = v["lines"].as_array().ok_or_else(|| bad("missing page"))?;
                        for line in lines {
                            let text = line.as_str().ok_or_else(|| bad("invalid line"))?;
                            if text.contains(term) {
                                if found.len() == 128 {
                                    return Ok(serde_json::to_vec(
                                        &serde_json::json!({"sequence":cut,"partial":true,"matches":found}),
                                    )?);
                                }
                                found.push(serde_json::json!({"row":start,"text":text}));
                            }
                            start += 1;
                        }
                        if u64::from(start) >= total {
                            break;
                        }
                        if lines.is_empty() {
                            return Err(bad("incomplete history page"));
                        }
                    }
                    Ok(serde_json::to_vec(
                        &serde_json::json!({"sequence":cut,"partial":false,"matches":found}),
                    )?)
                }
                ("result", [pos, _])
                    if pos.is_empty()
                        || pos.len() >= 512
                        || pos.starts_with('-')
                        || pos.chars().any(char::is_control) =>
                {
                    Err(bad("invalid result position"))
                }
                ("result", [pos, msg]) if label(msg) => {
                    let k = cli_path(&env::current_exe()?);
                    let out = Command::new(k)
                        .current_dir(&r.cwd)
                        .args(["result", "save", pos, msg])
                        .arg(&r.cwd)
                        .output()?;
                    if !out.status.success() {
                        return Err(bad("Kajo Return did not confirm the selection"));
                    }
                    Ok(out.stdout)
                }
                _ => Err(bad("invalid resource operation")),
            }
        }
        _ => Err(bad(
            "expected create, list, inspect, attach, stop, remove, history or result",
        )),
    }
}
fn target(root: &Path, h: &str, handle: &str) -> Result<(PathBuf, [u8; 16], Record)> {
    let parts: Vec<_> = handle.split(':').collect();
    let [host, id, inc] = parts.as_slice() else {
        return Err(bad("expected HOST:RESOURCE:INCARNATION"));
    };
    if *host != h {
        return Err(bad("wrong host catalogue"));
    }
    io::unhex::<16>(id)?;
    let i = io::unhex(inc)?;
    let d = root.join(id);
    let r = rec(&d).map_err(|e| match e.kind() {
        // The kind stays: whoever attaches need not ask again.
        kind @ ErrorKind::NotFound => std::io::Error::new(
            kind,
            "this host has no terminal with this handle; it may have been removed",
        ),
        _ => e,
    })?;
    if r.inc.as_deref() != Some(*inc) {
        return Err(bad("stale execution incarnation"));
    }
    Ok((d, i, r))
}
pub(super) fn send(w: &mut impl Write, k: u8, n: u64, b: &[u8]) -> Result<()> {
    w.write_all(&frame(k, n, b))?;
    w.flush()
}
/// Why a request failed, and the number that goes with the words: `GONE`, or nothing.
struct Failure(u64, std::io::Error);
impl From<std::io::Error> for Failure {
    fn from(why: std::io::Error) -> Self {
        Self(0, why)
    }
}
impl From<serde_json::Error> for Failure {
    fn from(why: serde_json::Error) -> Self {
        Self(0, why.into())
    }
}
fn endpoint(pane: bool) -> std::result::Result<(), Failure> {
    let (k, said, b) = crate::protocol::read_max(&mut std::io::stdin().lock(), 8192)?;
    if k != CAPS {
        return Err(bad("expected v1 hello").into());
    }
    let a: Vec<String> = serde_json::from_slice(&b)?;
    let root = store()?;
    let h = host_id(&root)?;
    if pane && !matches!(a.as_slice(), [verb, _, policy] if verb == "attach" && policy == "control")
    {
        return Err(bad("expected pane attachment").into());
    }
    if let [verb, handle, policy] = a.as_slice()
        && verb == "attach"
    {
        let (d, i, _) = target(&root, &h, handle).map_err(|why| {
            let gone = why.kind() == ErrorKind::NotFound;
            Failure(if gone { GONE } else { 0 }, why)
        })?;
        if !matches!(policy.as_str(), "observe" | "control" | "interactive") {
            return Err(bad("invalid attachment policy").into());
        }
        let large = said & kajo_client_core::wire::LARGE != 0;
        return client::bridge(&d, i, policy, pane, large).map_err(|why| {
            if lost(&d, &why) {
                Failure(GONE, bad(LOST))
            } else {
                why.into()
            }
        });
    }
    let b = manage(&a, &root, &h)?;
    Ok(send(&mut std::io::stdout().lock(), ACK, 0, &b)?)
}
pub(super) fn entry() -> Result<()> {
    let a: Vec<_> = env::args().skip(1).collect();
    match a.as_slice() {
        [v, d, rest @ ..] if v == "serve" && rest.len() <= 1 => {
            let lines = rest.first().map(|lines| lines.parse());
            let lines = lines.transpose().map_err(|_| bad("invalid lines"))?;
            serve(Path::new(d), lines)
        }
        [v] if v == "rpc" || (cfg!(target_os = "linux") && v == "pane-rpc") => {
            if let Err(Failure(what, e)) = endpoint(v == "pane-rpc") {
                send(
                    &mut std::io::stdout().lock(),
                    ERR,
                    what,
                    e.to_string().as_bytes(),
                )?;
                return Err(e);
            }
            Ok(())
        }
        _ => client::front(a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::{UnixListener, UnixStream};

    #[test]
    fn a_machine_is_called_by_its_own_name_without_its_network() {
        for (name, said) in [
            ("fedora", Some("fedora")),
            ("studio.fritz.box", Some("studio")),
            ("localhost.localdomain", None),
            ("", None),
        ] {
            assert_eq!(short(name), said, "{name}");
        }
    }

    /// A socket that refuses, by itself, proves nothing: only with the life lock free, and
    /// with the socket still there, is the owner gone.
    #[test]
    fn a_terminal_is_lost_only_when_its_owner_is_gone_without_ending_it() -> Result<()> {
        let d = env::temp_dir().join(format!("kjlost{}", std::process::id()));
        mkdir(&d)?;
        let socket = d.join("socket");
        let check = || -> Result<()> {
            let ask = || UnixStream::connect(&socket).map(drop);
            let life = lock(&d)?;
            let starting = ask().expect_err("nobody listens yet");
            assert!(!lost(&d, &starting), "one that starts");
            let owner = UnixListener::bind(&socket)?;
            ask()?;
            drop(owner);
            let refused = ask().expect_err("nobody listens any more");
            assert_eq!(refused.kind(), ErrorKind::ConnectionRefused);
            assert!(!lost(&d, &refused), "an owner that lives and is busy");
            drop(life);
            assert!(!lost(&d, &starting), "no socket was reached");
            assert!(lost(&d, &refused), "its owner is gone");
            // Looking takes nothing: whoever wants to clear it away can.
            drop(lock(&d)?);
            fs::remove_file(&socket)?;
            assert!(!lost(&d, &refused), "one that ended meanwhile");
            Ok(())
        };
        let checked = check();
        fs::remove_dir_all(&d)?;
        checked
    }
}
