// Raw local PTY round trip to a completed CPU bitmap, NOT to a displayed frame.
use crate::{
    engine::{Render, Term},
    raster,
    wire::{View, delta, read_cells},
};
use std::{
    ffi::{c_char, c_void},
    fs::File,
    io::{Read, Write},
    os::fd::FromRawFd,
    path::Path,
    process::{Command, Stdio},
    time::Instant,
};
#[repr(C)]
struct Size {
    rows: u16,
    cols: u16,
    x: u16,
    y: u16,
}
unsafe extern "C" {
    fn openpty(
        master: *mut i32,
        slave: *mut i32,
        name: *mut c_char,
        termios: *const c_void,
        size: *const Size,
    ) -> i32;
}
pub fn echo(bytes: usize) {
    assert!(bytes <= 131072);
    let line = b"0123456789 abcdefghijklmnopqrstuvwxyz\r\n";
    let flood: Vec<u8> = line.iter().copied().cycle().take(bytes).collect();
    let mut stdin = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    out.write_all(b"READY!").unwrap();
    out.flush().unwrap();
    for _ in 0..101 {
        let mut ch = [0];
        stdin.read_exact(&mut ch).unwrap();
        out.write_all(&flood).unwrap();
        out.write_all(b"\x1b[Hvisible:").unwrap();
        out.write_all(&ch).unwrap();
        out.write_all(b":end!").unwrap();
        out.flush().unwrap()
    }
}
pub fn run(dir: &Path) {
    let mut csv = File::create(dir.join("pty-latency.csv")).unwrap();
    writeln!(csv, "burst_bytes,index,write_to_verified_cpu_bitmap_ns").unwrap();
    for bytes in [0, 131072] {
        let t0 = Instant::now();
        let (mut m, mut s) = (-1, -1);
        assert_eq!(
            unsafe {
                openpty(
                    &mut m,
                    &mut s,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &Size {
                        rows: 24,
                        cols: 80,
                        x: 720,
                        y: 432,
                    },
                )
            },
            0
        );
        let (mut master, slave) = unsafe { (File::from_raw_fd(m), File::from_raw_fd(s)) };
        assert!(
            Command::new("/bin/stty")
                .args(["raw", "-echo"])
                .stdin(slave.try_clone().unwrap())
                .status()
                .unwrap()
                .success()
        );
        let mut p = Command::new(std::env::current_exe().unwrap())
            .arg("pty-echo")
            .arg(bytes.to_string())
            .env_clear()
            .stdin(slave.try_clone().unwrap())
            .stdout(slave)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut ready = [0u8; 6];
        master.read_exact(&mut ready).unwrap();
        assert_eq!(&ready, b"READY!");
        let mut term = Term::new();
        let mut ren = Render::new();
        let mut v = View::default();
        term.feed(&ready);
        v.apply(&delta(term.meta(), &ren.rows(&term, true)))
            .unwrap();
        raster::draw(&v, None);
        println!(
            "pty_setup_to_ready_bitmap_us burst={bytes} us={}",
            t0.elapsed().as_micros()
        );
        for i in 0..101 {
            let key = b'a' + (i % 26) as u8;
            let now = Instant::now();
            master.write_all(&[key]).unwrap();
            let mut buf = [0u8; 8192];
            let mut remaining = bytes + b"\x1b[Hvisible:".len() + 1 + b":end!".len();
            while remaining != 0 {
                let n = remaining.min(buf.len());
                let got = master.read(&mut buf[..n]).unwrap();
                assert!(got > 0);
                term.feed(&buf[..got]);
                remaining -= got;
            }
            v.apply(&delta(term.meta(), &ren.rows(&term, false)))
                .unwrap();
            let mut line = String::new();
            read_cells(&v.rows[0], v.meta[0], |_, g, _, _| line.push_str(g)).unwrap();
            assert!(line.starts_with(&format!("visible:{}:end!", key as char)));
            raster::draw(&v, None);
            let ns = now.elapsed().as_nanos();
            writeln!(csv, "{bytes},{i},{ns}").unwrap()
        }
        assert!(p.wait().unwrap().success());
    }
}
