//! Live C-ABI exports for `src/agg/star/probe.c` (part 2: range segment-tree stabbing,
//! batch probes, probe memoization, dict-row cache, and cursor expansion).

use core::ptr;
use core::slice;

use sift_abi::agg::{SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;

use crate::plan::abi::star::{
    CSiftStarCursor, CSiftStarProbe, SIFT_STAR_MAX_KEYS, SIFT_STAR_NULL_KEY_HASH, SSC_STR,
    star_is_left, star_mix64, star_period,
};
use crate::plan::bridge::pg_common::{bit_at, host_alloc_in, host_free_ptr};
use crate::plan::star::probe::{
    DICT_CACHE_MAX, ProbeCell, dict_cache_valid, dict_hash_in_cache, free_cells, hash_first,
    key_slot, probe_cell, sift_star_probe_i64, slot_first, with_star_cache,
};
use sift_pg_agg_abi::plan_star::CSiftStarDim;

const PROBE_AHEAD: usize = 16;
const PROBE_MEMO_SLOTS: usize = 256;

#[inline]
const fn lo_holds(d: &CSiftStarDim, lo: i64, x: i64) -> bool {
    x > lo || (d.shape.lo_inc && x == lo)
}

#[inline]
const fn hi_holds(d: &CSiftStarDim, hi: i64, x: i64) -> bool {
    x < hi || (d.shape.hi_inc && x == hi)
}

unsafe fn stab(
    d: &CSiftStarDim,
    node: u32,
    nl: u32,
    nr: u32,
    p: u32,
    x: i64,
    out: *mut u32,
    cap: u32,
    mut n: u32,
) -> u32 {
    // SAFETY: `node < 2 * d.rng_size`.
    let node_max = unsafe { *d.rng_max.add(node as usize) };
    if (cap == 1 && n > 0) || nl > p || !hi_holds(d, node_max, x) {
        return n;
    }
    if nl == nr {
        if n < cap {
            // SAFETY: `nl < d.nrng` and `n < cap`.
            unsafe {
                *out.add(n as usize) = *d.rng_ord.add(nl as usize);
            }
        }
        return n + 1;
    }
    let mid = nl + (nr - nl) / 2;
    // SAFETY: left child within `2 * rng_size`.
    n = unsafe { stab(d, 2 * node, nl, mid, p, x, out, cap, n) };
    // SAFETY: right child within `2 * rng_size`.
    unsafe { stab(d, 2 * node + 1, mid + 1, nr, p, x, out, cap, n) }
}

unsafe fn range_hits(d: &CSiftStarDim, x: i64, out: *mut u32, cap: u32) -> u32 {
    let mut lo = 0u32;
    let mut hi = d.nrng;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < d.nrng`.
        if lo_holds(d, unsafe { *d.rng_lo.add(mid as usize) }, x) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return 0;
    }
    if d.rng_disjoint {
        // SAFETY: `lo - 1 < d.nrng`.
        if !hi_holds(d, unsafe { *d.rng_hi.add((lo - 1) as usize) }, x) {
            return 0;
        }
        if cap > 0 {
            // SAFETY: `out` has `cap` elements.
            unsafe {
                *out = *d.rng_ord.add((lo - 1) as usize);
            }
        }
        return 1;
    }
    // SAFETY: segment tree has `d.rng_size` leaves.
    unsafe { stab(d, 1, 0, d.rng_size - 1, lo - 1, x, out, cap, 0) }
}

unsafe fn range_first(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    r: u32,
    cur: &mut CSiftStarCursor,
) -> u32 {
    let mut c = ProbeCell::default();
    // SAFETY: `p.key[0]` covers `r`.
    unsafe { probe_cell(p.key[0], r, false, &mut c) };
    cur.hit_at = 0;
    cur.nhit = if c.isnull {
        0
    } else {
        // SAFETY: `cur.hit` has `cur.hit_cap` elements.
        unsafe { range_hits(d, c.i, cur.hit, cur.hit_cap) }
    };
    if cur.nhit > 0 {
        // SAFETY: `cur.hit` has at least 1 element.
        unsafe { *cur.hit + 1 }
    } else {
        0
    }
}

unsafe fn first_match(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    gate: *const u64,
    r: u32,
    cur: &mut CSiftStarCursor,
) -> u32 {
    // SAFETY: `gate` covers `r`.
    if !unsafe { bit_at(gate, r) } {
        return 0;
    }
    if star_period(d.shape.mode) {
        // SAFETY: `d` is range dim.
        unsafe { range_first(d, p, r, cur) }
    } else {
        // SAFETY: `d` is hash/dense dim.
        unsafe { hash_first(d, p, r) }
    }
}

unsafe fn next_match(d: &CSiftStarDim, chain: u32, cur: &mut CSiftStarCursor) -> u32 {
    if star_period(d.shape.mode) {
        cur.hit_at += 1;
        return if cur.hit_at < cur.nhit {
            // SAFETY: `cur.hit_at < cur.nhit <= cur.hit_cap`.
            unsafe { *cur.hit.add(cur.hit_at as usize) + 1 }
        } else {
            0
        };
    }
    if d.dense || d.unique_keys {
        0
    } else {
        // SAFETY: `chain - 1 < d.nrows`.
        unsafe { *d.next.add((chain - 1) as usize) }
    }
}

/// Initializes a star-join expansion cursor (`sift_star_cursor_init`).
///
/// # Safety
/// `d_ptr` and `cur_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_cursor_init(
    d_ptr: *const CSiftStarDim,
    cur_ptr: *mut CSiftStarCursor,
) {
    // SAFETY: `d_ptr` and `cur_ptr` are valid.
    let d = unsafe { &*d_ptr };
    // SAFETY: zeroes `cur_ptr`.
    unsafe { ptr::write_bytes(cur_ptr, 0, 1) };
    // SAFETY: `cur_ptr` is initialized.
    let cur = unsafe { &mut *cur_ptr };
    if d.nrng > 0 {
        cur.hit_cap = if d.rng_disjoint { 1 } else { d.nrng };
        // SAFETY: allocates `hit` array in `CurrentMemoryContext`.
        cur.hit =
            unsafe { host_alloc_in(ptr::null_mut(), (cur.hit_cap as usize) * 4, false) }.cast();
    }
}

/// Frees buffers owned by `cur` (`sift_star_cursor_free`).
///
/// # Safety
/// `cur_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_cursor_free(cur_ptr: *mut CSiftStarCursor) {
    // SAFETY: `cur_ptr` is valid.
    let cur = unsafe { &mut *cur_ptr };
    // SAFETY: frees `cur.hit` if non-null.
    unsafe { host_free_ptr(cur.hit.cast()) };
    cur.hit = ptr::null_mut();
}

unsafe fn probe_hashed<const N: usize>(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    let mut k = [[ProbeCell::default(); N]; PROBE_AHEAD];
    let mut slot = [0u32; PROBE_AHEAD];
    let mut keyed = [false; PROBE_AHEAD];
    let mut hits = 0u32;
    let n = u32::from(p.n);

    let mut r0 = 0u32;
    while r0 < n {
        let m = (n - r0).min(PROBE_AHEAD as u32) as usize;
        for i in 0..m {
            let r = r0 + i as u32;
            // SAFETY: `p.active` covers `r`.
            if unsafe { bit_at(p.active, r) } {
                // SAFETY: `d` and `p` cover `r`.
                if let Some(sl) = unsafe { key_slot(d, p, r, &mut k[i]) } {
                    #[cfg(target_arch = "x86_64")]
                    // SAFETY: sl is masked to the dimension hash table capacity.
                    unsafe {
                        use core::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
                        _mm_prefetch(d.head.add(sl as usize).cast(), _MM_HINT_T0);
                    }
                    slot[i] = sl;
                    keyed[i] = true;
                    continue;
                }
            }
            keyed[i] = false;
        }
        for i in 0..m {
            let r = (r0 + i as u32) as usize;
            let res = if keyed[i] {
                // SAFETY: `d` is valid hash-form dim.
                let v = unsafe { slot_first(d, slot[i], &k[i]) };
                // SAFETY: frees numeric wires in `k[i]`.
                unsafe { free_cells(&mut k[i], d.shape.nkeys as usize) };
                v
            } else {
                0
            };
            // SAFETY: `match_out` covers `r < n`.
            unsafe {
                *match_out.add(r) = res;
            }
            hits += u32::from(res != 0);
        }
        r0 += PROBE_AHEAD as u32;
    }
    hits
}

#[derive(Copy, Clone)]
struct ProbeMemoKey<const N: usize, const W: usize> {
    word: [[u64; W]; N],
    nulls: u32,
}

impl<const N: usize, const W: usize> ProbeMemoKey<N, W> {
    #[inline(always)]
    fn matches(&self, other: &Self) -> bool {
        self.nulls == other.nulls
            && (0..N).all(|k| {
                self.word[k][0] == other.word[k][0]
                    && (W == 1 || self.word[k][1] == other.word[k][1])
            })
    }
}

unsafe fn probe_memo_eligible(d: &CSiftStarDim, p: &CSiftStarProbe) -> bool {
    let mut codes = 0usize;
    for k in 0..(d.shape.nkeys as usize) {
        // SAFETY: `p.key[k]` is valid.
        let v = unsafe { &*p.key[k] };
        if !v.nan.is_null()
            || !matches!(
                v.r#type,
                SVEC_DICT32 | SVEC_STRVIEW | SVEC_I32 | SVEC_I64 | SVEC_BOOL
            )
        {
            return false;
        }
        if v.r#type == SVEC_DICT32 {
            codes += 1;
        }
    }
    codes > 0 && d.shape.nkeys > 1
}

