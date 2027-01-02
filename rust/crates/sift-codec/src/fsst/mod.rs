//! FSST static symbol table and `SIFT_CENC_STR_FSST` string chunk codec with
//! `FSCP` 256-row sparse checkpoints and compressed equality / IN / prefix
//! filtering, mirroring `src/col/fsst.{h,c}`, `src/col/granule/enc_str.c`,
//! `src/col/granule/dec_fsst.c`, and `src/col/granule/filter.c`.

use sift_abi::align::align8;
use std::cmp::Ordering;

use sift_host::SiftError;

use crate::fsst_c_table::{SiftFsst, index_table, load_le_bytes, longest_code, set_symbol};
use crate::{corrupt, fib64};

pub const FSST_MAX_SYMBOLS: usize = 255;
pub const FSST_ESCAPE: u8 = 255;
pub const FSST_SYMBOL_BYTES: usize = 8;
pub const FSST_SLACK: usize = 8;
pub(crate) const FSST_SAMPLE_BYTES: usize = 16_384;
pub const FSST_BUCKETS: usize = 512;

const GENERATIONS: usize = 5;
const LITERAL: usize = 256;
const IDS: usize = LITERAL + 256;

/// Static FSST symbol table (`SiftFsst`).
#[derive(Clone, Debug)]
pub struct FsstTable(pub(crate) SiftFsst);

impl Default for FsstTable {
    fn default() -> Self {
        let mut inner = SiftFsst::default();
        index_table(&mut inner);
        Self(inner)
    }
}

impl FsstTable {
    #[inline]
    pub const fn nsym(&self) -> usize {
        self.0.nsym as usize
    }

    #[inline]
    pub fn symbol(&self, code: u8) -> Option<&[u8]> {
        let idx = usize::from(code);
        if idx < self.nsym() { Some(&self.0.sym[idx][..usize::from(self.0.len[idx])]) } else { None }
    }

    /// Trains an FSST symbol table on `strings` using 5 greedy generations
    /// (`sift_fsst_train`). Returns `(table, sample_permille)`.
    pub fn train(strings: &[&[u8]]) -> (Self, u32) {
        let total: u64 = strings.iter().map(|s| s.len() as u64).sum();
        let stride = if total <= FSST_SAMPLE_BYTES as u64 {
            1usize
        } else {
            ((total / (FSST_SAMPLE_BYTES as u64)) as usize).min(strings.len()).max(1)
        };
        let mut sample: Vec<&[u8]> = Vec::new();
        let mut sample_bytes = 0u64;
        for &s in strings.iter().step_by(stride) {
            if sample_bytes >= (2 * FSST_SAMPLE_BYTES) as u64 {
                break;
            }
            sample.push(s);
            sample_bytes += s.len() as u64;
        }

        let mut t = Self::default();
        let mut cn = Counts::new();
        if sample_bytes > 0 {
            for _ in 0..GENERATIONS {
                next_table(&mut t, &sample, &mut cn);
            }
        }
        let permille = if sample_bytes == 0 {
            1000
        } else {
            ((code_sample(&t, &sample, None) * 1000).checked_div(sample_bytes).unwrap_or(1000)) as u32
        };
        (t, permille)
    }

    /// Encodes one string `s`, appending coded bytes to `out` and returning
    /// the coded byte length (`sift_fsst_encode`).
    pub fn encode(&self, s: &[u8], out: &mut Vec<u8>) -> usize {
        let start = out.len();
        out.reserve(s.len());
        let mut rest = s;
        while let Some(&b0) = rest.first() {
            let w = load_le_bytes(rest);
            let code = longest_code(&self.0, w, rest.len());
            out.push(code);
            if code == FSST_ESCAPE {
                out.push(b0);
            }
            rest = &rest[usize::from(self.0.len[usize::from(code)])..];
        }
        out.len() - start
    }

