//! Pure safe Rust execution kernels for `src/col/f2/agg/unnest/{xtest,rows,cols,member,path,json,where,two_stream_dates}.c`.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero `mul_add`, zero PG callbacks.

pub use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
use sift_vec::{ELEM_KIND_JNULL, VEC_WORDS};

/// `SIFT_ELEM_KIND_JNULL` constant (`src/agg/vec.h`).
pub const SIFT_ELEM_KIND_JNULL: i64 = ELEM_KIND_JNULL;
pub(crate) const SIFT_GATHER_NONE: u32 = u32::MAX;

/// Evaluates `sift_f2_unnest_drop_failed` bitmask logic over `n` rows (`unnest/rows.c`).
/// Returns the updated active row count.
pub fn drop_failed_mask(
    held: &mut [u64],
    failed: &[u64],
    raised: &[u64],
    bs_mask: &mut [u64],
    heap: &mut [u64],
    n: usize,
) -> u16 {
    let words = n.div_ceil(64);
    let mut active = 0u16;
    for w in 0..words {
        held[w] &= !raised[w];
        bs_mask[w] &= !(failed[w] & !raised[w]);
        heap[w] |= bs_mask[w] & !held[w];
        active += bs_mask[w].count_ones() as u16;
    }
    active
}

/// Counts active bits in `mask` over `n` rows (`count_mask_bits` / `count_active`).
#[inline]
pub fn count_active_bits(mask: &[u64], n: usize) -> u16 {
    let words = n.div_ceil(64);
    let mut active = 0u16;
    for &w in mask.iter().take(words) {
        active += w.count_ones() as u16;
    }
    active
}

/// Applies `dst[w] &= keep[w]` over `words` and returns `true` if any bit remains set.
#[inline]
pub fn mask_and_any(dst: &mut [u64], keep: &[u64], words: usize) -> bool {
    let mut any = 0u64;
    for w in 0..words {
        dst[w] &= keep[w];
        any |= dst[w];
    }
    any != 0
}

/// Splits `heap` rows out of `bs_mask` before batch-qual filtering (`sift_f2_unnest_restrict_quals`).
#[inline]
pub fn split_heap_mask(
    bs_mask: &mut [u64],
    heap_in: &[u64],
    heap_out: &mut [u64],
    n: usize,
) -> u16 {
    let words = n.div_ceil(64);
    let mut active = 0u16;
    for w in 0..words {
        let h = bs_mask[w] & heap_in[w];
        heap_out[w] = h;
        bs_mask[w] &= !h;
        active += bs_mask[w].count_ones() as u16;
    }
    active
}

/// Merges `heap_in` back into `bs_mask` after batch-qual filtering and returns active count.
#[inline]
pub fn merge_heap_mask(bs_mask: &mut [u64], heap_in: &[u64], n: usize) -> u16 {
    let words = n.div_ceil(64);
    let mut active = 0u16;
    for w in 0..words {
        bs_mask[w] |= heap_in[w];
        active += bs_mask[w].count_ones() as u16;
    }
    active
}

/// Computes `date_range_safe` `[lo, hi]` day bounds for `two_stream_dates.c`.
pub const fn two_stream_date_bounds(
    month_day_min: i64,
    month_day_max: i64,
    iv_month: i32,
    iv_day: i32,
    iv_time: i64,
) -> (i64, i64) {
    let usecs_per_day = 86_400_000_000i64;
    let days =
        (iv_month as i64).abs() * 31 + (iv_day as i64).abs() + (iv_time / usecs_per_day).abs() + 35;
    (month_day_min + days, month_day_max - days)
}

/// Checks if a `date_trunc` unit name is supported by `two_stream_dates.c` (ASCII case-insensitive).
pub fn two_stream_trunc_unit_supported(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b"day")
        || name.eq_ignore_ascii_case(b"week")
        || name.eq_ignore_ascii_case(b"month")
        || name.eq_ignore_ascii_case(b"quarter")
        || name.eq_ignore_ascii_case(b"year")
}

/// Scans dictionary codes in `[lo, hi)` for `target` (`member.c::find`).
/// Returns `(all_valid, found_idx_or_none)`.
pub fn find_map_dict_code(
    codes: &[u32],
    valid: &[u64],
    lo: usize,
    hi: usize,
    target: u32,
) -> (bool, u32) {
    let mut at = SIFT_GATHER_NONE;
    for e in lo..hi {
        if ((valid[e >> 6] >> (e & 63)) & 1) == 0 {
            return (false, SIFT_GATHER_NONE);
        }
        if codes[e] == target {
            at = e as u32;
        }
    }
    (true, at)
}

