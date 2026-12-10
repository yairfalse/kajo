//! Recompute nearest-rank quantiles from all saved 101-sample runs.
use std::{env, fs, path::PathBuf};
fn main() {
    let mut dirs: Vec<PathBuf> = fs::read_dir(env::args().nth(1).expect("results directory"))
        .unwrap()
        .map(|p| p.unwrap().path())
        .filter(|p| p.join("samples.csv").is_file())
        .collect();
    dirs.sort();
    println!("run,metric,n,p50_ns,p95_ns,p99_ns");
    for dir in dirs {
        let csv = fs::read_to_string(dir.join("samples.csv")).unwrap();
        let mut lines = csv.lines();
        let header = lines.next().unwrap();
        let values: Vec<Vec<u64>> = lines
            .map(|l| l.split(',').map(|n| n.parse().unwrap()).collect())
            .collect();
        assert_eq!(values.len(), 101);
        for (i, column) in header.split(',').enumerate().skip(1) {
            let mut sorted: Vec<_> = values.iter().map(|v| v[i]).collect();
            sorted.sort_unstable();
            let rank = |p: usize| sorted[(p * sorted.len()).div_ceil(100) - 1];
            println!(
                "{},{column},{},{},{},{}",
                dir.file_name().unwrap().to_str().unwrap(),
                sorted.len(),
                rank(50),
                rank(95),
                rank(99)
            );
        }
    }
}
