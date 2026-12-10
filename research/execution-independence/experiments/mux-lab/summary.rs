//! Nearest-rank quantiles; skip p99 for n < 100. No host-dependent timing assumptions.
use std::{collections::BTreeMap, env, fs};
fn main() {
    println!("source,metric,n,p50_us,p95_us,p99_us,mean_control_rx_bytes");
    for path in env::args().skip(1) {
        let raw = fs::read_to_string(&path).unwrap();
        let mut groups = BTreeMap::<&str, Vec<(u64, u64)>>::new();
        for row in raw.lines().skip(1) {
            let f: Vec<_> = row.split(',').collect();
            assert_eq!(f.len(), 4);
            groups
                .entry(f[0])
                .or_default()
                .push((f[2].parse().unwrap(), f[3].parse().unwrap()));
        }
        for (k, mut v) in groups {
            v.sort_unstable();
            let n = v.len();
            let q = |pct: usize| v[(n * pct).div_ceil(100) - 1].0;
            println!(
                "{path},{k},{n},{},{},{},{:.1}",
                q(50),
                q(95),
                if n < 100 {
                    "NA".into()
                } else {
                    q(99).to_string()
                },
                v.iter().map(|x| x.1).sum::<u64>() as f64 / n as f64
            );
        }
    }
}
