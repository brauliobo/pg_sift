//! Live C-ABI exports for `src/agg/group/compact.h`, replacing `src/agg/group/gid_fold.c` (564 LOC).
//!
//! Vectorized per-group accumulation over `SiftSaltedHT` and `SiftCompact` using the
//! active `sift_aggk` SIMD kernels. Rare non-vectorized / generic / exact-float fallback
//! aggregates are collected into a small worklist and run in the thin C shell so zero
//! PG callbacks or `siglongjmp` unwinds ever cross a Rust frame.

use crate::agg::exec::abi::misc::sift_agg_exact_float;
use crate::agg::exec::filter::pivot::sift_fmasks_bits;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::NUMERICOID;

use sift_vec::{SEL_SLACK, VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::vec::{CSiftAggSlot64, CSiftTwoLevelHT};
use crate::agg::exec::abi::vec::{CSiftI128, CSiftVec, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64};

use crate::agg::exec::abi::agg::{CAggSet, CSiftAggGroup};
use crate::agg::exec::{
    abi::agg::CAggAcc,
    common::{agg_col_class, agg_is_ext, agg_is_gen, agg_kind_distinct, f8_takes},
    consts::{
        SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT,
        SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    },
};

const FSUM_BITS: i32 = 26;
use crate::abi::consts::FSUM_FLAG_SHIFT;
use crate::abi::consts::FSUM_TOP_SHIFT;
const FSUM_NAN: u64 = 1;
const FSUM_POS_ZERO: u64 = 8;

use crate::agg::exec::group::dist_tiered::sift_ht_ext_ptr;

unsafe extern "C" {
    fn ldexp(x: f64, exp: c_int) -> f64;
}

/// Fallback descriptor returned from Rust to C for aggregates that must invoke `fold_row`
/// or `agg_gen_fold` outside Rust frames.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCompactFoldFallback {
    pub agg_idx: i32,
    pub wo: i32,
    pub is_f64_sum: bool,
    pub all_valid: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSliceFoldFallback {
    pub agg_idx: i32,
    pub kind: u8, // 0 = fold_row all, 1 = agg_gen_fold all, 2 = fold_row filtered(sel_v), 3 = f64_sum fallback
    pub fc: i32,
    pub vbits: *const u64,
}

#[inline]
fn ceil_log2_u32(v: u32) -> u32 {
    if v <= 1 {
        0
    } else {
        32 - (v - 1).leading_zeros()
    }
}

#[inline]
fn fsum_top(a: &CAggAcc) -> i32 {
    ((((a.n as u64) >> FSUM_TOP_SHIFT) & 0xff) as i32) - 1
}

#[inline]
pub(crate) fn fsum_has_nan(a: &CAggAcc) -> bool {
    (((a.n as u64) >> FSUM_FLAG_SHIFT) & FSUM_NAN) != 0
}

#[inline]
fn fsum_set_top(a: &mut CAggAcc, top: i32) {
    let n = (a.n as u64) & !(0xffu64 << FSUM_TOP_SHIFT);
    a.n = (n | (((top + 1) as u64) << FSUM_TOP_SHIFT)) as i64;
}

#[inline]
fn fsum_raise(a: &mut CAggAcc, top: i32) {
    let cur = fsum_top(a);
    if cur >= 0 {
        let delta = top - cur;
        let mut c = [a.v0 as i64, a.v1, a.aux];
        for k in (0..3).rev() {
            c[k] = if (k as i32) >= delta {
                c[(k as i32 - delta) as usize]
            } else {
                0
            };
        }
        a.v0 = c[0] as u64;
        a.v1 = c[1];
        a.aux = c[2];
    }
    fsum_set_top(a, top);
}

#[inline]
pub(crate) fn fsum_fast_bin_ok(bits: u64, bin: &mut i32) -> bool {
    let exp = ((bits >> 52) & 0x7ff) as i32;
    if exp == 0 || exp == 0x7ff {
        return false;
    }
    let top = (exp - 1 + 52) / FSUM_BITS;
    let shift = (top * FSUM_BITS - (exp - 1)) as u32;
    if (*bin >= 0 && top != *bin) || (bits & ((1u64 << shift) - 1)) != 0 {
        return false;
    }
    *bin = top;
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn gid_try_fast_f64_sum(
    exact_float: bool,
    v_data: *const f64,
    gid_by_row: *const u32,
    sel_use: *const u16,
    nv: u16,
    cnt_use: &[i64],
    ng: usize,
    mut acc_ptr: impl FnMut(usize) -> *mut CAggAcc,
) -> bool {
    if exact_float {
        return false;
    }
    for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
        if c_bg > 0 {
            // SAFETY: caller guarantees `acc_ptr(bg)` is a valid `CAggAcc`.
            if fsum_has_nan(unsafe { &*acc_ptr(bg) }) {
                return false;
            }
        }
    }
    let mut fsum_buf = [MaybeUninit::<f64>::uninit(); VEC_LEN];
    let mut pzero_buf = [MaybeUninit::<u8>::uninit(); VEC_LEN];
    let mut bin = -1i32;
    // SAFETY: `gid_sum_f64_try` initializes `pzero[..ng]` and `fsum[..ng]` before reading.
    let (fsum, pzero) = unsafe {
        (
            core::slice::from_raw_parts_mut(fsum_buf.as_mut_ptr().cast::<f64>(), ng),
            core::slice::from_raw_parts_mut(pzero_buf.as_mut_ptr().cast::<u8>(), ng),
        )
    };
    // SAFETY: runs fast f64 sum when eligible.
    let ok = unsafe { gid_sum_f64_try(v_data, gid_by_row, sel_use, nv, ng, fsum, pzero, &mut bin) };
    if ok {
        for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
            if c_bg > 0 {
                // SAFETY: caller guarantees `acc_ptr(bg)` is writable.
                unsafe { gid_fsum_deposit(&mut *acc_ptr(bg), fsum[bg], bin, pzero[bg], c_bg) };
            }
        }
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn gid_compute_minmax(
    is_f64: bool,
    ng: usize,
    fmn: *mut f64,
    fmx: *mut f64,
    imn: *mut i64,
    imx: *mut i64,
    gid_by_row: *const u32,
    v_data: *const c_void,
    sel_use: *const u16,
    nv: u16,
) {
    // SAFETY: dispatches to the matching `minmax_gid_*` kernel with valid pointers covering `ng`.
    unsafe {
        if is_f64 {
            core::slice::from_raw_parts_mut(fmn, ng).fill(f64::INFINITY);
            core::slice::from_raw_parts_mut(fmx, ng).fill(f64::NEG_INFINITY);
            (crate::agg::exec::common::aggk().minmax_gid_f64)(
                fmn,
                fmx,
                gid_by_row,
                v_data.cast(),
                sel_use,
                nv,
            );
        } else {
            core::slice::from_raw_parts_mut(imn, ng).fill(i64::MAX);
            core::slice::from_raw_parts_mut(imx, ng).fill(i64::MIN);
            (crate::agg::exec::common::aggk().minmax_gid_i64)(
                imn,
                imx,
                gid_by_row,
                v_data.cast(),
                sel_use,
                nv,
            );
        }
    }
}

#[inline]
pub(crate) fn i128_add(acc: &mut CSiftI128, add: CSiftI128) {
    let a = ((acc.hi as u64 as u128) << 64) | u128::from(acc.lo);
    let b = ((add.hi as u64 as u128) << 64) | u128::from(add.lo);
    let r = a.wrapping_add(b);
    acc.lo = r as u64;
    acc.hi = (r >> 64) as i64;
}

#[inline]
pub(crate) unsafe fn gid_fsum_deposit(acc: &mut CAggAcc, sum: f64, bin: i32, pzero: u8, cnt: i64) {
    if pzero != 0 {
        acc.n |= (FSUM_POS_ZERO << FSUM_FLAG_SHIFT) as i64;
    }
    if bin >= 0 && sum != 0.0 {
        if bin > fsum_top(acc) {
            fsum_raise(acc, bin);
        }
        let top = fsum_top(acc);
        if top - bin < 3 {
            let mut cols = [acc.v0 as i64, acc.v1, acc.aux];
            let exp = 1074 - bin * FSUM_BITS;
            let scaled = if (-1022..=1023).contains(&exp) {
                (sum * f64::from_bits(((1023 + exp) as u64) << 52)) as i64
            } else {
                // SAFETY: pure libm `ldexp` for extreme exponents outside normal power-of-two range.
                let v = unsafe { ldexp(sum, exp) };
                v as i64
            };
            cols[(top - bin) as usize] = cols[(top - bin) as usize].wrapping_add(scaled);
            acc.v0 = cols[0] as u64;
            acc.v1 = cols[1];
            acc.aux = cols[2];
        }
    }
    acc.n = acc.n.wrapping_add(cnt);
}

#[inline]
pub(crate) unsafe fn gid_map_ptrs(
    ptrs: *const *mut c_void,
    sel: *const u16,
    n: u16,
    gid_by_row: &mut [u32; VEC_LEN],
    uniq: &mut [*mut c_void; VEC_LEN],
    all_cnt: &mut [i64; VEC_LEN],
) -> u32 {
    // SAFETY: delegates to raw-pointer implementation; caller slices have `VEC_LEN` elements.
    unsafe {
        gid_map_ptrs_raw(
            ptrs,
            sel,
            n,
            gid_by_row.as_mut_ptr(),
            uniq.as_mut_ptr(),
            all_cnt.as_mut_ptr(),
        )
    }
}

#[inline]
pub(crate) unsafe fn gid_map_ptrs_raw(
    ptrs: *const *mut c_void,
    sel: *const u16,
    n: u16,
    gid_by_row: *mut u32,
    uniq: *mut *mut c_void,
    all_cnt: *mut i64,
) -> u32 {
    let bits = ceil_log2_u32(2 * u32::from(n)).max(5);
    let ht_cap = 1usize << bits;
    let mask = (ht_cap - 1) as u32;
    let mut ht_ptr_buf = [MaybeUninit::<*mut c_void>::uninit(); 2 * VEC_LEN];
    let mut ht_id_buf = [MaybeUninit::<u16>::uninit(); 2 * VEC_LEN];
    // SAFETY: zero-initializes only `ht_cap` entries (<= 2 * VEC_LEN).
    unsafe {
        ptr::write_bytes(ht_ptr_buf.as_mut_ptr(), 0, ht_cap);
    }
    let ht_ptr = ht_ptr_buf.as_mut_ptr().cast::<*mut c_void>();
    let ht_id = ht_id_buf.as_mut_ptr().cast::<u16>();
    let mut ng = 0u32;

    for k in 0..usize::from(n) {
        // SAFETY: `ptrs` covers `n`; `h < ht_cap`; `ht_id[h]` is written whenever `ht_ptr[h]` becomes non-null.
        unsafe {
            let p = *ptrs.add(k);
            let mut h = ((((p as usize) >> 4) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
                >> (64 - bits)) as u32;
            while !(*ht_ptr.add(h as usize)).is_null() && *ht_ptr.add(h as usize) != p {
                h = (h + 1) & mask;
            }
            if (*ht_ptr.add(h as usize)).is_null() {
                *ht_ptr.add(h as usize) = p;
                *ht_id.add(h as usize) = ng as u16;
                *all_cnt.add(ng as usize) = 0;
                *uniq.add(ng as usize) = p;
                ng += 1;
            }
            let bg = u32::from(*ht_id.add(h as usize));
            let r = usize::from(*sel.add(k));
            *gid_by_row.add(r) = bg;
            *all_cnt.add(bg as usize) += 1;
        }
    }
    ng
}

#[inline]
pub(crate) unsafe fn gid_compact_sel(
    sel: *const u16,
    n: u16,
    m0: *const u64,
    m1: *const u64,
    out: &mut [u16; VEC_LEN + SEL_SLACK],
) -> u16 {
    if n > 0
        // SAFETY: `sel` covers `n`.
        && unsafe { *sel } == 0
        // SAFETY: `sel` covers `n - 1`.
        && unsafe { *sel.add(usize::from(n) - 1) } == n - 1
    {
        // SAFETY: invokes SIMD bitmap kernels from `sift_aggk`.
        let to_sel = unsafe { crate::agg::exec::common::aggk().mask_to_sel16 };
        if !m0.is_null() && !m1.is_null() {
            let mut comb = [0u64; VEC_WORDS];
            // SAFETY: valid masks for `n` bits.
            unsafe {
                (crate::agg::exec::common::aggk().mask_and)(comb.as_mut_ptr(), m0, m1, n);
                return to_sel(out.as_mut_ptr(), comb.as_ptr(), n);
            }
        }
        let m = if !m0.is_null() { m0 } else { m1 };
        // SAFETY: valid mask for `n` bits.
        return unsafe { to_sel(out.as_mut_ptr(), m, n) };
    }
    let mut nv = 0usize;
    for k in 0..usize::from(n) {
        // SAFETY: `sel` covers `n`.
        let r = unsafe { *sel.add(k) };
        let ru = usize::from(r);
        let ok0 = m0.is_null()
            // SAFETY: `m0` covers word `ru >> 6`.
            || ((unsafe { *m0.add(ru >> 6) } >> (ru & 63)) & 1) != 0;
        let ok1 = m1.is_null()
            // SAFETY: `m1` covers word `ru >> 6`.
            || ((unsafe { *m1.add(ru >> 6) } >> (ru & 63)) & 1) != 0;
        if ok0 && ok1 {
            out[nv] = r;
            nv += 1;
        }
    }
    nv as u16
}

#[inline]
pub(crate) unsafe fn gid_sum_f64_try(
    v: *const f64,
    gid_by_row: *const u32,
    sel: *const u16,
    nv: u16,
    ng: usize,
    fsum: &mut [f64],
    pzero: &mut [u8],
    bin_out: &mut i32,
) -> bool {
    let mut bin = -1i32;
    pzero[..ng].fill(0);
    fsum[..ng].fill(0.0);
    for k in 0..usize::from(nv) {
        // SAFETY: `sel` covers `nv`, `v` covers `sel[k]`, and `gid_by_row[r] < ng`.
        let (val, g) = unsafe {
            let r = usize::from(*sel.add(k));
            (*v.add(r), *gid_by_row.add(r) as usize)
        };
        let bits = val.to_bits();
        if (bits << 1) == 0 {
            if bits == 0 {
                pzero[g] = 1;
            }
            continue;
        }
        if !fsum_fast_bin_ok(bits, &mut bin) {
            return false;
        }
        fsum[g] += val;
    }
    if bin >= 0 {
        for &val in &fsum[..ng] {
            if !val.is_finite() {
                return false;
            }
        }
    }
    *bin_out = bin;
    true
}

#[inline]
pub(crate) unsafe fn gid_sum_i128(
    sum: &mut [CSiftI128; VEC_LEN],
    v: &CSiftVec,
    gid_by_row: *const u32,
    sel: *const u16,
    nv: u16,
    ng: usize,
) {
    if v.r#type == SVEC_I32 {
        let mut sum64 = [0i64; VEC_LEN];
        // SAFETY: invokes `sum_gid_i32` with valid arrays.
        unsafe {
            (crate::agg::exec::common::aggk().sum_gid_i32)(
                sum64.as_mut_ptr(),
                gid_by_row,
                v.data.cast(),
                sel,
                nv,
            )
        };
        for bg in 0..ng {
            let x = sum64[bg];
            sum[bg] = CSiftI128 {
                lo: x as u64,
                hi: if x < 0 { -1 } else { 0 },
            };
        }
        return;
    }
    sum[..ng].fill(CSiftI128::default());
    // SAFETY: invokes `sum_gid_i64_to_i128` with valid arrays.
    unsafe {
        (crate::agg::exec::common::aggk().sum_gid_i64_to_i128)(
            sum.as_mut_ptr().cast(),
            gid_by_row,
            v.data.cast(),
            sel,
            nv,
        )
    };
}

#[inline]
unsafe fn set_slot_ext(set: &CAggSet, slot: *const CSiftAggSlot64) -> *mut u8 {
    let tlht: *const CSiftTwoLevelHT = set.tlht;
    if !tlht.is_null() {
        // SAFETY: `tlht` is a valid `CSiftTwoLevelHT`.
        let t = unsafe { &*tlht };
        if !t.two_level {
            // SAFETY: `t.single` owns `slot`.
            unsafe { sift_ht_ext_ptr(&t.single, slot) }
        } else {
            // SAFETY: reads `slot->hash64` to select bucket.
            let b = (unsafe { (*slot).hash64 } >> 56) as usize;
            // SAFETY: `t.buckets[b]` owns `slot`.
            unsafe { sift_ht_ext_ptr(&t.buckets[b], slot) }
        }
    } else {
        // SAFETY: `set->ht` owns `slot`.
        unsafe { sift_ht_ext_ptr(&set.ht, slot) }
    }
}

/// Vectorized per-group fold for `SiftSaltedHT` / `SiftTwoLevelHT` (`sift_rs_group_gid_fold_slice`).
/// Returns the number of fallback entries written to `fb_out` (up to `fb_cap`).
///
/// # Safety
/// All pointers must be valid for their respective counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_gid_fold_slice(
    g_raw: *mut c_void,
    set_raw: *mut c_void,
    n: u16,
    argvec: *const *mut CSiftVec,
    fb_out: *mut CSliceFoldFallback,
    fb_cap: usize,
) -> usize {
    if n == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `g_raw`, `set_raw`, and `g->spec` are valid.
    let (g, set, spec) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        (g, &mut *set_raw.cast::<CAggSet>(), &*g.spec)
    };
    let naggs = spec.naggs as usize;
    let aggs = spec.agg;
    let offs = g.off;
    let gsel = g.sel.as_ptr();
    let gslots = g.slots.as_ptr();
    let filters_active = g.filters_active;
    let fmasks = g.fmasks.cast_const();
    let dist_tiers = !g.dist_done && g.dist_count_pieces == 0;
    // SAFETY: reads `sift_agg_exact_float`.
    let exact_float = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);

    let last_n = set.last_n;
    let last_ng = set.last_ng;
    let gid_skip = set.gid_skip;
    let high_card = last_n >= 16 && u32::from(last_ng) * 2 > u32::from(last_n);
    let skip_gid = high_card && (gid_skip & 15) != 0;
    set.gid_skip = if high_card {
        gid_skip.wrapping_add(1)
    } else {
        0
    };

    let mut gid_by_row = [0u32; VEC_LEN];
    let mut uniq = [ptr::null_mut::<c_void>(); VEC_LEN];
    let mut all_cnt = [0i64; VEC_LEN];
    let mut cnt = [0i64; VEC_LEN];
    let mut sel_v = [0u16; VEC_LEN + SEL_SLACK];
    let mut cached_fclause: i32 = -1;
    let mut cached_valid: *const u64 = ptr::null();
    let mut cached_nv: u16 = 0;
    let mut cached_cnt_ok = false;
    let mut mm_fclause: i32 = -1;
    let mut mm_vec: *const CSiftVec = ptr::null();
    let mut fmn = [0.0f64; VEC_LEN];
    let mut fmx = [0.0f64; VEC_LEN];
    let mut imn = [0i64; VEC_LEN];
    let mut imx = [0i64; VEC_LEN];
    let mut ng = 0usize;
    let mut mapped = false;
    let mut n_fb = 0usize;

    for j in 0..naggs {
        // SAFETY: `aggs` covers `naggs` entries.
        let a = unsafe { &*aggs.add(j) };
        let kind = a.kind;
        let typid = a.arg.typid;
        let scale = a.arg.scale;
        let derive = a.arg.derive;
        let nxcols = a.nxcols;
        let fclause = a.fclause;
        // SAFETY: reads `g->off[j]`.
        let off = unsafe { *offs.add(j) } as usize;
        // SAFETY: reads `argvec[j]`.
        let v_ptr = unsafe { *argvec.add(j) }.cast_const();

        let cls = agg_col_class(typid, scale);
        let dist_fusable = kind == SAGG_COUNT_DISTINCT
            && nxcols == 0
            && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL);
        if dist_tiers && dist_fusable {
            continue;
        }

        let sum_wide = (kind == SAGG_SUM || kind == SAGG_AVG) && derive > 0 && typid == NUMERICOID;
        let vec_ok = if kind == SAGG_COUNT_STAR {
            true
        } else if !v_ptr.is_null() {
            // SAFETY: `v_ptr` is non-null.
            let v = unsafe { &*v_ptr };
            v.nan.is_null()
                && (kind == SAGG_COUNT
                    || ((kind == SAGG_SUM || kind == SAGG_AVG)
                        && !sum_wide
                        && (v.r#type == SVEC_I32
                            || v.r#type == SVEC_I64
                            || v.r#type == SVEC_NUM64
                            || (v.r#type == SVEC_F64 && !exact_float)))
                    || ((kind == SAGG_MIN || kind == SAGG_MAX)
                        && (v.r#type == SVEC_I64
                            || v.r#type == SVEC_NUM64
                            || v.r#type == SVEC_F64)))
        } else {
            false
        };

        let use_gid = !skip_gid
            && n >= 16
            && !agg_is_gen(kind)
            && !agg_kind_distinct(kind)
            && !agg_is_ext(kind, typid)
            && kind != SAGG_ARG_MIN
            && kind != SAGG_ARG_MAX
            && kind != SAGG_GROUPING
            && vec_ok;

        if use_gid && !mapped {
            // SAFETY: maps `g->slots[0..n]` to dense group ids.
            ng = unsafe {
                gid_map_ptrs(
                    gslots.cast(),
                    gsel,
                    n,
                    &mut gid_by_row,
                    &mut uniq,
                    &mut all_cnt,
                )
            } as usize;
            set.last_ng = ng as u16;
            set.last_n = n;
            mapped = true;
        }

        let v_is_f64 = !v_ptr.is_null()
            // SAFETY: `v_ptr` is non-null.
            && unsafe { (*v_ptr).r#type == SVEC_F64 };
        if use_gid && (ng * 2 <= usize::from(n) || v_is_f64) {
            let fc = if filters_active { fclause } else { 0 };
            let vbits = if kind == SAGG_COUNT_STAR
                // SAFETY: `v_ptr` is valid when `kind != SAGG_COUNT_STAR`.
                || unsafe { (*v_ptr).all_valid }
            {
                ptr::null()
            } else {
                // SAFETY: `v_ptr` is valid.
                unsafe { (*v_ptr).valid.cast_const() }
            };

            let (sel_use, cnt_use, nv): (*const u16, &[i64], u16) = if fc == 0 && vbits.is_null() {
                (gsel, &all_cnt, n)
            } else {
                if fc != cached_fclause || vbits != cached_valid {
                    let fbits = if fc > 0 {
                        // SAFETY: fetches clause bitmap.
                        unsafe { sift_fmasks_bits(fmasks.cast(), fc - 1) }
                    } else {
                        ptr::null()
                    };
                    // SAFETY: compacts selection vector.
                    cached_nv = unsafe { gid_compact_sel(gsel, n, fbits, vbits, &mut sel_v) };
                    cached_fclause = fc;
                    cached_valid = vbits;
                    cached_cnt_ok = false;
                }
                let nv_cur = cached_nv;
                if nv_cur == 0 {
                    continue;
                }
                if nv_cur < 8 {
                    if kind == SAGG_COUNT_STAR || kind == SAGG_COUNT {
                        for &r in &sel_v[..usize::from(nv_cur)] {
                            let slot =
                                uniq[gid_by_row[usize::from(r)] as usize].cast::<CSiftAggSlot64>();
                            // SAFETY: increments `acc->n`.
                            unsafe {
                                let acc = &mut *set_slot_ext(set, slot).add(off).cast::<CAggAcc>();
                                acc.n += 1;
                            }
                        }
                    } else if n_fb < fb_cap {
                        // SAFETY: records sparse filtered fallback for C shell.
                        unsafe {
                            *fb_out.add(n_fb) = CSliceFoldFallback {
                                agg_idx: j as i32,
                                kind: 2,
                                fc,
                                vbits,
                            };
                        }
                        n_fb += 1;
                    }
                    continue;
                }
                if !cached_cnt_ok {
                    cnt[..ng].fill(0);
                    // SAFETY: invokes `count_gid` with valid arrays.
                    unsafe {
                        (crate::agg::exec::common::aggk().count_gid)(
                            cnt.as_mut_ptr(),
                            gid_by_row.as_ptr(),
                            sel_v.as_ptr(),
                            nv_cur,
                        );
                    }
                    cached_cnt_ok = true;
                }
                (sel_v.as_ptr(), &cnt, nv_cur)
            };

            if kind == SAGG_COUNT_STAR || kind == SAGG_COUNT {
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    // SAFETY: updates `acc->n`.
                    unsafe {
                        let acc = &mut *set_slot_ext(set, uniq[bg].cast())
                            .add(off)
                            .cast::<CAggAcc>();
                        acc.n += c_bg;
                    }
                }
            } else if kind == SAGG_SUM || kind == SAGG_AVG {
                // SAFETY: `v_ptr` is non-null.
                let v = unsafe { &*v_ptr };
                if v.r#type == SVEC_F64 {
                    // SAFETY: `uniq[bg]` ext slot holds a writable `CAggAcc` at `off`.
                    let try_ok = unsafe {
                        gid_try_fast_f64_sum(
                            false,
                            v.data.cast(),
                            gid_by_row.as_ptr(),
                            sel_use,
                            nv,
                            cnt_use,
                            ng,
                            |bg| {
                                set_slot_ext(set, uniq[bg].cast())
                                    .add(off)
                                    .cast::<CAggAcc>()
                            },
                        )
                    };
                    if !try_ok && n_fb < fb_cap {
                        // SAFETY: records f64 sum fallback.
                        unsafe {
                            *fb_out.add(n_fb) = CSliceFoldFallback {
                                agg_idx: j as i32,
                                kind: 3,
                                fc,
                                vbits,
                            };
                        }
                        n_fb += 1;
                    }
                    continue;
                }
                let mut sum128 = [CSiftI128::default(); VEC_LEN];
                // SAFETY: computes 128-bit sums.
                unsafe { gid_sum_i128(&mut sum128, v, gid_by_row.as_ptr(), sel_use, nv, ng) };
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    if c_bg > 0 {
                        // SAFETY: updates `acc`.
                        unsafe {
                            let acc = &mut *set_slot_ext(set, uniq[bg].cast())
                                .add(off)
                                .cast::<CAggAcc>();
                            let mut s = CSiftI128 {
                                lo: acc.v0,
                                hi: acc.v1,
                            };
                            i128_add(&mut s, sum128[bg]);
                            acc.v0 = s.lo;
                            acc.v1 = s.hi;
                            acc.n += c_bg;
                        }
                    }
                }
            } else {
                let is_min = kind == SAGG_MIN;
                // SAFETY: `v_ptr` is non-null.
                let v = unsafe { &*v_ptr };
                let is_f64 = v.r#type == SVEC_F64;
                if mm_fclause != fc || mm_vec != v_ptr {
                    // SAFETY: computes per-group min/max over active rows.
                    unsafe {
                        gid_compute_minmax(
                            is_f64,
                            ng,
                            fmn.as_mut_ptr(),
                            fmx.as_mut_ptr(),
                            imn.as_mut_ptr(),
                            imx.as_mut_ptr(),
                            gid_by_row.as_ptr(),
                            v.data,
                            sel_use,
                            nv,
                        );
                    }
                    mm_fclause = fc;
                    mm_vec = v_ptr;
                }
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    if c_bg > 0 {
                        // SAFETY: updates `acc`.
                        unsafe {
                            let acc = &mut *set_slot_ext(set, uniq[bg].cast())
                                .add(off)
                                .cast::<CAggAcc>();
                            if is_f64 {
                                let cand = if is_min { fmn[bg] } else { fmx[bg] };
                                let cur = f64::from_bits(acc.v0);
                                if acc.n == 0 || f8_takes(cand, cur, is_min) {
                                    acc.v0 = cand.to_bits();
                                }
                            } else {
                                let cand = if is_min { imn[bg] } else { imx[bg] };
                                let cur = acc.v0 as i64;
                                if acc.n == 0 || if is_min { cand < cur } else { cand > cur } {
                                    acc.v0 = cand as u64;
                                }
                            }
                            acc.n += c_bg;
                        }
                    }
                }
            }
            continue;
        }

        if kind == SAGG_COUNT_STAR && fclause == 0 {
            for k in 0..usize::from(n) {
                // SAFETY: updates `acc->n` for `g->slots[k]`.
                unsafe {
                    let slot = *gslots.add(k);
                    let acc = &mut *set_slot_ext(set, slot).add(off).cast::<CAggAcc>();
                    acc.n += 1;
                }
            }
            continue;
        }

        if n_fb < fb_cap {
            // SAFETY: records fallback for `agg_gen_fold` or `fold_row`.
            unsafe {
                *fb_out.add(n_fb) = CSliceFoldFallback {
                    agg_idx: j as i32,
                    kind: u8::from(agg_is_gen(kind)),
                    fc: 0,
                    vbits: ptr::null(),
                };
            }
            n_fb += 1;
        }
    }
    n_fb
}