    /// Reads a serialized symbol table from `src` (`sift_fsst_read_table`).
    /// Returns `(table, bytes_consumed)`.
    pub fn try_read_table(src: &[u8]) -> Option<(Self, usize)> {
        if src.len() < 4 {
            return None;
        }
        let nsym = u32::from_le_bytes([src[0], src[1], src[2], src[3]]) as usize;
        if nsym > FSST_MAX_SYMBOLS || src.len() < 4 + nsym {
            return None;
        }
        let mut inner = SiftFsst { nsym: nsym as u32, ..SiftFsst::default() };
        let mut at = 4 + nsym;
        for c in 0..nsym {
            let l = usize::from(src[4 + c]);
            if !(1..=FSST_SYMBOL_BYTES).contains(&l) || src.len() - at < l {
                return None;
            }
            set_symbol(&mut inner, c, &src[at..at + l]);
            at += l;
        }
        let padded = align8(at);
        if padded > src.len() {
            return None;
        }
        index_table(&mut inner);
        Some((Self(inner), padded))
    }

    pub fn read_table(src: &[u8]) -> Result<(Self, usize), SiftError> {
        Self::try_read_table(src).ok_or_else(|| corrupt("FSST symbol table invalid or truncated"))
    }

    /// Decodes a single FSST-encoded string into `out` (`sift_fsst_decode`).
    pub fn decode(&self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, SiftError> {
        let start = out.len();
        let mut rest = input;
        while let Some((&code, tail)) = rest.split_first() {
            if code == FSST_ESCAPE {
                let Some((&lit, after)) = tail.split_first() else {
                    return Err(corrupt("FSST stream truncated inside escape"));
                };
                out.push(lit);
                rest = after;
            } else {
                let ci = usize::from(code);
                if ci >= self.nsym() {
                    return Err(corrupt("FSST stream contains unknown symbol code"));
                }
                let l = usize::from(self.0.len[ci]);
                out.extend_from_slice(&self.0.sym[ci][..l]);
                rest = tail;
            }
        }
        Ok(out.len() - start)
    }

    /// Batch decodes `n` coded strings at `enc[off[i]..off[i+1]]` into
    /// `(out_bytes, out_offsets)` (`sift_fsst_decode_strs`).
    pub fn decode_strs(
        &self,
        enc: &[u8],
        off: &[u32],
        dst_bytes: &mut Vec<u8>,
        dst_off: &mut Vec<u32>,
    ) -> Result<(), SiftError> {
        if off.is_empty() {
            return Err(corrupt("FSST batch offsets empty"));
        }
        dst_off.clear();
        dst_off.reserve(off.len());
        dst_off.push(dst_bytes.len() as u32);
        for pair in off.windows(2) {
            let s = pair[0] as usize;
            let e = pair[1] as usize;
            if e < s || e > enc.len() {
                return Err(corrupt("FSST batch offsets invalid or out of bounds"));
            }
            self.decode(&enc[s..e], dst_bytes)?;
            dst_off.push(dst_bytes.len() as u32);
        }
        Ok(())
    }
}

/* --------------------- FSST Trainer Internals --------------------- */

#[derive(Copy, Clone, Default)]
struct Cand {
    key: u64,
    gain: u64,
    len: u8,
}

#[inline]
fn cmp_cand_best(a: &Cand, b: &Cand) -> Ordering {
    b.gain.cmp(&a.gain).then_with(|| b.len.cmp(&a.len)).then_with(|| b.key.cmp(&a.key))
}

struct Counts {
    single: [u32; IDS],
    word: [u64; IDS],
    len: [u8; IDS],
    slots: Vec<Cand>,
    live: Vec<usize>,
    bits: u32,
}

impl Counts {
    fn new() -> Self {
        let bits = 10u32;
        Self {
            single: [0; IDS],
            word: [0; IDS],
            len: [0; IDS],
            slots: vec![Cand::default(); 1usize << bits],
            live: Vec::with_capacity(1usize << (bits - 1)),
            bits,
        }
    }

