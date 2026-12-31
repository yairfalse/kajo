/// The largest grid the attachment protocol carries, as columns and rows.
/// Existing viewers refuse a larger one, so raising it needs negotiation.
pub const HOSTED_LIMIT: [u16; 2] = [160, 60];
/// The largest grid of a local execution, which no packet ever carries.
pub const LOCAL_LIMIT: [u16; 2] = [512, 256];

/// A set of grid rows, one bit for each row up to `LOCAL_LIMIT`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowSet([u64; LOCAL_LIMIT[1] as usize / 64]);
impl RowSet {
    /// Rows `0..n`.
    pub fn first(n: u16) -> Self {
        let mut set = Self::default();
        (0..n).for_each(|y| {
            set.insert(y);
        });
        set
    }
    /// Whether `y` was absent. `y` must be below the local row limit.
    pub fn insert(&mut self, y: u16) -> bool {
        let (word, bit) = (&mut self.0[usize::from(y / 64)], 1 << (y % 64));
        let absent = *word & bit == 0;
        *word |= bit;
        absent
    }
    pub fn union(&mut self, other: Self) {
        for (word, more) in self.0.iter_mut().zip(other.0) {
            *word |= more;
        }
    }
    pub fn iter(self) -> impl Iterator<Item = usize> {
        self.0.into_iter().enumerate().flat_map(|(i, mut word)| {
            std::iter::from_fn(move || {
                let y = (word != 0).then(|| i * 64 + word.trailing_zeros() as usize);
                word &= word.wrapping_sub(1);
                y
            })
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct View {
    pub meta: [u16; 10],
    pub rows: Vec<Vec<u8>>,
}
impl View {
    pub fn apply(&mut self, p: &[u8]) -> Result<(), &'static str> {
        self.apply_tracked(p).map(|_| ())
    }

    pub(crate) fn apply_tracked(&mut self, p: &[u8]) -> Result<RowSet, &'static str> {
        let (m, updates) = parts(p)?;
        self.commit(m, updates, HOSTED_LIMIT)
    }

    /// Apply in-memory rows without a packet round trip. The result names changed
    /// cell contents; a painter also needs to account for the cursor.
    pub fn apply_rows(
        &mut self,
        m: [u16; 10],
        rows: Vec<(u16, Vec<u8>)>,
    ) -> Result<RowSet, &'static str> {
        self.commit(m, rows, LOCAL_LIMIT)
    }

    // Both borrowed packet slices and owned local rows must pass the same
    // checks before touching a single byte of the last good viewport.
    fn commit<T: AsRef<[u8]> + Into<Vec<u8>>>(
        &mut self,
        m: [u16; 10],
        updates: Vec<(u16, T)>,
        limit: [u16; 2],
    ) -> Result<RowSet, &'static str> {
        if m[2] >= m[0] || m[3] >= m[1] || m[4] > 1 || m[5] > 1 || m[6] > 1 || m[9] > 3 {
            return Err("cursor");
        }
        if !(1..=limit[0]).contains(&m[0]) || !(1..=limit[1]).contains(&m[1]) {
            return Err("dimensions");
        }
        let reset = self.meta[..2] != m[..2];
        let mut seen = RowSet::default();
        for (y, r) in &updates {
            if *y >= m[1] || !seen.insert(*y) {
                return Err("row bounds or duplicate");
            }
            read_cells(r.as_ref(), m[0], |_, _, _, _, _, _| {})?;
        }
        if reset && updates.len() != usize::from(m[1]) {
            return Err("incomplete geometry change");
        }
        self.meta = m;
        self.rows.resize_with(m[1] as usize, Vec::new);
        let mut changed = RowSet::default();
        for (y, r) in updates {
            let old = &mut self.rows[usize::from(y)];
            if reset || old.as_slice() != r.as_ref() {
                *old = r.into();
                changed.insert(y);
            }
        }
        Ok(changed)
    }
}
/// The metadata and the rows of an update, as `delta` joins them.
#[allow(clippy::type_complexity)]
pub fn parts(p: &[u8]) -> Result<([u16; 10], Vec<(u16, &[u8])>), &'static str> {
    if p.len() < 20 {
        return Err("metadata");
    }
    let mut m = [0; 10];
    for (i, c) in p[..20].chunks_exact(2).enumerate() {
        m[i] = u16::from_le_bytes(c.try_into().unwrap())
    }
    let mut data = &p[20..];
    let mut rows = Vec::new();
    while !data.is_empty() {
        if data.len() < 6 {
            return Err("row header");
        }
        let y = u16::from_le_bytes(data[..2].try_into().unwrap());
        let n = u32::from_le_bytes(data[2..6].try_into().unwrap()) as usize;
        if rows.len() >= usize::from(HOSTED_LIMIT[1]) || n > data.len() - 6 {
            return Err("row bounds or duplicate");
        }
        rows.push((y, &data[6..6 + n]));
        data = &data[6 + n..];
    }
    Ok((m, rows))
}
pub fn delta(m: [u16; 10], rows: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut p = Vec::with_capacity(20 + rows.iter().map(|(_, r)| 6 + r.len()).sum::<usize>());
    for n in m {
        p.extend(n.to_le_bytes())
    }
    for (y, row) in rows {
        p.extend(y.to_le_bytes());
        p.extend((row.len() as u32).to_le_bytes());
        p.extend(row)
    }
    p
}