unsafe fn probe_memo_key<const N: usize, const W: usize>(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    row: u32,
    key: &mut ProbeMemoKey<N, W>,
) -> bool {
    let idx = row as usize;
    let count = if N == SIFT_STAR_MAX_KEYS {
        d.shape.nkeys as usize
    } else {
        N
    };
    for k in 0..count {
        // SAFETY: `p.key[k]` is valid.
        let v = unsafe { &*p.key[k] };
        // SAFETY: `v.valid` covers `idx` when `!v.all_valid`.
        if !unsafe { v.valid_at(idx) } {
            if ((d.shape.null_safe >> k) & 1) == 0 {
                return false;
            }
            key.nulls |= 1u32 << k;
        } else {
            match v.r#type {
                SVEC_STRVIEW if W == 2 => {
                    // SAFETY: `CSiftStrView` is 16 bytes = `[u64; 2]`.
                    let [lo, hi] = unsafe { *v.data.cast::<[u64; 2]>().add(idx) };
                    key.word[k][0] = lo;
                    key.word[k][1] = hi;
                }
                SVEC_DICT32 | SVEC_I32 => {
                    // SAFETY: `v.data` holds `u32` lanes.
                    key.word[k][0] = u64::from(unsafe { *v.data.cast::<u32>().add(idx) });
                }
                SVEC_I64 => {
                    // SAFETY: `v.data` holds `u64` lanes.
                    key.word[k][0] = unsafe { *v.data.cast::<u64>().add(idx) };
                }
                _ => {
                    // SAFETY: `v.data` holds `u8` lanes.
                    key.word[k][0] = u64::from(unsafe { *v.data.cast::<u8>().add(idx) });
                }
            }
        }
    }
    true
}

