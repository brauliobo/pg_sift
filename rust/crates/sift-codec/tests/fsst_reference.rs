//! Port of `test/unit/col/fsst.c`: verifies `FsstTable` matches a reference
//! greedy-longest-match coder over random overlapping tables (including NUL and
//! 0xFF bytes and all 255 symbols) and that trained tables round-trip.

use sift_codec::fsst::{FSST_ESCAPE, FSST_MAX_SYMBOLS, FSST_SYMBOL_BYTES, FsstTable};

const ROUNDS: usize = 400;
const STRS: usize = 200;
const MAXLEN: usize = 40;
const ALPHABET: [u8; 5] = [b'a', b'b', b'c', 0, 0xFF];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }

    fn draw(&mut self) -> u8 {
        ALPHABET[self.below(ALPHABET.len())]
    }
}

fn ref_longest(t: &FsstTable, s: &[u8]) -> Option<(u8, usize)> {
    let mut best: Option<(u8, usize)> = None;
    for c in 0..t.nsym() {
        let sym = t.symbol(c as u8).unwrap();
        if s.starts_with(sym) && best.is_none_or(|(_, blen)| sym.len() > blen) {
            best = Some((c as u8, sym.len()));
        }
    }
    best
}

fn ref_encode(t: &FsstTable, s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s;
    while let Some(&b0) = rest.first() {
        if let Some((code, len)) = ref_longest(t, rest) {
            out.push(code);
            rest = &rest[len..];
        } else {
            out.push(FSST_ESCAPE);
            out.push(b0);
            rest = &rest[1..];
        }
    }
    out
}

fn random_table(r: &mut Rng, nsym: usize) -> FsstTable {
    let mut blob = vec![0u8; 4 + FSST_MAX_SYMBOLS * 9 + 8];
    blob[..4].copy_from_slice(&(nsym as u32).to_le_bytes());
    let mut at = 4 + nsym;
    for c in 0..nsym {
        let max_l = if r.below(2) != 0 { 3 } else { FSST_SYMBOL_BYTES };
        let l = 1 + r.below(max_l);
        blob[4 + c] = l as u8;
        for _ in 0..l {
            blob[at] = r.draw();
            at += 1;
        }
    }
    let padded = (at + 7) & !7;
    let (t, consumed) = FsstTable::try_read_table(&blob[..padded]).unwrap();
    assert_eq!(consumed, padded);
    t
}

#[test]
fn fsst_encode_matches_reference_over_overlapping_tables() {
    let mut r = Rng(0xF557);
    let mut enc = Vec::new();
    let mut s = Vec::with_capacity(MAXLEN);
    for round in 0..ROUNDS {
        let nsym = if round % 4 == 0 { FSST_MAX_SYMBOLS } else { r.below(FSST_MAX_SYMBOLS + 1) };
        let t = random_table(&mut r, nsym);
        for _ in 0..STRS {
            let len = r.below(MAXLEN + 1);
            s.clear();
            for _ in 0..len {
                s.push(r.draw());
            }
            enc.clear();
            let g = t.encode(&s, &mut enc);
            let want = ref_encode(&t, &s);
            assert_eq!(g, enc.len());
            assert_eq!(enc, want, "round {round} len {len}");
        }
    }
}

#[test]
fn fsst_trained_table_round_trips() {
    let mut r = Rng(0xF558);
    let owned: Vec<Vec<u8>> = (0..STRS)
        .map(|_| {
            let len = r.below(MAXLEN + 1);
            (0..len).map(|_| r.draw()).collect()
        })
        .collect();
    let refs: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
    let (t, permille) = FsstTable::train(&refs);
    assert!(t.nsym() > 0 && permille < 1000, "nsym={} permille={permille}", t.nsym());
    let mut enc = Vec::new();
    let mut dec = Vec::new();
    for (k, s) in refs.iter().enumerate() {
        enc.clear();
        let l = t.encode(s, &mut enc);
        assert_eq!(enc, ref_encode(&t, s), "string {k}");
        dec.clear();
        let dl = t.decode(&enc[..l], &mut dec).unwrap();
        assert_eq!(dl, s.len(), "string {k}");
        assert_eq!(dec, *s, "string {k}");
    }
}

#[test]
fn fsst_empty_strings() {
    let samples: [&[u8]; 3] = [b"", b"a null pointer of no bytes codes to nothing", b""];
    let (t, _permille) = FsstTable::train(&samples);
    let mut enc = Vec::new();
    assert_eq!(t.encode(b"", &mut enc), 0);
    assert!(enc.is_empty());
}