#[test]
fn local_and_packet_rows_reject_bad_bytes_without_partial_repaint() {
    let meta = [1, 2, 0, 0, 0, 1, 0, 0, 0, 0];
    let cell = |b| vec![0, 1, 0, 1, 0, b, 0, 0];
    let mut before = View::default();
    before
        .apply_rows(meta, vec![(0, cell(b'a')), (1, cell(b'b'))])
        .unwrap();
    let mut grid = before.clone();
    for b in 0..=u8::MAX {
        let rows = vec![(0, cell(b'c')), (1, cell(b))];
        let valid = (0x20..=0x7e).contains(&b);
        assert_eq!(grid.apply_rows(meta, rows.clone()).is_ok(), valid);
        if valid {
            assert_eq!(grid.rows[1], cell(b));
            grid = before.clone();
        }
        assert_eq!(grid, before);
        assert_eq!(grid.apply(&delta(meta, &rows)).is_ok(), valid);
        if valid {
            grid = before.clone();
        }
        assert_eq!(grid, before);
    }
}
pub fn read_cells<'a>(
    mut p: &'a [u8],
    cols: u16,
    mut cb: impl FnMut(u16, u8, u16, &'a str, Option<[u8; 3]>, Option<[u8; 3]>),
) -> Result<(), &'static str> {
    for x in 0..cols {
        let head = p.get(..5).ok_or("missing cell")?;
        let width = head[0];
        if width > 3 {
            return Err("invalid width");
        }
        let flags = u16::from_le_bytes([head[1], head[2]]);
        let n = u16::from_le_bytes([head[3], head[4]]) as usize;
        let rest = &p[5..];
        if n > 4096 || n > rest.len() {
            return Err("grapheme length");
        }
        // Most terminal cells contain one printable ASCII byte and two
        // absent colour tags. The two tag bytes are part of the match.
        if n == 1
            && let [0x20..=0x7e, 0, 0, tail @ ..] = rest
        {
            let glyph = std::str::from_utf8(&rest[..1]).map_err(|_| "invalid text")?;
            cb(x, width, flags, glyph, None, None);
            p = tail;
            continue;
        }
        let s = std::str::from_utf8(&rest[..n]).map_err(|_| "invalid text")?;
        p = &rest[n..];
        let mut colors = [None, None];
        for c in &mut colors {
            let (&tag, rest) = p.split_first().ok_or("color tag")?;
            p = rest;
            match tag {
                0 => {}
                1 if p.len() >= 3 => {
                    *c = Some(p[..3].try_into().unwrap());
                    p = &p[3..]
                }
                _ => return Err("color"),
            }
        }
        if s.chars().any(char::is_control) {
            return Err("control character in display cell");
        }
        cb(x, width, flags, s, colors[0], colors[1]);
    }
    if p.is_empty() {
        Ok(())
    } else {
        Err("excess cell bytes")
    }
}

#[test]
fn a_row_set_reaches_every_local_row_in_order() {
    let rows = [0, 59, 60, 63, 64, 127, 128, 255];
    let mut set = RowSet::default();
    for y in rows.into_iter().rev() {
        assert!(set.insert(y));
        assert!(!set.insert(y));
    }
    assert!(set.iter().eq(rows.map(usize::from)));
    for n in [0, 1, 63, 64, 65, LOCAL_LIMIT[1]] {
        assert!(RowSet::first(n).iter().eq(0..usize::from(n)));
    }
    set.union(RowSet::first(3));
    assert!(set.iter().take(4).eq([0, 1, 2, 59]));
}

#[test]
fn only_local_rows_may_exceed_the_hosted_grid() {
    let grid = |[cols, rows]: [u16; 2]| {
        let row = [0, 0, 0, 1, 0, b'a', 0, 0].repeat(cols.into());
        let meta = [cols, rows, 0, rows - 1, 0, 1, 0, 0, 0, 0];
        (
            meta,
            (0..rows).map(|y| (y, row.clone())).collect::<Vec<_>>(),
        )
    };
    let [cols, rows] = HOSTED_LIMIT;
    for (size, hosted) in [
        ([cols, rows], true),
        ([cols + 1, rows], false),
        ([cols, rows + 1], false),
        (LOCAL_LIMIT, false),
    ] {
        let (meta, cells) = grid(size);
        let mut view = View::default();
        assert_eq!(view.apply(&delta(meta, &cells)).is_ok(), hosted, "{size:?}");
        let mut view = View::default();
        let changed = view.apply_rows(meta, cells).unwrap();
        assert_eq!(changed, RowSet::first(size[1]));
        // One row far below the old limit is one changed row.
        let (last, mut row) = (size[1] - 1, view.rows[0].clone());
        row[5] = b'b';
        let changed = view.apply_rows(meta, vec![(last, row)]).unwrap();
        assert!(changed.iter().eq([usize::from(last)]));
    }
    for size in [[LOCAL_LIMIT[0] + 1, 1], [1, LOCAL_LIMIT[1] + 1]] {
        let (meta, cells) = grid(size);
        assert!(View::default().apply_rows(meta, cells).is_err());
    }
}
