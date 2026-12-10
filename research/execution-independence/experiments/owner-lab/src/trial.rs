use super::*;
struct Trial {
    child: Child,
    root: PathBuf,
    id: [u8; 16],
    key: [u8; 16],
    pid: u32,
}
impl Trial {
    fn start() -> R<Self> {
        let root = env::temp_dir().join(format!("ko-{}", hex(&nonce()?)[..10].to_owned()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let mut child = Command::new(env::current_exe()?)
            .arg("serve")
            .arg(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut s = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut s)?;
        let v: Vec<_> = s.split_whitespace().collect();
        if v.len() != 3 {
            return Err(err("host failed before handshake"));
        }
        Ok(Self {
            child,
            root,
            id: decode(v[0])?,
            key: decode(v[1])?,
            pid: v[2].parse().map_err(|_| err("pid"))?,
        })
    }
    fn client(&self, role: u8) -> R<UnixStream> {
        let (c, code) = self.connect(1, role, self.id, self.key)?;
        if code != 0 {
            return Err(err(&format!("hello refused {code}")));
        }
        Ok(c)
    }
    fn connect(&self, version: u8, role: u8, id: [u8; 16], key: [u8; 16]) -> R<(UnixStream, u8)> {
        let mut c = UnixStream::connect(self.root.join("sock"))?;
        c.set_read_timeout(Some(Duration::from_secs(3)))?;
        c.set_write_timeout(Some(Duration::from_secs(1)))?;
        c.write_all(&[version, role])?;
        c.write_all(&id)?;
        c.write_all(&key)?;
        let (code, b) = receive(&mut c)?;
        if code == 0 && b != self.pid.to_be_bytes() {
            return Err(err("pid differs"));
        }
        Ok((c, code))
    }
    fn stop(&mut self, w: &mut UnixStream, seq: u64) -> R<()> {
        ok(w, b'X', seq, &[])?;
        if !self.child.wait()?.success() {
            return Err(err("normal stop"));
        }
        Ok(())
    }
}
impl Drop for Trial {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        let _ = fs::remove_file(self.root.join("sock"));
        let _ = fs::remove_dir(&self.root);
    }
}
fn req(c: &mut UnixStream, op: u8, seq: u64, b: &[u8]) -> R<(u8, Vec<u8>)> {
    let mut frame = vec![op];
    frame.extend(seq.to_be_bytes());
    frame.extend((b.len() as u16).to_be_bytes());
    frame.extend(b);
    c.write_all(&frame)?;
    receive(c)
}
fn ok(c: &mut UnixStream, op: u8, seq: u64, b: &[u8]) -> R<Vec<u8>> {
    let (r, v) = req(c, op, seq, b)?;
    if r == 0 {
        Ok(v)
    } else {
        Err(err(&format!("operation {op} returned {r}")))
    }
}
fn cursor(c: &mut UnixStream) -> R<u64> {
    Ok(u64::from_be_bytes(
        ok(c, b'T', 0, &[])?.try_into().map_err(|_| err("cursor"))?,
    ))
}
fn expect(c: &mut UnixStream, mut at: u64, needle: &str) -> R<u64> {
    let d = Instant::now();
    let mut tail = Vec::new();
    while d.elapsed() < Duration::from_secs(3) {
        let b = ok(c, b'R', at, &[])?;
        at += b.len() as u64;
        tail.extend_from_slice(&b);
        if tail.windows(needle.len()).any(|w| w == needle.as_bytes()) {
            return Ok(at);
        }
        if tail.len() > 8192 {
            tail.drain(..tail.len() - needle.len().min(8192));
        }
        if b.is_empty() {
            thread::sleep(Duration::from_micros(100));
        }
    }
    Err(err(&format!("timed out observing fixture marker {needle}")))
}
fn us(t: Instant) -> u128 {
    t.elapsed().as_micros()
}
fn sample(k: &str, i: usize, v: u128) {
    println!("sample,{k},{i},{v}")
}
pub(super) fn hold() -> R<()> {
    // Test harness passes only public locator, ID and PID; no writer key, no env credentials.
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    let mut x = s.split_whitespace();
    let sock = x.next().ok_or(err("sock"))?;
    let id = decode(x.next().ok_or(err("id"))?)?;
    let mut c = UnixStream::connect(sock)?;
    c.write_all(&[1, 0])?;
    c.write_all(&id)?;
    c.write_all(&[0; 16])?;
    if receive(&mut c)?.0 != 0 {
        return Err(err("observer handshake"));
    }
    println!("attached");
    io::stdout().flush()?;
    loop {
        ok(&mut c, b'T', 0, &[])?;
        thread::sleep(Duration::from_millis(200));
    }
}
fn process_rss(pid: u32) -> R<u128> {
    let o = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()?;
    String::from_utf8_lossy(&o.stdout)
        .trim()
        .parse()
        .map_err(|_| err("ps RSS unavailable"))
}
pub(super) fn bench() -> R<()> {
    println!(
        "type,metric_or_check,sample,value  (times in us; resource samples explicitly labelled)"
    );
    for i in 0..40 {
        let t = Instant::now();
        let mut h = Trial::start()?;
        let mut w = h.client(1)?;
        expect(&mut w, 0, "LAB> ")?;
        sample("process_start_to_pty_prompt_us", i, us(t));
        sample("owner_idle_rss_KiB", i, process_rss(h.child.id())?);
        h.stop(&mut w, 1)?;
    }
    let mut h = Trial::start()?;
    let mut w = h.client(1)?;
    let mut r = h.client(0)?;
    let mut seq = 1;
    let mut at = expect(&mut r, 0, "LAB> ")?;
    ok(
        &mut w,
        b'W',
        seq,
        b"stty -echo; state=42; printf 'READY-%s\\n' \"$$\"\n",
    )?;
    seq += 1;
    at = expect(&mut r, at, &format!("READY-{}", h.pid))?;
    let mut p = Command::new(env::current_exe()?)
        .arg("hold")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        p.stdin.take().unwrap(),
        "{} {}",
        h.root.join("sock").display(),
        hex(&h.id)
    )?;
    let mut ready = String::new();
    BufReader::new(p.stdout.take().unwrap()).read_line(&mut ready)?;
    assert_eq!(ready.trim(), "attached");
    p.kill()?;
    p.wait()?;
    drop(r);
    r = h.client(0)?;
    ok(
        &mut w,
        b'W',
        seq,
        b"printf 'AFTER-%s-%s\\n' \"$$\" \"$state\"\n",
    )?;
    seq += 1;
    at = expect(&mut r, at, &format!("AFTER-{}-42", h.pid))?;
    println!("check,kill_observer_reattach_same_shell_pid_and_unexported_state,1,pass");
    for (name, op) in [
        ("observe_no_write", b'W'),
        ("observe_no_resize", b'Z'),
        ("observe_no_stop", b'X'),
    ] {
        assert_eq!(req(&mut r, op, 1, b"")?.0, 1);
        println!("check,{name},1,pass");
    }
    assert_eq!(h.connect(1, 1, h.id, [0; 16])?.1, 1);
    assert_eq!(h.connect(1, 1, h.id, h.key)?.1, 2);
    assert_eq!(h.connect(9, 0, h.id, [0; 16])?.1, 5);
    assert_eq!(h.connect(1, 0, [0; 16], [0; 16])?.1, 6);
    println!("check,bad_key_competing_writer_version_incarnation,1,pass");
    ok(&mut w, b'Z', seq, &[0, 30, 0, 99])?;
    seq += 1;
    assert_eq!(req(&mut w, b'Z', seq - 1, &[0, 80, 0, 1])?.0, 7);
    assert_eq!(req(&mut w, b'W', seq + 1, b"ignored")?.0, 7);
    ok(&mut w, b'W', seq, b"stty size\n")?;
    seq += 1;
    at = expect(&mut r, at, "30 99")?;
    println!("check,stale_resize_and_skipped_write_refused_geometry_verified,1,pass");
    for i in 0..200 {
        let t = Instant::now();
        let a = h.client(0)?;
        sample("observer_connect_handshake_us", i, us(t));
        drop(a);
        let t = Instant::now();
        ok(
            &mut w,
            b'W',
            seq,
            format!("printf 'MARK{i}-%s\\n' \"$state\"\n").as_bytes(),
        )?;
        seq += 1;
        at = expect(&mut r, at, &format!("MARK{i}-42"))?;
        sample("keypress_batch_to_shell_output_observed_us", i, us(t));
    }
    // An incomplete frame occupies one client slot but does not own the reader.
    let mut stalled = UnixStream::connect(h.root.join("sock"))?;
    stalled.write_all(&[1])?;
    let old = cursor(&mut r)?;
    let t = Instant::now();
    ok(
        &mut w,
        b'W',
        seq,
        b"head -c 1048576 /dev/zero; printf 'FLOOD-%s\\n' \"$state\"\n",
    )?;
    seq += 1;
    loop {
        if cursor(&mut r)? >= old + 1_048_576 {
            break;
        }
        if t.elapsed() > Duration::from_secs(3) {
            return Err(err("flood timed out"));
        }
        thread::sleep(Duration::from_millis(1));
    }
    let end = cursor(&mut r)?;
    let rewind = end - 1024;
    expect(&mut r, rewind, "FLOOD-42")?;
    assert_eq!(req(&mut r, b'R', old, &[])?.0, 3);
    sample("1MiB_drain_slow_partial_client_us", 0, us(t));
    println!("check,old_cursor_returns_gap_not_silent_truncation,1,pass");
    sample("owner_post_flood_rss_KiB", 0, process_rss(h.child.id())?);
    drop(stalled);
    // Stop scheduling just our host process, not the system. No inference of laptop sleep.
    checked(unsafe { libc::kill(h.child.id() as _, libc::SIGSTOP) })?;
    thread::sleep(Duration::from_millis(100));
    checked(unsafe { libc::kill(h.child.id() as _, libc::SIGCONT) })?;
    let at = cursor(&mut r)?;
    ok(
        &mut w,
        b'W',
        seq,
        b"printf 'WAKE-%s-%s\\n' \"$$\" \"$state\"\n",
    )?;
    seq += 1;
    expect(&mut r, at, &format!("WAKE-{}-42", h.pid))?;
    println!("check,host_scheduler_pause_same_state_not_machine_sleep,1,pass");
    // Simulate an interrupted client message; the server must not dispatch a prefix.
    drop(w);
    thread::sleep(Duration::from_millis(30));
    let mut partial = h.client(1)?;
    partial.write_all(b"W\0\0")?;
    drop(partial);
    thread::sleep(Duration::from_millis(30));
    let mut w = h.client(1)?;
    let at = cursor(&mut r)?;
    ok(&mut w, b'W', 1, b"printf 'SAME-%s\\n' \"$state\"\n")?;
    expect(&mut r, at, "SAME-42")?;
    let _ = seq;
    println!("check,incomplete_control_frame_disconnect_release_lease,1,pass");
    let oldid = h.id;
    h.child.kill()?;
    h.child.wait()?;
    assert!(UnixStream::connect(h.root.join("sock")).is_err());
    let mut replacement = Trial::start()?;
    assert_ne!(oldid, replacement.id);
    assert_eq!(replacement.connect(1, 0, oldid, [0; 16])?.1, 6);
    let mut w = replacement.client(1)?;
    replacement.stop(&mut w, 1)?;
    assert!(!replacement.root.join("sock").exists());
    println!("check,host_crash_stale_identity_refused_clean_stop_reaps_direct_child,1,pass");
    Ok(())
}

