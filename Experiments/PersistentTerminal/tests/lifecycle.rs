//! Wire-level acceptance with real processes: no simulated PTY or screen oracle.
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
struct Peer {
    initial_bytes: usize,
    c: Child,
    w: Option<ChildStdin>,
    r: ChildStdout,
}
impl Drop for Peer {
    fn drop(&mut self) {
        drop(self.w.take());
        let _ = self.c.kill();
        let _ = self.c.wait();
    }
}
impl Peer {
    fn send(&mut self, k: u8, b: &[u8]) -> R<()> {
        let w = self.w.as_mut().unwrap();
        w.write_all(b"KPT1")?;
        w.write_all(&[k])?;
        w.write_all(&0u64.to_le_bytes())?;
        w.write_all(&(b.len() as u32).to_le_bytes())?;
        w.write_all(b)?;
        w.flush()?;
        Ok(())
    }
    fn get(&mut self) -> R<(u8, Vec<u8>)> {
        use std::os::fd::AsRawFd;
        let mut poll = libc::pollfd {
            fd: self.r.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, 8000) } <= 0 {
            return Err("timeout waiting for a protocol frame".into());
        }
        let mut h = [0; 17];
        self.r.read_exact(&mut h)?;
        assert_eq!(&h[..4], b"KPT1");
        let n = u32::from_le_bytes(h[13..].try_into()?) as usize;
        assert!(n <= 4194304);
        let mut b = vec![0; n];
        self.r.read_exact(&mut b)?;
        Ok((h[4], b))
    }
    fn until(&mut self, k: u8) -> R<Vec<u8>> {
        for _ in 0..128 {
            let (t, b) = self.get()?;
            if t == k {
                return Ok(b);
            }
            if t == 0 {
                return Err(String::from_utf8_lossy(&b).into_owned().into());
            }
        }
        Err("no expected reply".into())
    }
}
struct Lab {
    d: PathBuf,
    bin: String,
}
impl Lab {
    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.bin);
        c.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .env("HOME", &self.d)
            .env("LANG", "C.UTF-8")
            .env("KAJO_HOST_HOME", self.d.join("store"));
        c
    }
    fn cli(&self, args: &[&str]) -> R<String> {
        let o = self.cmd().args(args).output()?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned().into());
        }
        Ok(String::from_utf8(o.stdout)?.trim().to_owned())
    }
    fn attach(&self, id: &str, mode: &str) -> R<Peer> {
        let mut c = self
            .cmd()
            .arg("rpc")
            .stderr(Stdio::null())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut p = Peer {
            initial_bytes: 0,
            w: c.stdin.take(),
            r: c.stdout.take().unwrap(),
            c,
        };
        p.send(19, &serde_json::to_vec(&["attach", id, mode])?)?;
        p.until(19)?;
        p.initial_bytes = p.until(12)?.len() + 17;
        p.until(10)?;
        Ok(p)
    }
    fn file(&self, name: &str) -> R<String> {
        let t = Instant::now();
        loop {
            if let Ok(s) = fs::read_to_string(self.d.join(name))
                && !s.trim().is_empty()
            {
                return Ok(s);
            }
            if t.elapsed() > Duration::from_secs(5) {
                return Err(format!("missing {name}").into());
            }
            thread::sleep(Duration::from_millis(10))
        }
    }
}
struct Cleanup<'a>(&'a Lab, &'a str);
impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = self.0.cli(&["stop", self.1]);
        let _ = self.0.cli(&["remove", self.1]);
    }
}
#[test]
fn stop_retries_the_marker_without_resignalling_the_child() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("ksm{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "marker", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    let marker =
        l.d.join("store")
            .join(id.split(':').nth(1).unwrap())
            .join("ended");
    fs::create_dir(&marker)?;
    assert!(l.cli(&["stop", &id]).is_err());
    assert!(!l.cli(&["inspect", &id])?.contains("\"state\":\"stopped\""));
    fs::remove_dir(&marker)?;
    // Simulate a short marker left by an interrupted non-atomic write.
    fs::write(&marker, b"short")?;
    assert!(l.cli(&["stop", &id])?.contains("reaped"));
    assert_eq!(fs::read_to_string(&marker)?, id.split(':').nth(2).unwrap());
    l.cli(&["remove", &id])?;
    Ok(())
}
#[test]
fn stop_terminates_hangup_resistant_foreground_job_before_confirming() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("kg{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "fg", l.d.to_str().unwrap()])?;
    let _cleanup = Cleanup(&l, &id);
    {
        let file = fs::File::open(l.d.join("store/lock"))?;
        file.lock()?;
        assert!(l.cli(&["list"])?.contains(&id));
        assert!(l.cli(&["inspect", &id])?.contains("running=true"));
    }
    let mut p = l.attach(&id, "control")?;
    p.send(
        5,
        b"set -m; /bin/sh -c 'trap \"\" HUP; echo $$ > fg; exec /bin/sleep 7'; echo ran > successor\n",
    )?;
    let fg = l.file("fg")?.trim().parse::<i32>()?;
    assert!(fg > 1 && unsafe { libc::getpgid(fg) } == fg);
    let session = unsafe { libc::getsid(fg) };
    assert!(session > 1 && session != fg);
    let stopped = l.cli(&["stop", &id])?;
    assert!(stopped.contains("reaped"));
    l.cli(&["remove", &id])?;
    // A zombie cannot execute. In a guest without a subreaper it may persist in ps.
    let mut running = true;
    for _ in 0..20 {
        if unsafe { libc::kill(fg, 0) } < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ESRCH) {
                return Err(err.into());
            }
            running = false;
            break;
        }
        let out = Command::new("ps")
            .args(["-o", "stat=", "-p", &fg.to_string()])
            .output()?;
        let state = String::from_utf8(out.stdout)?;
        if out.status.success() && state.trim().starts_with('Z') {
            running = false;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        !l.d.join("successor").exists(),
        "shell advanced its command list during Stop"
    );
    assert!(
        !running,
        "stop confirmed while the foreground job was still executing"
    );
    Ok(())
}
#[test]
fn real_owner_reattaches_to_state_rejects_observer_and_stale_control() -> R<()> {
    let d = PathBuf::from("/tmp")
        .canonicalize()?
        .join(format!("kv{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "shell", l.d.to_str().unwrap(), "test-project"])?;
    let _cleanup = Cleanup(&l, &id);
    let before = l.cli(&["inspect", &id])?;
    assert!(before.contains("running=true"));
    assert!(l.cli(&["remove", &id]).is_err());
    let mut p = l.attach(&id, "control")?;
    let mut observer = l.attach(&id, "observe")?;
    observer.send(5, b"touch unexpected\n")?;
    assert!(String::from_utf8(observer.until(0)?)?.contains("read-only"));
    observer.send(6, &[100, 0, 30, 0])?;
    observer.until(0)?;
    observer.send(16, &[])?;
    observer.until(0)?;
    p.send(
        5,
        b"stty -echo; private_value=137; printf '%s:%s' \"$$\" \"$private_value\" > one\n",
    )?;
    let one = l.file("one")?;
    let mut next = l.attach(&id, "interactive")?;
    next.send(16, &[])?;
    assert!(String::from_utf8(next.until(0)?)?.contains("busy"));
    p.send(17, &[])?;
    p.until(10)?;
    next.send(16, &[])?;
    next.until(10)?;
    next.send(6, &[90, 0, 28, 0])?;
    next.send(
        5,
        b"stty size > size; printf '%s:%s' \"$$\" \"$private_value\" > two\n",
    )?;
    assert_eq!(one, l.file("two")?);
    assert_eq!(l.file("size")?.trim(), "28 90");
    next.send(5, b"vim -Nu NONE -i NONE -n\n")?;
    thread::sleep(Duration::from_millis(350));
    next.send(5,b":let g:kajo_proof=137 | call setline(1,'unsaved-kajo') | call writefile([string(getpid())], 'vim-before')\r")?;
    let vim = l.file("vim-before")?;
    drop(next);
    drop(observer);
    drop(p);
    let mut resumed = None;
    for _ in 0..80 {
        if let Ok(p) = l.attach(&id, "control") {
            resumed = Some(p);
            break;
        }
        thread::sleep(Duration::from_millis(90))
    }
    let mut p = resumed.ok_or("control lease did not release")?;
    p.send(5,b":call writefile([string(getpid()),getline(1),string(g:kajo_proof),string(&modified)],'vim-after')\r")?;
    let after = l.file("vim-after")?;
    assert_eq!(
        after.lines().collect::<Vec<_>>(),
        [vim.trim(), "unsaved-kajo", "137", "1"]
    );
    p.send(5, b":q!\r")?;
    thread::sleep(Duration::from_millis(100));
    p.send(
        5,
        b"i=0; while [ $i -lt 45 ]; do echo line-$i; i=$((i+1)); done; echo done > output-end\n",
    )?;
    l.file("output-end")?;
    thread::sleep(Duration::from_millis(150));
    let page = l.cli(&["history", &id, "0", "64"])?;
    let v: serde_json::Value = serde_json::from_str(&page)?;
    assert!(v["total"].as_u64().unwrap() > 0 && page.contains("line-"));
    assert!(l.cli(&["search", &id, "line-1"])?.contains("line-1"));
    let cut = v["sequence"].to_string();
    p.send(5, b"echo advance; echo yes > advanced\n")?;
    l.file("advanced")?;
    thread::sleep(Duration::from_millis(50));
    assert!(l.cli(&["history", &id, "0", "2", &cut]).is_err());
    drop(p);
    let stop = l.cli(&["stop", &id])?;
    assert!(stop.contains("reaped"));
    assert!(l.cli(&["inspect", &id])?.contains("stopped"));
    assert!(l.attach(&id, "control").is_err());
    l.cli(&["remove", &id])?;
    assert!(l.cli(&["inspect", &id]).is_err());
    assert!(!l.d.join("unexpected").exists());
    println!(
        "original shell {one}, original modified Vim {}, same buffer and app variable, observer denied, controller handed over, history cut refused, stop/reap/remove confirmed",
        vim.trim()
    );
    Ok(())
}
#[test]
fn owner_crash_is_unknown_not_exit_and_stale_handle_cannot_remove_live_resource() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("kf{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "crash", l.d.to_str().unwrap()])?;
    let mut p = l.attach(&id, "control")?;
    p.send(5, b"printf '%s' \"$PPID\" > owner\n")?;
    let owner = l.file("owner")?.trim().parse::<i32>()?;
    assert!(owner > 1);
    let mut stale = id.clone();
    stale.replace_range(66..98, "00000000000000000000000000000000");
    assert!(l.cli(&["stop", &stale]).is_err());
    assert!(l.cli(&["remove", &id, "--lost"]).is_err());
    assert_eq!(unsafe { libc::kill(owner, libc::SIGKILL) }, 0);
    drop(p);
    for _ in 0..100 {
        if l.cli(&["inspect", &id])?.contains("\"state\":\"unknown\"") {
            break;
        }
        thread::sleep(Duration::from_millis(10))
    }
    assert!(l.cli(&["inspect", &id])?.contains("\"state\":\"unknown\""));
    assert!(l.cli(&["stop", &id]).is_err());
    assert!(l.cli(&["remove", &id]).is_err());
    let resource = l.d.join("store").join(id.split(':').nth(1).unwrap());
    fs::write(
        resource.join("pending-00000000000000000000000000000000"),
        b"interrupted",
    )?;
    l.cli(&["remove", &id, "--lost"])?;
    let new = l.cli(&["create", "crash", l.d.to_str().unwrap()])?;
    assert_ne!(new, id);
    assert!(l.cli(&["inspect", &id]).is_err());
    l.cli(&["stop", &new])?;
    l.cli(&["remove", &new])?;
    Ok(())
}
#[test]
fn signed_out_agent_onboarding_when_requested() -> R<()> {
    let Some(bin) = std::env::var_os("KPT_SIGNED_OUT_CODEX") else {
        return Ok(());
    };
    let bin = bin.to_str().ok_or("agent path")?;
    assert!(
        bin.starts_with('/')
            && bin
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/@._-".contains(&b))
    );
    let d = PathBuf::from("/tmp").join(format!("ka{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "agent", l.d.to_str().unwrap()])?;
    let check = (|| -> R<()> {
        let mut p = l.attach(&id, "control")?;
        p.send(
            5,
            format!("stty -echo; sh -c 'echo $$ > agentpid; exec {bin}'\n").as_bytes(),
        )?;
        let pid = l.file("agentpid")?;
        thread::sleep(Duration::from_millis(800));
        let status = || {
            Command::new("/bin/ps")
                .args(["-p", pid.trim(), "-o", "pid=,lstart=,comm="])
                .output()
        };
        let before = status()?;
        if !(before.status.success()
            && String::from_utf8_lossy(&before.stdout)
                .to_lowercase()
                .contains("codex"))
        {
            return Err("agent executable not live".into());
        }
        drop(p);
        let _q = l.attach(&id, "observe")?;
        let after = status()?;
        assert_eq!(after.stdout, before.stdout);
        println!(
            "isolated signed-out Codex kept its PID and start time across reconnect; no prompt or transcript captured"
        );
        Ok(())
    })();
    let _ = l.cli(&["stop", &id]);
    let _ = l.cli(&["remove", &id]);
    check
}
#[test]
#[ignore = "explicit timing workload; run with --ignored --nocapture"]
fn resource_metrics() -> R<()> {
    let d = PathBuf::from("/tmp").join(format!("km{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let l = Lab {
        d,
        bin: env!("CARGO_BIN_EXE_kajo-host").into(),
    };
    let id = l.cli(&["create", "metrics", l.d.to_str().unwrap()])?;
    let test = (|| -> R<()> {
        let mut c = l.attach(&id, "control")?;
        c.send(5,b"stty -echo; i=0; while [ $i -lt 90 ]; do echo compiler-result-$i; i=$((i+1)); done; echo built > ready\n")?;
        l.file("ready")?;
        thread::sleep(Duration::from_millis(80));
        drop(c);
        let state = l.cli(&["inspect", &id])?;
        let owner = state
            .split("owner_pid=")
            .nth(1)
            .ok_or("no owner PID")?
            .split_whitespace()
            .next()
            .unwrap();
        let ps = |field: &str| -> R<String> {
            let o = Command::new("/bin/ps")
                .args(["-p", owner, "-o", field])
                .output()?;
            if !o.status.success() {
                return Err("owner counter unavailable".into());
            }
            Ok(String::from_utf8(o.stdout)?.trim().to_string())
        };
        println!("metric,sample,value");
        let t = Instant::now();
        println!("owner_cpu_before,0,{}", ps("time=")?);
        thread::sleep(Duration::from_secs(3));
        println!("owner_cpu_after,0,{}", ps("time=")?);
        println!("idle_wall_us,0,{}", t.elapsed().as_micros());
        println!("owner_rss_kib,0,{}", ps("rss=")?);
        for n in 0..101 {
            let t = Instant::now();
            let p = l.attach(&id, "observe")?;
            let us = t.elapsed().as_micros();
            println!(
                "subscribe_helper_us,{n},{us}\ninitial_rows_wire_bytes,{n},{}",
                p.initial_bytes
            );
            drop(p);
            let t = Instant::now();
            let page = l.cli(&["history", &id, "0", "16"])?;
            assert!(page.contains("compiler-result"));
            println!(
                "history_cli_us,{n},{}\nhistory_json_bytes,{n},{}",
                t.elapsed().as_micros(),
                page.len()
            );
        }
        let mut view = l.attach(&id, "observe")?;
        // Fresh writer waits for any abandoned helper's lease rather than overriding it.
        thread::sleep(Duration::from_secs(5));
        let mut c = l.attach(&id, "control")?;
        let observer = thread::spawn(move || -> (usize, usize) {
            let mut wire = 0;
            let mut frames = 0;
            while let Ok((k, b)) = view.get() {
                wire += 17 + b.len();
                frames += 1;
                if k == 15 {
                    break;
                }
            }
            (wire, frames)
        });
        c.send(5,b"i=0; while [ $i -lt 500 ]; do printf 'build:%04d abcdefghijklmnopqrstuvwxyz0123456789\\n' $i; i=$((i+1)); done; exit\n")?;
        let (wire, frames) = observer.join().map_err(|_| "observer")?;
        let state = l.cli(&["inspect", &id])?;
        println!(
            "build500_observer_bytes,0,{wire}\nbuild500_frames_including_end,0,{frames}\nowner_final_rss_kib,0,{}",
            ps("rss=")?
        );
        assert!(state.contains("eof=true"));
        Ok(())
    })();
    let _ = l.cli(&["stop", &id]);
    let _ = l.cli(&["remove", &id]);
    test
}
#[test]
fn existing_project_and_selected_return_result_when_integrated() -> R<()> {
    if std::env::var_os("KPT_PROVE_PROJECT").is_none() {
        return Ok(());
    }
    let d = PathBuf::from("/tmp")
        .join(format!("kj{}", std::process::id()))
        .canonicalize()
        .unwrap_or_else(|_| {
            PathBuf::from("/tmp")
                .canonicalize()
                .unwrap()
                .join(format!("kj{}", std::process::id()))
        });
    fs::DirBuilder::new().mode(0o700).create(&d)?;
    let tree = d.join("tree");
    assert!(
        Command::new("/usr/bin/git")
            .args(["init", "-q"])
            .arg(&tree)
            .status()?
            .success()
    );
    fs::write(tree.join("demo.txt"), "fixture\n")?;
    let data = d.join("profile");
    fs::DirBuilder::new().mode(0o700).create(&data)?;
    let uuid = "5fbb79fb-e938-447d-8854-54def280f87b";
    fs::write(
        data.join("workspace.json"),
        serde_json::to_vec(
            &serde_json::json!({"version":1,"projects":[{"id":uuid,"name":"real project","repositories":[tree]}]}),
        )?,
    )?;
    let bin = std::path::Path::new(env!("CARGO_BIN_EXE_kajo-host"));
    let k = bin.with_file_name("kajo");
    let cmd = |args: &[&str]| -> R<String> {
        let o = Command::new(&k)
            .env("KAJO_HOST_HOME", d.join("store"))
            .env("KAJO_DATA_DIR", &data)
            .env("HOME", &d)
            .env("SHELL", "/bin/sh")
            .args(args)
            .output()?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned().into());
        }
        Ok(String::from_utf8(o.stdout)?.trim().into())
    };
    let id = cmd(&["terminal", "create", "context", tree.to_str().unwrap()])?;
    let check = (|| -> R<()> {
        let v: serde_json::Value = serde_json::from_str(&cmd(&["terminal", "inspect", &id])?)?;
        if v["kajo_context_at_creation"]["projects"][0] != uuid {
            return Err("project reference missing".into());
        }
        let r = cmd(&[
            "terminal",
            "result",
            &id,
            "demo.txt:1",
            "Selected diagnostic",
        ])?;
        let content = cmd(&["result", "show", &r])?;
        assert!(content.contains("Selected diagnostic"));
        Ok(())
    })();
    let _ = cmd(&["terminal", "stop", &id]);
    let _ = cmd(&["terminal", "remove", &id]);
    check
}
