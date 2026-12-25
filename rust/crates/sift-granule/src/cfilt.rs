//! Compressed filter pushdown kernels (`cfilt`) mirroring
//! `src/col/granule/cfilt/{kern,cc}.c`.
//!
//! Includes:
//! - Safe fixed-size [`CfiltMask`] (`[u64; 136]`) eliminating stack-smash bugs
//! - Direct compressed evaluation over `0xC5` [`CcChunk`] including cold-tier
//!   `DELTA_BYTE` and `BSS` 1024-row block skipping (`blocks_skipped`)
//! - Wide-span `IN` / `NOT IN` set evaluation (`set_i64_keys`) combining
//!   `sift_simd::agg::in_set_i64` (`nset <= 12`) and a 512-bit Bloom prefilter
//!   + open-addressed hash table (`nset <= 512`)

use sift_codec::{CcChunk, CcTag};
use sift_host::SiftError;
use sift_simd::agg::{hash_i64, hash1, in_set_i64};

use crate::vec::SIFT_VEC_LEN;
use crate::{GRANULE_ROWS, bit_words, corrupt};

/// Number of 64-bit words covering `GRANULE_ROWS` (`8192 / 64 = 128`).
pub const CFILT_WORDS: usize = GRANULE_ROWS / 64;
/// Internal dense bitmask size with 8-word SIMD tail padding (`128 + 8 = 136`).
pub const CFILT_DENSE_WORDS: usize = CFILT_WORDS + 8;

/// Safe, zero-stack-smash granule filter mask sized at `CFILT_DENSE_WORDS` (136 words).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CfiltMask {
    words: [u64; CFILT_DENSE_WORDS],
}

impl Default for CfiltMask {
    fn default() -> Self {
        Self::new()
    }
}

impl CfiltMask {
    #[inline]
    pub const fn new() -> Self {
        Self {
            words: [0u64; CFILT_DENSE_WORDS],
        }
    }

    #[inline]
    pub const fn all_ones_for(n: usize) -> Self {
        let mut m = Self::new();
        let full = n >> 6;
        let mut w = 0;
        while w < full && w < CFILT_WORDS {
            m.words[w] = u64::MAX;
            w += 1;
        }
        if (n & 63) != 0 && full < CFILT_WORDS {
            m.words[full] = (1u64 << (n & 63)) - 1;
        }
        m
    }

    #[inline]
    pub fn as_slice(&self) -> &[u64] {
        &self.words
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u64] {
        &mut self.words
    }

    #[inline]
    pub fn row_words(&self, n: usize) -> &[u64] {
        &self.words[..bit_words(n)]
    }

    #[inline]
    pub fn clear(&mut self) {
        self.words.fill(0);
    }

    #[inline]
    pub fn get(&self, row: usize) -> bool {
        row < GRANULE_ROWS && ((self.words[row >> 6] >> (row & 63)) & 1) != 0
    }

    #[inline]
    pub fn set(&mut self, row: usize) {
        if row < GRANULE_ROWS {
            self.words[row >> 6] |= 1u64 << (row & 63);
        }
    }

    #[inline]
    pub fn clear_tail(&mut self, n: usize) {
        clear_tail_slice(&mut self.words, n);
    }

    #[inline]
    pub fn invert(&mut self, n: usize) {
        invert_slice(&mut self.words, n);
    }

    #[inline]
    pub fn count(&self, n: usize) -> usize {
        let nw = bit_words(n);
        let mut c = 0usize;
        for (w, &word) in self.words[..nw].iter().enumerate() {
            let masked = if w + 1 == nw && (n & 63) != 0 {
                word & ((1u64 << (n & 63)) - 1)
            } else {
                word
            };
            c += masked.count_ones() as usize;
        }
        c
    }
}

/// Statistics collected during compressed filter pushdown (`SiftCfiltStatId`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CfStats {
    pub packed_passes: u64,
    pub blocks_skipped: u64,
    pub blocks_touched: u64,
    pub blocks_decoded: u64,
    pub full_decoded_arrays: u64,
    pub empty_mask_evals: u64,
    pub dict_recheck_emitted: u64,
}

