pub(super) fn patch(base: &[u8], new: &[u8]) -> Vec<u8> {
    let prefix = base.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = base[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = Vec::new();
    size(&mut out, base.len());
    size(&mut out, new.len());
    copy(&mut out, 0, prefix);
    for chunk in new[prefix..new.len() - suffix].chunks(127) {
        out.push(chunk.len() as u8);
        out.extend(chunk);
    }
    copy(&mut out, base.len() - suffix, suffix);
    out
}

pub(super) mod lines {
    use super::{copy, size};
    use std::collections::HashMap;
    /// Git delta between two JSONL files: copy unchanged lines, insert the others.
    pub fn delta(base: &[u8], new: &[u8]) -> Vec<u8> {
        let mut lines = HashMap::new();
        let mut at = 0;
        for l in base.split_inclusive(|b| *b == b'\n') {
            if lines.len() == 100_000 {
                return super::patch(base, new);
            }
            lines.insert(l, at);
            at += l.len();
        }
        let mut out = vec![];
        size(&mut out, base.len());
        size(&mut out, new.len());
        let mut run: Option<(usize, usize)> = None;
        for l in new.split_inclusive(|b| *b == b'\n') {
            match (lines.get(l), &mut run) {
                (Some(&at), Some((s, n))) if *s + *n == at => *n += l.len(),
                (Some(&at), _) => {
                    if let Some((s, n)) = run.replace((at, l.len())) {
                        copy(&mut out, s, n)
                    }
                }
                (None, _) => {
                    if let Some((s, n)) = run.take() {
                        copy(&mut out, s, n)
                    }
                    for c in l.chunks(127) {
                        out.push(c.len() as u8);
                        out.extend(c);
                    }
                }
            }
        }
        if let Some((s, n)) = run {
            copy(&mut out, s, n)
        }
        out
    }
}

fn size(out: &mut Vec<u8>, mut n: usize) {
    while n > 127 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
fn copy(out: &mut Vec<u8>, mut at: usize, mut len: usize) {
    while len > 0 {
        let n = len.min(0xffff);
        let (at_bytes, n_bytes) = ((at as u32).to_le_bytes(), (n as u32).to_le_bytes());
        let head = out.len();
        out.push(128);
        for (i, b) in at_bytes.iter().chain(&n_bytes[..2]).enumerate() {
            if *b != 0 {
                out[head] |= 1 << i;
                out.push(*b);
            }
        }
        at += n;
        len -= n;
    }
}
