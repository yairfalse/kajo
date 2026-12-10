//! Run from an authorized second system. Only an explicitly provisioned synthetic profile.
use std::{
    env,
    io::{Read, Write},
    process::{Command, Stdio},
    thread,
    time::Duration,
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
fn frame(w: &mut impl Write, k: u8, p: &[u8]) -> R<()> {
    w.write_all(b"KPT1")?;
    w.write_all(&[k])?;
    w.write_all(&0u64.to_le_bytes())?;
    w.write_all(&(p.len() as u32).to_le_bytes())?;
    w.write_all(p)?;
    w.flush()?;
    Ok(())
}
fn read(r: &mut impl Read) -> R<(u8, Vec<u8>)> {
    let mut h = [0; 17];
    r.read_exact(&mut h)?;
    assert_eq!(&h[..4], b"KPT1");
    let n = u32::from_le_bytes(h[13..].try_into()?) as usize;
    assert!(n < 4194304);
    let mut p = vec![0; n];
    r.read_exact(&mut p)?;
    if h[4] == 0 {
        return Err(String::from_utf8_lossy(&p).into_owned().into());
    }
    Ok((h[4], p))
}
fn main() -> R<()> {
    let a = env::args().skip(1).collect::<Vec<_>>();
    let [cli, config, alias, helper, work] = a.as_slice() else {
        return Err("CLI SSH_CONFIG ALIAS REMOTE_FIXTURE_BIN REMOTE_DIR".into());
    };
    if !helper.starts_with('/')
        || !helper
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c))
        || alias.starts_with('-')
    {
        return Err("unsafe helper or alias".into());
    }
    let cmd = |args: &[&str]| -> R<String> {
        let o = Command::new(cli)
            .args(["terminal", "--ssh", alias])
            .args(args)
            .env("KAJO_SSH_CONFIG", config)
            .env("KAJO_REMOTE_HOST_BIN", helper)
            .output()?;
        if !o.status.success() {
            return Err(String::from_utf8_lossy(&o.stderr).into_owned().into());
        }
        Ok(String::from_utf8(o.stdout)?.trim().into())
    };
    let id = cmd(&["create", "ssh-proof", work, "remote-v0"])?;
    assert!(id.bytes().all(|c| c.is_ascii_hexdigit() || c == b':'));
    let original = cmd(&["inspect", &id])?;
    let attach = || -> R<_> {
        let mut c = Command::new("/usr/bin/ssh")
            .args([
                "-T",
                "-F",
                config,
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                "ControlPath=none",
                "--",
                alias,
                helper,
                "rpc",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut w = c.stdin.take().unwrap();
        let mut r = c.stdout.take().unwrap();
        frame(
            &mut w,
            19,
            format!(r#"["attach","{id}","control"]"#).as_bytes(),
        )?;
        for expected in [19, 12, 10] {
            assert_eq!(read(&mut r)?.0, expected)
        }
        Ok((c, w, r))
    };
    let test = (|| -> R<()> {
        let (mut ssh, mut w, _r) = attach()?;
        frame(&mut w,5,b"stty -echo; secret=937; printf 'BEFORE-%s-%s\\n' \"$$\" \"$secret\"; (sleep 1; printf 'DETACHED-PROGRESS\\n') &\n")?;
        thread::sleep(Duration::from_millis(300));
        ssh.kill()?;
        ssh.wait()?;
        drop(w);
        thread::sleep(Duration::from_secs(6));
        let gap = cmd(&["inspect", &id])?;
        assert!(gap.contains("running=true") && gap.contains("clients=0"));
        let (mut ssh, mut w, _r) = attach()?;
        frame(&mut w,5,b"printf 'AFTER-%s-%s\\n' \"$$\" \"$secret\"; i=0; while [ $i -lt 40 ]; do echo advance; i=$((i+1)); done\n")?;
        thread::sleep(Duration::from_millis(300));
        drop(w);
        ssh.wait()?;
        let page = cmd(&["history", &id, "0", "64"])?;
        let pid = original
            .split("pid=")
            .nth(1)
            .ok_or("no original PID")?
            .split_whitespace()
            .next()
            .unwrap();
        assert!(
            page.contains(&format!("BEFORE-{pid}-937"))
                && page.contains(&format!("AFTER-{pid}-937"))
                && page.contains("DETACHED-PROGRESS")
        );
        println!(
            "original remote PID {pid}, unexported value 937 and background progress survived killed SSH; verified zero attachments before reconnect"
        );
        Ok(())
    })();
    let stop = cmd(&["stop", &id]);
    let remove = cmd(&["remove", &id]);
    test?;
    println!("{}; {}", stop?, remove?);
    Ok(())
}
