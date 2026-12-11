//! Disposable tmux control-mode probe. No Kajo or Rust dependencies.
#[cfg(gtk_view)]
mod viewer;
use std::{
    collections::VecDeque,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{Receiver, sync_channel},
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
mod oracle_tests {
    use super::*;
    #[test]
    fn process_absence_needs_success_and_a_positive_row_in_the_same_response() {
        assert_eq!(pid_observation(Some(0), b"1\n123\n", 123), Some(true));
        assert_eq!(pid_observation(Some(0), b"1\n", 123), Some(false));
        for (status, body) in [
            (Some(255), &b""[..]),
            (Some(1), b"1\n"),
            (Some(0), b""),
            (Some(0), b"123\n"),
            (Some(0), b"1\nbad\n"),
        ] {
            assert_eq!(pid_observation(status, body, 123), None);
        }
    }
    #[test]
    fn endpoint_absence_requires_the_exact_tmux_diagnostic_and_status() {
        let sock = "/tmp/private-s";
        let d = b"no server running on /tmp/private-s\n";
        assert!(missing_owner(Some(1), b"", d, sock));
        assert!(!missing_owner(Some(255), b"", d, sock));
        assert!(!missing_owner(Some(1), b"", b"permission denied\n", sock));
        assert!(!missing_owner(
            Some(1),
            b"",
            b"no server running on /tmp/other\n",
            sock
        ));
    }
}

fn pid_observation(status: Option<i32>, stdout: &[u8], pid: u32) -> Option<bool> {
    if status != Some(0) || pid <= 1 {
        return None;
    }
    let mut rows: Vec<u32> = std::str::from_utf8(stdout)
        .ok()?
        .lines()
        .map(|s| s.trim().parse().ok())
        .collect::<Option<_>>()?;
    rows.sort_unstable();
    if rows == [1] {
        Some(false)
    } else if rows == [1, pid] {
        Some(true)
    } else {
        None
    }
}
fn missing_owner(status: Option<i32>, stdout: &[u8], stderr: &[u8], sock: &str) -> bool {
    status == Some(1)
        && stdout.is_empty()
        && stderr == format!("no server running on {sock}\n").as_bytes()
}
// Positional operands are quoted a second time ONLY at the OpenSSH remote-shell boundary.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
#[derive(Clone)]
struct Host {
    ssh: Option<(String, String)>,
}
impl Host {
    fn command(&self, program: &str, args: &[&str]) -> Command {
        match &self.ssh {
            Some((config, host)) => {
                let mut c = Command::new("/usr/bin/ssh");
                c.args([
                    "-T",
                    "-o",
                    "BatchMode=yes",
                    "-o",
                    "ConnectTimeout=5",
                    "-o",
                    "ClearAllForwardings=yes",
                    "-o",
                    "ForwardAgent=no",
                    "-o",
                    "StrictHostKeyChecking=yes",
                    "-o",
                    "ControlMaster=no",
                    "-o",
                    "ControlPath=none",
                    "-F",
                    config,
                    "--",
                    host,
                ]);
                c.arg(format!(
                    "exec {} {}",
                    quote(program),
                    args.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ")
                ));
                c
            }
            None => {
                let mut c = Command::new(program);
                c.args(args);
                c
            }
        }
    }
    fn output(&self, p: &str, args: &[&str]) -> String {
        let o = self.command(p, args).output().unwrap();
        assert!(
            o.status.success(),
            "{p}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim_end().to_owned()
    }
}
struct Server {
    host: Host,
    dir: String,
    sock: String,
}
impl Server {
    fn cmd(&self, args: &[&str]) -> Command {
        let mut a = vec![
            "-i",
            "PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin",
            "TERM=xterm-256color",
            "LC_ALL=C",
            "tmux",
            "-u",
            "-f",
            "/dev/null",
            "-S",
            self.sock.as_str(),
        ];
        a.extend_from_slice(args);
        self.host.command("/usr/bin/env", &a)
    }
    fn run(&self, args: &[&str]) -> String {
        let o = self.cmd(args).output().unwrap();
        assert!(
            o.status.success(),
            "tmux {:?}: {}",
            args,
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap().trim_end().to_owned()
    }
    fn new(host: Host) -> Self {
        let dir = host.output("mktemp", &["-d", "/tmp/kajo-mux.XXXXXXXX"]);
        assert!(
            dir.starts_with("/tmp/kajo-mux.")
                && dir[14..].bytes().all(|b| b.is_ascii_alphanumeric())
        );
        let sock = format!("{dir}/s");
        Self { host, dir, sock }
    }
    fn launch(&self, proc: &[&str]) {
        let mut args = vec!["new-session", "-d", "-s", "trial", "-x", "80", "-y", "24"];
        args.extend_from_slice(proc);
        self.run(&args);
    }
    fn attach(&self, flags: &[&str]) -> Client {
        let mut a = vec!["-C", "attach-session", "-t", "=trial"];
        a.extend_from_slice(flags);
        Client::new(self.cmd(&a))
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.cmd(&["kill-server"]).output();
        for name in ["s", "check1", "check2"] {
            let _ = self
                .host
                .command("rm", &["-f", &format!("{}/{}", self.dir, name)])
                .output();
        }
        let _ = self.host.command("rmdir", &[&self.dir]).output();
    }
}
struct Client {
    child: Child,
    input: ChildStdin,
    rx: Receiver<Vec<u8>>,
    bytes: usize,
    events: VecDeque<Vec<u8>>,
    dropped: u64,
}
impl Client {
    fn new(mut c: Command) -> Self {
        let mut child = c
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let input = child.stdin.take().unwrap();
        let (tx, rx) = sync_channel(64);
        thread::spawn(move || {
            let mut r = BufReader::new(out);
            loop {
                let mut v = Vec::new();
                match r.by_ref().take(2_000_001).read_until(b'\n', &mut v) {
                    Ok(n) if n > 0 => {
                        if v.len() > 2_000_000 || !v.ends_with(b"\n") || tx.send(v).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        });
        let mut a = Self {
            child,
            input,
            rx,
            bytes: 0,
            events: VecDeque::new(),
            dropped: 0,
        };
        a.reply().expect("attach existing target");
        a
    }
    fn line(&mut self) -> Vec<u8> {
        let v = self
            .rx
            .recv_timeout(Duration::from_secs(8))
            .expect("control read timed out/closed");
        self.bytes += v.len();
        v
    }
    fn event(&mut self, l: Vec<u8>) {
        if l.starts_with(b"%output ") {
            self.events.push_back(l);
            if self.events.len() > 128 {
                self.dropped += 1;
                self.events.pop_front();
            }
        }
    }
    fn reply(&mut self) -> Result<String, String> {
        let mut result = Vec::new();
        let mut inside = false;
        loop {
            let l = self.line();
            if !inside && l.starts_with(b"%begin ") {
                inside = true;
                continue;
            }
            if inside && l.starts_with(b"%end ") {
                return Ok(String::from_utf8_lossy(&result).trim_end().into());
            }
            if inside && l.starts_with(b"%error ") {
                return Err(String::from_utf8_lossy(&result).trim_end().into());
            }
            if inside {
                assert!(result.len() + l.len() < 2_000_000);
                result.extend(l)
            } else {
                self.event(l)
            }
        }
    }
    fn request(&mut self, s: &str) -> Result<String, String> {
        assert!(!s.contains('\n'));
        writeln!(self.input, "{s}").unwrap();
        self.input.flush().unwrap();
        self.reply()
    }
    fn ok(&mut self, s: &str) -> String {
        self.request(s).unwrap()
    }
    fn detach(mut self) {
        self.ok("detach-client");
        let deadline = Instant::now() + Duration::from_secs(4);
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "expected detach acknowledgement followed by process exit"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    fn until(&mut self, pane: &str, key: &str) {
        let prefix = format!("%output {pane} ");
        let mut tail = Vec::new();
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            let l = self.events.pop_front().unwrap_or_else(|| self.line());
            if let Some(body) = l.strip_prefix(prefix.as_bytes()) {
                tail.extend(decode(&body[..body.len() - 1]));
                if tail.windows(key.len()).any(|s| s == key.as_bytes()) {
                    return;
                }
                if tail.len() > key.len() {
                    tail.drain(..tail.len() - key.len());
                }
            }
        }
        panic!("no live marker")
    }
    fn vim(&mut self, s: &str) {
        self.ok(&format!("send-keys -t %0 -l {}", quote(s)));
        self.ok("send-keys -t %0 Enter");
    }
}
fn decode(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\'
            && i + 3 < s.len()
            && s[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b))
        {
            let oct = &s[i + 1..i + 4];
            let v = (oct[0] - 48) as u16 * 64 + (oct[1] - 48) as u16 * 8 + (oct[2] - 48) as u16;
            if v < 256 {
                out.push(v as u8);
                i += 4;
                continue;
            }
        }
        out.push(s[i]);
        i += 1
    }
    out
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn elapsed(t: Instant) -> u128 {
    t.elapsed().as_micros()
}
fn facts(c: &mut Client) -> String {
    c.ok("display-message -p -t %0 '#{pid} #{session_id} #{window_id} #{pane_id} #{pane_pid}'")
}
fn check(s: &Server, c: &mut Client, name: &str) -> String {
    let f = format!("{}/{name}", s.dir);
    c.vim(&format!(":call writefile([getline(1), string(g:kajo_trial), string(getpid()), string(&modified)], '{f}')"));
    for _ in 0..50 {
        let o = s.host.command("cat", &[&f]).output().unwrap();
        if o.status.success() && !o.stdout.is_empty() {
            return String::from_utf8(o.stdout).unwrap().trim().into();
        }
        thread::sleep(Duration::from_millis(20))
    }
    panic!("missing application oracle");
}
fn sample(c: &mut Client, pane: &str, mode: &str, n: usize, out: &mut fs::File) {
    for i in 0..n {
        let marker = format!("k{i:04}");
        let t = Instant::now();
        let b = c.bytes;
        c.ok(&format!("send-keys -t {pane} -l {marker}"));
        c.until(pane, &marker);
        writeln!(out, "{mode},{i},{},{}", elapsed(t), c.bytes - b).unwrap();
        c.ok(&format!("send-keys -t {pane} C-u"));
    }
}
fn main() {
    #[cfg(gtk_view)]
    if env::args().nth(1).as_deref() == Some("--view") {
        viewer::run(&env::args().nth(2).expect("PNG destination"));
        return;
    }
    let mut args = env::args().skip(1);
    let out = PathBuf::from(
        args.next()
            .expect("out dir, optionally followed by SSH config and host"),
    );
    let host = Host {
        ssh: args.next().map(|cfg| (cfg, args.next().expect("host"))),
    };
    let remote = host.ssh.is_some();
    fs::create_dir_all(&out).unwrap();
    let mut csv = fs::File::create(out.join("samples.csv")).unwrap();
    writeln!(csv, "metric,trial,elapsed_us,control_rx_bytes").unwrap();
    let s = Server::new(host);
    println!(
        "route={} host_os={} tmux={} vim={}",
        if remote { "SSH" } else { "local" },
        s.host.output("uname", &["-smr"]),
        s.run(&["-V"]),
        s.host.output("vim", &["--version"]).lines().next().unwrap()
    );
    let t = Instant::now();
    s.launch(&[
        "/usr/bin/vim",
        "-Nu",
        "NONE",
        "-i",
        "NONE",
        "-n",
        "--noplugin",
        "-X",
    ]);
    println!("owner_spawn_command_us={}", elapsed(t));
    let mut c = s.attach(&[]);
    thread::sleep(Duration::from_millis(250));
    c.ok("send-keys -t %0 Escape");
    c.ok("send-keys -t %0 -l iunsaved-kajo-buffer");
    c.ok("send-keys -t %0 Escape");
    c.vim(":let g:kajo_trial=712983");
    let first = facts(&mut c);
    let inventory = s.run(&["list-sessions", "-F", "#{session_id}:#{session_name}"]);
    assert_eq!(inventory, "$0:trial");
    let absent = s
        .cmd(&["-N", "-C", "attach-session", "-t", "=missing"])
        .output()
        .unwrap();
    assert_eq!(absent.status.code(), Some(1));
    assert!(
        absent.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&absent.stderr)
    );
    let body = String::from_utf8(absent.stdout).unwrap();
    assert!(
        body.lines().any(|l| l == "can't find session: missing")
            && body.lines().any(|l| l.starts_with("%error "))
    );
    assert_eq!(
        s.run(&["list-sessions", "-F", "#{session_id}:#{session_name}"]),
        inventory
    );
    println!(
        "live_owner_absent_target_attach_rc=1 tmux_error=missing_session positive_inventory_before_and_after={inventory}"
    );
    let v1 = check(&s, &mut c, "check1");
    assert!(v1.starts_with("unsaved-kajo-buffer\n712983\n"));
    assert!(v1.ends_with("\n1"));
    println!("before={first}; oracle={}", v1.replace('\n', ","));
    drop(c);
    let mut att = String::new();
    for _ in 0..20 {
        att = s.run(&["list-sessions", "-F", "#{session_attached}"]);
        if att == "0" {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(att, "0");
    println!("abrupt_client_loss_attached={att}");
    let mut c = s.attach(&[]);
    assert_eq!(first, facts(&mut c));
    assert_eq!(v1, check(&s, &mut c, "check2"));
    println!(
        "after={} same_modified_buffer_variable_vim_pid=true",
        facts(&mut c)
    );
    for i in 0..if remote { 24 } else { 100 } {
        let t = Instant::now();
        let mut a = s.attach(&[]);
        assert_eq!(facts(&mut a), first);
        let frame = a.ok("capture-pane -p -t %0");
        assert!(frame.contains("unsaved-kajo-buffer"));
        writeln!(
            csv,
            "attach_existing_to_capture,{i},{},{}",
            elapsed(t),
            a.bytes
        )
        .unwrap();
        if i == 0 {
            fs::write(out.join("capture.txt"), frame).unwrap();
        }
        a.detach();
    }
    c.ok("set-window-option window-size smallest");
    c.ok("refresh-client -C 100x40");
    let mut peer = s.attach(&[]);
    peer.ok("refresh-client -C 55x18");
    let effective = c.ok("display-message -p '#{window_width}x#{window_height}'");
    println!("requested_viewports=100x40,55x18 effective={effective}");
    assert_eq!(effective, "55x18");
    peer.detach();
    let mut ro = s.attach(&["-r"]);
    println!(
        "observer_flags={}",
        ro.ok("display-message -p '#{client_flags}'")
    );
    let denied = ro.request("send-keys -t %0 Escape");
    println!("observer_write_response={denied:?}");
    let resized = ro.request("refresh-client -C 31x11");
    println!(
        "observer_resize_response={resized:?} effective={}",
        c.ok("display-message -p '#{window_width}x#{window_height}'")
    );
    ro.detach();
    let p = c.ok("split-window -d -P -F '#{pane_id}' /bin/cat");
    assert!(p.starts_with('%'));
    let mut peer = s.attach(&[]);
    let barrier = std::sync::Barrier::new(2);
    thread::scope(|scope| {
        let p = &p;
        let b = &barrier;
        let peer = &mut peer;
        scope.spawn(move || {
            b.wait();
            peer.ok(&format!("send-keys -t {p} -l first"));
        });
        barrier.wait();
        c.ok(&format!("send-keys -t {p} -l second"));
    });
    c.ok(&format!("send-keys -t {p} Enter"));
    thread::sleep(Duration::from_millis(30));
    let combined = c.ok(&format!("capture-pane -p -t {p}"));
    assert!(
        combined
            .lines()
            .any(|l| l == "firstsecond" || l == "secondfirst")
    );
    println!("two_writers_one_input_line=true");
    peer.detach();
    sample(&mut c, &p, "input_to_control_output", 120, &mut csv);
    let pid = first.split_whitespace().next().unwrap();
    let usage = || s.host.output("ps", &["-p", pid, "-o", "rss=,time="]);
    println!("before_idle_rss_kib_cpu_time={}", usage().trim());
    thread::sleep(Duration::from_secs(1));
    println!("after_1s_idle_rss_kib_cpu_time={}", usage().trim());
    // Non-reading control connection: bounded fixture. Its reader stops at the bounded channel.
    let frozen = s.attach(&["-f", "pause-after=1"]);
    let f = c.ok("split-window -d -P -F '#{pane_id}' /bin/sh");
    fs::write(out.join("topology.txt"),c.ok("list-panes -F '#{session_id} #{window_id} #{pane_id} #{pane_left} #{pane_top} #{pane_width} #{pane_height}'")).unwrap();
    c.ok(&format!("send-keys -t {f} -l {}",quote("awk 'BEGIN { for (i=0;i<120000;i++) print \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"; print \"KajoFloodEnd\" }'")));
    let t = Instant::now();
    let b = c.bytes;
    c.ok(&format!("send-keys -t {f} Enter"));
    sample(&mut c, &p, "input_while_flood_scheduled", 120, &mut csv);
    // Marker must be anchored in the host's grid, not matched in the echoed shell source.
    let mut finished = false;
    for _ in 0..100 {
        if c.ok(&format!("capture-pane -p -t {f}"))
            .lines()
            .any(|line| line == "KajoFloodEnd")
        {
            finished = true;
            break;
        }
        thread::sleep(Duration::from_millis(10))
    }
    println!(
        "flood_done={finished} elapsed_with_samples_us={} control_rx_total={} clients={}",
        elapsed(t),
        c.bytes - b,
        c.ok("list-clients -F '#{client_flags}'").replace('\n', ";")
    );
    assert!(finished);
    println!(
        "after_flood_rss_kib_cpu_time={} marker_probe_queue_evictions={}",
        usage().trim(),
        c.dropped
    );
    // A transport with pending output may still exist on the remote side after
    // its local process dies. Resume consumption and explicitly detach before
    // expecting graceful owner shutdown. Only the continuity trial kills a client.
    frozen.detach();
    // Keep one reader alive across host death; a stale local/SSH pipe is not a live owner.
    s.run(&["kill-server"]);
    let mut exited = false;
    for _ in 0..100 {
        if c.child.try_wait().unwrap().is_some() {
            exited = true;
            break;
        }
        thread::sleep(Duration::from_millis(10))
    }
    assert!(exited);
    drop(c);
    let old_pid = first.split_whitespace().next().unwrap();
    let mut gone = false;
    for _ in 0..15 {
        let o = s
            .host
            .command("ps", &["-p", &format!("1,{old_pid}"), "-o", "pid="])
            .output()
            .unwrap();
        assert!(
            o.stderr.is_empty(),
            "unexpected ps diagnostic: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let present = pid_observation(o.status.code(), &o.stdout, old_pid.parse().unwrap())
            .expect("process presence unknown: transport, ps or PID 1 sentinel failed");
        if !present {
            gone = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        gone,
        "private tmux owner PID {old_pid} remains after shutdown; retain this exact identity and private directory for diagnosis"
    );
    println!("original_owner_pid_absent=true successful_ps_with_pid1_sentinel=true");
    for args in [
        &["-N", "-C", "attach-session", "-t", "=trial"][..],
        &["-N", "list-sessions"][..],
    ] {
        let o = s.cmd(args).output().unwrap();
        assert!(
            missing_owner(o.status.code(), &o.stdout, &o.stderr, &s.sock),
            "endpoint state unknown: {args:?} returned {:?}: {}",
            o.status.code(),
            String::from_utf8_lossy(&o.stderr)
        );
    }
    assert_eq!(
        s.host.output("/bin/echo", &["checked-host-roundtrip"]),
        "checked-host-roundtrip"
    );
    println!(
        "stopped_owner_attach_rc=1 exact_private_endpoint_no_server=true subsequent_noncreating_inventory=no_server positive_host_roundtrip=true"
    );
    // Replacement is deliberately distinct from reattachment.
    thread::sleep(Duration::from_millis(300));
    let replace = s
        .cmd(&[
            "new-session",
            "-d",
            "-s",
            "trial",
            "-x",
            "80",
            "-y",
            "24",
            "/bin/sleep",
            "120",
        ])
        .output()
        .unwrap();
    let other;
    let s = if replace.status.success() {
        println!("replacement_endpoint=same");
        &s
    } else {
        assert_eq!(
            replace.status.code(),
            Some(1),
            "replacement infrastructure failure"
        );
        assert_eq!(
            String::from_utf8_lossy(&replace.stderr).trim(),
            "server exited unexpectedly",
            "refusing to classify an unrelated diagnostic as a same-endpoint lifecycle result"
        );
        println!(
            "same_endpoint_replacement_error={} ; testing fresh owner directory instead",
            String::from_utf8_lossy(&replace.stderr).trim()
        );
        other = Server::new(s.host.clone());
        other.launch(&["/bin/sleep", "120"]);
        println!("replacement_endpoint=different");
        &other
    };
    let mut new = s.attach(&[]);
    let next = facts(&mut new);
    assert_ne!(next, first);
    println!(
        "owner_kill_disconnect=true missing_target_refused=true replacement={next}; old={first}"
    );
    let pid = next.split_whitespace().next().unwrap();
    for i in 1..=16 {
        if i > 1 {
            s.run(&[
                "new-session",
                "-d",
                "-s",
                &format!("memory{i}"),
                "/bin/sleep",
                "120",
            ]);
        }
        if [1, 8, 16].contains(&i) {
            println!(
                "owner_sessions={i} owner_rss_kib_cpu_time={}",
                s.host.output("ps", &["-p", pid, "-o", "rss=,time="]).trim()
            );
        }
    }
    println!("result=PASS");
}