/// Computes `[lo, hi)` element offset range covering active parent rows (`xtest_materialize_rem`).
pub fn active_elem_range(
    held: &[u64],
    doc_valid: Option<&[u64]>,
    offsets: &[u32],
    n_parents: usize,
) -> Option<(u32, u32)> {
    let pwords = n_parents.div_ceil(64);
    let mut found = false;
    let mut lo = 0u32;
    let mut hi = 0u32;
    for w in 0..pwords {
        let bits = held[w] & doc_valid.map_or(!0u64, |dv| dv[w]);
        if bits == 0 {
            continue;
        }
        if !found {
            let first_r = w * 64 + bits.trailing_zeros() as usize;
            lo = offsets[first_r];
            found = true;
        }
        let last_r = w * 64 + 63 - bits.leading_zeros() as usize;
        hi = offsets[last_r + 1];
    }
    (found && lo < hi).then_some((lo, hi))
}

// ---------------------------------------------------------------------------
// Per-test dict-bitmask evaluator (`src/col/f2/agg/unnest/xtest.c`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct XTestConj {
    pub vcol: usize,
    pub kcol: Option<usize>,
    pub op: u32,
    pub is_text: bool,
    pub str_val: Vec<u8>,
    pub i64_val: i64,
    pub dict_gen: u64,
    pub nmatch: u32,
    pub match_code: u32,
    pub lut: Vec<u8>,
}

impl XTestConj {
    /// Prepares per-granule dictionary match state (single code or LUT).
    pub fn prepare_dict(&mut self, n: u32, offs: &[u32], bytes: &[u8], gcx_gen: u64) {
        if gcx_gen != 0 && self.dict_gen == gcx_gen {
            return;
        }
        let mut nmatch = 0u32;
        let mut match_code = 0u32;
        let n_u = n as usize;
        for c in 0..n_u {
            let lo = offs[c] as usize;
            let hi = offs[c + 1] as usize;
            if &bytes[lo..hi] == self.str_val.as_slice() {
                match_code = c as u32;
                nmatch += 1;
            }
        }
        if nmatch > 1 || (nmatch == 1 && n > i32::MAX as u32) {
            self.lut.clear();
            self.lut.reserve(n_u + 4);
            for c in 0..n_u {
                let lo = offs[c] as usize;
                let hi = offs[c + 1] as usize;
                let eq = &bytes[lo..hi] == self.str_val.as_slice();
                let pass = if self.op as i32 == SCMP_EQ { eq } else { !eq };
                self.lut.push(u8::from(pass));
            }
            self.lut.resize(n_u + 4, 0);
        }
        self.dict_gen = gcx_gen;
        self.nmatch = nmatch;
        self.match_code = match_code;
    }

    /// Evaluates an `i64` comparison chunk (`cnt <= VEC_LEN`) into `bits[0..nwords]`.
    pub fn eval_i64_chunk(&self, vals: &[i64], vvalid: Option<&[u64]>, bits: &mut [u64]) {
        let cnt = vals.len();
        let nwords = cnt.div_ceil(64);
        for w in 0..nwords {
            let base = w * 64;
            let lim = (cnt - base).min(64);
            let mut word = 0u64;
            for b in 0..lim {
                let v = vals[base + b];
                let ok = match self.op as i32 {
                    SCMP_EQ => v == self.i64_val,
                    SCMP_NE => v != self.i64_val,
                    SCMP_LT => v < self.i64_val,
                    SCMP_LE => v <= self.i64_val,
                    SCMP_GT => v > self.i64_val,
                    SCMP_GE => v >= self.i64_val,
                    _ => false,
                };
                if ok {
                    word |= 1u64 << b;
                }
            }
            if let Some(vv) = vvalid {
                word &= vv[w];
            }
            bits[w] = word;
        }
    }

