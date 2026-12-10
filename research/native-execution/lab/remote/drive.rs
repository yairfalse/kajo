//! macOS driver. No multiplexer's server, tunnel or terminal state involved.
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn checked(o: Output, op: &str) -> String {
    assert!(
        o.status.success(),
        "{op}: exit {:?}: {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap().trim().into()
}
fn safe_path(p: &str) {
    assert!(
        p.starts_with('/')
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    );
}
struct Ssh {
    config: String,
    guest: String,
    bin: String,
}
impl Ssh {
    fn base(&self) -> Command {
        let mut c = Command::new("/usr/bin/ssh");
        c.args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
            "-F",
            &self.config,
        ]);
        c
    }
    fn remote(&self, script: &str) -> Command {
        let mut c = self.base();
        c.args(["-o", "ClearAllForwardings=yes", "--", &self.guest, script]);
        c
    }
    fn cmd(&self, p: &str, a: &[&str]) -> Output {
        self.remote(&format!(
            "exec {} {}",
            quote(p),
            a.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ")
        ))
        .output()
        .unwrap()
    }
    fn ok(&self, p: &str, a: &[&str]) -> String {
        checked(self.cmd(p, a), p)
    }
    fn host(&self, a: &[&str]) -> String {
        self.ok(&self.bin, a)
    }
    fn input(&self, root: &str, id: &str, bytes: &str) {
        self.host(&["input", root, id, bytes]);
    }
    fn tunnel(&self, local: &Path, remote: &str) -> Tunnel {
        let socket = local.join("socket");
        safe_path(socket.to_str().unwrap());
        safe_path(remote);
        let spec = format!("{}:{remote}/socket", socket.display());
        let mut c = self.base();
        c.args([
            "-N",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "StreamLocalBindMask=0177",
            "-L",
            &spec,
            "--",
            &self.guest,
        ]);
        let mut t = Tunnel {
            child: c
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
            socket,
        };
        wait("local forwarding socket", || {
            assert!(t.child.try_wait().unwrap().is_none());
            t.socket.exists().then_some(())
        });
        t
    }
}
struct Tunnel {
    child: Child,
    socket: PathBuf,
}
impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
    }
}
fn wait<T>(op: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(9) {
        if let Some(v) = f() {
            return v;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("{op}: deadline");
}
fn read_file(s: &Ssh, root: &str, k: &str) -> String {
    let p = format!("{root}/work/{k}");
    wait(k, || {
        let o = s.cmd("/bin/cat", &[&p]);
        if o.status.success() {
            let v = checked(o, "oracle");
            if !v.is_empty() {
                return Some(v);
            }
        } else {
            assert!(
                o.status.code() == Some(1)
                    && String::from_utf8_lossy(&o.stderr).contains("No such file or directory"),
                "oracle transport/permission failed"
            );
        }
        None
    })
}
fn local(bin: &str, op: &str, d: &Path, id: &str, more: &[&str]) -> Output {
    Command::new(bin)
        .arg(op)
        .arg(d)
        .arg(id)
        .args(more)
        .output()
        .unwrap()
}
fn capture(bin: &str, d: &Path, id: &str, m: &str, f: &Path) -> (String, u128) {
    let t = Instant::now();
    let res = local(bin, "attach", d, id, &[m, "1", f.to_str().unwrap()]);
    (checked(res, "Mac decoded attach"), t.elapsed().as_micros())
}
fn read_frame(s: &mut UnixStream) -> (u8, u64, Vec<u8>) {
    let mut h = [0; 17];
    s.read_exact(&mut h).unwrap();
    assert_eq!(&h[..4], b"KNP1");
    let n = u32::from_le_bytes(h[13..17].try_into().unwrap()) as usize;
    assert!(n <= 4 * 1024 * 1024);
    let mut p = vec![0; n];
    s.read_exact(&mut p).unwrap();
    (h[4], u64::from_le_bytes(h[5..13].try_into().unwrap()), p)
}
fn request(d: &Path, id: &str, op: u8, p: &[u8]) -> (UnixStream, u8, u64, Vec<u8>) {
    assert_eq!(id.len(), 32);
    let mut s = UnixStream::connect(d.join("socket")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut h = b"KNP1".to_vec();
    h.push(op);
    for i in (0..32).step_by(2) {
        h.push(u8::from_str_radix(&id[i..i + 2], 16).unwrap());
    }
    h.extend([0; 32]);
    h.extend((p.len() as u16).to_le_bytes());
    h.extend(p);
    s.write_all(&h).unwrap();
    let (k, n, payload) = read_frame(&mut s);
    (s, k, n, payload)
}
struct Stop<'a> {
    ssh: &'a Ssh,
    root: String,
    id: String,
    done: bool,
}
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.ssh.cmd(&self.ssh.bin, &["stop", &self.root, &self.id]);
        }
    }
}
fn main() {
    let a: Vec<_> = env::args().collect();
    assert_eq!(
        a.len(),
        6,
        "local-host-binary SSH-config guest remote-host-binary output-dir"
    );
    let bin = &a[1];
    let ssh = Ssh {
        config: a[2].clone(),
        guest: a[3].clone(),
        bin: a[4].clone(),
    };
    safe_path(&ssh.bin);
    let out = Path::new(&a[5]);
    fs::create_dir_all(out).unwrap();
    let start = || {
        let root = ssh.ok("/usr/bin/mktemp", &["-d", "/tmp/kajo-native-wire.XXXXXXXX"]);
        safe_path(&root);
        assert!(root.starts_with("/tmp/kajo-native-wire."));
        let launch = format!(
            "umask 077; nohup {} serve {} </dev/null >{}/owner.log 2>&1 & printf '%s\\n' \"$!\"",
            quote(&ssh.bin),
            quote(&root),
            quote(&root)
        );
        let owner = checked(
            ssh.remote(&launch).output().unwrap(),
            "start independent owner",
        )
        .parse::<u32>()
        .unwrap();
        assert!(owner > 1);
        let id = wait("remote owner ready", || {
            let o = ssh.cmd(&ssh.bin, &["identify", &root]);
            if o.status.success() {
                let txt = checked(o, "identify");
                txt.split_whitespace()
                    .find(|w| w.len() == 32 && w.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(str::to_string)
            } else {
                assert_ne!(o.status.code(), Some(255), "SSH failure");
                None
            }
        });
        (root, owner, id)
    };
    let (root, owner, id) = start();
    let mut stop = Stop {
        ssh: &ssh,
        root: root.clone(),
        id: id.clone(),
        done: false,
    };
    let localdir = PathBuf::from(checked(
        Command::new("mktemp")
            .args(["-d", "/private/tmp/kajo-remote-view.XXXXXXXX"])
            .output()
            .unwrap(),
        "private Mac directory",
    ));
    let gate = localdir.join("observer");
    fs::DirBuilder::new().mode(0o700).create(&gate).unwrap();
    let tunnel = ssh.tunnel(&gate, &root);
    let shell="KPRIVATE=$(cat /proc/sys/kernel/random/uuid); printf '%s:%s\\n' \"$$\" \"$KPRIVATE\" >shell.before; exec 3>&-; vim -Nu NONE -i NONE -n -X\n";
    ssh.input(&root, &id, shell);
    let shell1 = read_file(&ssh, &root, "shell.before");
    assert!(shell1.len() > 37);
    thread::sleep(Duration::from_millis(180));
    ssh.input(&root,&id,"\u{1b}inative unsaved remote buffer\u{1b}:let g:kprivate=trim(system('cat /proc/sys/kernel/random/uuid'))\r");
    let oracle=":call writefile([getline(1),string(&modified),string(getpid()),g:kprivate], 'vim.before')\r";
    ssh.input(&root, &id, oracle);
    let v1 = read_file(&ssh, &root, "vim.before");
    let rows: Vec<_> = v1.lines().collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0], "native unsaved remote buffer");
    assert_eq!(rows[1], "1");
    let vim_pid = rows[2].parse::<u32>().unwrap();
    assert!(rows[3].len() >= 32);
    let job = ssh.ok(
        "ps",
        &[
            "-p",
            &vim_pid.to_string(),
            "-o",
            "pid=,pgid=,sid=,tpgid=,tty=,comm=",
        ],
    );
    let cols: Vec<_> = job.split_whitespace().collect();
    assert_eq!(cols[0], cols[1]);
    assert_eq!(cols[0], cols[3]);
    assert_eq!(Some(cols[2]), shell1.split(':').next());
    println!("foreground_vim_process_table={}", cols.join(":"));
    let before = ssh.host(&["inspect", &root, &id]);
    println!("owner_start_pid={owner} vim_pid={vim_pid} before={before}");
    // Start two real Mac decoder runs and check their terminal cuts through the tunnel.
    let (va, ta) = capture(bin, &gate, &id, "A", &out.join("a.before"));
    let (vb, tb) = capture(bin, &gate, &id, "B", &out.join("b.before"));
    println!("initial_mac_decoder_a_us={ta} {va}\ninitial_mac_decoder_b_us={tb} {vb}");
    let img = fs::read(out.join("a.before")).unwrap();
    let bimg = fs::read(out.join("b.before")).unwrap();
    println!(
        "initial_a_b_artifacts_equal={} a_bytes={} b_bytes={}",
        img == bimg,
        img.len(),
        bimg.len()
    );
    assert_eq!(img, bimg, "quiescent remote Vim projection mismatch");
    let next = |mode: &str| {
        Command::new(bin)
            .arg("attach")
            .arg(&gate)
            .arg(&id)
            .arg(mode)
            .arg("2")
            .arg(out.join(format!("{}.live", mode)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let ca = next("A");
    let cb = next("B");
    wait("two Mac decoder subscriptions", || {
        let st = ssh.host(&["inspect", &root, &id]);
        st.split_whitespace()
            .any(|s| s == "clients=2")
            .then_some(())
    });
    ssh.input(&root, &id, ":echo 'Live SSH cut'\r");
    let la = checked(ca.wait_with_output().unwrap(), "Mac A snapshot and VT");
    let lb = checked(cb.wait_with_output().unwrap(), "Mac B cut and delta");
    let fld = |s: &str, k: &str| {
        s.split_whitespace()
            .find_map(|v| v.strip_prefix(k))
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    assert_eq!(fld(&la, "first="), fld(&lb, "first="));
    assert_eq!(fld(&la, "last="), fld(&lb, "last="));
    assert_eq!(fld(&la, "last="), fld(&la, "first=") + 1);
    assert_eq!(
        fs::read(out.join("A.live")).unwrap(),
        fs::read(out.join("B.live")).unwrap()
    );
    println!("same_cut_mac_live_projections_equal=true\nmac_snapshot_then_VT={la}\nmac_full_then_delta={lb}");
    // The complete initial A snapshot and B rows confirm two independent live subscriptions before relay death.
    let (mut tap_a, kind_a, seq_a, pa) = request(&gate, &id, 3, &1000u32.to_le_bytes());
    assert_eq!(kind_a, 11);
    let (mut tap_b, kind_b, seq_b, pb) = request(&gate, &id, 4, &1000u32.to_le_bytes());
    assert_eq!(kind_b, 12);
    println!(
        "simultaneous_observer_initial_cuts=A:{seq_a}:{} B:{seq_b}:{}",
        pa.len(),
        pb.len()
    );
    // A full-length, all-zero key represents absence of the writer capability. Require a server ERR,
    // not a CLI failure to find a local credential or a dropped SSH connection.
    for (op, p) in [(5u8, &b"X"[..]), (6u8, &[65u8, 0, 25, 0][..])] {
        let (_, kind, _, msg) = request(&gate, &id, op, p);
        assert_eq!(kind, 0);
        assert_eq!(msg, b"current controller lease required");
        println!(
            "observer_op={op} server_error={}",
            String::from_utf8_lossy(&msg)
        );
    }
    let stale = "ffffffffffffffffffffffffffffffff";
    assert_ne!(id, stale);
    let (_, k, _, msg) = request(&gate, stale, 2, &[]);
    assert_eq!(k, 0);
    assert_eq!(msg, b"stale execution incarnation");
    println!("wrong_incarnation_error={}", String::from_utf8_lossy(&msg));
    // No participant injects output after disconnect. A Vim timer alone increments application memory.
    ssh.input(
        &root,
        &id,
        ":let g:ktick=0 | call timer_start(1800,{timer -> execute('let g:ktick+=1 | redraw!')})\r",
    );
    drop(tunnel);
    fn closed(s: &mut UnixStream) -> bool {
        let mut b = [0; 8192];
        loop {
            match s.read(&mut b) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return true
                }
                Err(_) => return false,
            }
        }
    }
    assert!(closed(&mut tap_a) && closed(&mut tap_b));
    drop(tap_a);
    drop(tap_b);
    thread::sleep(Duration::from_millis(2100));
    let between = ssh.host(&["inspect", &root, &id]);
    assert!(between.split_whitespace().any(|v| v == "clients=0"));
    assert!(between.split_whitespace().any(|v| v == "cols=80"));
    assert!(between.split_whitespace().any(|v| v == "rows=24"));
    println!("independent_ssh_inspect_after_loss={between}");
    let t = Instant::now();
    let new_tunnel = ssh.tunnel(&gate, &root);
    let (a2, _) = capture(bin, &gate, &id, "A", &out.join("a.after"));
    println!(
        "fresh_ssh_transport_plus_mac_A_us={} {a2}",
        t.elapsed().as_micros()
    );
    let (b2, _) = capture(bin, &gate, &id, "B", &out.join("b.after"));
    println!("new_mac_B={b2}");
    ssh.input(&root,&id,":call writefile([getline(1),string(&modified),string(getpid()),g:kprivate,string(g:ktick)], 'vim.after')\r");
    let v2 = read_file(&ssh, &root, "vim.after");
    assert_eq!(v2, format!("{v1}\n1"));
    ssh.input(&root, &id, ":qa!\r");
    thread::sleep(Duration::from_millis(150));
    ssh.input(
        &root,
        &id,
        "printf '%s:%s\\n' \"$$\" \"$KPRIVATE\" >shell.after\n",
    );
    assert_eq!(read_file(&ssh, &root, "shell.after"), shell1);
    println!("same_owner_incarnation=true same_vim_pid_modified_buffer_private_variable=true vim_timer_progress=true same_shell_pid_nonexported_variable=true");
    let mut csv = fs::File::create(out.join("attach.csv")).unwrap();
    writeln!(csv, "mode,trial,attach_decode_save_us").unwrap();
    for i in 0..40 {
        for m in if i % 2 == 0 { ["A", "B"] } else { ["B", "A"] } {
            let (_, t) = capture(bin, &gate, &id, m, &localdir.join(format!("view-{i}-{m}")));
            writeln!(csv, "{m},{i},{t}").unwrap();
        }
    }
    drop(new_tunnel);
    let mut cold = fs::File::create(out.join("fresh-attach.csv")).unwrap();
    writeln!(cold, "mode,trial,ssh_start_to_attach_decode_save_us").unwrap();
    for i in 0..20 {
        for m in if i % 2 == 0 { ["A", "B"] } else { ["B", "A"] } {
            let t = Instant::now();
            let one = ssh.tunnel(&gate, &root);
            capture(bin, &gate, &id, m, &localdir.join(format!("cold-{i}-{m}")));
            writeln!(cold, "{m},{i},{}", t.elapsed().as_micros()).unwrap();
            drop(one);
        }
    }
    let stopped = ssh.host(&["stop", &root, &id]);
    println!("explicit_stop={stopped}");
    stop.done = true;
    let pids = format!("1,{owner},{}", shell1.split(':').next().unwrap());
    wait("owner and shell absent", || {
        let list = ssh.ok("ps", &["-p", &pids, "-o", "pid="]);
        (list.trim() == "1").then_some(())
    });
    assert_eq!(
        ssh.ok("/bin/echo", &["remote-positive-control"]),
        "remote-positive-control"
    );
    let retired = ssh.cmd(&ssh.bin, &["inspect", &root, &id]);
    assert_eq!(retired.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&retired.stderr).contains("No such file or directory"));
    let check = format!(
        "test -d {} && test ! -S {} && printf 'checked-absent\\n'",
        quote(&root),
        quote(&format!("{root}/socket"))
    );
    assert_eq!(
        checked(
            ssh.remote(&check).output().unwrap(),
            "checked retired directory"
        ),
        "checked-absent"
    );
    let (r2, o2, i2) = start();
    assert_ne!(id, i2);
    let mut stop2 = Stop {
        ssh: &ssh,
        root: r2.clone(),
        id: i2.clone(),
        done: false,
    };
    let st2 = ssh.host(&["inspect", &r2, &i2]);
    let child2 = st2
        .split_whitespace()
        .find_map(|f| f.strip_prefix("pid="))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let replacement = ssh.tunnel(&gate, &r2);
    let (_, k, _, failure) = request(&gate, &id, 2, &[]);
    assert_eq!(k, 0);
    assert_eq!(failure, b"stale execution incarnation");
    println!("previously_valid_incarnation_on_new_owner=refused positive_new_owner_inspect={st2}");
    drop(replacement);
    ssh.host(&["stop", &r2, &i2]);
    stop2.done = true;
    wait("second owner cleanup", || {
        let p = ssh.ok("ps", &["-p", &format!("1,{o2},{child2}"), "-o", "pid="]);
        (p.trim() == "1").then_some(())
    });
    println!("cleanup_ps_pid1_present_original_owner_shell_absent=true retired_inspect_did_not_revive=true remote_directory={root} replacement_dir={r2} result=PASS");
}
