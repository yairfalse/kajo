//! Experimental controller: no process/listener is needed to keep the catalogue.
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
fn failure(s: &str) -> Box<dyn std::error::Error> {
    io::Error::other(s).into()
}
fn require(ok: bool, msg: &str) -> R<()> {
    if ok { Ok(()) } else { Err(failure(msg)) }
}
const MAX_CATALOG: usize = 128;
const MAX_ATTEMPTS: usize = 32;
const MAX_IO: u64 = 8 * 1024 * 1024;
fn token() -> R<String> {
    let mut b = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}
fn is_id(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn label(s: &str) -> R<&str> {
    require(
        !s.is_empty() && s.len() <= 96 && s.chars().all(|c| !c.is_control()),
        "bad display label",
    )?;
    Ok(s)
}
fn mkdir(p: &Path) -> R<()> {
    fs::DirBuilder::new().mode(0o700).create(p)?;
    Ok(())
}
fn private(p: &Path) -> R<()> {
    let m = fs::symlink_metadata(p)?;
    require(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "expected private user-owned directory",
    )
}
fn write_new(p: &Path, b: &[u8]) -> R<()> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(p)?;
    f.write_all(b)?;
    f.sync_all()?;
    Ok(())
}
fn bounded(p: &Path, lim: u64) -> R<Vec<u8>> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)?;
    let m = f.metadata()?;
    require(m.is_file() && m.len() <= lim, "invalid or oversized file")?;
    let mut b = vec![];
    f.take(lim + 1).read_to_end(&mut b)?;
    require(b.len() as u64 <= lim, "read limit")?;
    Ok(b)
}
fn string(p: &Path, n: u64) -> R<String> {
    Ok(String::from_utf8(bounded(p, n)?)?)
}
fn store(p: &Path, v: &Record) -> R<()> {
    let t = p.join(format!("pending-{}", token()?));
    write_new(&t, &serde_json::to_vec(v)?)?;
    fs::rename(t, p.join("record"))?;
    File::open(p)?.sync_all()?;
    Ok(())
}
fn lock(root: &Path) -> R<File> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("lock"))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(failure("catalogue busy or unavailable"));
    }
    Ok(f)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    profile: String,
    workspace: String,
    worktree: PathBuf,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    number: u16,
    incarnation: Option<String>,
    recovered_from: Option<u16>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    v: u8,
    id: String,
    name: String,
    bookmarked: bool,
    spec: Spec,
    attempts: Vec<Attempt>,
}
fn get(root: &Path, id: &str) -> R<(PathBuf, Record)> {
    require(is_id(id), "invalid terminal id")?;
    let p = root.join("resources").join(id);
    private(&p)?;
    let v: Record = serde_json::from_slice(&bounded(&p.join("record"), 65536)?)?;
    require(
        v.v == 1
            && v.id == id
            && !v.attempts.is_empty()
            && v.attempts.len() <= MAX_ATTEMPTS
            && v.attempts.iter().enumerate().all(|(i, a)| {
                usize::from(a.number) == i + 1 && a.incarnation.as_deref().is_none_or(is_id)
            }),
        "invalid catalogue record",
    )?;
    Ok((p, v))
}
fn current(v: &Record) -> &Attempt {
    v.attempts.last().expect("validated nonempty")
}
fn fence(a: &Attempt) -> String {
    format!(
        "{}:{}",
        a.number,
        a.incarnation.as_deref().unwrap_or("unconfirmed")
    )
}
fn exact(v: &Record, s: &str) -> R<()> {
    require(
        current(v).incarnation.is_some() && fence(current(v)) == s,
        "stale or unconfirmed attempt",
    )
}
fn location(p: &Path, a: &Attempt) -> PathBuf {
    p.join(format!("a{}", a.number))
}
fn host() -> R<PathBuf> {
    Ok(env::current_exe()?
        .parent()
        .ok_or("no binary directory")?
        .join("native-host"))
}
fn host_args(op: &str, d: &Path, inc: &str) -> R<Command> {
    let mut c = Command::new(host()?);
    c.arg(op).arg(d).arg(inc);
    Ok(c)
}
fn good(o: std::process::Output) -> R<Vec<u8>> {
    if o.status.success() {
        Ok(o.stdout)
    } else {
        Err(failure(&format!(
            "owner did not confirm: {}",
            String::from_utf8_lossy(&o.stderr[..o.stderr.len().min(512)]).trim()
        )))
    }
}
fn inc(a: &Attempt) -> R<&str> {
    a.incarnation
        .as_deref()
        .ok_or_else(|| failure("attempt not confirmed"))
}
fn ended(d: &Path, a: &Attempt) -> bool {
    a.incarnation
        .as_deref()
        .is_some_and(|id| string(&d.join("ended"), 64).is_ok_and(|s| s.trim() == id))
}
fn begin(p: &Path, v: &mut Record, from: Option<u16>, value: Option<u64>) -> R<()> {
    require(v.attempts.len() < MAX_ATTEMPTS, "attempt limit")?;
    let a = Attempt {
        number: (v.attempts.len() + 1) as u16,
        incarnation: None,
        recovered_from: from,
    };
    let d = location(p, &a);
    mkdir(&d)?;
    v.attempts.push(a);
    store(p, v)?;
    let cwd = fs::canonicalize(&v.spec.worktree)?;
    require(
        cwd == v.spec.worktree && cwd.is_dir(),
        "worktree mapping changed",
    )?;
    write_new(
        &d.join("launch-cwd"),
        cwd.to_str().ok_or("non-UTF-8 path")?.as_bytes(),
    )?;
    if let Some(n) = value {
        write_new(&d.join("launch-counter"), n.to_string().as_bytes())?;
    }
    let mut c = Command::new(host()?);
    c.arg("serve")
        .arg(&d)
        .current_dir(&d)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = c.spawn()?;
    let id = wait_owner(&mut child, &d)?;
    v.attempts.last_mut().unwrap().incarnation = Some(id);
    store(p, v)?;
    println!("{} {}", v.id, fence(current(v)));
    Ok(())
}
fn wait_owner(c: &mut Child, d: &Path) -> R<String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if let Some(x) = c.try_wait()? {
            return Err(failure(&format!("owner exited before readiness: {x}")));
        }
        if d.join("socket").exists() {
            let o = Command::new(host()?).arg("identify").arg(d).output()?;
            if o.status.success() {
                let s = String::from_utf8(o.stdout)?;
                if let Some(t) = s.trim().strip_prefix("incarnation ")
                    && is_id(t)
                {
                    return Ok(t.to_string());
                }
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err(failure(
        "owner readiness unknown; preserve attempt; do not automatically create another",
    ))
}
fn status(p: &Path, v: &Record) -> serde_json::Value {
    let a = current(v);
    let d = location(p, a);
    let (state, detail) = if ended(&d, a) {
        ("ended", None)
    } else {
        let r = inc(a).and_then(|i| good(host_args("inspect", &d, i)?.output()?));
        match r {
            Ok(b) => {
                let detail = String::from_utf8_lossy(&b).trim().to_owned();
                let state = if detail.split_whitespace().any(|s| s == "running=true") {
                    "live"
                } else if detail.split_whitespace().any(|s| s == "running=false") {
                    "child-ended"
                } else {
                    "unknown"
                };
                (state, Some(detail))
            }
            Err(e) => ("unknown", Some(e.to_string())),
        }
    };
    serde_json::json!({"id":v.id,"name":v.name,"bookmarked":v.bookmarked,"spec":v.spec,"attempt":fence(a),"observed":state,"detail":detail,"recovered_from":a.recovered_from})
}
fn init(root: &Path) -> R<()> {
    mkdir(root)?;
    mkdir(&root.join("resources"))?;
    write_new(&root.join("host-id"), token()?.as_bytes())?;
    File::open(root)?.sync_all()?;
    Ok(())
}
fn git_root(dir: &str) -> R<PathBuf> {
    let p = fs::canonicalize(dir)?;
    require(p.is_dir(), "not a directory")?;
    let o = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&p)
        .args(["rev-parse", "--show-toplevel"])
        .output()?;
    require(
        o.status.success(),
        "a live local Git worktree is required for this fixture",
    )?;
    let s = String::from_utf8(o.stdout)?;
    let path = Path::new(s.strip_suffix('\n').ok_or("git response")?);
    require(
        p == fs::canonicalize(path)?,
        "pass the exact Git worktree root",
    )?;
    Ok(p)
}
fn run(root: &Path, args: &[String]) -> R<()> {
    let cmd = args.first().map(String::as_str).unwrap_or("");
    if cmd == "init" && args.len() == 1 {
        return init(root);
    }
    private(root)?;
    let hostid = string(&root.join("host-id"), 64)?;
    require(is_id(&hostid), "invalid host catalogue")?;
    let args = if cmd == "on" {
        require(args.len() >= 3 && args[1] == hostid, "wrong host catalogue")?;
        &args[2..]
    } else {
        args
    };
    let cmd = args.first().map(String::as_str).unwrap_or("");
    if cmd == "list" && args.len() == 1 {
        let mut errors = vec![];
        let mut rows = vec![];
        for entry in fs::read_dir(root.join("resources"))?.take(MAX_CATALOG + 1) {
            match entry
                .map_err(|e| e.into())
                .and_then(|e| get(root, &e.file_name().to_string_lossy()))
            {
                Ok((p, v)) => rows.push(status(&p, &v)),
                Err(e) => errors.push(e.to_string()),
            }
        }
        let partial = !errors.is_empty() || rows.len() > MAX_CATALOG;
        println!(
            "{}",
            serde_json::json!({"host":hostid,"terminals":rows,"partial":partial,"warnings":errors})
        );
        if partial {
            std::process::exit(4)
        }
        return Ok(());
    }
    let _lock = if matches!(
        cmd,
        "create" | "rename" | "forget" | "recover" | "retain" | "save-result"
    ) {
        Some(lock(root)?)
    } else {
        None
    };
    if cmd == "create" && args.len() == 5 {
        require(
            fs::read_dir(root.join("resources"))?.count() < MAX_CATALOG,
            "resource quota",
        )?;
        let id = token()?;
        let p = root.join("resources").join(&id);
        require(
            matches!(args[2].as_str(), "shell" | "counter-v1"),
            "unsupported profile",
        )?;
        let mut v = Record {
            v: 1,
            id,
            name: label(&args[1])?.to_owned(),
            bookmarked: true,
            spec: Spec {
                profile: args[2].clone(),
                workspace: label(&args[3])?.to_owned(),
                worktree: git_root(&args[4])?,
            },
            attempts: vec![],
        };
        mkdir(&p)?;
        let val = (v.spec.profile == "counter-v1").then_some(0);
        return begin(&p, &mut v, None, val);
    }
    let id = args.get(1).ok_or("missing id")?;
    let (p, mut v) = get(root, id)?;
    if cmd == "inspect" && args.len() == 2 {
        println!("{}", status(&p, &v));
        return Ok(());
    }
    if cmd == "rename" && args.len() == 3 {
        v.name = label(&args[2])?.to_owned();
        return store(&p, &v);
    }
    if cmd == "forget" && args.len() == 2 {
        v.bookmarked = false;
        return store(&p, &v);
    }
    let target = args.get(2).ok_or("missing attempt fence")?;
    if matches!((cmd, args.len()), ("save-result", 5) | ("show-result", 3)) {
        let a = v
            .attempts
            .iter()
            .find(|a| a.incarnation.is_some() && fence(a) == *target)
            .ok_or("no such attempt")?;
        let receipt = location(&p, a).join("selected-result");
        let bin = env::current_exe()?.with_file_name("kajo");
        let mut k = Command::new(bin);
        k.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("KAJO_DATA_DIR", root.join("return"))
            .current_dir(&v.spec.worktree)
            .arg("result");
        if cmd == "save-result" {
            require(!receipt.exists(), "one selection per attempt")?;
            label(&args[4])?;
            require(
                args[3].len() <= 512 && !args[3].chars().any(char::is_control),
                "invalid source location",
            )?;
            let bytes = good(
                k.arg("save")
                    .args(&args[3..])
                    .arg(&v.spec.worktree)
                    .output()?,
            )?;
            let reference = std::str::from_utf8(&bytes)?.trim();
            require(
                reference.len() == 36
                    && reference
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() || b == b'-'),
                "unrecognized issued result reference",
            )?;
            write_new(&receipt, reference.as_bytes()).map_err(|_| {
                failure("Return saved the selection but catalogue receipt was not confirmed")
            })?;
            File::open(location(&p, a))?.sync_all()?;
            println!("{reference}");
        } else {
            let reference = string(&receipt, 64)?;
            io::stdout().write_all(&good(k.arg("show").arg(reference).output()?)?)?;
        }
        return Ok(());
    }
    if cmd == "retained" && args.len() == 3 {
        let a = v
            .attempts
            .iter()
            .find(|a| a.incarnation.is_some() && fence(a) == *target)
            .ok_or("no such attempt")?;
        let data = bounded(&location(&p, a).join("retained.v1"), MAX_IO)?;
        let partial = archive_partial(&data)?;
        io::stdout().write_all(&data)?;
        io::stdout().flush()?;
        if partial {
            std::process::exit(4)
        }
        return Ok(());
    }
    exact(&v, target)?;
    let a = current(&v);
    let d = location(&p, a);
    let i = inc(a)?;
    match (cmd, args.len()) {
        ("recover", 3) => {
            require(
                v.spec.profile == "counter-v1" && ended(&d, a),
                "recovery requires the supported profile and a confirmed reaped previous child",
            )?;
            let ck = string(&d.join("counter.checkpoint"), 64)?;
            let n = ck
                .strip_suffix('\n')
                .and_then(|s| s.strip_prefix("counter/v1 "))
                .ok_or("invalid application checkpoint")?
                .parse::<u64>()?;
            let prev = a.number;
            begin(&p, &mut v, Some(prev), Some(n))
        }
        ("attach", 5) => {
            require(matches!(args[3].as_str(), "A" | "B"), "choose A or B")?;
            let n = args[4].parse::<u32>()?;
            require((1..=4096).contains(&n), "bounded frame count required")?;
            let out = d.join(format!("view-{}", token()?));
            let r = good(
                host_args(cmd, &d, i)?
                    .args([&args[3], &args[4]])
                    .arg(&out)
                    .output()?,
            );
            let result = r.and_then(|_| bounded(&out, MAX_IO));
            let _ = fs::remove_file(out);
            io::stdout().write_all(&result?)?;
            Ok(())
        }
        ("retain", 4) => {
            let _: u64 = args[3].parse()?;
            let dst = d.join("retained.v1");
            require(!dst.exists(), "one explicit retention per attempt")?;
            let tmp = d.join(format!("retain-{}", token()?));
            let o = host_args("history", &d, i)?
                .arg(&args[3])
                .arg(&tmp)
                .output()?;
            let partial = o.status.code() == Some(4);
            let head = if partial { Ok(o.stdout) } else { good(o) };
            let data = head.and_then(|mut header| {
                require(
                    header.len() <= 1024
                        && header.ends_with(b"\n")
                        && header.starts_with(b"oldest="),
                    "invalid archive metadata",
                )?;
                header.extend(bounded(&tmp, MAX_IO - 1024)?);
                Ok(header)
            });
            let _ = fs::remove_file(tmp);
            let data = data?;
            require(
                archive_partial(&data)? == partial,
                "capture status disagrees with archive",
            )?;
            let pending = d.join(format!("archive-{}", token()?));
            write_new(&pending, &data)?;
            fs::rename(&pending, &dst)?;
            File::open(&d)?.sync_all()?;
            if partial {
                eprintln!("history capture is partial; retained range is recorded with the bytes");
                std::process::exit(4)
            }
            Ok(())
        }
        ("input", 4) | ("resize", 5) | ("stop", 3) => {
            let o = good(host_args(cmd, &d, i)?.args(&args[3..]).output()?)?;
            io::stdout().write_all(&o)?;
            Ok(())
        }
        _ => Err(failure("unsupported operation or argument count")),
    }
}
// Coverage is independently verified at capture and read, not inferred from a text label.
fn archive_partial(data: &[u8]) -> R<bool> {
    let pos = data
        .iter()
        .take(1024)
        .position(|c| *c == b'\n')
        .ok_or("corrupt retention header")?;
    let mut fields = std::str::from_utf8(&data[..pos])?.split_whitespace();
    let mut take = |key| {
        fields
            .next()
            .and_then(|s| s.strip_prefix(key))
            .ok_or("invalid retention header")
    };
    let oldest = take("oldest=")?.parse::<u64>()?;
    let newest = take("newest=")?.parse::<u64>()?;
    let request = take("requested=")?.parse::<u64>()?;
    let partial = take("partial=")?.parse::<bool>()?;
    let end = newest.checked_add(1).ok_or("sequence overflow")?;
    require(
        fields.next().is_none()
            && oldest > 0
            && oldest <= end
            && request <= end
            && partial == (request < oldest),
        "inconsistent retention range",
    )?;
    let mut seq = oldest.max(request);
    let mut frames = &data[pos + 1..];
    while !frames.is_empty() {
        let h = frames.get(..17).ok_or("truncated frame header")?;
        let n = u32::from_le_bytes(h[13..17].try_into()?) as usize;
        require(
            &h[..4] == b"KNP1"
                && (13..=15).contains(&h[4])
                && (h[4] != 14 || n == 4)
                && u64::from_le_bytes(h[5..13].try_into()?) == seq
                && seq < end,
            "invalid event sequence or type",
        )?;
        frames = frames.get(17 + n..).ok_or("truncated event")?;
        seq += 1;
    }
    require(seq == end, "missing retained events")?;
    Ok(partial)
}
fn safe_path(s: &str) -> bool {
    s.starts_with('/')
        && s.len() < 512
        && s.split('/').skip(1).all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}