    /// Evaluates a `DICT32` code comparison chunk into `bits[0..nwords]`.
    pub fn eval_dict_chunk(
        &self,
        codes: &[u32],
        dict_n: u32,
        vvalid: Option<&[u64]>,
        bits: &mut [u64],
    ) {
        let cnt = codes.len();
        let nwords = cnt.div_ceil(64);
        if self.nmatch == 0 {
            if self.op as i32 == SCMP_NE {
                for w in 0..nwords {
                    let lim = (cnt - w * 64).min(64);
                    let full = if lim == 64 { !0u64 } else { (1u64 << lim) - 1 };
                    bits[w] = vvalid.map_or(full, |vv| full & vv[w]);
                }
            } else {
                bits[..nwords].fill(0);
            }
            return;
        }
        let single = self.nmatch == 1 && dict_n <= i32::MAX as u32;
        for w in 0..nwords {
            let base = w * 64;
            let lim = (cnt - base).min(64);
            let mut word = 0u64;
            if single {
                let target = self.match_code;
                if self.op as i32 == SCMP_EQ {
                    for b in 0..lim {
                        if codes[base + b] == target {
                            word |= 1u64 << b;
                        }
                    }
                } else {
                    for b in 0..lim {
                        if codes[base + b] != target {
                            word |= 1u64 << b;
                        }
                    }
                }
            } else {
                let lut = self.lut.as_slice();
                for b in 0..lim {
                    let c = codes[base + b] as usize;
                    if c < lut.len() && lut[c] != 0 {
                        word |= 1u64 << b;
                    }
                }
            }
            if let Some(vv) = vvalid {
                word &= vv[w];
            }
            bits[w] = word;
        }
    }
}

/// ORs `kinds[i] == SIFT_ELEM_KIND_JNULL` (masked by `kvalid`) into `bits[0..nwords]`.
pub fn or_jnull_chunk(kinds: &[i64], kvalid: Option<&[u64]>, bits: &mut [u64]) {
    let cnt = kinds.len();
    let nwords = cnt.div_ceil(64);
    for w in 0..nwords {
        let base = w * 64;
        let lim = (cnt - base).min(64);
        let mut jw = 0u64;
        for b in 0..lim {
            if kinds[base + b] == SIFT_ELEM_KIND_JNULL {
                jw |= 1u64 << b;
            }
        }
        if let Some(kv) = kvalid {
            jw &= kv[w];
        }
        bits[w] |= jw;
    }
}

/// Evaluates `sift_unnest_any` over 64-aligned `offsets[0..=n_parents]` (relative to `base`)
/// and element bitmap `keep`, writing `yes` and `known` parent bitmasks.
pub fn unnest_any_parents_based(
    offsets: &[u32],
    base: u32,
    n_parents: usize,
    keep: &[u64],
    pmask: &[u64],
    doc_valid: Option<&[u64]>,
    yes: &mut [u64; VEC_WORDS],
    known: &mut [u64; VEC_WORDS],
) {
    let pwords = n_parents.div_ceil(64);
    for w in 0..pwords {
        let active = pmask[w] & doc_valid.map_or(!0u64, |dv| dv[w]);
        known[w] = active;
        let mut yw = 0u64;
        let mut bits = active;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + bit;
            let lo = (offsets[r] - base) as usize;
            let hi = (offsets[r + 1] - base) as usize;
            if lo < hi && range_has_any_bit(keep, lo, hi) {
                yw |= 1u64 << bit;
            }
        }
        yes[w] = yw;
    }
    for w in pwords..VEC_WORDS {
        yes[w] = 0;
        known[w] = 0;
    }
}

/// Evaluates `sift_unnest_any` over 64-aligned relative `offsets[0..=n_parents]` and element
/// bitmap `keep`, writing `yes` and `known` parent bitmasks.
pub fn unnest_any_parents(
    offsets: &[u32],
    n_parents: usize,
    keep: &[u64],
    pmask: &[u64],
    doc_valid: Option<&[u64]>,
    yes: &mut [u64; VEC_WORDS],
    known: &mut [u64; VEC_WORDS],
) {
    unnest_any_parents_based(offsets, 0, n_parents, keep, pmask, doc_valid, yes, known);
}

/// Fused `sift_unnest_any` for a complementary test pair `(keep_a, keep_b)` in a single pass
/// over active parents.
#[allow(clippy::too_many_arguments)]
pub fn unnest_any_parents_pair_based(
    offsets: &[u32],
    base: u32,
    n_parents: usize,
    keep_a: &[u64],
    keep_b: &[u64],
    pmask: &[u64],
    doc_valid: Option<&[u64]>,
    yes_a: &mut [u64; VEC_WORDS],
    yes_b: &mut [u64; VEC_WORDS],
    known_a: &mut [u64; VEC_WORDS],
    known_b: &mut [u64; VEC_WORDS],
) {
    let pwords = n_parents.div_ceil(64);
    for w in 0..pwords {
        let active = pmask[w] & doc_valid.map_or(!0u64, |dv| dv[w]);
        known_a[w] = active;
        known_b[w] = active;
        let mut ya = 0u64;
        let mut yb = 0u64;
        let mut bits = active;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + bit;
            let lo = (offsets[r] - base) as usize;
            let hi = (offsets[r + 1] - base) as usize;
            if lo < hi {
                if range_has_any_bit(keep_a, lo, hi) {
                    ya |= 1u64 << bit;
                }
                if range_has_any_bit(keep_b, lo, hi) {
                    yb |= 1u64 << bit;
                }
            }
        }
        yes_a[w] = ya;
        yes_b[w] = yb;
    }
    for w in pwords..VEC_WORDS {
        yes_a[w] = 0;
        yes_b[w] = 0;
        known_a[w] = 0;
        known_b[w] = 0;
    }
}

