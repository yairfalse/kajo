//! Native renderers for a complete B viewport. No terminal parser, PTY, sockets or credentials.
use std::{fs, io::Write, path::Path, time::Instant};

mod engine {
    pub const MAX: usize = 2 * 1024 * 1024;
}
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod native;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod native;
#[allow(dead_code)]
#[path = "../../../execution-independence/experiments/state-lab/wire.rs"]
mod wire;
const CW: usize = 12;
const CH: usize = 24;
const PAPER: [u8; 3] = [29, 27, 24];
const INK: [u8; 3] = [242, 232, 211];
const SELECT: [u8; 3] = [37, 78, 111];

fn fixture(cols: u16, rows: u16) -> Vec<u8> {
    let meta = [cols, rows, 2, 3, 0, 1, 0, 0, 0];
    let mut out = Vec::new();
    for y in 0..rows {
        let mut row = Vec::new();
        for x in 0..cols {
            let t = if y == 1 {
                match x {
                    0 => "A",
                    2 => "e\u{301}",
                    4 => "界",
                    7 => "🧪",
                    10 => "👩‍💻",
                    14 => "λ",
                    _ => "",
                }
            } else if y == 3 {
                match x {
                    0 => "a",
                    1 => "t",
                    2 => "t",
                    3 => "a",
                    4 => "c",
                    5 => "h",
                    _ => "",
                }
            } else {
                ""
            };
            row.push(t.len() as u8);
            row.extend_from_slice(t.as_bytes());
            if y == 1 && x == 2 {
                row.extend_from_slice(&[1, 250, 196, 58]);
            } else {
                row.push(0);
            }
            if y == 3 && x < 6 {
                row.extend_from_slice(&[1, 128, 40, 15]);
            } else {
                row.push(0);
            }
        }
        out.push((y, row));
    }
    wire::delta(meta, &out)
}

// Entirely synthetic, populated screen; the live shell frame is mostly blank.
fn dense(cols: u16, rows: u16) -> Vec<u8> {
    let mut out = Vec::new();
    let alphabet =
        b"build: module-0123456789 / 123 x 456 = finished; [] abcdefghijklmnopqrstuvwxyz";
    for y in 0..rows {
        let mut row = Vec::new();
        for x in 0..cols {
            let ch = alphabet[(x as usize + y as usize * 13) % alphabet.len()];
            row.extend_from_slice(&[1, ch]);
            if (x / 5 + y) % 3 == 0 {
                row.extend_from_slice(&[1, 245, 213, 151]);
            } else {
                row.push(0);
            }
            if (x / 10 + y) % 4 == 0 {
                row.extend_from_slice(&[1, 65, 44, 39]);
            } else {
                row.push(0);
            }
        }
        out.push((y, row));
    }
    wire::delta([cols, rows, cols - 1, rows - 1, 0, 1, 0, 0, 0], &out)
}

fn decode(bytes: &[u8]) -> Result<wire::View, &'static str> {
    if bytes.len() > engine::MAX {
        return Err("oversized viewport");
    }
    let mut v = wire::View::default();
    v.apply(bytes)?;
    if v.meta[2] >= v.meta[0] || v.meta[3] >= v.meta[1] || v.meta[5] > 1 {
        return Err("invalid cursor");
    }
    Ok(v)
}
type Selection = Option<(u16, u16, u16)>; // one row, half-open columns; UI-local
fn draw(p: &mut native::Painter, v: &wire::View, selected: Selection, only: Option<u16>) {
    for (y, row) in v.rows.iter().enumerate() {
        if only.is_some_and(|r| r as usize != y) {
            continue;
        }
        p.begin_row(y * CH, CH);
        p.fill(0, y * CH, v.meta[0] as usize * CW, CH, PAPER);
        wire::read_cells(row, v.meta[0], |x, _, _, bg| {
            let selected = selected.is_some_and(|(r, a, b)| r as usize == y && x >= a && x < b);
            if let Some(color) = if selected { Some(SELECT) } else { bg } {
                p.fill(x as usize * CW, y * CH, CW, CH, color);
            }
        })
        .unwrap();
        wire::read_cells(row, v.meta[0], |x, s, fg, _| {
            if !s.is_empty() && s != " " {
                p.text(x as usize * CW, y * CH, s, fg.unwrap_or(INK));
            }
        })
        .unwrap();
        if v.meta[5] == 1 && y == v.meta[3] as usize {
            p.fill(
                v.meta[2] as usize * CW,
                y * CH + CH - 3,
                CW,
                2,
                [251, 213, 61],
            );
        }
        p.end_row();
    }
    p.flush();
}