/// Result of a compressed filter kernel (`SiftCfResult`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CfResult {
    False,
    True,
    Bits,
    Unsupported,
}

/// Predicate kind on integer/key streams (`SiftCfKind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CfKind {
    None,
    All,
    Range,
    NotRange,
    Set,
    NotSet,
    Member,
}

/// Compiled integer/key predicate (`SiftCfTest`).
#[derive(Clone, Debug)]
pub struct CfTest<'a> {
    pub kind: CfKind,
    pub lo: i64,
    pub hi: i64,
    /// Sorted ascending target set for `Set` / `NotSet`.
    pub set: &'a [i64],
    /// Code membership bitset for `Member` (`0..nmember`).
    pub member: &'a [u64],
    pub nmember: u32,
}

impl<'a> CfTest<'a> {
    pub const fn none() -> Self {
        Self {
            kind: CfKind::None,
            lo: 0,
            hi: -1,
            set: &[],
            member: &[],
            nmember: 0,
        }
    }

    pub const fn all() -> Self {
        Self {
            kind: CfKind::All,
            lo: i64::MIN,
            hi: i64::MAX,
            set: &[],
            member: &[],
            nmember: 0,
        }
    }

    pub const fn range(lo: i64, hi: i64) -> Self {
        Self {
            kind: CfKind::Range,
            lo,
            hi,
            set: &[],
            member: &[],
            nmember: 0,
        }
    }

    pub const fn not_range(lo: i64, hi: i64) -> Self {
        Self {
            kind: CfKind::NotRange,
            lo,
            hi,
            set: &[],
            member: &[],
            nmember: 0,
        }
    }

    pub const fn in_set(sorted: &'a [i64]) -> Self {
        Self {
            kind: CfKind::Set,
            lo: 0,
            hi: 0,
            set: sorted,
            member: &[],
            nmember: 0,
        }
    }

    pub const fn not_in_set(sorted: &'a [i64]) -> Self {
        Self {
            kind: CfKind::NotSet,
            lo: 0,
            hi: 0,
            set: sorted,
            member: &[],
            nmember: 0,
        }
    }

    pub const fn member(bits: &'a [u64], nmember: u32) -> Self {
        Self {
            kind: CfKind::Member,
            lo: 0,
            hi: 0,
            set: &[],
            member: bits,
            nmember,
        }
    }

    /// Evaluates the predicate on one scalar key (`sift_cf_test_value`).
    #[inline]
    pub fn test_value(&self, v: i64) -> bool {
        match self.kind {
            CfKind::None => false,
            CfKind::All => true,
            CfKind::Member => {
                v >= 0
                    && (v as u64) < u64::from(self.nmember)
                    && ((self.member[(v as usize) >> 6] >> (v & 63)) & 1) != 0
            }
            CfKind::Range => self.lo <= self.hi && v >= self.lo && v <= self.hi,
            CfKind::NotRange => !(self.lo <= self.hi && v >= self.lo && v <= self.hi),
            CfKind::Set => self.set.binary_search(&v).is_ok(),
            CfKind::NotSet => self.set.binary_search(&v).is_err(),
        }
    }
}

/// Known `[vmin, vmax]` chunk bounds (`SiftCfBounds`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CfBounds {
    pub known: bool,
    pub vmin: i64,
    pub vmax: i64,
}

#[inline]
pub(crate) fn clear_tail_slice(words: &mut [u64], n: usize) {
    let nw = bit_words(n);
    if (n & 63) != 0 && nw > 0 && nw <= words.len() {
        words[nw - 1] &= (1u64 << (n & 63)) - 1;
    }
    if nw < words.len() {
        words[nw..].fill(0);
    }
}

#[inline]
pub(crate) fn invert_slice(words: &mut [u64], n: usize) {
    let nw = bit_words(n);
    for w in words.iter_mut().take(nw) {
        *w = !*w;
    }
    clear_tail_slice(words, n);
}

