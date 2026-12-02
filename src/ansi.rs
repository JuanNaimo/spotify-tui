use std::io::{self, Write};

const PALETTE: [(u8, u8, u8); 16] = [
    (0, 0, 0),
    (205, 0, 0),
    (0, 205, 0),
    (205, 205, 0),
    (0, 0, 238),
    (205, 0, 205),
    (0, 205, 205),
    (229, 229, 229),
    (127, 127, 127),
    (255, 0, 0),
    (0, 255, 0),
    (255, 255, 0),
    (92, 92, 255),
    (255, 0, 255),
    (0, 255, 255),
    (255, 255, 255),
];
const MAX_PENDING: usize = 64;

pub struct AnsiDowngrade<W: Write> {
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> AnsiDowngrade<W> {
    pub fn new(inner: W) -> Self {
        Self { inner, pending: Vec::new() }
    }

    fn feed(&mut self, buf: &[u8], out: &mut Vec<u8>) {
        for &b in buf {
            if self.pending.is_empty() {
                if b == 0x1b {
                    self.pending.push(b);
                } else {
                    out.push(b);
                }
                continue;
            }
            self.pending.push(b);
            if self.pending.len() == 2 && b != b'[' {
                out.append(&mut self.pending);
            } else if self.pending.len() > 2 && (0x40..=0x7e).contains(&b) {
                if b == b'm' {
                    let params = String::from_utf8_lossy(&self.pending[2..self.pending.len() - 1]).to_string();
                    out.extend_from_slice(rewrite_sgr(&params).as_bytes());
                    self.pending.clear();
                } else {
                    out.append(&mut self.pending);
                }
            } else if self.pending.len() > MAX_PENDING {
                out.append(&mut self.pending);
            }
        }
    }
}

impl<W: Write> Write for AnsiDowngrade<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut out = Vec::with_capacity(buf.len());
        self.feed(buf, &mut out);
        self.inner.write_all(&out)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn rewrite_sgr(params: &str) -> String {
    let parts: Vec<&str> = if params.is_empty() { vec!["0"] } else { params.split(';').collect() };
    let mut codes: Vec<String> = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let p = parts[i];
        let n: u32 = p.parse().unwrap_or(0);
        match n {
            38 | 48 => {
                let color = match parts.get(i + 1).copied() {
                    Some("5") => {
                        let idx = parts.get(i + 2).and_then(|v| v.parse::<u8>().ok());
                        i += 3;
                        idx.map(indexed_rgb)
                    }
                    Some("2") => {
                        let c = |k: usize| parts.get(i + k).and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
                        let rgb = (c(2), c(3), c(4));
                        i += 5;
                        Some(rgb)
                    }
                    _ => {
                        i += 1;
                        None
                    }
                };
                if n == 38 {
                    if let Some(rgb) = color {
                        codes.push(fg_code(nearest(rgb)).to_string());
                    }
                }
                continue;
            }
            30 => codes.push("97".to_string()),
            1 | 2 => {}
            40..=49 | 100..=107 => {}
            _ => codes.push(p.to_string()),
        }
        i += 1;
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

fn indexed_rgb(idx: u8) -> (u8, u8, u8) {
    match idx {
        0..=15 => PALETTE[idx as usize],
        16..=231 => {
            let v = [0u8, 95, 135, 175, 215, 255];
            let i = idx - 16;
            (v[(i / 36) as usize], v[((i / 6) % 6) as usize], v[(i % 6) as usize])
        }
        _ => {
            let g = 8 + 10 * (idx - 232);
            (g, g, g)
        }
    }
}

pub fn nearest(rgb: (u8, u8, u8)) -> usize {
    let dist = |p: (u8, u8, u8)| {
        let d = |a: u8, b: u8| (a as i32 - b as i32).pow(2);
        d(rgb.0, p.0) + d(rgb.1, p.1) + d(rgb.2, p.2)
    };
    (0..16).min_by_key(|&i| dist(PALETTE[i])).unwrap_or(15)
}

fn fg_code(idx: usize) -> u32 {
    match idx {
        0 => 90,
        1..=7 => 30 + idx as u32,
        _ => 90 + idx as u32 - 8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(input: &[&[u8]]) -> Vec<u8> {
        let mut w = AnsiDowngrade::new(Vec::new());
        for chunk in input {
            w.write_all(chunk).unwrap();
        }
        w.inner
    }

    #[test]
    fn maps_named_indexed_and_rgb_colors_to_basic_16() {
        assert_eq!(rewrite_sgr("38;5;14"), "\x1b[96m");
        assert_eq!(rewrite_sgr("38;5;6"), "\x1b[36m");
        assert_eq!(rewrite_sgr("38;5;8"), "\x1b[90m");
        assert_eq!(rewrite_sgr("38;2;250;10;10"), "\x1b[91m");
        assert_eq!(rewrite_sgr("38;5;0"), "\x1b[90m");
        assert_eq!(rewrite_sgr("1;38;5;10"), "\x1b[92m");
        assert_eq!(rewrite_sgr("1"), "");
        assert_eq!(rewrite_sgr("0"), "\x1b[0m");
        assert_eq!(rewrite_sgr(""), "\x1b[0m");
    }

    #[test]
    fn drops_backgrounds_and_black_foreground() {
        assert_eq!(rewrite_sgr("48;5;11"), "");
        assert_eq!(rewrite_sgr("48;2;0;0;0"), "");
        assert_eq!(rewrite_sgr("49"), "");
        assert_eq!(rewrite_sgr("30"), "\x1b[97m");
    }

    #[test]
    fn handles_sequences_split_across_writes_and_leaves_others_alone() {
        let out = run(&[b"a\x1b[38;5", b";9mb\x1b[2;5Hc\x1b[48;5;1md"]);
        assert_eq!(out, b"a\x1b[91mb\x1b[2;5Hcd".to_vec());
    }
}