fn ppm(path: &Path, w: usize, h: usize, rgb: &[u8]) {
    let mut f = fs::File::create(path).unwrap();
    write!(f, "P6\n{w} {h}\n255\n").unwrap();
    f.write_all(rgb).unwrap();
}
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode] if mode == "widths" => {
            let v = decode(&fixture(24, 5)).unwrap();
            let mut p = native::Painter::new(24 * CW, 5 * CH);
            draw(&mut p, &v, None, None);
            println!("text_debug,native_logical_advance_px");
            for (text, width) in p.widths() {
                println!("{text:?},{width:.3}");
            }
        }
        [mode, file, cols, rows] if mode == "fixture" || mode == "dense" => {
            let (c, r) = (cols.parse().unwrap(), rows.parse().unwrap());
            assert!((16..=160).contains(&c) && (4..=60).contains(&r));
            fs::write(
                file,
                if mode == "dense" {
                    dense(c, r)
                } else {
                    fixture(c, r)
                },
            )
            .unwrap();
        }
        [mode, file, dir] if mode == "render" => {
            let dir = Path::new(dir);
            fs::create_dir_all(dir).unwrap();
            assert!(fs::metadata(file).unwrap().len() <= engine::MAX as u64);
            let input = fs::read(file).unwrap();
            let v = decode(&input).unwrap();
            let (w, h) = (v.meta[0] as usize * CW, v.meta[1] as usize * CH);
            let mut p = native::Painter::new(w, h);
            let start = Instant::now();
            draw(&mut p, &v, None, None);
            let cold = start.elapsed().as_nanos();
            let base = p.rgb();
            ppm(&dir.join("native.ppm"), w, h, &base);
            let selrow = 1.min(v.meta[1] - 1);
            let sel = Some((selrow, 0, 16.min(v.meta[0])));
            let mut samples = fs::File::create(dir.join("samples.csv")).unwrap();
            writeln!(
                samples,
                "sample,decode_ns,full_draw_ns,selected_row_draw_ns"
            )
            .unwrap();
            for i in 0..101 {
                let t = Instant::now();
                let next = decode(&input).unwrap();
                let decode_ns = t.elapsed().as_nanos();
                let t = Instant::now();
                draw(&mut p, &next, None, None);
                let full = t.elapsed().as_nanos();
                let t = Instant::now();
                draw(&mut p, &next, sel, Some(selrow));
                let dirty = t.elapsed().as_nanos();
                writeln!(samples, "{i},{decode_ns},{full},{dirty}").unwrap();
            }
            let selected = p.rgb();
            let pixels = base
                .chunks_exact(3)
                .zip(selected.chunks_exact(3))
                .filter(|(a, b)| a != b)
                .count();
            assert!(pixels > 0, "selection had no pixel effect");
            draw(&mut p, &v, sel, None);
            assert_eq!(selected, p.rgb(), "dirty row disagrees with full redraw");
            draw(&mut p, &v, None, Some(selrow));
            assert_eq!(base, p.rgb(), "deselected row left stale pixels");
            let mut inspect = fs::File::create(dir.join("inspection.txt")).unwrap();
            writeln!(inspect,"backend={}\ngeometry={:?}\ninput_bytes={}\nwidth_px={w} height_px={h} selection_changed_pixels={pixels}\ncold_draw_ns={cold}\ndirty_full_equal=true deselect_restores_exact_bytes=true",native::NAME,v.meta,input.len()).unwrap();
            for (text, font, missing) in p.audit() {
                writeln!(inspect, "text={text:?}\tfont={font}\tmissing={missing}").unwrap();
            }
            println!(
                "{} {}x{} → {}x{} pixels; {} native samples",
                native::NAME,
                v.meta[0],
                v.meta[1],
                w,
                h,
                101
            );
        }
        _ => panic!("(fixture|dense) FILE COLS ROWS | render VIEWPORT OUTPUT_DIR | widths"),
    }
}

#[cfg(test)]
mod checks {
    use super::*;
    #[test]
    fn invalid_utf8_cursor_or_incomplete_view_never_reaches_the_painter() {
        let good = fixture(24, 5);
        for cut in [0, 17, 18, 25, good.len() - 1] {
            assert!(decode(&good[..cut]).is_err());
        }
        let mut bad = good.clone();
        bad[4..6].copy_from_slice(&24u16.to_le_bytes());
        assert_eq!(decode(&bad), Err("invalid cursor"));
        let mut bad = good.clone();
        let offset = bad.windows(3).position(|b| b == [1, b'A', 0]).unwrap();
        bad[offset + 1] = 255;
        assert!(decode(&bad).is_err());
        assert!(decode(&good).is_ok());
    }
}
