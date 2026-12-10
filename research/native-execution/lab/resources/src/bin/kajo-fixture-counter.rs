//! Only a fixture. This app, not the terminal or VT stream, creates its checkpoint.
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut count = env::args().nth(1).ok_or("missing value")?.parse::<u64>()?;
    let path = PathBuf::from(
        env::var_os("KAJO_FIXTURE_CHECKPOINT").ok_or("no private checkpoint target")?,
    );
    println!("COUNTER-READY value={count} pid={}", std::process::id());
    io::stdout().flush()?;
    for line in io::stdin().lock().lines() {
        match line?.trim() {
            "inc" => count = count.checked_add(1).ok_or("overflow")?,
            "show" => {}
            "save" => {
                let tmp = path.with_extension("pending");
                let mut f = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&tmp)?;
                writeln!(f, "counter/v1 {count}")?;
                f.sync_all()?;
                fs::rename(&tmp, &path)?;
                File::open(path.parent().ok_or("path")?)?.sync_all()?;
                println!("CHECKPOINT {count}");
            }
            "exit" => break,
            _ => {
                println!("expected inc, show, save or exit");
                continue;
            }
        }
        println!("COUNTER value={count} pid={}", std::process::id());
        io::stdout().flush()?;
    }
    Ok(())
}
