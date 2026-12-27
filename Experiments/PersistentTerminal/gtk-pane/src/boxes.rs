//! Lines and blocks, U+2500 to U+259F, drawn to the edges of their cell.
//! Fonts leave a pixel here and there, which shows as gaps in every border.
use gtk::cairo::Context;

/// The arms of U+2500 to U+257F, up, right, down and left. 1 is light, 2 is
/// heavy and 3 is double. 0000 is drawn in another way.
#[rustfmt::skip]
const ARMS: [u16; 128] = [
    0x0101, 0x0202, 0x1010, 0x2020, 0, 0, 0, 0, 0, 0, 0, 0, 0x0110, 0x0210, 0x0120, 0x0220,
    0x0011, 0x0012, 0x0021, 0x0022, 0x1100, 0x1200, 0x2100, 0x2200,
    0x1001, 0x1002, 0x2001, 0x2002, 0x1110, 0x1210, 0x2110, 0x1120,
    0x2120, 0x2210, 0x1220, 0x2220, 0x1011, 0x1012, 0x2011, 0x1021,
    0x2021, 0x2012, 0x1022, 0x2022, 0x0111, 0x0112, 0x0211, 0x0212,
    0x0121, 0x0122, 0x0221, 0x0222, 0x1101, 0x1102, 0x1201, 0x1202,
    0x2101, 0x2102, 0x2201, 0x2202, 0x1111, 0x1112, 0x1211, 0x1212,
    0x2111, 0x1121, 0x2121, 0x2112, 0x2211, 0x1122, 0x1221, 0x2212,
    0x1222, 0x2122, 0x2221, 0x2222, 0, 0, 0, 0,
    0x0303, 0x3030, 0x0310, 0x0130, 0x0330, 0x0013, 0x0031, 0x0033,
    0x1300, 0x3100, 0x3300, 0x1003, 0x3001, 0x3003, 0x1310, 0x3130,
    0x3330, 0x1013, 0x3031, 0x3033, 0x0313, 0x0131, 0x0333, 0x1303,
    0x3101, 0x3303, 0x1313, 0x3131, 0x3333, 0, 0, 0,
    0, 0, 0, 0, 0x0001, 0x1000, 0x0100, 0x0010,
    0x0002, 0x2000, 0x0200, 0x0020, 0x0201, 0x1020, 0x0102, 0x2010,
];

pub(super) const KNOWN: fn(char) -> bool = |c| ('\u{2500}'..='\u{259f}').contains(&c);

/// Draw `text` in the cell at `x`, `y`, in the color that is set. False if it
/// is not a line or a block.
pub(super) fn draw(cr: &Context, text: &str, (x, y, w, h): (f64, f64, f64, f64)) -> bool {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return false;
    };
    if !KNOWN(c) {
        return false;
    }
    let _ = cr.save();
    cr.translate(x, y);
    let code = c as u32;
    match code {
        0x2580.. => block(cr, code, w, h),
        _ => match ARMS[(code - 0x2500) as usize] {
            0 => special(cr, code, w, h),
            arms => lines(cr, arms, w, h),
        },
    }
    let _ = cr.restore();
    true
}

/// Fill from one point to the opposite one.
fn fill(cr: &Context, left: f64, top: f64, right: f64, bottom: f64) {
    cr.rectangle(left, top, right - left, bottom - top);
    let _ = cr.fill();
}

/// As thick as VTE draws them.
fn light(w: f64) -> f64 {
    ((w + 2.) / 5.).floor().max(1.)
}

/// The first pixel of a line of this thickness through the middle.
fn middle(size: f64, thick: f64) -> f64 {
    ((size - thick) / 2.).floor()
}

fn lines(cr: &Context, arms: u16, w: f64, h: f64) {
    let thin = light(w);
    let arms = [12, 8, 4, 0].map(|shift| (arms >> shift) & 15);
    for (side, &arm) in arms.iter().enumerate() {
        if arm == 0 {
            continue;
        }
        // Measured along the arm from its own edge, and across it from the
        // left or the top.
        let upright = side % 2 == 0;
        let far = side == 1 || side == 2;
        let (length, across) = if upright { (h, w) } else { (w, h) };
        let (before, after) = (arms[(side + 3) % 4], arms[(side + 1) % 4]);
        // The arms that start to the left of or above this one, and opposite.
        let (first, second) = if far == upright {
            (after, before)
        } else {
            (before, after)
        };
        let opposite = arms[(side + 2) % 4];
        let bar = |from: f64, thick: f64, reach: f64| {
            let (start, end) = if far {
                (length - reach, length)
            } else {
                (0., reach)
            };
            if upright {
                fill(cr, from, start, from + thick, end);
            } else {
                fill(cr, start, from, end, from + thick);
            }
        };
        // How far to go to cover a line of this thickness, `rail` away from
        // the middle: negative is nearer to the edge the arm comes from.
        let reach = |thick: f64, rail: f64| {
            let start = middle(length, thick);
            if far {
                length - start + rail
            } else {
                start + thick + rail
            }
        };
        let rail = 2. * thin;
        let widest = before.max(after);
        if arm == 3 {
            let start = middle(across, thin);
            for (offset, beside, other) in [(-rail / 2., first, second), (rail / 2., second, first)]
            {
                let end = match (beside, other) {
                    (3, _) => reach(thin, -rail / 2.),
                    (_, 3) => reach(thin, rail / 2.),
                    _ => reach(thin, 0.),
                };
                bar(start + offset, thin, end);
            }
        } else {
            let thick = f64::from(arm) * thin;
            let end = match (widest, before == after) {
                (3, true) if opposite == 0 => reach(thin, -rail / 2.),
                (3, false) => reach(thin, rail / 2.),
                (3, true) => reach(thin, 0.),
                (n, _) => reach(f64::from(n.max(1)) * thin, 0.),
            };
            bar(middle(across, thick), thick, end);
        }
    }
}

