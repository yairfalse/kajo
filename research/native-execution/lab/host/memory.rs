//! Coarse process memory endpoints. No other user's processes or data are sampled.
use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::Duration,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [exe, dir] = args.as_slice() else {
        return Err("absolute native-host binary, fresh short absolute directory".into());
    };
    let d = PathBuf::from(dir);
    assert!(d.is_absolute());
    fs::create_dir(&d)?;
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700))?;
    let mut owner = Command::new(exe)
        .arg("serve")
        .arg(&d)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    let mut inc = None;
    for _ in 0..300 {
        if owner.try_wait()?.is_some() {
            return Err("owner failed".into());
        }
        let o = Command::new(exe).arg("identify").arg(&d).output()?;
        if o.status.success() {
            inc = String::from_utf8(o.stdout)?
                .trim()
                .strip_prefix("incarnation ")
                .map(str::to_owned);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let Some(inc) = inc else {
        owner.kill()?;
        owner.wait()?;
        return Err("readiness not confirmed".into());
    };
    let run = || -> Result<(), Box<dyn std::error::Error>> {
        for k in 0..10 {
            let out = Command::new("/bin/ps")
                .args(["-p", &owner.id().to_string(), "-o", "rss="])
                .output()?;
            if !out.status.success() {
                return Err("RSS unavailable".into());
            }
            println!(
                "owner_idle_rss_kib,{k},{}",
                std::str::from_utf8(&out.stdout)?.trim().parse::<u64>()?
            );
            for mode in if k % 2 == 0 { ["A", "B"] } else { ["B", "A"] } {
                let mut c = Command::new("/usr/bin/time");
                #[cfg(target_os = "macos")]
                c.arg("-l");
                #[cfg(target_os = "linux")]
                c.args(["-f", "peak_kib %M"]);
                let out = c
                    .arg(exe)
                    .arg("attach")
                    .arg(&d)
                    .args([&inc, mode, "1"])
                    .arg(d.join(format!("{k}{mode}")))
                    .output()?;
                if !out.status.success() {
                    return Err(format!(
                        "attach timing failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    )
                    .into());
                }
                let info = std::str::from_utf8(&out.stderr)?;
                #[cfg(target_os = "macos")]
                let kib = info
                    .lines()
                    .find(|l| l.contains("maximum resident set size"))
                    .and_then(|l| l.split_whitespace().next())
                    .ok_or("no RSS")?
                    .parse::<u64>()?
                    / 1024;
                #[cfg(target_os = "linux")]
                let kib = info
                    .lines()
                    .find_map(|l| l.strip_prefix("peak_kib "))
                    .ok_or("no RSS")?
                    .parse::<u64>()?;
                println!("{mode}_attach_process_peak_kib,{k},{kib}");
            }
        }
        Ok(())
    }();
    let stop = Command::new(exe).arg("stop").arg(&d).arg(inc).output()?;
    if !stop.status.success() {
        owner.kill()?;
        owner.wait()?;
        return Err(io::Error::other("owner stop not confirmed").into());
    }
    owner.wait()?;
    run
}