unsafe fn probe_memo<const N: usize, const W: usize>(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    let empty = ProbeMemoKey {
        word: [[0; W]; N],
        nulls: 0,
    };
    let mut memo = [None; PROBE_MEMO_SLOTS];
    let mut cells = [ProbeCell::default(); N];
    let mut hits = 0u32;

    for r in 0..u32::from(p.n) {
        let mut key = empty;
        // SAFETY: `p.active` and `p.key` cover `r`.
        if !unsafe { bit_at(p.active, r) } || !unsafe { probe_memo_key(d, p, r, &mut key) } {
            // SAFETY: `match_out` covers `r`.
            unsafe { *match_out.add(r as usize) = 0 };
            continue;
        }
        let hash = if W == 1 {
            key.word[0][0].wrapping_mul(31).wrapping_add(key.word[1][0]) ^ u64::from(key.nulls)
        } else {
            let mut hash = u64::from(key.nulls);
            for word in &key.word[..d.shape.nkeys as usize] {
                hash = hash
                    .wrapping_mul(31)
                    .wrapping_add(word[0])
                    .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    .wrapping_add(word[1]);
            }
            hash
        };
        let slot = (star_mix64(hash) as usize) & (PROBE_MEMO_SLOTS - 1);
        let m = match &memo[slot] {
            Some((cached, row)) if key.matches(cached) => *row,
            _ => {
                // SAFETY: memo-eligible lanes never allocate numeric wires. N covers all keys.
                let row = unsafe {
                    key_slot(d, p, r, &mut cells).map_or(0, |sl| slot_first(d, sl, &cells))
                };
                memo[slot] = Some((key, row));
                row
            }
        };
        // SAFETY: `match_out` covers `r`.
        unsafe {
            *match_out.add(r as usize) = m;
        }
        hits += u32::from(m != 0);
    }
    hits
}

