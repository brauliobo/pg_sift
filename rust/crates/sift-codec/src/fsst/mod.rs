//! FSST static symbol table and `SIFT_CENC_STR_FSST` string chunk codec with
//! `FSCP` 256-row sparse checkpoints and compressed equality / IN / prefix
//! filtering, mirroring `src/col/fsst.{h,c}`, `src/col/granule/enc_str.c`,
//! `src/col/granule/dec_fsst.c`, and `src/col/granule/filter.c`.

mod chunk;

use sift_abi::align::align8;
use std::cmp::Ordering;

use sift_host::SiftError;

use crate::{corrupt, fib64, put_u32_le, read_u32_le};

pub use chunk::{
    CENC_STR_FSST, FSST_CHECKPOINT_MAGIC, FSST_CHECKPOINT_ROWS, FsstChunk, encode_fsst_chunk,
};

pub const FSST_MAX_SYMBOLS: usize = 255;
pub const FSST_ESCAPE: u8 = 255;
pub const FSST_SYMBOL_BYTES: usize = 8;
pub const FSST_SLACK: usize = 8;
pub const FSST_SAMPLE_BYTES: usize = 16_384;
pub const FSST_BUCKETS: usize = 512;

const GENERATIONS: usize = 5;
const LITERAL: usize = 256;
const IDS: usize = LITERAL + 256;
const BUCKET_BITS: u32 = 9;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct FsstBucket {
    prefix: u16,
    at: u8,
    n: u8,
}

/// Static FSST symbol table (`SiftFsst`).
#[derive(Clone, Debug)]
pub struct FsstTable {
    nsym: usize,
    len: [u8; 256],
    sym: [[u8; FSST_SYMBOL_BYTES]; 256],
    mask: [u64; 256],
    single: [u8; 256],
    maxlen: [u8; 256],
    bucket: [FsstBucket; FSST_BUCKETS],
    order: [u8; FSST_MAX_SYMBOLS],
}

impl Default for FsstTable {
    fn default() -> Self {
        let mut t = Self {
            nsym: 0,
            len: [0; 256],
            sym: [[0; FSST_SYMBOL_BYTES]; 256],
            mask: [0; 256],
            single: [FSST_ESCAPE; 256],
            maxlen: [1; 256],
            bucket: [FsstBucket::default(); FSST_BUCKETS],
            order: [0; FSST_MAX_SYMBOLS],
        };
        t.index_table();
        t
    }
}

#[inline]
fn bucket_hash(prefix: u32) -> usize {
    (prefix.wrapping_mul(0x9E37_79B1) >> (32 - BUCKET_BITS)) as usize
}

#[inline]
fn load_le_bytes(s: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = s.len().min(8);
    buf[..n].copy_from_slice(&s[..n]);
    u64::from_le_bytes(buf)
}

impl FsstTable {
    #[inline]
    pub const fn nsym(&self) -> usize {
        self.nsym
    }

    #[inline]
    pub fn symbol(&self, code: u8) -> Option<&[u8]> {
        let idx = usize::from(code);
        if idx < self.nsym {
            Some(&self.sym[idx][..usize::from(self.len[idx])])
        } else {
            None
        }
    }

    fn set_symbol(&mut self, code: usize, bytes: &[u8]) {
        self.sym[code] = [0u8; FSST_SYMBOL_BYTES];
        let l = bytes.len();
        self.sym[code][..l].copy_from_slice(bytes);
        self.len[code] = l as u8;
        self.mask[code] = if l == 8 {
            u64::MAX
        } else {
            (1u64 << (8 * l)) - 1
        };
    }

    #[inline]
    fn sym_prefix(&self, code: usize) -> u32 {
        u32::from(self.sym[code][0]) | (u32::from(self.sym[code][1]) << 8)
    }

    fn bucket_idx_of(&mut self, prefix: u32) -> usize {
        let mut h = bucket_hash(prefix);
        while self.bucket[h].n != 0 && u32::from(self.bucket[h].prefix) != prefix {
            h = (h + 1) & (FSST_BUCKETS - 1);
        }
        self.bucket[h].prefix = prefix as u16;
        h
    }