#[inline]
fn set_bits_range(out: &mut [u64], mut pos: usize, len: usize) {
    let end = pos + len;
    while pos < end {
        let w = pos >> 6;
        let lo = pos & 63;
        let k = (end - pos).min(64 - lo);
        let mask = if k == 64 { u64::MAX } else { (1u64 << k) - 1 } << lo;
        out[w] |= mask;
        pos += k;
    }
}

pub(crate) fn finish_live(out: &mut [u64], live: Option<&[u64]>, n: usize) -> CfResult {
    if n == 0 {
        return CfResult::False;
    }
    let nw = bit_words(n);
    clear_tail_slice(out, n);
    let mut cnt = 0usize;
    let mut lcnt = 0usize;
    for (w, slot) in out.iter_mut().take(nw).enumerate() {
        if let Some(l) = live {
            let lw = if w + 1 == nw && (n & 63) != 0 {
                l[w] & ((1u64 << (n & 63)) - 1)
            } else {
                l[w]
            };
            *slot &= lw;
            lcnt += lw.count_ones() as usize;
        }
        cnt += slot.count_ones() as usize;
    }
    let expected = if live.is_some() { lcnt } else { n };
    if cnt == 0 {
        CfResult::False
    } else if cnt == expected {
        CfResult::True
    } else {
        CfResult::Bits
    }
}

/// Evaluates `t` against known chunk bounds `[vmin, vmax]` (`bounds_verdict`).
pub fn bounds_verdict(t: &CfTest<'_>, b: CfBounds) -> CfResult {
    match t.kind {
        CfKind::None => return CfResult::False,
        CfKind::All => return CfResult::True,
        CfKind::Member => return CfResult::Bits,
        _ => {}
    }
    if !b.known {
        return CfResult::Bits;
    }
    let (may_in, all_in) = match t.kind {
        CfKind::Range | CfKind::NotRange => {
            let may = t.lo <= t.hi && t.hi >= b.vmin && t.lo <= b.vmax;
            let all = t.lo <= t.hi && t.lo <= b.vmin && t.hi >= b.vmax;
            (may, all)
        }
        CfKind::Set | CfKind::NotSet => {
            let lo = t.set.partition_point(|&v| v < b.vmin);
            let may = lo < t.set.len() && t.set[lo] <= b.vmax;
            let all = b.vmin == b.vmax && may;
            (may, all)
        }
        _ => (true, false),
    };
    match t.kind {
        CfKind::Range | CfKind::Set => {
            if !may_in {
                CfResult::False
            } else if all_in {
                CfResult::True
            } else {
                CfResult::Bits
            }
        }
        CfKind::NotRange | CfKind::NotSet => {
            if !may_in {
                CfResult::True
            } else if all_in {
                CfResult::False
            } else {
                CfResult::Bits
            }
        }
        _ => CfResult::Bits,
    }
}

/// Evaluates a boolean bit-packed chunk (`sift_cf_bool`).
pub fn cf_bool(bits: &[u8], n: usize, pass0: bool, pass1: bool, out: &mut [u64]) -> CfResult {
    if n == 0 || (!pass0 && !pass1) {
        return CfResult::False;
    }
    if pass0 && pass1 {
        return CfResult::True;
    }
    let nw = bit_words(n);
    out[..nw].fill(0);
    let nbytes = n.div_ceil(8);
    for (i, &byte) in bits.iter().take(nbytes).enumerate() {
        out[i >> 3] |= u64::from(byte) << (8 * (i & 7));
    }
    if pass0 {
        invert_slice(out, n);
    }
    finish_live(out, None, n)
}