unsafe fn probe_dict_single(d: &CSiftStarDim, p: &CSiftStarProbe, match_out: *mut u32) -> u32 {
    // SAFETY: caller verified `p.key[0]` is a valid `SVEC_DICT32` with non-null `dict`.
    let v = unsafe { &*p.key[0] };
    // SAFETY: `v.dict` is a valid `CSiftGranuleDict`.
    let gd = unsafe { &*v.dict.cast::<CSiftGranuleDict>() };
    let codes = v.data.cast::<u32>();
    let null_safe = (d.shape.null_safe & 1) != 0;
    let dim_addr = ptr::from_ref(d) as usize;
    let head_addr = d.head as usize;
    let bytes_addr = gd.bytes as usize;

    with_star_cache(|cache| {
        {
            let rc = &mut cache.row_slot;
            if rc.dim != dim_addr
                || rc.head != head_addr
                || rc.nrows != d.nrows
                || rc.ht_cap != d.ht_cap
                || !dict_cache_valid(gd, rc.dict_gen)
                || rc.bytes != bytes_addr
                || rc.n != gd.n
            {
                rc.dim = dim_addr;
                rc.head = head_addr;
                rc.nrows = d.nrows;
                rc.ht_cap = d.ht_cap;
                rc.dict_gen = gd.gcx_gen;
                rc.bytes = bytes_addr;
                rc.n = gd.n;
                rc.null_row = u32::MAX;
                rc.row_ids[..gd.n as usize].fill(u32::MAX);
            }
        }
        let mut hits = 0u32;
        let mask = d.ht_cap - 1;
        for r in 0..u32::from(p.n) {
            // SAFETY: `p.active` covers `r`.
            if !unsafe { bit_at(p.active, r) } {
                // SAFETY: `match_out` covers `r`.
                unsafe {
                    *match_out.add(r as usize) = 0;
                }
                continue;
            }
            // SAFETY: `v.valid` covers `r` when `!v.all_valid`.
            let row = if !unsafe { v.valid_at(r as usize) } {
                if null_safe {
                    if cache.row_slot.null_row == u32::MAX {
                        let c = ProbeCell {
                            isnull: true,
                            ..ProbeCell::default()
                        };
                        let sl = (star_mix64(SIFT_STAR_NULL_KEY_HASH) as u32) & mask;
                        // SAFETY: `d` is valid hash-form dim.
                        cache.row_slot.null_row = unsafe { slot_first(d, sl, slice::from_ref(&c)) };
                    }
                    cache.row_slot.null_row
                } else {
                    0
                }
            } else {
                // SAFETY: `codes` covers `r`.
                let code = unsafe { *codes.add(r as usize) } as usize;
                if cache.row_slot.row_ids[code] == u32::MAX {
                    // SAFETY: `gd.off` covers `code + 1`.
                    let off = unsafe { *gd.off.add(code) } as usize;
                    // SAFETY: `gd.off` covers `code + 1`.
                    let len = (unsafe { *gd.off.add(code + 1) } as usize) - off;
                    let c = ProbeCell {
                        // SAFETY: `gd.bytes + off` holds `len` bytes.
                        p: unsafe { gd.bytes.add(off) },
                        len: len as u32,
                        ..ProbeCell::default()
                    };
                    // SAFETY: `gd`, `off`, and `len` are valid.
                    let h = unsafe { dict_hash_in_cache(cache, gd, code as u32, off, len) };
                    let sl = (star_mix64(h) as u32) & mask;
                    // SAFETY: `d` is valid hash-form dim.
                    cache.row_slot.row_ids[code] =
                        unsafe { slot_first(d, sl, slice::from_ref(&c)) };
                }
                cache.row_slot.row_ids[code]
            };
            // SAFETY: `match_out` covers `r`.
            unsafe {
                *match_out.add(r as usize) = row;
            }
            hits += u32::from(row != 0);
        }
        hits
    })
}

