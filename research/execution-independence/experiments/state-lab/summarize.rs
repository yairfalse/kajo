// Nearest-rank quantiles for numeric lab CSV columns, no external dependency.
use std::{collections::BTreeMap, fs, path::Path};
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let dir = Path::new(&dir);
    let mut groups: BTreeMap<(String, String), Vec<f64>> = BTreeMap::new();
    for file in ["samples.csv", "parser.csv", "pty-latency.csv"] {
        let data = fs::read_to_string(dir.join(file)).unwrap();
        let mut lines = data.lines();
        let headers: Vec<_> = lines.next().unwrap().split(',').collect();
        for line in lines {
            let row: Vec<_> = line.split(',').collect();
            assert_eq!(row.len(), headers.len());
            match file {
                "samples.csv" => {
                    for (i, h) in headers.iter().enumerate().skip(2) {
                        groups
                            .entry((row[0].to_string(), h.to_string()))
                            .or_default()
                            .push(row[i].parse().unwrap());
                    }
                }
                "parser.csv" => {
                    let bytes: f64 = row[1].parse().unwrap();
                    let ns: f64 = row[2].parse().unwrap();
                    groups
                        .entry(("shell".into(), "parse_MiB_per_second".into()))
                        .or_default()
                        .push(bytes * 1e9 / (ns * 1048576.));
                }
                _ => {
                    groups
                        .entry((format!("burst_{}", row[0]), "write_to_cpu_bitmap_us".into()))
                        .or_default()
                        .push(row[2].parse::<f64>().unwrap() / 1000.);
                }
            }
        }
    }
    println!("workload,metric,n,p50,p95,p99");
    for ((w, k), mut xs) in groups {
        xs.sort_by(f64::total_cmp);
        let q = |p: usize| xs[(xs.len() * p).div_ceil(100) - 1];
        println!(
            "{w},{k},{},{:.3},{:.3},{:.3}",
            xs.len(),
            q(50usize),
            q(95),
            q(99)
        )
    }
}
