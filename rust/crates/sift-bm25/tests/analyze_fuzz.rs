#![forbid(unsafe_code)]
//! BM25 analyzer invariant fuzz test (replaces `tools/analyze/harness.c` `fuzz`).
//! Env: `SIFT_ANALYZE_ITERS` (default `1000`), `SIFT_ANALYZE_SEED` (default `1`).

use sift_abi::hash::splitmix64_next;
use sift_bm25::analyze::{Analyzer, AnalyzerConfig, Stemmer};
use sift_bm25::{SIFT_MAX_DL, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF};

const MAXLEN: usize = 4096;
const POOL: &[(u32, u32)] = &[
    (b'a' as u32, b'z' as u32),
    (b'A' as u32, b'Z' as u32),
    (b'0' as u32, b'9' as u32),
    (b' ' as u32, b'/' as u32),
    (0xC0, 0x17F),
    (0x370, 0x3FF),
    (0x400, 0x4FF),
    (0x300, 0x36F),
    (0x4E00, 0x4E40),
    (0x3040, 0x30FF),
    (0xAC00, 0xAC20),
    (0x0E00, 0x0E5B),
    (0x0900, 0x097F),
    (0x1F300, 0x1F64F),
    (0x1F1E6, 0x1F1FF),
    (0x1F3FB, 0x1F3FF),
    (0x200B, 0x200F),
    (0xFE00, 0xFE0F),
    (0xAD, 0xAD),
    (0xFB00, 0xFB06),
    (0xFF01, 0xFF5E),
    (0x1D400, 0x1D4FF),
    (0x0590, 0x06FF),
    (0x2190, 0x27BF),
    (0, 0x10FFFF),
];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        ((splitmix64_next(&mut self.0) >> 33) as u32) % n
    }
}

fn push_cp(out: &mut Vec<u8>, cp: u32) {
    let mut tmp = [0u8; 4];
    if let Some(ch) = char::from_u32(cp) {
        out.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
    }
}

fn gen_text(rng: &mut Rng, out: &mut Vec<u8>, max: usize) {
    out.clear();
    let target = rng.below(max as u32) as usize;
    while out.len() + 8 < target {
        let k = rng.below((POOL.len() + 3) as u32) as usize;
        if k == POOL.len() {
            out.push((0x80 + rng.below(0x80)) as u8);
        } else if k == POOL.len() + 1 {
            let run = rng.below(300) as usize;
            for _ in 0..run {
                if out.len() + 8 >= target {
                    break;
                }
                let cp = if rng.below(3) != 0 { b'a' as u32 + rng.below(26) } else { 0xE9 };
                push_cp(out, cp);
            }
        } else if k == POOL.len() + 2 {
            out.push(b' ');
        } else {
            let (lo, hi) = POOL[k];
            let mut cp = lo + rng.below(hi - lo + 1);
            if cp == 0 || (0xD800..=0xDFFF).contains(&cp) {
                cp = b'x' as u32;
            }
            push_cp(out, cp);
        }
    }
}

fn self_analyzes(a: &Analyzer, tok: &[u8]) -> bool {
    if tok.len() > 19 && &tok[tok.len() - 19..tok.len() - 16] == b"\xEF\xBF\xBF" {
        return true;
    }
    let r = a.analyze_tokens(tok);
    r.len() == 1 && r[0].term == tok
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

#[test]
fn analyze_fuzz() {
    let iters = env_u64("SIFT_ANALYZE_ITERS", 1000);
    let seed = env_u64("SIFT_ANALYZE_SEED", 1);
    let mut rng = Rng(seed);

    let analyzers: Vec<Analyzer> = (0..16)
        .map(|idx| {
            let utf8 = (idx & 8) == 0;
            let case_fold = (idx & 1) != 0;
            let accent_fold = (idx & 2) != 0;
            let stemmer = if (idx & 4) != 0 { Stemmer::En } else { Stemmer::None };
            Analyzer::with_encoding(AnalyzerConfig::new(case_fold, accent_fold, stemmer), utf8)
        })
        .collect();

    let mut a_buf = Vec::with_capacity(MAXLEN);
    let mut b_buf = Vec::with_capacity(MAXLEN);
    let mut joined = Vec::with_capacity(2 * MAXLEN + 1);

    for it in 0..iters {
        gen_text(&mut rng, &mut a_buf, MAXLEN);
        let e = rng.below(2) as usize;
        let m = rng.below(4) as usize;
        let s = rng.below(2) as usize;
        let an = &analyzers[(e << 3) | (s << 2) | m];

        let toks = an.analyze_tokens(&a_buf);
        for (i, tok) in toks.iter().enumerate() {
            assert!(!tok.term.is_empty() && tok.term.len() <= SIFT_MAX_TERM_BYTES, "seed {seed} iter {it}");
            assert_eq!(tok.pos, i as u32, "seed {seed} iter {it}");
            assert!(tok.start < tok.end && tok.end <= a_buf.len(), "seed {seed} iter {it}");
            if i > 0 {
                assert!(tok.start >= toks[i - 1].end, "seed {seed} iter {it}");
            }
            if e == 0 {
                assert!(std::str::from_utf8(&tok.term).is_ok(), "invalid UTF-8 token at seed {seed} iter {it}");
            }
            assert!(self_analyzes(an, &tok.term), "token not idempotent at seed {seed} iter {it}");
        }

        let (bag, dl) = an.analyze_doc(&a_buf);
        assert_eq!(u64::from(dl), (toks.len() as u64).min(u64::from(SIFT_MAX_DL)), "seed {seed} iter {it}");
        let mut total = 0usize;
        for (i, entry) in bag.iter().enumerate() {
            if i > 0 {
                let prev = &bag[i - 1];
                assert!(
                    prev.hash < entry.hash || (prev.hash == entry.hash && prev.term != entry.term),
                    "bag order at seed {seed} iter {it}"
                );
            }
            let cnt = toks.iter().filter(|t| t.term == entry.term).count();
            assert!(cnt > 0 && u32::from(entry.tf) == (cnt as u32).min(u32::from(SIFT_MAX_TF)));
            total += cnt;
        }
        assert_eq!(total, toks.len(), "bag total at seed {seed} iter {it}");

        gen_text(&mut rng, &mut b_buf, MAXLEN - 1);
        joined.clear();
        joined.extend_from_slice(&a_buf);
        joined.push(b' ');
        joined.extend_from_slice(&b_buf);
        let tc = an.analyze_tokens(&joined);
        let tb = an.analyze_tokens(&b_buf);
        assert_eq!(tc.len(), toks.len() + tb.len(), "concat len at seed {seed} iter {it}");
        for (left, full) in toks.iter().zip(&tc) {
            assert_eq!((full.term.as_slice(), full.end), (left.term.as_slice(), left.end));
        }
        for (right, full) in tb.iter().zip(&tc[toks.len()..]) {
            assert_eq!(
                (full.term.as_slice(), full.start, full.pos),
                (right.term.as_slice(), right.start + a_buf.len() + 1, right.pos + toks.len() as u32)
            );
        }
    }
    println!("fuzz: {iters} iterations ok");
}