    fn index_table(&mut self) {
        let mut fill = [0u8; FSST_BUCKETS];
        self.set_symbol(usize::from(FSST_ESCAPE), &[]);
        self.len[usize::from(FSST_ESCAPE)] = 1;
        self.single.fill(FSST_ESCAPE);
        self.maxlen.fill(1);
        self.bucket.fill(FsstBucket::default());
        self.order.fill(0);

        for c in 0..self.nsym {
            let b = usize::from(self.sym[c][0]);
            self.maxlen[b] = self.maxlen[b].max(self.len[c]);
            if self.len[c] > 1 {
                let prefix = self.sym_prefix(c);
                let bi = self.bucket_idx_of(prefix);
                self.bucket[bi].n += 1;
            } else if self.single[b] == FSST_ESCAPE {
                self.single[b] = c as u8;
            }
        }
        let mut at = 0u32;
        for bk in &mut self.bucket {
            bk.at = at as u8;
            at += u32::from(bk.n);
        }
        for c in 0..self.nsym {
            if self.len[c] == 1 {
                continue;
            }
            let prefix = self.sym_prefix(c);
            let bi = self.bucket_idx_of(prefix);
            let bk_at = usize::from(self.bucket[bi].at);
            let mut i = bk_at + usize::from(fill[bi]);
            fill[bi] += 1;
            while i > bk_at && self.len[usize::from(self.order[i - 1])] < self.len[c] {
                self.order[i] = self.order[i - 1];
                i -= 1;
            }
            self.order[i] = c as u8;
        }
    }

    #[inline]
    fn longest(&self, w: u64, n: usize) -> u8 {
        if n < 2 {
            return self.single[(w & 0xFF) as usize];
        }
        let prefix = (w & 0xFFFF) as u32;
        let mut h = bucket_hash(prefix);
        while self.bucket[h].n != 0 {
            let bk = self.bucket[h];
            if u32::from(bk.prefix) == prefix {
                let start = usize::from(bk.at);
                let end = start + usize::from(bk.n);
                for &code in &self.order[start..end] {
                    let ci = usize::from(code);
                    if usize::from(self.len[ci]) <= n {
                        let sym_w = u64::from_le_bytes(self.sym[ci]);
                        if ((w ^ sym_w) & self.mask[ci]) == 0 {
                            return code;
                        }
                    }
                }
                break;
            }
            h = (h + 1) & (FSST_BUCKETS - 1);
        }
        self.single[(w & 0xFF) as usize]
    }

    /// Trains an FSST symbol table on `strings` using 5 greedy generations
    /// (`sift_fsst_train`). Returns `(table, sample_permille)`.
    pub fn train(strings: &[&[u8]]) -> (Self, u32) {
        let total: u64 = strings.iter().map(|s| s.len() as u64).sum();
        let stride = if total <= FSST_SAMPLE_BYTES as u64 {
            1usize
        } else {
            ((total / (FSST_SAMPLE_BYTES as u64)) as usize)
                .min(strings.len())
                .max(1)
        };
        let mut sample: Vec<&[u8]> = Vec::new();
        let mut sample_bytes = 0u64;
        let mut i = 0usize;
        while i < strings.len() && sample_bytes < (2 * FSST_SAMPLE_BYTES) as u64 {
            sample.push(strings[i]);
            sample_bytes += strings[i].len() as u64;
            i += stride;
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
            ((code_sample(&t, &sample, None) * 1000)
                .checked_div(sample_bytes)
                .unwrap_or(1000)) as u32
        };
        (t, permille)
    }

    /// Encodes one string `s`, appending coded bytes to `out` and returning
    /// the coded byte length (`sift_fsst_encode`).
    pub fn encode(&self, s: &[u8], out: &mut Vec<u8>) -> usize {
        let start = out.len();
        out.reserve(s.len());
        let mut i = 0usize;
        let n = s.len();
        while i < n {
            let w = load_le_bytes(&s[i..]);
            let code = self.longest(w, n - i);
            out.push(code);
            if code == FSST_ESCAPE {
                out.push(s[i]);
            }
            i += usize::from(self.len[usize::from(code)]);
        }
        out.len() - start
    }

    /// Encodes the guaranteed-safe prefix of `prefix` (`sift_fsst_encode_safe_prefix`).
    pub fn encode_safe_prefix(&self, prefix: &[u8]) -> (Vec<u8>, usize) {
        let mut out = Vec::with_capacity(prefix.len());
        let plen = prefix.len();
        let mut i = 0usize;
        while i < plen && i + usize::from(self.maxlen[usize::from(prefix[i])]) <= plen {
            let w = load_le_bytes(&prefix[i..]);
            let code = self.longest(w, plen - i);
            out.push(code);
            if code == FSST_ESCAPE {
                out.push(prefix[i]);
            }
            i += usize::from(self.len[usize::from(code)]);
        }
        (out, i)
    }