/// Evaluates a run-length encoded integer stream (`sift_cf_rle`).
pub fn cf_rle(vals: &[i64], lens: &[u32], n: usize, t: &CfTest<'_>, out: &mut [u64]) -> CfResult {
    if vals.len() != lens.len() {
        return CfResult::Unsupported;
    }
    let sum: u64 = lens.iter().map(|&l| u64::from(l)).sum();
    if sum != n as u64 {
        return CfResult::Unsupported;
    }
    if n == 0 {
        return CfResult::False;
    }
    let nw = bit_words(n);
    out[..nw].fill(0);
    let mut pos = 0usize;
    for (&v, &l) in vals.iter().zip(lens.iter()) {
        if t.test_value(v) {
            set_bits_range(out, pos, l as usize);
        }
        pos += l as usize;
    }
    finish_live(out, None, n)
}

/// Marks entries of a sorted integer dictionary matching `t` (`sift_cf_dict_match_sorted`).
pub fn cf_dict_match_sorted(dict: &[i64], t: &CfTest<'_>, out: &mut [u64]) -> usize {
    let n = dict.len();
    let nw = bit_words(n);
    out[..nw].fill(0);
    match t.kind {
        CfKind::None => 0,
        CfKind::All => {
            set_bits_range(out, 0, n);
            n
        }
        CfKind::Range | CfKind::NotRange => {
            let (from, to) = if t.lo <= t.hi {
                (
                    dict.partition_point(|&v| v < t.lo),
                    dict.partition_point(|&v| v <= t.hi),
                )
            } else {
                (0, 0)
            };
            if t.kind == CfKind::Range {
                set_bits_range(out, from, to - from);
                to - from
            } else {
                set_bits_range(out, 0, from);
                set_bits_range(out, to, n - to);
                n - (to - from)
            }
        }
        CfKind::Member => {
            let mut cnt = 0usize;
            for (i, &v) in dict.iter().enumerate() {
                if t.test_value(v) {
                    out[i >> 6] |= 1u64 << (i & 63);
                    cnt += 1;
                }
            }
            cnt
        }
        CfKind::Set | CfKind::NotSet => {
            let mut cnt = 0usize;
            if n < 64 || t.set.len() > n / 8 {
                let mut di = 0usize;
                let mut si = 0usize;
                while di < n && si < t.set.len() {
                    match dict[di].cmp(&t.set[si]) {
                        std::cmp::Ordering::Less => di += 1,
                        std::cmp::Ordering::Greater => si += 1,
                        std::cmp::Ordering::Equal => {
                            out[di >> 6] |= 1u64 << (di & 63);
                            cnt += 1;
                            di += 1;
                            si += 1;
                        }
                    }
                }
            } else {
                let mut base = 0usize;
                for &target in t.set {
                    if base >= n {
                        break;
                    }
                    let at = base + dict[base..].partition_point(|&v| v < target);
                    base = at;
                    if at < n && dict[at] == target && ((out[at >> 6] >> (at & 63)) & 1) == 0 {
                        out[at >> 6] |= 1u64 << (at & 63);
                        cnt += 1;
                    }
                }
            }
            if t.kind == CfKind::NotSet {
                invert_slice(out, n);
                n - cnt
            } else {
                cnt
            }
        }
    }
}

