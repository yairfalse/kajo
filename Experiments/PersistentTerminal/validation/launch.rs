//! Matched macOS launch probes. Keep all raw timings on stdout, summaries on stderr.
use std::{
    env,
    io::{self, BufRead, BufReader},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const N: usize = 20;

fn sample(app: &str, expected: Option<&str>) -> io::Result<(String, f64)> {
    let mut child = Command::new(app)
        .arg("--launch-probe")
        .env_remove("KAJO_PROBE_OWN_SHELL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    // The app's own timeout runs on the UI thread, which can itself stall.
    // Read one line without waiting for any descendant to close stdout.
    let deadline = Instant::now() + Duration::from_secs(10);
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(BufReader::new(stdout).lines().next());
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "launch exceeded 10 s",
            ));
        }
        thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        return Err(io::Error::other(format!("probe exited {status}")));
    }
    let line = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("no launch output"))??;
    let ms = output_ms(&line, expected)?;
    Ok((line, ms))
}

fn output_ms(line: &str, expected: Option<&str>) -> io::Result<f64> {
    let (details, timing) = line
        .trim_end()
        .strip_prefix("Launch: ")
        .and_then(|s| s.rsplit_once(", output frame "))
        .ok_or_else(|| io::Error::other("missing output frame"))?;
    if let Some(renderer) = expected
        && details.rsplit_once(", renderer ").map(|(_, r)| r) != Some(renderer)
    {
        return Err(io::Error::other(format!("expected renderer {renderer}")));
    }
    timing
        .strip_suffix(" ms")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| io::Error::other("missing or invalid output frame"))
}

#[test]
fn strict_comparison_rejects_unlabelled_and_swapped_samples() {
    let old = "Launch: main 7 ms, output frame 100 ms";
    let baseline = "Launch: main 7 ms, renderer SwiftTerm, output frame 100 ms";
    let candidate = "Launch: main 7 ms, renderer Ghostty, output frame 102 ms";
    assert_eq!(output_ms(old, None).unwrap(), 100.0);
    assert_eq!(output_ms(baseline, Some("SwiftTerm")).unwrap(), 100.0);
    assert_eq!(output_ms(candidate, Some("Ghostty")).unwrap(), 102.0);
    assert!(output_ms(old, Some("Ghostty")).is_err());
    assert!(output_ms(baseline, Some("Ghostty")).is_err());
    assert!(output_ms(candidate, Some("SwiftTerm")).is_err());
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let (paths, renderers) = match args.as_slice() {
        [_, _, _] => (&args[..], [None, None]),
        [_, _, _, mode] if mode == "--ghostty" => {
            (&args[..3], [Some("SwiftTerm"), Some("Ghostty")])
        }
        _ => {
            return Err(io::Error::other(
                "usage: launch BASE CANDIDATE MARGIN_MS [--ghostty]",
            ));
        }
    };
    let margin = paths[2]
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or_else(|| io::Error::other("expected a nonnegative margin in ms"))?;
    let mut slower = 0;
    for round in 1..=2 {
        let mut times = [[0.0; N]; 2];
        for i in 0..=N {
            for side in [i % 2, 1 - i % 2] {
                let (line, ms) = sample(&paths[side], renderers[side])?;
                println!("{round},{i},{side},{}", line.trim_end());
                if i > 0 {
                    times[side][i - 1] = ms;
                }
            }
        }
        for (side, values) in times.iter_mut().enumerate() {
            values.sort_by(f64::total_cmp);
            eprintln!(
                "round {round}, side {side}, n={N} output frame ms p50={:.1} p95={:.1}",
                values[N / 2 - 1],
                values[(95 * N).div_ceil(100) - 1]
            );
        }
        if times[1][N / 2 - 1] > times[0][N / 2 - 1] + margin {
            slower += 1;
        }
    }
    if slower == 2 {
        return Err(io::Error::other(
            "median output frame exceeded margin in both rounds",
        ));
    }
    Ok(())
}