fn remote(args: &[String]) -> R<()> {
    require(
        args.len() >= 5,
        "remote CONFIG ALIAS ABSOLUTE_BINARY ABSOLUTE_CATALOGUE COMMAND ...",
    )?;
    let [config, alias, bin, cat] = &args[..4] else {
        unreachable!()
    };
    require(
        !alias.starts_with('-')
            && !alias.is_empty()
            && alias
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && safe_path(bin)
            && safe_path(cat),
        "remote helper must be fixed, absolute and shell-inert",
    )?;
    let req = serde_json::to_vec(&args[4..])?;
    require(req.len() <= 16384, "control message too large")?;
    let mut ssh = Command::new("/usr/bin/ssh")
        .args([
            "-F",
            config,
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "--",
            alias,
            bin,
            cat,
            "rpc",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    ssh.stdin.take().ok_or("no ssh input")?.write_all(&req)?;
    let exit = ssh.wait()?;
    match exit.code() {
        Some(0) => Ok(()),
        Some(4) => std::process::exit(4),
        _ => Err(failure(&format!(
            "remote command/transport not confirmed: {exit}"
        ))),
    }
}
fn main() -> R<()> {
    let a: Vec<_> = env::args().skip(1).collect();
    if a.first().map(String::as_str) == Some("remote") {
        return remote(&a[1..]);
    }
    let root = Path::new(a.first().ok_or("expected private catalogue path")?);
    require(root.is_absolute(), "use absolute catalogue path")?;
    if a.get(1).map(String::as_str) == Some("rpc") && a.len() == 2 {
        let mut b = Vec::new();
        io::stdin().take(16385).read_to_end(&mut b)?;
        require(b.len() <= 16384, "request too large")?;
        let request: Vec<String> = serde_json::from_slice(&b)?;
        require(
            request.first().is_some_and(|s| s == "on")
                || (request.len() == 1 && matches!(request[0].as_str(), "init" | "list")),
            "pin host catalogue with on HOST_ID",
        )?;
        run(root, &request)
    } else {
        run(root, &a[1..])
    }
}

#[cfg(test)]
mod checks {
    use super::*;
    #[test]
    fn retention_requires_all_events_even_when_header_claims_complete() {
        let mut b = b"oldest=1 newest=1 requested=1 partial=false\n".to_vec();
        assert!(archive_partial(&b).is_err());
        b.extend(b"KNP1\x0d");
        b.extend(1u64.to_le_bytes());
        b.extend(2u32.to_le_bytes());
        b.push(b'x');
        assert!(archive_partial(&b).is_err());
        b.push(b'y');
        assert!(!archive_partial(&b).unwrap());
        b.extend_from_within(b.len() - 19..);
        assert!(archive_partial(&b).is_err());
    }
    #[test]
    fn empty_range_and_refused_coverage_lie() {
        assert!(!archive_partial(b"oldest=1 newest=0 requested=1 partial=false\n").unwrap());
        assert!(archive_partial(b"oldest=9 newest=8 requested=1 partial=true\n").unwrap());
        assert!(archive_partial(b"oldest=9 newest=8 requested=1 partial=false\n").is_err());
    }
}