/// Wide-span `IN` set test over decoded `i64` keys (`sift_cf_set_i64_keys`):
/// - `set.len() <= 12`: `sift_simd::agg::in_set_i64`
/// - `13..=512`: 512-bit (`[u64; 8]`) Bloom prefilter + open-addressed hash table
///   accelerated with `sift_simd::agg::hash_i64`
/// - `> 512`: binary search over sorted `set`
pub fn set_i64_keys(keys: &[i64], set: &[i64], live: Option<&[u64]>, out: &mut [u64]) {
    let nn = keys.len();
    let nw = bit_words(nn);
    out[..nw].fill(0);
    if nn == 0 || set.is_empty() {
        return;
    }
    let nset = set.len();
    fn for_each_live_block(
        nn: usize,
        live: Option<&[u64]>,
        out: &mut [u64],
        mut on_block: impl FnMut(usize, usize, usize, usize, &mut [u64]),
    ) {
        let mut off = 0usize;
        while off < nn {
            let cnt = SIFT_VEC_LEN.min(nn - off);
            let w0 = off >> 6;
            let bw = bit_words(cnt);
            if !live.is_some_and(|l| l[w0..w0 + bw].iter().all(|&w| w == 0)) {
                on_block(off, cnt, w0, bw, &mut out[w0..w0 + bw]);
            }
            off += SIFT_VEC_LEN;
        }
    }
    if nset <= 12 {
        for_each_live_block(nn, live, out, |off, cnt, w0, bw, dst| {
            in_set_i64(dst, &keys[off..off + cnt], set);
            if let Some(l) = live {
                for w in 0..bw {
                    dst[w] &= l[w0 + w];
                }
            }
        });
        clear_tail_slice(out, nn);
        return;
    }
    if nset <= 512 {
        let mut cap = 32usize;
        while cap < nset * 2 {
            cap <<= 1;
        }
        let mask = cap - 1;
        let mut ht_k = [0i64; 1024];
        let mut ht_u = [0u8; 1024];
        let mut bf = [0u64; 8];
        for &val in set {
            let h = hash1(val as u64);
            bf[((h >> 6) & 7) as usize] |= 1u64 << (h & 63);
            let mut slot = (h as usize) & mask;
            while ht_u[slot] != 0 && ht_k[slot] != val {
                slot = (slot + 1) & mask;
            }
            ht_k[slot] = val;
            ht_u[slot] = 1;
        }
        let mut hv = [0u64; SIFT_VEC_LEN];
        for_each_live_block(nn, live, out, |off, cnt, _w0, _bw, dst| {
            hash_i64(&mut hv[..cnt], &keys[off..off + cnt], None, false);
            for (i, &h) in hv.iter().enumerate().take(cnt) {
                if ((bf[((h >> 6) & 7) as usize] >> (h & 63)) & 1) == 0 {
                    continue;
                }
                let r = off + i;
                if let Some(l) = live
                    && ((l[r >> 6] >> (r & 63)) & 1) == 0
                {
                    continue;
                }
                let target = keys[r];
                let mut s = (h as usize) & mask;
                while ht_u[s] != 0 {
                    if ht_k[s] == target {
                        dst[i >> 6] |= 1u64 << (i & 63);
                        break;
                    }
                    s = (s + 1) & mask;
                }
            }
        });
        clear_tail_slice(out, nn);
        return;
    }
    for (i, &k) in keys.iter().enumerate() {
        if let Some(l) = live
            && ((l[i >> 6] >> (i & 63)) & 1) == 0
        {
            continue;
        }
        if set.binary_search(&k).is_ok() {
            out[i >> 6] |= 1u64 << (i & 63);
        }
    }
    clear_tail_slice(out, nn);
}

/// Evaluates cold-tier `DELTA_BYTE` or `BSS` chunks in 1024-row blocks, skipping
/// dead blocks (`blocks_skipped`) without decoding them (`cf_cold_blocks`).
fn filter_cold_blocks(
    cc: &CcChunk<'_>,
    t: &CfTest<'_>,
    live: Option<&[u64]>,
    dense: &mut [u64],
    mut stats: Option<&mut CfStats>,
) -> Result<CfResult, SiftError> {
    let n = cc.nrows() as usize;
    if n == 0 {
        return Ok(CfResult::False);
    }
    let nw = bit_words(n);
    dense[..nw].fill(0);
    if let Some(st) = stats.as_deref_mut() {
        st.packed_passes += 1;
    }
    let nblks = n.div_ceil(1024);
    let mut run = [0i64; 1024];

    for b in 0..nblks {
        let from = b * 1024;
        let cnt = 1024.min(n - from);
        let w0 = from >> 6;
        let bw = bit_words(cnt);
        let bl = live.map(|l| &l[w0..w0 + bw]);
        if let Some(bl_words) = bl
            && bl_words.iter().all(|&w| w == 0)
        {
            if let Some(st) = stats.as_deref_mut() {
                st.blocks_skipped += 1;
            }
            continue;
        }
        if let Some(st) = stats.as_deref_mut() {
            st.blocks_touched += 1;
            st.blocks_decoded += 1;
        }
        cc.decode_range(from as u32, &mut run[..cnt])?;
        let bo = &mut dense[w0..w0 + bw];
        if matches!(t.kind, CfKind::Set | CfKind::NotSet) {
            set_i64_keys(&run[..cnt], t.set, bl, bo);
            if t.kind == CfKind::NotSet {
                invert_slice(bo, cnt);
            }
        } else {
            for (j, &val) in run[..cnt].iter().enumerate() {
                if t.test_value(val) {
                    bo[j >> 6] |= 1u64 << (j & 63);
                }
            }
        }
        if let Some(bl_words) = bl {
            for w in 0..bw {
                bo[w] &= bl_words[w];
            }
        }
    }
    Ok(finish_live(dense, live, n))
}

