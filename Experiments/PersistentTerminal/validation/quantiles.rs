//! Consume one raw pixel or resource run. Refuse to summarize partial series.
use std::{collections::BTreeMap, io};
#[cfg(not(test))]
fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [profile, file] = args.as_slice() else {
        return Err(io::Error::other(
            "usage: quantiles {resources|[direct-|snapshot-]x11|[direct-|snapshot-]wayland} FILE",
        ));
    };
    if report(
        profile,
        &std::fs::read_to_string(file)?,
        io::stdout().lock(),
    )? {
        std::process::exit(4);
    }
    Ok(())
}
fn report(profile: &str, raw: &str, mut out: impl io::Write) -> io::Result<bool> {
    let mut groups = BTreeMap::<String, BTreeMap<usize, u64>>::new();
    if profile == "resources" {
        for key in ["subscribe_helper_us", "history_cli_us"] {
            groups.insert(key.into(), BTreeMap::new());
        }
    } else {
        let (display, paths): (_, &[&str]) = match profile.split_once('-') {
            Some(("direct", display)) => (display, &["direct"]),
            Some(("snapshot", display)) => (display, &["snapshot"]),
            _ => (profile, &["direct", "mux", "native"]),
        };
        let metric = match display {
            "x11" => "key_to_xpixel",
            "wayland" => "key_to_wayland_composited_pixel",
            _ => return Err(io::Error::other("unknown profile")),
        };
        for path in paths {
            for flood in [false, true] {
                groups.insert(format!("{metric}/{path}/{flood}"), BTreeMap::new());
            }
        }
    }
    for line in raw.lines() {
        let f: Vec<_> = line.split(',').collect();
        let (group, i, v) = match f.as_slice() {
            [name, path, load, i, v] if name.starts_with("key_to_") => {
                (format!("{name}/{path}/{load}"), i, v)
            }
            [name @ ("subscribe_helper_us" | "history_cli_us"), i, v] => (name.to_string(), i, v),
            _ => continue,
        };
        let i = i.parse::<usize>().map_err(io::Error::other)?;
        let v = v.parse::<u64>().map_err(io::Error::other)?;
        if groups
            .get_mut(&group)
            .ok_or_else(|| io::Error::other("sample does not belong to declared run profile"))?
            .insert(i, v)
            .is_some()
        {
            return Err(io::Error::other("duplicate sample identifier"));
        }
    }
    let mut partial = false;
    for (k, g) in groups {
        let n = if k.starts_with("key_to_") { 100 } else { 101 };
        if !g.keys().copied().eq(0..n) {
            writeln!(out, "{k} PARTIAL {}/{}; quantiles withheld", g.len(), n)?;
            partial = true;
            continue;
        }
        let mut v: Vec<_> = g.into_values().collect();
        v.sort_unstable();
        let q = |p: usize| v[(p * n).div_ceil(100) - 1];
        writeln!(
            out,
            "{k} n={n} us p50={} p95={} p99={}",
            q(50),
            q(95),
            q(99)
        )?;
    }
    Ok(partial)
}
#[test]
fn an_entirely_absent_series_is_partial_even_when_another_series_completed() {
    let raw = (0..100)
        .map(|n| format!("key_to_xpixel,snapshot,false,{n},1000\n"))
        .collect::<String>();
    let mut out = vec![];
    assert!(report("snapshot-x11", &raw, &mut out).unwrap());
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("snapshot/true PARTIAL 0/100"));
    assert!(out.contains("snapshot/false n=100"));
}

#[test]
fn direct_baseline_requires_both_loads_on_the_declared_display() {
    let rows = |load| {
        (0..100)
            .map(|n| format!("key_to_xpixel,direct,{load},{n},{}\n", n + 1))
            .collect::<String>()
    };
    let mut raw = rows(false);
    assert!(report("direct-x11", &raw, io::sink()).unwrap());
    raw.push_str(&rows(true));
    let mut out = vec![];
    assert!(!report("direct-x11", &raw, &mut out).unwrap());
    assert_eq!(
        String::from_utf8(out)
            .unwrap()
            .matches("p50=50 p95=95")
            .count(),
        2
    );
    assert!(report("direct-wayland", &raw, io::sink()).is_err());
    assert!(report("x11", &raw, io::sink()).unwrap());
}