    fn slot_idx(&self, key: u64, len: u8) -> usize {
        let mask = (1usize << self.bits) - 1;
        let mut i = (fib64(key ^ u64::from(len)) >> (64 - self.bits)) as usize;
        while self.slots[i].len != 0 && (self.slots[i].key != key || self.slots[i].len != len) {
            i = (i + 1) & mask;
        }
        i
    }

    fn grow(&mut self) {
        let old = std::mem::take(&mut self.slots);
        self.bits += 1;
        self.slots = vec![Cand::default(); 1usize << self.bits];
        self.live.clear();
        for c in old {
            if c.len != 0 {
                let idx = self.slot_idx(c.key, c.len);
                self.slots[idx] = c;
                self.live.push(idx);
            }
        }
    }

    fn add_cand(&mut self, key: u64, len: u8, gain: u64) {
        let mut idx = self.slot_idx(key, len);
        if self.slots[idx].len == 0 {
            if 2 * (self.live.len() + 1) > (1usize << self.bits) {
                self.grow();
                idx = self.slot_idx(key, len);
            }
            self.slots[idx] = Cand { key, gain: 0, len };
            self.live.push(idx);
        }
        self.slots[idx].gain += gain;
    }

    fn reset(&mut self, t: &FsstTable) {
        self.single.fill(0);
        for &idx in &self.live {
            self.slots[idx].len = 0;
        }
        self.live.clear();
        for id in 0..IDS {
            if id < LITERAL {
                self.word[id] = u64::from_le_bytes(t.0.sym[id]);
                self.len[id] = t.0.len[id];
            } else {
                self.word[id] = (id - LITERAL) as u64;
                self.len[id] = 1;
            }
        }
    }
}

fn code_sample(t: &FsstTable, sample: &[&[u8]], mut cn: Option<&mut Counts>) -> u64 {
    let mut coded = 0u64;
    for &s in sample {
        let mut rest = s;
        let mut prev = IDS;
        while let Some(&b0) = rest.first() {
            let w = load_le_bytes(rest);
            let code = longest_code(&t.0, w, rest.len());
            let id = if code == FSST_ESCAPE { LITERAL + usize::from(b0) } else { usize::from(code) };
            coded += 1 + u64::from(code == FSST_ESCAPE);
            rest = &rest[usize::from(t.0.len[usize::from(code)])..];
            if let Some(counts) = cn.as_deref_mut() {
                counts.single[id] += 1;
                if prev != IDS && usize::from(counts.len[prev]) + usize::from(counts.len[id]) <= FSST_SYMBOL_BYTES {
                    let combined_len = counts.len[prev] + counts.len[id];
                    let combined_key = counts.word[prev] | (counts.word[id] << (8 * u32::from(counts.len[prev])));
                    counts.add_cand(combined_key, combined_len, u64::from(combined_len));
                }
                prev = id;
            }
        }
    }
    coded
}

fn next_table(t: &mut FsstTable, sample: &[&[u8]], cn: &mut Counts) {
    cn.reset(t);
    let _ = code_sample(t, sample, Some(cn));
    for id in 0..IDS {
        if cn.single[id] > 0 {
            let w = cn.word[id];
            let l = cn.len[id];
            let g = u64::from(cn.single[id]) * u64::from(l);
            cn.add_cand(w, l, g);
        }
    }
    let mut cands: Vec<Cand> = cn.live.iter().map(|&idx| cn.slots[idx]).collect();
    sift_host::sort::sort_unstable_by(&mut cands[..], &mut |a, b| cmp_cand_best(a, b));
    let m = cands.len().min(FSST_MAX_SYMBOLS);
    t.0.nsym = m as u32;
    for (i, c) in cands.iter().take(m).enumerate() {
        let bytes = c.key.to_le_bytes();
        set_symbol(&mut t.0, i, &bytes[..usize::from(c.len)]);
    }
    index_table(&mut t.0);
}