pub(super) fn limits() -> R<()> {
    // Child-only resource ceilings; never fill the shared machine.
    let root = env::temp_dir().join(format!("ko-file-{}", hex(&nonce()?)));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&root)?;
    fs::remove_file(root)?;
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        checked(libc::setrlimit(
            libc::RLIMIT_FSIZE,
            &libc::rlimit {
                rlim_cur: 4096,
                rlim_max: 4096,
            },
        ))?;
    }
    f.write_all(&[0; 4096])?;
    let e = f.write_all(&[1]).unwrap_err();
    assert_eq!(e.raw_os_error(), Some(libc::EFBIG));
    println!("check,scoped_file_limit_failed_write_no_storage_receipt,1,pass");
    #[cfg(target_os = "linux")]
    {
        unsafe {
            checked(libc::setrlimit(
                libc::RLIMIT_AS,
                &libc::rlimit {
                    rlim_cur: 64 << 20,
                    rlim_max: 64 << 20,
                },
            ))?;
        }
        let mut data: Vec<u8> = Vec::new();
        assert!(data.try_reserve_exact(128 << 20).is_err());
        println!("check,scoped_address_space_exhaustion_detected,1,pass");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn scaling() -> R<()> {
    fn counters(pid: u32) -> R<(u64, u64, u64)> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        let f: Vec<_> = stat
            .rsplit_once(") ")
            .ok_or(err("stat"))?
            .1
            .split_whitespace()
            .collect();
        let ticks = f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap();
        let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
        let val = |s: &str, k: &str| -> R<u64> {
            s.lines()
                .find_map(|l| l.strip_prefix(k))
                .and_then(|v| v.split_whitespace().next())
                .and_then(|n| n.parse().ok())
                .ok_or(err("counter"))
        };
        let pss = fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))?;
        Ok((
            ticks,
            val(&status, "voluntary_ctxt_switches:")?,
            val(&pss, "Pss:")?,
        ))
    }
    for n in [1, 4, 8] {
        let mut hosts = Vec::new();
        for _ in 0..n {
            hosts.push(Trial::start()?)
        }
        let mut total = 0;
        for h in &hosts {
            total += counters(h.child.id())?.2 + counters(h.pid)?.2;
        }
        println!("sample,idle_owner_plus_shell_total_PSS_KiB,{n},{total}");
        for mut h in hosts {
            let mut w = h.client(1)?;
            h.stop(&mut w, 1)?;
        }
    }
    let mut h = Trial::start()?;
    let a = counters(h.child.id())?;
    let t = Instant::now();
    thread::sleep(Duration::from_secs(3));
    let b = counters(h.child.id())?;
    println!("sample,idle_observation_us,1,{}", us(t));
    println!(
        "sample,idle_main_thread_voluntary_context_switches,1,{}",
        b.1 - a.1
    );
    println!("sample,idle_process_cpu_ticks,1,{}", b.0 - a.0);
    for n in [1, 2, 4, 8] {
        let mut clients = Vec::new();
        for _ in 0..n {
            clients.push(h.client(0)?);
        }
        let gate = Arc::new(std::sync::Barrier::new(n + 1));
        let mut jobs = Vec::new();
        for mut c in clients {
            let g = gate.clone();
            jobs.push(thread::spawn(move || -> R<u64> {
                g.wait();
                let mut tail = 0;
                for _ in 0..500 {
                    tail = cursor(&mut c)?;
                }
                Ok(tail)
            }));
        }
        let cpu = counters(h.child.id())?.0;
        let begin = Instant::now();
        gate.wait();
        for j in jobs {
            j.join().unwrap()?;
        }
        let elapsed = us(begin);
        let now = counters(h.child.id())?.0;
        println!("sample,concurrent_500_cursor_roundtrips_each_wall_us,{n},{elapsed}");
        println!("sample,concurrent_owner_cpu_ticks,{n},{}", now - cpu);
        thread::sleep(Duration::from_millis(30));
    }
    let mut w = h.client(1)?;
    h.stop(&mut w, 1)?;
    Ok(())
}
