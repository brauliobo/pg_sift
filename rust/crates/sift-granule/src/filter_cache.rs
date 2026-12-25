//! Dictionary and FSST predicate caches plus single-string predicate evaluator
//! (`SiftDictPredCache`, `SiftFsstPredCache`).

use std::collections::HashSet;

use sift_codec::FsstTable;
use sift_shred::{LikeNeedle, LikePattern, LikeVerdict, fold_ascii, has_high_byte};

use crate::bit_words;
use crate::cfilt::invert_slice;
use crate::filter::{ColOp, ColPred, PredVal};

/// Precomputed bitset of matching codes over a sorted string dictionary
/// (`SiftDictPredCache`).
#[derive(Clone, Debug)]
pub struct DictPredCache {
    pub dict_n: u32,
    pub n_matches: u32,
    pub n_maybe: u32,
    pub min_match: u32,
    pub max_match: u32,
    pub is_contiguous: bool,
    pub is_all: bool,
    pub bits: Vec<u64>,
    pub maybe_bits: Option<Vec<u64>>,
}

fn dict_lower(bytes: &[u8], off: &[u32], n: u32, target: &[u8]) -> u32 {
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let s = &bytes[off[mid as usize] as usize..off[mid as usize + 1] as usize];
        if s < target {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[inline]
fn verdict_of(b: bool) -> LikeVerdict {
    if b { LikeVerdict::Yes } else { LikeVerdict::No }
}

pub(crate) fn eval_str_pred_single(p: &ColPred, s: &[u8]) -> LikeVerdict {
    match p.op {
        ColOp::Eq => {
            if p.vals.first().and_then(PredVal::as_bytes) == Some(s) {
                LikeVerdict::Yes
            } else {
                LikeVerdict::No
            }
        }
        ColOp::Ne => {
            if p.vals.first().and_then(PredVal::as_bytes) != Some(s) {
                LikeVerdict::Yes
            } else {
                LikeVerdict::No
            }
        }
        ColOp::Lt => {
            if p.vals
                .first()
                .and_then(PredVal::as_bytes)
                .is_some_and(|v| s < v)
            {
                LikeVerdict::Yes
            } else {
                LikeVerdict::No
            }
        }
        ColOp::Le => {
            if p.vals
                .first()
                .and_then(PredVal::as_bytes)
                .is_some_and(|v| s <= v)
            {
                LikeVerdict::Yes
            } else {
                LikeVerdict::No
            }
        }
        ColOp::Gt => verdict_of(
            p.vals
                .first()
                .and_then(PredVal::as_bytes)
                .is_some_and(|v| s > v),
        ),
        ColOp::Ge => verdict_of(
            p.vals
                .first()
                .and_then(PredVal::as_bytes)
                .is_some_and(|v| s >= v),
        ),
        ColOp::In => verdict_of(p.vals.iter().any(|v| v.as_bytes() == Some(s))),
        ColOp::NotIn => verdict_of(p.vals.iter().all(|v| v.as_bytes() != Some(s))),
        ColOp::Prefix => verdict_of(
            p.vals
                .first()
                .and_then(PredVal::as_bytes)
                .is_some_and(|v| s.starts_with(v)),
        ),
        ColOp::Suffix => verdict_of(
            p.vals
                .first()
                .and_then(PredVal::as_bytes)
                .is_some_and(|v| s.ends_with(v)),
        ),
        ColOp::Contains | ColOp::NotContains => {
            let needle_bytes = p.vals.first().and_then(PredVal::as_bytes).unwrap_or(&[]);
            let found = LikeNeedle::new(needle_bytes, false).find(s).is_some();
            verdict_of(found == (p.op == ColOp::Contains))
        }
        ColOp::IContains => {
            let needle_bytes = p.vals.first().and_then(PredVal::as_bytes).unwrap_or(&[]);
            let nd = LikeNeedle::new(needle_bytes, true);
            if p.utf8_ic {
                nd.test(s)
            } else if nd.find(s).is_some() {
                LikeVerdict::Yes
            } else {
                LikeVerdict::No
            }
        }
        ColOp::Like | ColOp::ILike => {
            let pat_bytes = p.vals.first().and_then(PredVal::as_bytes).unwrap_or(&[]);
            let Ok(pat_str) = core::str::from_utf8(pat_bytes) else {
                return LikeVerdict::No;
            };
            let compiled = if p.op == ColOp::ILike {
                LikePattern::compile_ilike(pat_str)
            } else {
                LikePattern::compile_like(pat_str)
            };
            match compiled {
                Ok(pat) => {
                    if p.op == ColOp::ILike
                        && p.utf8_ic
                        && (has_high_byte(s) || has_high_byte(pat_bytes))
                    {
                        LikeVerdict::Maybe
                    } else if let Ok(text_str) = core::str::from_utf8(s)
                        && pat.matches(text_str)
                    {
                        LikeVerdict::Yes
                    } else {
                        LikeVerdict::No
                    }
                }
                Err(_) => LikeVerdict::No,
            }
        }
        ColOp::IEq | ColOp::IIn => {
            if p.utf8_ic && has_high_byte(s) {
                return LikeVerdict::Maybe;
            }
            let mut folded_s = vec![0u8; s.len()];
            let _ = fold_ascii(s, &mut folded_s);
            let mut any_maybe = false;
            for v in &p.vals {
                let Some(vb) = v.as_bytes() else {
                    continue;
                };
                if p.utf8_ic && has_high_byte(vb) {
                    any_maybe = true;
                    continue;
                }
                let mut folded_v = vec![0u8; vb.len()];
                let _ = fold_ascii(vb, &mut folded_v);
                if folded_s == folded_v {
                    return LikeVerdict::Yes;
                }
            }
            if any_maybe {
                LikeVerdict::Maybe
            } else {
                LikeVerdict::No
            }
        }
        _ => LikeVerdict::No,
    }
}

impl DictPredCache {
    /// Prepares a dictionary match cache over a sorted dictionary of `n` entries
    /// (`sift_dict_pred_prepare`).
    pub fn prepare(p: &ColPred, n: u32, off: &[u32], bytes: &[u8]) -> Self {
        let nw = bit_words((n as usize) + 1);
        let mut bits = vec![0u64; nw];
        let mut maybe_bits: Option<Vec<u64>> = None;

        let set_range = |b: &mut [u64], from: u32, to: u32| {
            for c in from..to {
                b[(c >> 6) as usize] |= 1u64 << (c & 63);
            }
        };

        match p.op {
            ColOp::Eq | ColOp::Ne | ColOp::In | ColOp::NotIn => {
                for v in &p.vals {
                    if let Some(vb) = v.as_bytes() {
                        let c = dict_lower(bytes, off, n, vb);
                        if c < n
                            && &bytes[off[c as usize] as usize..off[c as usize + 1] as usize] == vb
                        {
                            bits[(c >> 6) as usize] |= 1u64 << (c & 63);
                        }
                    }
                }
                if matches!(p.op, ColOp::Ne | ColOp::NotIn) {
                    invert_slice(&mut bits, n as usize);
                }
            }
            ColOp::Lt => {
                if let Some(vb) = p.vals.first().and_then(PredVal::as_bytes) {
                    set_range(&mut bits, 0, dict_lower(bytes, off, n, vb));
                }
            }
            ColOp::Ge => {
                if let Some(vb) = p.vals.first().and_then(PredVal::as_bytes) {
                    set_range(&mut bits, dict_lower(bytes, off, n, vb), n);
                }
            }
            ColOp::Le | ColOp::Gt => {
                if let Some(vb) = p.vals.first().and_then(PredVal::as_bytes) {
                    let mut c = dict_lower(bytes, off, n, vb);
                    if c < n && &bytes[off[c as usize] as usize..off[c as usize + 1] as usize] == vb
                    {
                        c += 1;
                    }
                    if p.op == ColOp::Le {
                        set_range(&mut bits, 0, c);
                    } else {
                        set_range(&mut bits, c, n);
                    }
                }
            }
            ColOp::Prefix => {
                if let Some(vb) = p.vals.first().and_then(PredVal::as_bytes) {
                    let from = dict_lower(bytes, off, n, vb);
                    let mut to = from;
                    while to < n
                        && bytes[off[to as usize] as usize..off[to as usize + 1] as usize]
                            .starts_with(vb)
                    {
                        to += 1;
                    }
                    set_range(&mut bits, from, to);
                }
            }
            _ => {
                let mut mb = vec![0u64; nw];
                let mut any_maybe = false;
                for c in 0..n {
                    let s = &bytes[off[c as usize] as usize..off[c as usize + 1] as usize];
                    match eval_str_pred_single(p, s) {
                        LikeVerdict::Yes => bits[(c >> 6) as usize] |= 1u64 << (c & 63),
                        LikeVerdict::Maybe => {
                            mb[(c >> 6) as usize] |= 1u64 << (c & 63);
                            any_maybe = true;
                        }
                        LikeVerdict::No => {}
                    }
                }
                if any_maybe {
                    maybe_bits = Some(mb);
                }
            }
        }

        let mut n_matches = 0u32;
        let mut min_match = n;
        let mut max_match = 0u32;
        let row_nw = bit_words(n as usize);
        for (w, &word_raw) in bits.iter().take(row_nw).enumerate() {
            let word = if w + 1 == row_nw && (n & 63) != 0 {
                word_raw & ((1u64 << (n & 63)) - 1)
            } else {
                word_raw
            };
            if word == 0 {
                continue;
            }
            if n_matches == 0 {
                min_match = ((w as u32) << 6) + word.trailing_zeros();
            }
            max_match = ((w as u32) << 6) + (63 - word.leading_zeros());
            n_matches += word.count_ones();
        }
        let n_maybe = maybe_bits.as_ref().map_or(0u32, |mb| {
            mb.iter().take(row_nw).map(|w| w.count_ones()).sum()
        });
        let is_contiguous = n_matches > 0 && n_matches == max_match - min_match + 1;
        let is_all = n_matches == n;
        Self {
            dict_n: n,
            n_matches,
            n_maybe,
            min_match,
            max_match,
            is_contiguous,
            is_all,
            bits,
            maybe_bits,
        }
    }
}

/// Precomputed FSST needle set for a part-level FSST table (`SiftFsstPredCache`).
#[derive(Clone, Debug)]
pub struct FsstPredCache {
    pub needles: Vec<Vec<u8>>,
    pub encoded: Vec<Vec<u8>>,
    pub min_elen: u32,
    pub max_elen: u32,
    pub len_mask: u64,
    pub has_long: bool,
    pub enc_set: HashSet<Vec<u8>>,
}

impl FsstPredCache {
    pub fn prepare(table: &FsstTable, p: &ColPred) -> Self {
        let mut needles = Vec::new();
        let mut encoded = Vec::new();
        let mut enc_set = HashSet::new();
        let mut min_elen = u32::MAX;
        let mut max_elen = 0u32;
        let mut len_mask = 0u64;
        let mut has_long = false;

        for v in &p.vals {
            let Some(vb) = v.as_bytes() else {
                continue;
            };
            let mut enc = Vec::new();
            let elen = if p.op == ColOp::Prefix {
                let (e, _) = table.encode_safe_prefix(vb);
                enc = e;
                enc.len() as u32
            } else {
                table.encode(vb, &mut enc) as u32
            };
            min_elen = min_elen.min(elen);
            max_elen = max_elen.max(elen);
            if elen < 64 {
                len_mask |= 1u64 << elen;
            } else {
                has_long = true;
            }
            enc_set.insert(enc.clone());
            needles.push(vb.to_vec());
            encoded.push(enc);
        }
        Self {
            needles,
            encoded,
            min_elen,
            max_elen,
            len_mask,
            has_long,
            enc_set,
        }
    }
}