/// Probes non-lazy dimension `d` with batch `p` (`sift_rs_star_probe`).
///
/// # Safety
/// `d_ptr` (`d.lazy == null`), `p_ptr`, and `match_out` must be valid.
pub unsafe fn sift_rs_star_probe(
    d_ptr: *const CSiftStarDim,
    p_ptr: *const CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    // SAFETY: `d_ptr` and `p_ptr` are valid.
    let d = unsafe { &*d_ptr };
    // SAFETY: `p_ptr` is valid.
    let p = unsafe { &*p_ptr };

    if !star_period(d.shape.mode) && d.shape.nkeys == 1 {
        // SAFETY: the single key vector covers all rows of the batch.
        let v = unsafe { &*p.key[0] };
        if v.nan.is_null() && matches!(v.r#type, SVEC_I32 | SVEC_I64) && d.shape.kcls[0] != SSC_STR
        {
            let mut hits = 0;
            for r in 0..usize::from(p.n) {
                // SAFETY: active, validity, typed lanes and output cover r.
                unsafe {
                    let row = if !bit_at(p.active, r as u32) {
                        0
                    } else if !v.valid_at(r) {
                        sift_star_probe_i64(d, 0, false)
                    } else {
                        let key = if v.r#type == SVEC_I32 {
                            i64::from(*v.data.cast::<i32>().add(r))
                        } else {
                            *v.data.cast::<i64>().add(r)
                        };
                        sift_star_probe_i64(d, key, true)
                    };
                    *match_out.add(r) = row;
                    hits += u32::from(row != 0);
                }
            }
            return hits;
        }
    }
    if !star_period(d.shape.mode) && !d.dense {
        if d.shape.nkeys == 1 && d.shape.kcls[0] == SSC_STR {
            // SAFETY: `p.key[0]` is valid.
            let v0 = unsafe { &*p.key[0] };
            if v0.r#type == SVEC_DICT32 && v0.nan.is_null() && !v0.dict.is_null() {
                // SAFETY: `v0.dict` is a valid `CSiftGranuleDict`.
                let gd = unsafe { &*v0.dict.cast::<CSiftGranuleDict>() };
                if gd.gcx_gen != 0 && (gd.n as usize) <= DICT_CACHE_MAX {
                    // SAFETY: `d`, `p`, and `match_out` are valid.
                    return unsafe { probe_dict_single(d, p, match_out) };
                }
            }
        }
        // SAFETY: `d`, `p`, and `match_out` are valid.
        return if unsafe { probe_memo_eligible(d, p) } {
            // SAFETY: `d`, `p`, and `match_out` are valid.
            unsafe {
                if d.shape.nkeys == 2 {
                    if (*p.key[0]).r#type != SVEC_STRVIEW && (*p.key[1]).r#type != SVEC_STRVIEW {
                        probe_memo::<2, 1>(d, p, match_out)
                    } else {
                        probe_memo::<2, 2>(d, p, match_out)
                    }
                } else if d.shape.nkeys == 3 {
                    probe_memo::<3, 2>(d, p, match_out)
                } else {
                    probe_memo::<SIFT_STAR_MAX_KEYS, 2>(d, p, match_out)
                }
            }
        } else {
            // SAFETY: `d`, `p`, and `match_out` are valid.
            unsafe {
                match d.shape.nkeys {
                    1 => probe_hashed::<1>(d, p, match_out),
                    2 => probe_hashed::<2>(d, p, match_out),
                    3 => probe_hashed::<3>(d, p, match_out),
                    _ => probe_hashed::<SIFT_STAR_MAX_KEYS>(d, p, match_out),
                }
            }
        };
    }

    let mut first = 0u32;
    let mut cur = CSiftStarCursor {
        row: 0,
        chain: 0,
        in_row: false,
        matched: false,
        nhit: 0,
        hit_at: 0,
        hit_cap: 1,
        hit: &mut first,
    };
    let mut hits = 0u32;
    for r in 0..u32::from(p.n) {
        // SAFETY: `d`, `p`, and `cur` are valid.
        let m = unsafe { first_match(d, p, p.active, r, &mut cur) };
        // SAFETY: `match_out` covers `r`.
        unsafe {
            *match_out.add(r as usize) = m;
        }
        hits += u32::from(m != 0);
    }
    hits
}

