use std::{collections::BTreeMap, env, fs};
fn main() {
    println!("input,mode,n,p50_us,p95_us,p99_us,min_us,max_us");
    for path in env::args().skip(1) {
        let raw = fs::read_to_string(&path).unwrap();
        let mut mm = BTreeMap::new();
        for line in raw.lines().skip(1) {
            let f: Vec<_> = line.split(',').collect();
            assert_eq!(f.len(), 3);
            mm.entry(f[0])
                .or_insert_with(Vec::<u64>::new)
                .push(f[2].parse().unwrap());
        }
        for (k, mut v) in mm {
            v.sort_unstable();
            let n = v.len();
            let q = |p: usize| v[(p * n).div_ceil(100) - 1];
            println!(
                "{path},{k},{n},{},{},{},{},{}",
                q(50),
                q(95),
                if n < 100 {
                    "NA".into()
                } else {
                    q(99).to_string()
                },
                v[0],
                v[n - 1]
            );
        }
    }
}
