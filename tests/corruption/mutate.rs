//! Seeded damage shared by both corruption tests. Fixed fixtures replay from a seed;
//! generated vaults also need the retained failed folder.
#![allow(dead_code)]
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::mpsc,
    thread,
    time::Duration,
};

pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    pub fn word(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.word() % n.max(1) as u64) as usize
    }
    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.word() as u8).collect()
    }
}

/// One seed per round and file name. Generated vault names can change between runs.
pub fn seed(round: u64, name: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64 ^ round.wrapping_mul(0x9e3779b97f4a7c15);
    for b in name.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    h
}

/// How much damage to try. `just test` runs `Quick`: one seed, few cases. `just corrupt`
/// sets FUZZ_ROUNDS and runs `Few` (encrypted, each open pays for Argon2) or `Many`.
#[derive(Clone, Copy, PartialEq)]
pub enum Size {
    Quick,
    Few,
    Many,
}
/// The seeds to run, and whether this is the long run.
pub fn rounds() -> (u64, bool) {
    match std::env::var("FUZZ_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        Some(n) => (n, true),
        None => (1, false),
    }
}
pub fn size(long: bool, encrypted: bool) -> Size {
    match (long, encrypted) {
        (false, _) => Size::Quick,
        (true, true) => Size::Few,
        (true, false) => Size::Many,
    }
}

/// Damage to one file: a name for the replay line and the new content (`None` deletes it).
pub fn mutations(bytes: &[u8], rng: &mut Rng, size: Size) -> Vec<(String, Option<Vec<u8>>)> {
    let len = bytes.len();
    let many = size == Size::Many;
    let mut out: Vec<(String, Option<Vec<u8>>)> = vec![
        ("delete".into(), None),
        ("half".into(), Some(bytes[..len / 2].to_vec())),
    ];
    if size != Size::Quick {
        out.push(("empty".into(), Some(vec![])));
    }
    if len > 0 {
        if size != Size::Quick {
            out.push(("minus-one".into(), Some(bytes[..len - 1].to_vec())));
        }
        for _ in 0..match size {
            Size::Quick => 1,
            Size::Few => 2,
            Size::Many => 6,
        } {
            let (i, bit) = (rng.below(len), rng.below(8));
            let mut b = bytes.to_vec();
            b[i] ^= 1 << bit;
            out.push((format!("flip byte {i} bit {bit}"), Some(b)));
        }
        let start = rng.below(len);
        let n = (1 + rng.below(64)).min(len - start);
        if size != Size::Quick {
            let mut b = bytes.to_vec();
            b[start..start + n].copy_from_slice(&rng.bytes(n));
            out.push((format!("random {n} bytes at {start}"), Some(b)));
        }
        if many {
            let mut b = bytes.to_vec();
            b[start..start + n].fill(0);
            out.push((format!("zero {n} bytes at {start}"), Some(b)));
            let mut b = bytes.to_vec();
            b[start] = 0xff;
            out.push((format!("0xff at {start}"), Some(b)));
        }
    }
    let n = 1 + rng.below(4096);
    let mut b = bytes.to_vec();
    b.extend(rng.bytes(n));
    out.push((format!("append {n} bytes"), Some(b)));
    out
}

/// Run `run` the way an app would, on a thread with a normal stack, and fail with
/// the case name if it panics or does not finish. Stack overflow aborts the whole test.
pub fn guarded<T: Send + 'static>(case: &str, run: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let _ = tx.send(catch_unwind(AssertUnwindSafe(run)));
        })
        .unwrap();
    match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(Ok(value)) => value,
        Ok(Err(_)) => panic!("panic: {case}"),
        Err(_) => panic!("no answer in 20 s: {case}"),
    }
}
