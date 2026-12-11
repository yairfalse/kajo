//! The launcher is a shell ONLY inside its own isolated Kajo test window. No automation of other windows.
use std::{
    env, fs,
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
fn main() -> R<()> {
    let a = env::args().skip(1).collect::<Vec<_>>();
    if a.first()
        .is_some_and(|s| s == "-il" || s == "-i" || s == "-l")
    {
        return Err(
            Command::new(env::var_os("KPT_TEST_CLI").ok_or("missing fixture cli")?)
                .args([
                    "terminal",
                    "attach",
                    &env::var("KPT_TEST_HANDLE")?,
                    "--control",
                ])
                .exec()
                .into(),
        );
    }
    let [app, cli, dir] = a.as_slice() else {
        return Err("APP_EXECUTABLE CLI NEW_TEST_DIR".into());
    };
    let root = Path::new(dir);
    fs::DirBuilder::new().mode(0o700).create(root)?;
    let profile = root.join("host");
    let cmd = |args: &[&str]| -> R<String> {
        let o = Command::new(cli)
            .arg("terminal")
            .args(args)
            .env("HOME", root)
            .env("KAJO_HOST_HOME", &profile)
            .env("SHELL", "/bin/sh")
            .output()?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned().into());
        }
        Ok(String::from_utf8(o.stdout)?.trim().into())
    };
    let id = cmd(&["create", "desktop-close", dir, "device-fixture"])?;
    let trial = (|| -> R<()> {
        let first = cmd(&["inspect", &id])?;
        let pid = first
            .split("pid=")
            .nth(1)
            .ok_or("pid")?
            .split_whitespace()
            .next()
            .unwrap();
        for n in 0..2 {
            let mut k = Command::new(app)
                .env("KAJO_DATA_DIR", root.join(format!("profile-{n}")))
                .env("KAJO_HOST_HOME", &profile)
                .env("KPT_TEST_CLI", cli)
                .env("KPT_TEST_HANDLE", &id)
                .env("SHELL", env::current_exe()?)
                .current_dir(root)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()?;
            let until = Instant::now() + Duration::from_secs(12);
            let pass = loop {
                if k.try_wait()?.is_some() {
                    break false;
                }
                if cmd(&["inspect", &id])?.contains("controller_active=true") {
                    break true;
                }
                if Instant::now() > until {
                    break false;
                }
                thread::sleep(Duration::from_millis(100));
            };
            let kpid = k.id();
            let _ = k.kill();
            let _ = k.wait();
            if !pass {
                return Err("desktop never attached an interactive view".into());
            }
            let end = Instant::now() + Duration::from_secs(9);
            loop {
                let s = cmd(&["inspect", &id])?;
                // The PID alone is printed whether or not the shell is alive.
                if s.contains("clients=0")
                    && s.contains("controller_active=false")
                    && s.contains(&format!("pid={pid} "))
                    && s.contains("running=true")
                {
                    break;
                }
                if Instant::now() > end {
                    return Err("desktop loss did not detach its client".into());
                }
                thread::sleep(Duration::from_millis(100));
            }
            println!(
                "desktop {kpid} terminated: zero clients, no writer, original shell {pid} still running"
            );
        }
        Ok(())
    })();
    let stop = cmd(&["stop", &id]);
    let removal = cmd(&["remove", &id]);
    trial?;
    println!("fresh desktop reattached, {}; {}", stop?, removal?);
    Ok(())
}
