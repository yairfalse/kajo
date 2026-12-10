//! Independent RGB checks against bytes produced by each OS painter, before PNG export.
use std::{env, fs};
mod engine {
    pub const MAX: usize = 2 * 1024 * 1024;
}
#[allow(dead_code)]
#[path = "../../../execution-independence/experiments/state-lab/wire.rs"]
mod wire;
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(args.len(), 2, "pixel_check COMPLETE_B_FRAME IMAGE.ppm");
    let mut v = wire::View::default();
    v.apply(&fs::read(&args[0]).unwrap()).unwrap();
    let ppm = fs::read(&args[1]).unwrap();
    let mut fields = ppm.splitn(4, |&b| b == b'\n');
    assert_eq!(fields.next().unwrap(), b"P6");
    let dims: Vec<usize> = std::str::from_utf8(fields.next().unwrap())
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(dims, [12 * v.meta[0] as usize, 24 * v.meta[1] as usize]);
    assert_eq!(fields.next().unwrap(), b"255");
    let pixels = fields.next().unwrap();
    assert_eq!(pixels.len(), dims[0] * dims[1] * 3);
    let rgb = |x: usize, y: usize| {
        let i = (y * dims[0] + x) * 3;
        &pixels[i..i + 3]
    };
    assert_eq!(v.meta[5], 1, "these recorded cases have visible cursor");
    let (cx, cy) = (12 * v.meta[2] as usize, 24 * v.meta[3] as usize + 21);
    for y in cy..cy + 2 {
        for x in cx..cx + 12 {
            assert_eq!(rgb(x, y), [251, 213, 61], "cursor at {x},{y}");
        }
    }
    // Check actual explicit backgrounds at the top-left of their cells (the text baseline is lower).
    let mut bg_checks = 0;
    let mut exact_foreground_cells = 0;
    let mut foreground_cells = 0;
    for (row, bytes) in v.rows.iter().enumerate() {
        wire::read_cells(bytes, v.meta[0], |col, text, fg, bg| {
            let (x, y) = (12 * col as usize, 24 * row);
            if let Some(bg) = bg {
                assert_eq!(rgb(x, y), bg, "background at cell {col},{row}");
                bg_checks += 1;
            }
            if let Some(fg) = fg.filter(|_| !text.trim().is_empty()) {
                foreground_cells += 1;
                if (y..y + 24).any(|yy| (x..x + 12).any(|xx| rgb(xx, yy) == fg)) {
                    exact_foreground_cells += 1;
                }
            }
        })
        .unwrap()
    }
    assert!(bg_checks > 0);
    println!(
        "dimensions={}x{} cursor_exact_pixels=24 explicit_background_samples_matched={bg_checks} foreground_cells_with_any_exact_rgb={exact_foreground_cells}/{foreground_cells} (antialiasing allowed)",
        dims[0], dims[1]
    );
}