/// Expands multi-match / range / left star-join pairs up to `cap` (`sift_star_expand`).
///
/// # Safety
/// All pointers must be valid for their respective lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_expand(
    d_ptr: *const CSiftStarDim,
    p_ptr: *const CSiftStarProbe,
    gate: *const u64,
    cur_ptr: *mut CSiftStarCursor,
    fact_idx: *mut u16,
    dim_row: *mut u32,
    cap: u32,
) -> u32 {
    // SAFETY: `d_ptr`, `p_ptr`, and `cur_ptr` are valid.
    let d = unsafe { &*d_ptr };
    // SAFETY: `p_ptr` is valid.
    let p = unsafe { &*p_ptr };
    // SAFETY: `cur_ptr` is uniquely borrowed.
    let cur = unsafe { &mut *cur_ptr };
    let n = u32::from(p.n);
    let mut out = 0u32;

    while cur.row < n && out < cap {
        let r = cur.row;
        // SAFETY: `p.active` covers `r`.
        if !unsafe { bit_at(p.active, r) } {
            cur.row += 1;
            continue;
        }
        if !cur.in_row {
            // SAFETY: `d`, `p`, `gate`, and `cur` are valid.
            cur.chain = unsafe { first_match(d, p, gate, r, cur) };
            cur.in_row = true;
            if cur.chain == 0 {
                if star_is_left(&d.shape) {
                    // SAFETY: `out < cap`.
                    unsafe {
                        *fact_idx.add(out as usize) = r as u16;
                        *dim_row.add(out as usize) = 0;
                    }
                    out += 1;
                }
                cur.row += 1;
                cur.in_row = false;
                continue;
            }
        }
        // SAFETY: `out < cap`.
        unsafe {
            *fact_idx.add(out as usize) = r as u16;
            *dim_row.add(out as usize) = cur.chain;
        }
        out += 1;
        // SAFETY: `cur.chain` is a valid 1-based row of `d`.
        cur.chain = unsafe { next_match(d, cur.chain, cur) };
        if cur.chain == 0 {
            cur.row += 1;
            cur.in_row = false;
        }
    }
    out
}

/// Checks if the expansion cursor has finished all `n` fact rows (`sift_star_cursor_done`).
///
/// # Safety
/// `cur_ptr` must be valid.
pub unsafe extern "C" fn sift_star_cursor_done(cur_ptr: *const CSiftStarCursor, n: u16) -> bool {
    // SAFETY: `cur_ptr` is valid.
    unsafe { (*cur_ptr).row >= u32::from(n) }
}