/// Computes the element-level boolean complement of `bits_a` over `cnt` elements, masked by
/// `vvalid` (so SQL NULL / missing elements remain 0 in both `bits_a` and `bits_b`).
#[inline]
pub fn complement_chunk_bits(
    bits_a: &[u64],
    cnt: usize,
    vvalid: Option<&[u64]>,
    bits_b: &mut [u64],
) {
    let nwords = cnt.div_ceil(64);
    for w in 0..nwords {
        let lim = (cnt - w * 64).min(64);
        let full = if lim == 64 { !0u64 } else { (1u64 << lim) - 1 };
        let valid_mask = vvalid.map_or(full, |vv| vv[w] & full);
        bits_b[w] = (!bits_a[w]) & valid_mask;
    }
}

#[inline]
fn range_has_any_bit(bm: &[u64], lo: usize, hi: usize) -> bool {
    let w0 = lo >> 6;
    let w1 = (hi - 1) >> 6;
    let m0 = !0u64 << (lo & 63);
    let end_rem = hi & 63;
    let m1 = if end_rem == 0 {
        !0u64
    } else {
        (1u64 << end_rem) - 1
    };
    if w0 == w1 {
        return (bm[w0] & m0 & m1) != 0;
    }
    if (bm[w0] & m0) != 0 {
        return true;
    }
    for &word in &bm[(w0 + 1)..w1] {
        if word != 0 {
            return true;
        }
    }
    (bm[w1] & m1) != 0
}

/// Coalesces 64-aligned element spans `[lo, hi)` (relative to `base`) needed by active parents.
pub fn coalesce_active_spans_based(
    offsets: &[u32],
    base: u32,
    n_parents: usize,
    hi_total: u32,
    pmask: &[u64],
    doc_valid: Option<&[u64]>,
    out_spans: &mut Vec<(u32, u32)>,
) {
    out_spans.clear();
    let pwords = n_parents.div_ceil(64);
    let mut cur: Option<(u32, u32)> = None;
    for w in 0..pwords {
        let mut bits = pmask[w] & doc_valid.map_or(!0u64, |dv| dv[w]);
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let rlo = offsets[r] - base;
            let rhi = offsets[r + 1] - base;
            if rlo >= rhi {
                continue;
            }
            let wlo = rlo & !63u32;
            let whi = hi_total.min((rhi + 63) & !63u32);
            match cur {
                None => cur = Some((wlo, whi)),
                Some((cl, ch)) if wlo <= ch => cur = Some((cl, ch.max(whi))),
                Some(prev) => {
                    out_spans.push(prev);
                    cur = Some((wlo, whi));
                }
            }
        }
    }
    if let Some(last) = cur {
        out_spans.push(last);
    }
}

/// Coalesces 64-aligned element spans `[lo, hi)` needed by active parents in `pmask & doc_valid`.
pub fn coalesce_active_spans(
    offsets: &[u32],
    n_parents: usize,
    hi_total: u32,
    pmask: &[u64],
    doc_valid: Option<&[u64]>,
    out_spans: &mut Vec<(u32, u32)>,
) {
    coalesce_active_spans_based(offsets, 0, n_parents, hi_total, pmask, doc_valid, out_spans);
}

/// Returns the complementary comparison operator for non-NULL values, if any.
pub const fn complement_cmp_op(op: u32) -> Option<u32> {
    match op as i32 {
        SCMP_EQ => Some(SCMP_NE as u32),
        SCMP_NE => Some(SCMP_EQ as u32),
        SCMP_LT => Some(SCMP_GE as u32),
        SCMP_GE => Some(SCMP_LT as u32),
        SCMP_LE => Some(SCMP_GT as u32),
        SCMP_GT => Some(SCMP_LE as u32),
        _ => None,
    }
}

