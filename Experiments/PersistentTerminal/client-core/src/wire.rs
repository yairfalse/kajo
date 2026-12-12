#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct View {
    pub meta: [u16; 10],
    pub rows: Vec<Vec<u8>>,
}
impl View {
    pub fn apply(&mut self, p: &[u8]) -> Result<(), &'static str> {
        if p.len() < 20 {
            return Err("metadata");
        }
        let mut m = [0; 10];
        for (i, c) in p[..20].chunks_exact(2).enumerate() {
            m[i] = u16::from_le_bytes(c.try_into().unwrap())
        }
        if m[2] >= m[0] || m[3] >= m[1] || m[4] > 1 || m[5] > 1 || m[6] > 1 || m[9] > 3 {
            return Err("cursor");
        }
        if !(1..=160).contains(&m[0]) || !(1..=60).contains(&m[1]) {
            return Err("dimensions");
        }
        // Validate the whole update before changing a previously usable view.
        let mut data = &p[20..];
        let mut updates = Vec::new();
        let mut seen = [false; 60];
        while !data.is_empty() {
            if data.len() < 6 {
                return Err("row header");
            }
            let y = u16::from_le_bytes(data[..2].try_into().unwrap()) as usize;
            let n = u32::from_le_bytes(data[2..6].try_into().unwrap()) as usize;
            if y >= m[1] as usize || seen[y] || n > data.len() - 6 {
                return Err("row bounds or duplicate");
            }
            seen[y] = true;
            let row = &data[6..6 + n];
            read_cells(row, m[0], |_, _, _, _, _, _| {})?;
            updates.push((y, row));
            data = &data[6 + n..];
        }
        if self.meta[..2] != m[..2] && !seen[..m[1] as usize].iter().all(|&x| x) {
            return Err("incomplete geometry change");
        }
        self.meta = m;
        self.rows.resize(m[1] as usize, Vec::new());
        for (y, r) in updates {
            self.rows[y] = r.to_vec()
        }
        Ok(())
    }
}
pub fn delta(m: [u16; 10], rows: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut p = Vec::new();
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
