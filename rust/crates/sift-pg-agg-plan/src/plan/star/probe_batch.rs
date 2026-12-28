use crate::plan::abi::star::{
    CSiftStarCursor, CSiftStarProbe, SIFT_STAR_MAX_KEYS, SIFT_STAR_NULL_KEY_HASH, SSC_STR,
    star_date_to_ts_key, star_hash_bytes64, star_is_left, star_mix64, star_period,
};
use crate::plan::bridge::support::{bit_at, host_alloc_in, host_free_ptr};
use crate::plan::star::probe::{
    DICT_CACHE_MAX, ProbeCell, dict_cache_valid, dict_hash_in_cache, free_cells, hash_first,
    key_slot, probe_cell, sift_star_probe_i64, slot_first, with_star_cache,
};
use core::{ptr, slice};
use sift_abi::agg::{SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_abi::plan_star::CSiftStarDim;
use sift_pg_agg_abi::vector::CSiftStrView;
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
const PROBE_AHEAD: usize = 16;
const PROBE_MEMO_SLOTS: usize = 256;
const PROBE_MEMO_WORDS: usize = PROBE_MEMO_SLOTS / 64;
#[inline]
const fn lo_holds(d: &CSiftStarDim, lo: i64, x: i64) -> bool {
    x > lo || (d.shape.lo_inc && x == lo)
}
#[inline]
const fn hi_holds(d: &CSiftStarDim, hi: i64, x: i64) -> bool {
    x < hi || (d.shape.hi_inc && x == hi)
}
struct StabArgs<'a0> {
    d: &'a0 CSiftStarDim,
    node: u32,
    nl: u32,
    nr: u32,
    p: u32,
    x: i64,
    out: *mut u32,
    cap: u32,
    n: u32,
}
unsafe fn stab(
    StabArgs {
        d,
        node,
        nl,
        nr,
        p,
        x,
        out,
        cap,
        mut n,
    }: StabArgs<'_>,
) -> u32 {
    unsafe {
        let node_max = *d.rng_max.add(node as usize);
        if (cap == 1 && n > 0) || nl > p || !hi_holds(d, node_max, x) {
            return n;
        }
        if nl == nr {
            if n < cap {
                *out.add(n as usize) = *d.rng_ord.add(nl as usize);
            }
            return n + 1;
        }
        let mid = nl + (nr - nl) / 2;
        n = stab(StabArgs {
            d,
            node: 2 * node,
            nl,
            nr: mid,
            p,
            x,
            out,
            cap,
            n,
        });
        stab(StabArgs {
            d,
            node: 2 * node + 1,
            nl: mid + 1,
            nr,
            p,
            x,
            out,
            cap,
            n,
        })
    }
}
unsafe fn range_hits(d: &CSiftStarDim, x: i64, out: *mut u32, cap: u32) -> u32 {
    unsafe {
        let (mut lo, mut hi) = (0u32, d.nrng);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if lo_holds(d, *d.rng_lo.add(mid as usize), x) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return 0;
        }
        if d.rng_disjoint {
            if !hi_holds(d, *d.rng_hi.add((lo - 1) as usize), x) {
                return 0;
            }
            if cap > 0 {
                *out = *d.rng_ord.add((lo - 1) as usize);
            }
            return 1;
        }
        stab(StabArgs {
            d,
            node: 1,
            nl: 0,
            nr: d.rng_size - 1,
            p: lo - 1,
            x,
            out,
            cap,
            n: 0,
        })
    }
}
#[inline(always)]
fn range_first(d: &CSiftStarDim, p: &CSiftStarProbe, r: u32, cur: &mut CSiftStarCursor) -> u32 {
    unsafe {
        let mut c = ProbeCell::default();
        probe_cell(p.key[0], r, false, &mut c);
        cur.hit_at = 0;
        cur.nhit = if c.isnull {
            0
        } else {
            range_hits(d, c.i, cur.hit, cur.hit_cap)
        };
        if cur.nhit > 0 { *cur.hit + 1 } else { 0 }
    }
}
#[inline(always)]
unsafe fn first_match(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    gate: *const u64,
    r: u32,
    cur: &mut CSiftStarCursor,
) -> u32 {
    unsafe {
        if !bit_at(gate, r) {
            return 0;
        }
        if star_period(d.shape.mode) {
            range_first(d, p, r, cur)
        } else {
            hash_first(d, p, r)
        }
    }
}
#[inline(always)]
fn next_match(d: &CSiftStarDim, chain: u32, cur: &mut CSiftStarCursor) -> u32 {
    unsafe {
        if star_period(d.shape.mode) {
            cur.hit_at += 1;
            return if cur.hit_at < cur.nhit {
                *cur.hit.add(cur.hit_at as usize) + 1
            } else {
                0
            };
        }
        if d.dense || d.unique_keys {
            0
        } else {
            *d.next.add((chain - 1) as usize)
        }
    }
}
pub unsafe extern "C" fn sift_star_cursor_init(
    d_ptr: *const CSiftStarDim,
    cur_ptr: *mut CSiftStarCursor,
) {
    unsafe {
        let d = &*d_ptr;
        ptr::write_bytes(cur_ptr, 0, 1);
        let cur = &mut *cur_ptr;
        if d.nrng > 0 {
            cur.hit_cap = if d.rng_disjoint { 1 } else { d.nrng };
            cur.hit = host_alloc_in(ptr::null_mut(), (cur.hit_cap as usize) * 4, false).cast();
        }
    }
}
pub unsafe extern "C" fn sift_star_cursor_free(cur_ptr: *mut CSiftStarCursor) {
    unsafe {
        let cur = &mut *cur_ptr;
        host_free_ptr(cur.hit);
        cur.hit = ptr::null_mut();
    }
}
unsafe fn probe_hashed<const N: usize>(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    unsafe {
        let mut k = [[ProbeCell::default(); N]; PROBE_AHEAD];
        let mut slot = [0u32; PROBE_AHEAD];
        let mut keyed = [false; PROBE_AHEAD];
        let (mut hits, n, mut r0) = (0u32, u32::from(p.n), 0u32);
        while r0 < n {
            let m = (n - r0).min(PROBE_AHEAD as u32) as usize;
            for i in 0..m {
                let r = r0 + i as u32;
                if bit_at(p.active, r) {
                    if let Some(sl) = key_slot(d, p, r, &mut k[i]) {
                        #[cfg(target_arch = "x86_64")]
                        {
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
                    let v = slot_first(d, slot[i], &k[i]);
                    free_cells(&mut k[i], d.shape.nkeys as usize);
                    v
                } else {
                    0
                };
                *match_out.add(r) = res;
                hits += u32::from(res != 0);
            }
            r0 += PROBE_AHEAD as u32;
        }
        hits
    }
}
#[derive(Copy, Clone)]
struct ProbeMemoKey<const N: usize, const W: usize> {
    word: [[u64; W]; N],
    nulls: u32,
}
#[derive(Copy, Clone)]
struct ProbeMemoEntry<const N: usize, const W: usize> {
    word: [[u64; W]; N],
    nulls: u32,
    row: u32,
}
impl<const N: usize, const W: usize> ProbeMemoKey<N, W> {
    #[inline(always)]
    fn matches_entry(&self, other: &ProbeMemoEntry<N, W>) -> bool {
        let mut diff = u64::from(self.nulls ^ other.nulls);
        for k in 0..N {
            diff |= self.word[k][0] ^ other.word[k][0];
            if W == 2 {
                diff |= self.word[k][1] ^ other.word[k][1];
            }
        }
        diff == 0
    }
}
fn probe_memo_eligible(d: &CSiftStarDim, p: &CSiftStarProbe) -> bool {
    let mut codes = 0usize;
    for k in 0..(d.shape.nkeys as usize) {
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
#[derive(Copy, Clone)]
struct MemoColMeta {
    data: *const u8,
    valid: *const u64,
    dict: *const CSiftGranuleDict,
    vtype: u32,
    is_str: bool,
    d2ts: bool,
    all_valid: bool,
}
unsafe fn memo_key_to_slot<const N: usize, const W: usize>(
    cols: &[MemoColMeta; N],
    count: usize,
    ht_mask: u32,
    key: &ProbeMemoKey<N, W>,
    cells: &mut [ProbeCell; N],
    cache: &mut crate::plan::star::probe::StarThreadCache,
) -> u32 {
    unsafe {
        let mut h = 0u64;
        for k in 0..count {
            let cell = cells.get_unchecked_mut(k);
            cell.wire = ptr::null_mut();
            let kh = if ((key.nulls >> k) & 1) != 0 {
                cell.isnull = true;
                SIFT_STAR_NULL_KEY_HASH
            } else {
                cell.isnull = false;
                let c = cols.get_unchecked(k);
                let kw = key.word.get_unchecked(k);
                match c.vtype {
                    SVEC_DICT32 => {
                        let code = kw[0] as u32;
                        let gd = &*c.dict;
                        let off = *gd.off.add(code as usize) as usize;
                        let len = (*gd.off.add(code as usize + 1) as usize) - off;
                        cell.p = gd.bytes.add(off);
                        cell.len = len as u32;
                        if c.is_str {
                            if gd.gcx_gen == 0 || (gd.n as usize) > DICT_CACHE_MAX {
                                let bytes = if len == 0 {
                                    &[]
                                } else {
                                    slice::from_raw_parts(gd.bytes.cast::<u8>().add(off), len)
                                };
                                star_hash_bytes64(bytes)
                            } else {
                                dict_hash_in_cache(cache, gd, code, off, len)
                            }
                        } else {
                            star_mix64(cell.i as u64)
                        }
                    }
                    SVEC_STRVIEW if W == 2 => {
                        let sv = &*(&raw const *kw).cast::<CSiftStrView>();
                        let bytes = sv.as_bytes();
                        cell.p = bytes.as_ptr().cast();
                        cell.len = sv.len;
                        if c.is_str {
                            if bytes.is_empty() {
                                star_hash_bytes64(&[])
                            } else {
                                star_hash_bytes64(bytes)
                            }
                        } else {
                            star_mix64(cell.i as u64)
                        }
                    }
                    SVEC_I32 => {
                        let iv = kw[0] as u32 as i32;
                        cell.i = if c.d2ts {
                            star_date_to_ts_key(iv)
                        } else {
                            i64::from(iv)
                        };
                        star_mix64(cell.i as u64)
                    }
                    SVEC_I64 => {
                        let iv = kw[0] as i64;
                        cell.i = if c.d2ts {
                            star_date_to_ts_key(iv as i32)
                        } else {
                            iv
                        };
                        star_mix64(cell.i as u64)
                    }
                    _ => {
                        cell.i = kw[0] as i64;
                        star_mix64(cell.i as u64)
                    }
                }
            };
            h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
        }
        (h as u32) & ht_mask
    }
}
#[inline(always)]
unsafe fn probe_memo_key_fast<const N: usize, const W: usize, const ALL_VALID: bool>(
    cols: &[MemoColMeta; N],
    null_safe: u32,
    count: usize,
    idx: usize,
    key: &mut ProbeMemoKey<N, W>,
) -> bool {
    unsafe {
        key.nulls = 0;
        for k in 0..count {
            let c = cols.get_unchecked(k);
            let kw = key.word.get_unchecked_mut(k);
            if !ALL_VALID && !c.all_valid && ((*c.valid.add(idx >> 6) >> (idx & 63)) & 1) == 0 {
                if ((null_safe >> k) & 1) == 0 {
                    return false;
                }
                key.nulls |= 1u32 << k;
                *kw = [0; W];
            } else {
                match c.vtype {
                    SVEC_STRVIEW if W == 2 => {
                        let [lo, hi] = *c.data.cast::<[u64; 2]>().add(idx);
                        kw[0] = lo;
                        kw[1] = hi;
                    }
                    SVEC_DICT32 | SVEC_I32 => {
                        kw[0] = u64::from(*c.data.cast::<u32>().add(idx));
                        if W == 2 {
                            kw[1] = 0;
                        }
                    }
                    SVEC_I64 => {
                        kw[0] = *c.data.cast::<u64>().add(idx);
                        if W == 2 {
                            kw[1] = 0;
                        }
                    }
                    _ => {
                        kw[0] = u64::from(*c.data.add(idx));
                        if W == 2 {
                            kw[1] = 0;
                        }
                    }
                }
            }
        }
        true
    }
}
unsafe fn probe_memo_loop<const N: usize, const W: usize, const ALL_VALID: bool>(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    cols: &[MemoColMeta; N],
    count: usize,
    match_out: *mut u32,
) -> u32 {
    unsafe {
        let null_safe = d.shape.null_safe;
        let ht_mask = d.ht_cap - 1;
        let mut used = [0u64; PROBE_MEMO_WORDS];
        let mut memo = [core::mem::MaybeUninit::<ProbeMemoEntry<N, W>>::uninit(); PROBE_MEMO_SLOTS];
        let mut miss_r = [0u32; PROBE_AHEAD];
        let mut miss_memo_slot = [0u8; PROBE_AHEAD];
        let mut miss_ht_slot = [0u32; PROBE_AHEAD];
        let mut miss_keys = [ProbeMemoKey {
            word: [[0; W]; N],
            nulls: 0,
        }; PROBE_AHEAD];
        let mut miss_cells = [[ProbeCell::default(); N]; PROBE_AHEAD];
        let mut hits = 0u32;
        let mut key = ProbeMemoKey {
            word: [[0; W]; N],
            nulls: 0,
        };
        let n = u32::from(p.n);
        let mut r0 = 0u32;
        with_star_cache(|cache| {
            while r0 < n {
                let m = (n - r0).min(PROBE_AHEAD as u32) as usize;
                let mut nmiss = 0usize;
                for i in 0..m {
                    let r = r0 + i as u32;
                    if !bit_at(p.active, r)
                        || !probe_memo_key_fast::<N, W, ALL_VALID>(
                            cols, null_safe, count, r as usize, &mut key,
                        )
                    {
                        *match_out.add(r as usize) = 0;
                        continue;
                    }
                    let mut hash = u64::from(key.nulls);
                    for k in 0..count {
                        let word = key.word.get_unchecked(k);
                        hash = hash.rotate_left(13) ^ word[0];
                        if W == 2 {
                            hash = hash.rotate_left(7) ^ word[1];
                        }
                    }
                    let slot = ((hash.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize)
                        & (PROBE_MEMO_SLOTS - 1);
                    let w = slot >> 6;
                    let bit = 1u64 << (slot & 63);
                    if (*used.get_unchecked(w) & bit) != 0 {
                        let cached = memo.get_unchecked(slot).assume_init_ref();
                        if key.matches_entry(cached) {
                            let row = cached.row;
                            *match_out.add(r as usize) = row;
                            hits += u32::from(row != 0);
                            continue;
                        }
                    }
                    *miss_keys.get_unchecked_mut(nmiss) = key;
                    let sl = memo_key_to_slot(
                        cols,
                        count,
                        ht_mask,
                        miss_keys.get_unchecked(nmiss),
                        miss_cells.get_unchecked_mut(nmiss),
                        cache,
                    );
                    #[cfg(target_arch = "x86_64")]
                    {
                        use core::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
                        _mm_prefetch(d.head.add(sl as usize).cast(), _MM_HINT_T0);
                    }
                    *miss_r.get_unchecked_mut(nmiss) = r;
                    *miss_memo_slot.get_unchecked_mut(nmiss) = slot as u8;
                    *miss_ht_slot.get_unchecked_mut(nmiss) = sl;
                    nmiss += 1;
                }
                for j in 0..nmiss {
                    let row = slot_first(
                        d,
                        *miss_ht_slot.get_unchecked(j),
                        miss_cells.get_unchecked(j),
                    );
                    let slot = usize::from(*miss_memo_slot.get_unchecked(j));
                    let mk = miss_keys.get_unchecked(j);
                    memo.get_unchecked_mut(slot).write(ProbeMemoEntry {
                        word: mk.word,
                        nulls: mk.nulls,
                        row,
                    });
                    *used.get_unchecked_mut(slot >> 6) |= 1u64 << (slot & 63);
                    *match_out.add(*miss_r.get_unchecked(j) as usize) = row;
                    hits += u32::from(row != 0);
                }
                r0 += PROBE_AHEAD as u32;
            }
            hits
        })
    }
}
unsafe fn probe_memo<const N: usize, const W: usize>(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    unsafe {
        let count = if N == SIFT_STAR_MAX_KEYS {
            d.shape.nkeys as usize
        } else {
            N
        };
        let mut cols = [MemoColMeta {
            data: ptr::null(),
            valid: ptr::null(),
            dict: ptr::null(),
            vtype: 0,
            is_str: false,
            d2ts: false,
            all_valid: true,
        }; N];
        let mut all_valid = true;
        for k in 0..count {
            let v = &*p.key[k];
            if !v.all_valid {
                all_valid = false;
            }
            cols[k] = MemoColMeta {
                data: v.data.cast_const().cast::<u8>(),
                valid: v.valid.cast_const(),
                dict: v.dict.cast::<CSiftGranuleDict>(),
                vtype: v.r#type,
                is_str: d.shape.kcls[k] == SSC_STR,
                d2ts: ((d.shape.date_to_ts_mask >> k) & 1) != 0,
                all_valid: v.all_valid,
            };
        }
        if all_valid {
            probe_memo_loop::<N, W, true>(d, p, &cols, count, match_out)
        } else {
            probe_memo_loop::<N, W, false>(d, p, &cols, count, match_out)
        }
    }
}
unsafe fn probe_dict_single(d: &CSiftStarDim, p: &CSiftStarProbe, match_out: *mut u32) -> u32 {
    unsafe {
        let v = &*p.key[0];
        let gd = &*v.dict.cast::<CSiftGranuleDict>();
        let codes = v.data.cast::<u32>();
        let null_safe = (d.shape.null_safe & 1) != 0;
        let dim_addr = ptr::from_ref(d) as usize;
        let (head_addr, bytes_addr) = (d.head as usize, gd.bytes as usize);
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
            let (mut hits, mask) = (0u32, d.ht_cap - 1);
            for r in 0..u32::from(p.n) {
                if !bit_at(p.active, r) {
                    *match_out.add(r as usize) = 0;
                    continue;
                }
                let row = if !v.valid_at(r as usize) {
                    if null_safe {
                        if cache.row_slot.null_row == u32::MAX {
                            let c = ProbeCell {
                                isnull: true,
                                ..ProbeCell::default()
                            };
                            let sl = (star_mix64(SIFT_STAR_NULL_KEY_HASH) as u32) & mask;
                            cache.row_slot.null_row = slot_first(d, sl, slice::from_ref(&c));
                        }
                        cache.row_slot.null_row
                    } else {
                        0
                    }
                } else {
                    let code = (*codes.add(r as usize)) as usize;
                    if cache.row_slot.row_ids[code] == u32::MAX {
                        let off = (*gd.off.add(code)) as usize;
                        let len = ((*gd.off.add(code + 1)) as usize) - off;
                        let c = ProbeCell {
                            p: gd.bytes.add(off),
                            len: len as u32,
                            ..ProbeCell::default()
                        };
                        let h = dict_hash_in_cache(cache, gd, code as u32, off, len);
                        let sl = (star_mix64(h) as u32) & mask;
                        cache.row_slot.row_ids[code] = slot_first(d, sl, slice::from_ref(&c));
                    }
                    cache.row_slot.row_ids[code]
                };
                *match_out.add(r as usize) = row;
                hits += u32::from(row != 0);
            }
            hits
        })
    }
}
unsafe fn probe_single_int<T: Copy>(
    d: &CSiftStarDim,
    p: &CSiftStarProbe,
    match_out: *mut u32,
    to_i64: impl Fn(T) -> i64,
) -> u32 {
    unsafe {
        let v = &*p.key[0];
        let dp = v.data.cast::<T>();
        let n = usize::from(p.n);
        let mut hits = 0u32;
        let all_active = p.active.is_null();
        let all_valid = v.all_valid || v.valid.is_null();
        if all_active && all_valid {
            for r in 0..n {
                let row = sift_star_probe_i64(d, to_i64(*dp.add(r)), true);
                *match_out.add(r) = row;
                hits += u32::from(row != 0);
            }
        } else {
            for r in 0..n {
                let row = if !all_active && !bit_at(p.active, r as u32) {
                    0
                } else if !all_valid && !v.valid_at(r) {
                    sift_star_probe_i64(d, 0, false)
                } else {
                    sift_star_probe_i64(d, to_i64(*dp.add(r)), true)
                };
                *match_out.add(r) = row;
                hits += u32::from(row != 0);
            }
        }
        hits
    }
}
pub unsafe fn sift_rs_star_probe(d: &CSiftStarDim, p: &CSiftStarProbe, match_out: *mut u32) -> u32 {
    unsafe {
        if !star_period(d.shape.mode) && d.shape.nkeys == 1 {
            let v = &*p.key[0];
            if v.nan.is_null()
                && matches!(v.r#type, SVEC_I32 | SVEC_I64)
                && d.shape.kcls[0] != SSC_STR
            {
                return if v.r#type == SVEC_I32 {
                    probe_single_int::<i32>(d, p, match_out, i64::from)
                } else {
                    probe_single_int::<i64>(d, p, match_out, |x| x)
                };
            }
        }
        if !star_period(d.shape.mode) && !d.dense {
            if d.shape.nkeys == 1 && d.shape.kcls[0] == SSC_STR {
                let v0 = &*p.key[0];
                if v0.r#type == SVEC_DICT32 && v0.nan.is_null() && !v0.dict.is_null() {
                    let gd = &*v0.dict.cast::<CSiftGranuleDict>();
                    if gd.gcx_gen != 0 && (gd.n as usize) <= DICT_CACHE_MAX {
                        return probe_dict_single(d, p, match_out);
                    }
                }
            }
            return if probe_memo_eligible(d, p) {
                {
                    let n = d.shape.nkeys as usize;
                    let strings = p.key[..n].iter().any(|&v| (*v).r#type == SVEC_STRVIEW);
                    match (n, strings) {
                        (2, false) => probe_memo::<2, 1>(d, p, match_out),
                        (3, false) => probe_memo::<3, 1>(d, p, match_out),
                        (2, true) => probe_memo::<2, 2>(d, p, match_out),
                        (3, true) => probe_memo::<3, 2>(d, p, match_out),
                        _ => probe_memo::<SIFT_STAR_MAX_KEYS, 2>(d, p, match_out),
                    }
                }
            } else {
                match d.shape.nkeys {
                    1 => probe_hashed::<1>(d, p, match_out),
                    2 => probe_hashed::<2>(d, p, match_out),
                    3 => probe_hashed::<3>(d, p, match_out),
                    _ => probe_hashed::<SIFT_STAR_MAX_KEYS>(d, p, match_out),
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
            let m = first_match(d, p, p.active, r, &mut cur);
            *match_out.add(r as usize) = m;
            hits += u32::from(m != 0);
        }
        hits
    }
}
pub unsafe extern "C" fn sift_star_expand(
    d_ptr: *const CSiftStarDim,
    p_ptr: *const CSiftStarProbe,
    gate: *const u64,
    cur_ptr: *mut CSiftStarCursor,
    fact_idx: *mut u16,
    dim_row: *mut u32,
    cap: u32,
) -> u32 {
    unsafe {
        let (d, p, cur) = (&*d_ptr, &*p_ptr, &mut *cur_ptr);
        let (n, mut out) = (u32::from(p.n), 0u32);
        while cur.row < n && out < cap {
            let r = cur.row;
            if !bit_at(p.active, r) {
                cur.row += 1;
                continue;
            }
            if !cur.in_row {
                cur.chain = first_match(d, p, gate, r, cur);
                cur.in_row = true;
                if cur.chain == 0 {
                    if star_is_left(&d.shape) {
                        *fact_idx.add(out as usize) = r as u16;
                        *dim_row.add(out as usize) = 0;
                        out += 1;
                    }
                    cur.row += 1;
                    cur.in_row = false;
                    continue;
                }
            }
            *fact_idx.add(out as usize) = r as u16;
            *dim_row.add(out as usize) = cur.chain;
            out += 1;
            cur.chain = next_match(d, cur.chain, cur);
            if cur.chain == 0 {
                cur.row += 1;
                cur.in_row = false;
            }
        }
        out
    }
}
pub fn sift_star_cursor_done(cur_ptr: &CSiftStarCursor, n: u16) -> bool {
    cur_ptr.row >= u32::from(n)
}