impl XTestConj {
    pub fn same_predicate(&self, other: &Self) -> bool {
        self.vcol == other.vcol
            && self.kcol == other.kcol
            && self.op == other.op
            && self.is_text == other.is_text
            && self.str_val == other.str_val
            && self.i64_val == other.i64_val
    }

    pub fn is_complement_of(&self, other: &Self) -> bool {
        self.vcol == other.vcol
            && self.is_text == other.is_text
            && self.str_val == other.str_val
            && self.i64_val == other.i64_val
            && complement_cmp_op(self.op) == Some(other.op)
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum XTestExecPlan {
    EvalSolo,
    CopyFrom(usize),
    EvalPair(usize),
    PairedWith(usize),
}

#[derive(Clone, Debug)]
pub struct XTestPart {
    pub conj: Vec<XTestConj>,
}

#[derive(Clone, Debug)]
pub struct XTestItem {
    pub active: bool,
    pub stream: usize,
    pub parts: Vec<XTestPart>,
    pub plan: XTestExecPlan,
}

impl XTestItem {
    pub fn same_spec(&self, other: &Self) -> bool {
        self.active
            && other.active
            && self.stream == other.stream
            && self.parts.len() == other.parts.len()
            && self.parts.iter().zip(&other.parts).all(|(a, b)| {
                a.conj.len() == b.conj.len()
                    && a.conj
                        .iter()
                        .zip(&b.conj)
                        .all(|(x, y)| x.same_predicate(y))
            })
    }

    pub fn is_complement_pair(&self, other: &Self) -> bool {
        self.active
            && other.active
            && self.stream == other.stream
            && self.parts.len() == 1
            && other.parts.len() == 1
            && self.parts[0].conj.len() == 1
            && other.parts[0].conj.len() == 1
            && self.parts[0].conj[0].is_complement_of(&other.parts[0].conj[0])
    }
}

/// Rust-owned `UnXTest` engine (`src/col/f2/agg/unnest/xtest.c`).
#[derive(Clone, Debug)]
pub struct XTestEngine {
    pub items: Vec<XTestItem>,
    pub nactive: usize,
    pub keep: Vec<u64>,
    pub keep2: Vec<u64>,
    pub spans: Vec<(u32, u32)>,
    pub dict_grans: i64,
    pub str_grans: i64,
}

impl XTestEngine {
    pub fn new(ntests: usize) -> Self {
        Self {
            items: (0..ntests)
                .map(|_| XTestItem {
                    active: false,
                    stream: 0,
                    parts: Vec::new(),
                    plan: XTestExecPlan::EvalSolo,
                })
                .collect(),
            nactive: 0,
            keep: Vec::new(),
            keep2: Vec::new(),
            spans: Vec::with_capacity(64),
            dict_grans: 0,
            str_grans: 0,
        }
    }

    pub fn reserve_keep(&mut self, n_elems: usize) {
        let need = n_elems / 64 + 2;
        if self.keep.len() < need {
            self.keep.resize(need, 0);
        }
    }

    pub fn reserve_keep2(&mut self, n_elems: usize) {
        let need = n_elems / 64 + 2;
        if self.keep2.len() < need {
            self.keep2.resize(need, 0);
        }
    }

    /// Deduplicates identical tests and pairs complementary single-conjunct tests on the same
    /// stream so a pair is evaluated in one element scan.
    pub fn finalize_plans(&mut self) {
        let n = self.items.len();
        for item in &mut self.items {
            item.plan = XTestExecPlan::EvalSolo;
        }
        for k in 0..n {
            if !self.items[k].active {
                continue;
            }
            for prev in 0..k {
                if self.items[prev].active
                    && !matches!(self.items[prev].plan, XTestExecPlan::CopyFrom(_))
                    && self.items[prev].same_spec(&self.items[k])
                {
                    self.items[k].plan = XTestExecPlan::CopyFrom(prev);
                    break;
                }
            }
        }
        for k in 0..n {
            if !self.items[k].active || self.items[k].plan != XTestExecPlan::EvalSolo {
                continue;
            }
            for k2 in (k + 1)..n {
                if self.items[k2].active
                    && self.items[k2].plan == XTestExecPlan::EvalSolo
                    && self.items[k].is_complement_pair(&self.items[k2])
                {
                    self.items[k].plan = XTestExecPlan::EvalPair(k2);
                    self.items[k2].plan = XTestExecPlan::PairedWith(k);
                    break;
                }
            }
        }
    }
}