/// Dashes, round corners and diagonals.
fn special(cr: &Context, code: u32, w: f64, h: f64) {
    // Only these could reach into the next cell.
    cr.rectangle(0., 0., w, h);
    cr.clip();
    let thin = light(w);
    let (left, top) = (middle(w, thin), middle(h, thin));
    let (x, y) = (left + thin / 2., top + thin / 2.);
    cr.set_line_width(thin);
    match code {
        0x2571..=0x2573 => {
            if code != 0x2572 {
                cr.move_to(0., h);
                cr.line_to(w, 0.);
            }
            if code != 0x2571 {
                cr.move_to(0., 0.);
                cr.line_to(w, h);
            }
            let _ = cr.stroke();
        }
        0x256d..=0x2570 => {
            let across = if code == 0x256d || code == 0x2570 {
                w
            } else {
                0.
            };
            let down = if code <= 0x256e { h } else { 0. };
            let round = x.min(y);
            let (dx, dy) = (round * (across - x).signum(), round * (down - y).signum());
            cr.move_to(x, down);
            cr.line_to(x, y + dy);
            // A quarter of a circle.
            let k = 1. - 0.5523;
            cr.curve_to(x, y + dy * k, x + dx * k, y, x + dx, y);
            cr.line_to(across, y);
            let _ = cr.stroke();
        }
        _ => {
            let count = match code {
                0x2504..=0x2507 => 3,
                0x2508..=0x250b => 4,
                _ => 2,
            };
            let thick = thin * f64::from(1 + code % 2);
            let upright = code % 4 >= 2;
            let (length, across) = if upright { (h, w) } else { (w, h) };
            let from = middle(across, thick);
            for i in 0..count {
                let at = |i: u32| (length * f64::from(i) / f64::from(count)).round();
                let end =
                    (at(i + 1) - (length / f64::from(count) / 3.).round().max(1.)).max(at(i) + 1.);
                if upright {
                    fill(cr, from, at(i), from + thick, end);
                } else {
                    fill(cr, at(i), from, end, from + thick);
                }
            }
        }
    }
}