/// Evaluates `t` directly over a compressed `0xC5` [`CcChunk`] (`sift_cf_cc_filter_live`).
pub fn filter_cc_live(
    cc: &CcChunk<'_>,
    t: &CfTest<'_>,
    live: Option<&[u64]>,
    dense: &mut [u64],
    mut stats: Option<&mut CfStats>,
) -> Result<CfResult, SiftError> {
    let n = cc.nrows() as usize;
    let nw = bit_words(n);
    if dense.len() < nw {
        return Err(corrupt("cfilt output mask too small"));
    }
    if n == 0 {
        return Ok(CfResult::False);
    }
    let bnd = CfBounds {
        known: true,
        vmin: cc.min(),
        vmax: cc.max(),
    };
    let bv = bounds_verdict(t, bnd);
    if bv != CfResult::Bits {
        return Ok(bv);
    }
    let tag = cc.tag();
    if matches!(tag, CcTag::DeltaByte | CcTag::Bss) {
        return filter_cold_blocks(cc, t, live, dense, stats);
    }
    match t.kind {
        CfKind::None => Ok(CfResult::False),
        CfKind::All => Ok(CfResult::True),
        CfKind::Range | CfKind::NotRange => {
            if let Some(st) = stats.as_deref_mut() {
                st.packed_passes += 1;
            }
            cc.filter_live(t.lo, t.hi, live, &mut dense[..nw])?;
            if matches!(t.kind, CfKind::NotRange) {
                invert_slice(dense, n);
            }
            Ok(finish_live(dense, live, n))
        }
        CfKind::Member => {
            if let Some(st) = stats.as_deref_mut() {
                st.packed_passes += 1;
            }
            cc.filter_member_live(t.member, t.nmember, live, &mut dense[..nw])?;
            Ok(finish_live(dense, live, n))
        }
        CfKind::Set | CfKind::NotSet => {
            let lo = t.set.partition_point(|&v| v < cc.min());
            let hi = t.set.partition_point(|&v| v <= cc.max());
            let pruned = &t.set[lo..hi];
            if pruned.is_empty() {
                return Ok(if t.kind == CfKind::Set {
                    CfResult::False
                } else {
                    CfResult::True
                });
            }
            if pruned.len() == 1 {
                if let Some(st) = stats {
                    st.packed_passes += 1;
                }
                cc.filter_live(pruned[0], pruned[0], live, &mut dense[..nw])?;
            } else if tag == CcTag::Dict || (pruned[0] >= 0 && pruned[pruned.len() - 1] < 65_536) {
                if let Some(st) = stats {
                    st.packed_passes += 1;
                }
                cc.filter_in_live(pruned, live, &mut dense[..nw])?;
            } else {
                // Wide-span IN set: decode once and run SIMD `in_set_i64` + 512-bit Bloom prefilter
                if let Some(st) = stats {
                    st.full_decoded_arrays += 1;
                }
                let mut keys = vec![0i64; n];
                cc.decode(&mut keys)?;
                set_i64_keys(&keys, pruned, live, &mut dense[..nw]);
            }
            if t.kind == CfKind::NotSet {
                invert_slice(dense, n);
            }
            Ok(finish_live(dense, live, n))
        }
    }
}