    /// Serializes the symbol table to `out` padded to 8 bytes (`sift_fsst_put_table`).
    ///
    /// Wire format: `[u32 nsym, u8 len[nsym], symbol bytes..., zero pad to 8B]`.
    pub fn write_table(&self, out: &mut Vec<u8>) {
        let start = out.len();
        put_u32_le(out, self.nsym as u32);
        for c in 0..self.nsym {
            out.push(self.len[c]);
        }
        for c in 0..self.nsym {
            let l = usize::from(self.len[c]);
            out.extend_from_slice(&self.sym[c][..l]);
        }
        while !(out.len() - start).is_multiple_of(8) {
            out.push(0);
        }
    }

    /// Reads a serialized symbol table from `src` (`sift_fsst_read_table`).
    /// Returns `(table, bytes_consumed)`.
    pub fn read_table(src: &[u8]) -> Result<(Self, usize), SiftError> {
        if src.len() < 4 {
            return Err(corrupt("FSST symbol table header truncated"));
        }
        let nsym = read_u32_le(src, 0)? as usize;
        if nsym > FSST_MAX_SYMBOLS || src.len() < 4 + nsym {
            return Err(corrupt("FSST symbol table size out of range"));
        }
        let mut t = Self {
            nsym,
            ..Self::default()
        };
        let mut at = 4 + nsym;
        for c in 0..nsym {
            let l = usize::from(src[4 + c]);
            if !(1..=FSST_SYMBOL_BYTES).contains(&l) || src.len() - at < l {
                return Err(corrupt("FSST symbol length invalid or truncated"));
            }
            t.set_symbol(c, &src[at..at + l]);
            at += l;
        }
        let padded = align8(at);
        if padded > src.len() {
            return Err(corrupt("FSST symbol table padding truncated"));
        }
        t.index_table();
        Ok((t, padded))
    }

    /// Decodes a single FSST-encoded string into `out` (`sift_fsst_decode`).
    pub fn decode(&self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, SiftError> {
        let start = out.len();
        let mut i = 0usize;
        let len = input.len();
        while i < len {
            let code = input[i];
            if code == FSST_ESCAPE {
                if i + 1 >= len {
                    return Err(corrupt("FSST stream truncated inside escape"));
                }
                out.push(input[i + 1]);
                i += 2;
            } else {
                let ci = usize::from(code);
                if ci >= self.nsym {
                    return Err(corrupt("FSST stream contains unknown symbol code"));
                }
                let l = usize::from(self.len[ci]);
                out.extend_from_slice(&self.sym[ci][..l]);
                i += 1;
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
        out_bytes: &mut Vec<u8>,
        out_off: &mut Vec<u32>,
    ) -> Result<(), SiftError> {
        if off.is_empty() {
            return Err(corrupt("FSST batch offsets empty"));
        }
        out_off.clear();
        out_off.reserve(off.len());
        out_off.push(out_bytes.len() as u32);
        for pair in off.windows(2) {
            let s = pair[0] as usize;
            let e = pair[1] as usize;
            if e < s || e > enc.len() {
                return Err(corrupt("FSST batch offsets invalid or out of bounds"));
            }
            self.decode(&enc[s..e], out_bytes)?;
            out_off.push(out_bytes.len() as u32);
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
    b.gain
        .cmp(&a.gain)
        .then_with(|| b.len.cmp(&a.len))
        .then_with(|| b.key.cmp(&a.key))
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
                self.word[id] = u64::from_le_bytes(t.sym[id]);
                self.len[id] = t.len[id];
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
        let n = s.len();
        let mut i = 0usize;
        let mut prev = IDS;
        while i < n {
            let w = load_le_bytes(&s[i..]);
            let code = t.longest(w, n - i);
            let id = if code == FSST_ESCAPE {
                LITERAL + usize::from(s[i])
            } else {
                usize::from(code)
            };
            coded += 1 + u64::from(code == FSST_ESCAPE);
            i += usize::from(t.len[usize::from(code)]);
            if let Some(counts) = cn.as_deref_mut() {
                counts.single[id] += 1;
                if prev != IDS
                    && usize::from(counts.len[prev]) + usize::from(counts.len[id])
                        <= FSST_SYMBOL_BYTES
                {
                    let combined_len = counts.len[prev] + counts.len[id];
                    let combined_key =
                        counts.word[prev] | (counts.word[id] << (8 * u32::from(counts.len[prev])));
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
    cands.sort_unstable_by(cmp_cand_best);
    let m = cands.len().min(FSST_MAX_SYMBOLS);
    t.nsym = m;
    for (i, c) in cands.iter().take(m).enumerate() {
        let bytes = c.key.to_le_bytes();
        t.set_symbol(i, &bytes[..usize::from(c.len)]);
    }
    t.index_table();
}
