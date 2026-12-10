//! Black box exercising the exact same terminal resource verbs locally or over system SSH.
//! Run only against a fresh catalogue, and a dedicated synthetic Git worktree.
use std::{
    env, io,
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
struct Client {
    prefix: Vec<String>,
}
impl Client {
    fn call(&self, a: &[&str]) -> R<Output> {
        Ok(Command::new(&self.prefix[0])
            .args(&self.prefix[1..])
            .args(a)
            .output()?)
    }
    fn ok(&self, a: &[&str]) -> R<Vec<u8>> {
        let o = self.call(a)?;
        if !o.status.success() {
            return Err(format!(
                "{}: {} ({})",
                a[0],
                String::from_utf8_lossy(&o.stderr),
                o.status
            )
            .into());
        }
        Ok(o.stdout)
    }
    fn text(&self, a: &[&str]) -> R<String> {
        Ok(String::from_utf8(self.ok(a)?)?.trim().to_string())
    }
    fn inspect(&self, id: &str) -> R<serde_json::Value> {
        Ok(serde_json::from_slice(&self.ok(&["inspect", id])?)?)
    }
    fn reject(&self, a: &[&str], why: &str) -> R<()> {
        let o = self.call(a)?;
        if o.status.success() || !String::from_utf8_lossy(&o.stderr).contains(why) {
            return Err(format!("did not get expected scoped refusal: {}", a[0]).into());
        }
        Ok(())
    }
}
fn text_view(b: &[u8]) -> R<String> {
    if b.len() < 18 {
        return Err("short projection".into());
    }
    let cols = u16::from_le_bytes(b[0..2].try_into()?);
    let rows = u16::from_le_bytes(b[2..4].try_into()?);
    let mut data = &b[18..];
    let mut strings = vec![None; rows as usize];
    while !data.is_empty() {
        let y = u16::from_le_bytes(data.get(..2).ok_or("row")?.try_into()?) as usize;
        let n = u32::from_le_bytes(data.get(2..6).ok_or("length")?.try_into()?) as usize;
        let row = data.get(6..6 + n).ok_or("bad length")?;
        let mut p = 0;
        let mut s = String::new();
        for _ in 0..cols {
            let k = *row.get(p).ok_or("cell")? as usize;
            p += 1;
            let txt = std::str::from_utf8(row.get(p..p + k).ok_or("text")?)?;
            if txt.is_empty() {
                s.push(' ')
            } else {
                s.push_str(txt)
            }
            p += k;
            for _ in 0..2 {
                p += match row.get(p) {
                    Some(0) => 1,
                    Some(1) => 4,
                    _ => return Err("color".into()),
                };
            }
        }
        assert_eq!(p, row.len());
        let slot = strings.get_mut(y).ok_or("bad row index")?;
        assert!(slot.is_none());
        *slot = Some(s);
        data = &data[6 + n..];
    }
    let lines: Option<Vec<String>> = strings.into_iter().collect();
    Ok(lines.ok_or("missing row")?.join("\n"))
}
fn screen(c: &Client, id: &str, f: &str, kind: &str, marker: &str) -> R<()> {
    let t = Instant::now();
    loop {
        let b = c.ok(&["attach", id, f, kind, "1"])?;
        if text_view(&b)?.contains(marker) {
            return Ok(());
        }
        if t.elapsed() > Duration::from_secs(5) {
            return Err(format!("missing {kind} app marker {marker}").into());
        }
        thread::sleep(Duration::from_millis(15));
    }
}
fn app_pid(v: &serde_json::Value) -> R<u32> {
    v["detail"]
        .as_str()
        .ok_or("no live data")?
        .split_whitespace()
        .find_map(|s| s.strip_prefix("pid="))
        .ok_or("no pid")?
        .parse()
        .map_err(Into::into)
}
fn split(s: &str) -> R<(&str, &str)> {
    s.split_once(' ')
        .ok_or_else(|| io::Error::other("expected ID and fence").into())
}
fn main() -> R<()> {
    let mut args = env::args().skip(1);
    let work = args
        .next()
        .ok_or("WORKTREE then resource CLI invocation prefix")?;
    let mut c = Client {
        prefix: args.collect(),
    };
    if c.prefix.is_empty() {
        return Err("no CLI prefix".into());
    }
    c.ok(&["init"])?;
    let list: serde_json::Value = serde_json::from_slice(&c.ok(&["list"])?)?;
    assert_eq!(list["terminals"].as_array().unwrap().len(), 0);
    assert_eq!(list["partial"], false);
    c.reject(
        &["on", "00000000000000000000000000000000", "list"],
        "wrong host catalogue",
    )?;
    c.prefix.extend([
        "on".to_owned(),
        list["host"].as_str().ok_or("missing host id")?.to_owned(),
    ]);
    println!("empty local/remote host: no terminal yet");
    let ready = c.text(&[
        "create",
        "Counter demo",
        "counter-v1",
        "project:fixture",
        &work,
    ])?;
    let (id, f) = split(&ready)?;
    let old = c.inspect(id)?;
    let pid = app_pid(&old)?;
    assert_eq!(old["observed"], "live");
    println!("created stable_id={id} attempt={f} child_pid={pid}");
    c.reject(&["recover", id, f], "confirmed reaped")?;
    c.ok(&["input", id, f, "inc\ninc\nsave\ninc\nshow\n"])?;
    let actual = format!("COUNTER value=3 pid={pid}");
    for k in ["A", "B"] {
        screen(&c, id, f, k, &actual)?;
    }
    println!(
        "both separately attached A and B clients confirmed application value=3 at original pid; app saved value=2"
    );
    c.ok(&["rename", id, "Counter renamed"])?;
    c.ok(&["forget", id])?;
    let forgotten = c.inspect(id)?;
    assert_eq!(app_pid(&forgotten)?, pid);
    assert_eq!(forgotten["name"], "Counter renamed");
    assert_eq!(forgotten["bookmarked"], false);
    println!("rename and forget did not signal or detach job");
    c.ok(&["retain", id, f, "1"])?;
    let saved = c.ok(&["retained", id, f])?;
    assert!(saved.starts_with(b"oldest="));
    assert!(saved.windows(10).any(|w| w == b"CHECKPOINT"));
    println!(
        "explicit attempt-fenced event history captured bytes={} (header plus KNP frames; not screen snapshot)",
        saved.len()
    );
    c.ok(&["stop", id, f])?;
    assert_eq!(c.inspect(id)?["observed"], "ended");
    if env::var_os("NATIVE_PROVE_RETURN").is_some() {
        let reference = c.text(&[
            "save-result",
            id,
            f,
            "demo.txt:1",
            "Selected fixture finding",
        ])?;
        let selection = c.text(&["show-result", id, f])?;
        assert!(selection.contains("Selected fixture finding"));
        c.reject(
            &["save-result", id, f, "demo.txt:1", "duplicate"],
            "one selection",
        )?;
        println!(
            "Kajo Return: selected diagnostic saved and retrieved after stop, reference={reference}"
        );
    }
    assert_eq!(c.ok(&["retained", id, f])?, saved);
    let restored = c.text(&["recover", id, f])?;
    let (id2, f2) = split(&restored)?;
    assert_eq!(id, id2);
    assert_ne!(f, f2);
    let newer = c.inspect(id)?;
    let pid2 = app_pid(&newer)?;
    assert_ne!(pid, pid2);
    assert_eq!(newer["recovered_from"], 1);
    screen(
        &c,
        id,
        f2,
        "B",
        &format!("COUNTER-READY value=2 pid={pid2}"),
    )?;
    println!(
        "recovery same resource new_attempt={f2} new_pid={pid2} restored=2 (not unsaved value 3)"
    );
    for a in [
        vec!["stop", id, f],
        vec!["input", id, f, "inc\n"],
        vec!["attach", id, f, "A", "1"],
    ] {
        c.reject(&a, "stale or unconfirmed attempt")?;
    }
    assert_eq!(saved, c.ok(&["retained", id, f])?);
    c.ok(&["stop", id, f2])?;
    let s = c.text(&["create", "Shell", "shell", "project:fixture", &work])?;
    let (sid, sf) = split(&s)?;
    c.ok(&[
        "input",
        sid,
        sf,
        "stty -echo; private=53; printf 'LIVED-%s-%s\\n' \"$$\" \"$private\"\n",
    ])?;
    let shellpid = app_pid(&c.inspect(sid)?)?;
    screen(&c, sid, sf, "A", &format!("LIVED-{shellpid}-53"))?;
    c.ok(&[
        "input",
        sid,
        sf,
        "printf 'FROM-%s-%s\\n' \"$private\" \"$PWD\"\n",
    ])?;
    screen(&c, sid, sf, "B", &format!("FROM-53-{work}"))?;
    c.reject(
        &["retain", sid, "1:00000000000000000000000000000000", "1"],
        "stale or unconfirmed",
    )?;
    c.ok(&[
        "input",
        sid,
        sf,
        "head -c 400000 /dev/zero; printf 'FLOOD-%s\\n' \"$private\"\n",
    ])?;
    screen(&c, sid, sf, "B", "FLOOD-53")?;
    assert_eq!(c.call(&["retain", sid, sf, "1"])?.status.code(), Some(4));
    let partial = c.call(&["retained", sid, sf])?;
    assert_eq!(partial.status.code(), Some(4));
    assert!(
        partial
            .stdout
            .split(|b| *b == b'\n')
            .next()
            .unwrap()
            .windows(12)
            .any(|s| s == b"partial=true")
    );
    println!(
        "400000-byte output: evicted range returned partial status 4 at capture and subsequent read"
    );
    c.ok(&["stop", sid, sf])?;
    c.reject(&["recover", sid, sf], "supported profile")?;
    println!(
        "shell cwd, stable pid and unexported state verified; unsupported automatic shell recovery refused"
    );
    let v: serde_json::Value = serde_json::from_slice(&c.ok(&["list"])?)?;
    assert_eq!(v["partial"], false);
    assert!(
        v["terminals"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["observed"] == "ended")
    );
    println!("PASS: no fixture resource still reports live");
    Ok(())
}