fn block(cr: &Context, code: u32, w: f64, h: f64) {
    let part = |size: f64, eighths: u32| (size * f64::from(eighths) / 8.).round();
    let (cx, cy) = (part(w, 4), part(h, 4));
    match code {
        0x2580 => fill(cr, 0., 0., w, cy),
        // Lower one eighth to the full block.
        0x2581..=0x2588 => fill(cr, 0., part(h, 0x2588 - code).min(h - 1.), w, h),
        // Left seven eighths to one eighth.
        0x2589..=0x258f => fill(cr, 0., 0., part(w, 0x2590 - code).max(1.), h),
        0x2590 => fill(cr, cx, 0., w, h),
        0x2591..=0x2593 => {
            cr.rectangle(0., 0., w, h);
            cr.clip();
            let _ = cr.paint_with_alpha(f64::from(code - 0x2590) / 4.);
        }
        0x2594 => fill(cr, 0., 0., w, part(h, 1).max(1.)),
        0x2595 => fill(cr, w - part(w, 1).max(1.), 0., w, h),
        _ => {
            // Upper left, upper right, lower left and lower right.
            let quarters = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(code - 0x2596) as usize];
            for (bit, left, top, right, bottom) in [
                (1, 0., 0., cx, cy),
                (2, cx, 0., w, cy),
                (4, 0., cy, cx, h),
                (8, cx, cy, w, h),
            ] {
                if quarters & bit != 0 {
                    fill(cr, left, top, right, bottom);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::cairo::{Format, ImageSurface};

    /// Which pixels a character covers, by row.
    fn ink(c: char, w: usize, h: usize) -> Vec<Vec<bool>> {
        let mut image = ImageSurface::create(Format::Rgb24, w as i32, h as i32).unwrap();
        let cr = Context::new(&image).unwrap();
        cr.set_source_rgb(1., 1., 1.);
        assert!(draw(&cr, &c.to_string(), (0., 0., w as f64, h as f64)));
        drop(cr);
        let stride = image.stride() as usize;
        let data = image.data().unwrap();
        (0..h)
            .map(|y| (0..w).map(|x| data[y * stride + x * 4] > 0).collect())
            .collect()
    }

    const CELLS: [(usize, usize); 5] = [(7, 13), (10, 22), (11, 22), (12, 36), (24, 47)];

    #[test]
    fn the_table_has_each_combination_once_and_in_its_place() {
        let mut all: Vec<_> = ARMS.into_iter().filter(|arms| *arms > 0).collect();
        assert_eq!(all.len(), 109);
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 109);
        for (c, arms) in "│━┌┓└┛├┥┯╀╋═║╔╝╠╪╫╬╴╹╼╽╿".chars().zip([
            0x1010, 0x0202, 0x0110, 0x0022, 0x1100, 0x2002, 0x1110, 0x1012, 0x0212, 0x2111, 0x2222,
            0x0303, 0x3030, 0x0330, 0x3003, 0x3330, 0x1313, 0x3131, 0x3333, 0x0001, 0x2000, 0x0201,
            0x1020, 0x2010,
        ]) {
            assert_eq!(ARMS[c as usize - 0x2500], arms, "{c}");
        }
    }

    #[test]
    fn every_line_meets_the_same_line_in_the_next_cell() {
        for (w, h) in CELLS {
            let mut edges = std::collections::HashMap::new();
            for (i, arms) in ARMS.into_iter().enumerate().filter(|(_, arms)| *arms > 0) {
                let c = char::from_u32(0x2500 + i as u32).unwrap();
                let ink = ink(c, w, h);
                let column = |x: usize| ink.iter().map(|row| row[x]).collect::<Vec<_>>();
                let sides = [ink[0].clone(), column(w - 1), ink[h - 1].clone(), column(0)];
                for (side, edge) in sides.into_iter().enumerate() {
                    let arm = arms >> (12 - 4 * side) & 15;
                    let covered = edge.iter().filter(|&&on| on).count();
                    assert_eq!(covered > 0, arm > 0, "{c} side {side} in {w}×{h}");
                    // Up must continue down, and left must continue right.
                    let known = edges.entry((side % 2, arm)).or_insert_with(|| edge.clone());
                    assert_eq!(*known, edge, "{c} side {side} in {w}×{h}");
                }
            }
        }
    }

    #[test]
    fn a_line_is_in_one_piece() {
        for (w, h) in CELLS {
            for (i, arms) in ARMS.into_iter().enumerate().filter(|(_, arms)| *arms > 0) {
                let c = char::from_u32(0x2500 + i as u32).unwrap();
                let ink = ink(c, w, h);
                let mut seen = vec![vec![false; w]; h];
                let mut pieces = 0;
                for start in (0..w * h).map(|at| (at % w, at / w)) {
                    let mut todo = vec![start];
                    let mut found = false;
                    while let Some((x, y)) = todo.pop() {
                        if x >= w || y >= h || seen[y][x] || !ink[y][x] {
                            continue;
                        }
                        (seen[y][x], found) = (true, true);
                        todo.extend([(x + 1, y), (x, y + 1)]);
                        todo.extend([(x.wrapping_sub(1), y), (x, y.wrapping_sub(1))]);
                    }
                    pieces += usize::from(found);
                }
                // The two halves of a double line never touch by themselves.
                let expected = match arms {
                    0x0303 | 0x3030 | 0x0330 | 0x0033 | 0x3300 | 0x3003 => 2,
                    0x3330 | 0x3033 | 0x0333 | 0x3303 => 3,
                    0x3333 => 4,
                    0x3130 | 0x3031 | 0x0313 | 0x1303 => 2,
                    _ => 1,
                };
                assert_eq!(pieces, expected, "{c} in {w}×{h}");
            }
        }
    }

    #[test]
    fn blocks_fill_their_share_and_halves_make_a_whole() {
        for (w, h) in CELLS {
            let count = |c| ink(c, w, h).iter().flatten().filter(|&&on| on).count();
            assert_eq!(count('█'), w * h);
            for (a, b) in [('▀', '▄'), ('▌', '▐'), ('▚', '▞'), ('▙', '▝'), ('▛', '▗')]
            {
                let (first, second) = (ink(a, w, h), ink(b, w, h));
                let (first, second) = (first.iter().flatten(), second.iter().flatten());
                assert!(first.zip(second).all(|(a, b)| a != b), "{a}{b} in {w}×{h}");
            }
            for steps in ["▁▂▃▄▅▆▇█", "▏▎▍▌▋▊▉█"] {
                let sizes: Vec<_> = steps.chars().map(count).collect();
                assert!(sizes.is_sorted() && sizes[0] > 0, "{steps} in {w}×{h}");
            }
        }
        // Round corners, dashes, diagonals and shades leave something behind.
        for c in ('\u{2500}'..='\u{259f}').filter(|c| KNOWN(*c)) {
            assert!(ink(c, 10, 22).iter().flatten().any(|&on| on), "{c}");
        }
    }
}
