//! Summarize the owner and X11 timing CSVs from the programme directory.
use std::{collections::BTreeMap, fs, io};
fn main() -> io::Result<()> {
    let mut groups: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for host in ["linux", "mac"] {
        for line in fs::read_to_string(format!("results/owner-lab/{host}.csv"))?
            .lines()
            .filter(|s| s.starts_with("sample,"))
        {
            let f: Vec<_> = line.split(',').collect();
            groups
                .entry(format!("owner,{host},{}", f[1]))
                .or_default()
                .push(f[3].parse().unwrap());
        }
    }
    for line in fs::read_to_string("results/frame-lab/samples.csv")?
        .lines()
        .skip(1)
    {
        let f: Vec<_> = line.split(',').collect();
        groups
            .entry(format!("frame,{},{}/flood={}", f[1], f[0], f[2]))
            .or_default()
            .push(f[4].parse().unwrap());
    }
    println!("experiment,path,metric,n,min,p50,p95,p99,max");
    for (k, mut v) in groups {
        v.sort_unstable();
        let n = v.len();
        let pct = |p: usize| v[(n * p).div_ceil(100) - 1];
        let show = |p, min| {
            if n >= min {
                pct(p).to_string()
            } else {
                "NA".into()
            }
        };
        println!(
            "{k},{n},{},{},{},{},{}",
            v[0],
            pct(50),
            show(95, 20),
            show(99, 100),
            v[n - 1]
        );
    }
    Ok(())
}
