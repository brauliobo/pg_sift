use crate::abi::agg::{CAggAcc, CAggSet, CSiftAggGroup};
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::vec::{
    CSiftAggSlot64, CSiftI128, CSiftTwoLevelHT, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64,
};
use crate::common::{agg_col_class, agg_is_ext, agg_is_gen, agg_kind_distinct, f8_takes};
use crate::consts::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use crate::filter::pivot::sift_fmasks_bits;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::NUMERICOID;
use sift_vec::{SEL_SLACK, VEC_LEN, VEC_WORDS};
const SMALL_N: usize = 128;
const SMALL_LINEAR: usize = 8;
use crate::group::dist_tiered::sift_ht_ext_ptr;
use sift_pg_base::abi::consts::{
    FSUM_BITS, FSUM_FLAG_SHIFT, FSUM_HI_SHIFT, FSUM_NAN, FSUM_POS_ZERO,
};
unsafe extern "C" {
    fn ldexp(x: f64, exp: c_int) -> f64;
}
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
    ((((a.n as u64) >> FSUM_HI_SHIFT) & 0xff) as i32) - 1
}
#[inline]
pub fn fsum_has_nan(a: &CAggAcc) -> bool {
    (((a.n as u64) >> FSUM_FLAG_SHIFT) & u64::from(FSUM_NAN)) != 0
}
#[inline]
fn fsum_set_top(a: &mut CAggAcc, top: i32) {
    let n = (a.n as u64) & !(0xffu64 << FSUM_HI_SHIFT);
    a.n = (n | (((top + 1) as u64) << FSUM_HI_SHIFT)) as i64;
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
pub fn fsum_fast_bin_ok(bits: u64, bin: &mut i32) -> bool {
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
pub unsafe fn gid_try_fast_f64_sum(
    exact_float: bool,
    v_data: *const f64,
    gid_by_row: *const u32,
    sel_use: *const u16,
    nv: u16,
    cnt_use: &[i64],
    ng: usize,
    mut acc_ptr: impl FnMut(usize) -> *mut CAggAcc,
) -> bool {
    unsafe {
        if exact_float {
            return false;
        }
        for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
            if c_bg > 0 {
                if fsum_has_nan(&*acc_ptr(bg)) {
                    return false;
                }
            }
        }
        let mut fsum_buf = [MaybeUninit::<f64>::uninit(); VEC_LEN];
        let mut pzero_buf = [MaybeUninit::<u8>::uninit(); VEC_LEN];
        fsum_buf[..ng].fill(MaybeUninit::new(0.0));
        pzero_buf[..ng].fill(MaybeUninit::new(0));
        let mut bin = -1i32;
        let (fsum, pzero) = (
            {
                let ptr: *mut f64 = fsum_buf.as_mut_ptr().cast();
                crate::guard::opt_slice_mut(ptr, ng)
            },
            crate::guard::opt_slice_mut(pzero_buf.as_mut_ptr().cast::<u8>(), ng),
        );
        let ok = gid_sum_f64_try(v_data, gid_by_row, sel_use, nv, ng, fsum, pzero, &mut bin);
        if ok {
            for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                if c_bg > 0 {
                    gid_fsum_deposit(&mut *acc_ptr(bg), fsum[bg], bin, pzero[bg], c_bg);
                }
            }
        }
        ok
    }
}
pub unsafe fn gid_compute_minmax(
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
    unsafe {
        if is_f64 {
            let fmn_u: *mut MaybeUninit<f64> = fmn.cast();
            let fmx_u: *mut MaybeUninit<f64> = fmx.cast();
            crate::guard::opt_slice_mut(fmn_u, ng).fill(MaybeUninit::new(f64::INFINITY));
            crate::guard::opt_slice_mut(fmx_u, ng).fill(MaybeUninit::new(f64::NEG_INFINITY));
            (crate::common::aggk().minmax_gid_f64)(
                fmn,
                fmx,
                gid_by_row,
                v_data.cast(),
                sel_use,
                nv,
            );
        } else {
            let imn_u: *mut MaybeUninit<i64> = imn.cast();
            let imx_u: *mut MaybeUninit<i64> = imx.cast();
            crate::guard::opt_slice_mut(imn_u, ng).fill(MaybeUninit::new(i64::MAX));
            crate::guard::opt_slice_mut(imx_u, ng).fill(MaybeUninit::new(i64::MIN));
            (crate::common::aggk().minmax_gid_i64)(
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
pub fn i128_add(acc: &mut CSiftI128, add: CSiftI128) {
    let a = ((acc.hi as u64 as u128) << 64) | u128::from(acc.lo);
    let b = ((add.hi as u64 as u128) << 64) | u128::from(add.lo);
    let r = a.wrapping_add(b);
    acc.lo = r as u64;
    acc.hi = (r >> 64) as i64;
}
#[inline]
pub unsafe fn gid_fsum_deposit(acc: &mut CAggAcc, sum: f64, bin: i32, pzero: u8, cnt: i64) {
    if pzero != 0 {
        acc.n |= (u64::from(FSUM_POS_ZERO) << FSUM_FLAG_SHIFT) as i64;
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
pub unsafe fn gid_map_ptrs(
    ptrs: *const *mut c_void,
    sel: *const u16,
    n: u16,
    gid_by_row: &mut [u32; VEC_LEN],
    uniq: &mut [*mut c_void; VEC_LEN],
    all_cnt: &mut [i64; VEC_LEN],
) -> u32 {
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
pub unsafe fn gid_map_ptrs_raw(
    ptrs: *const *mut c_void,
    sel: *const u16,
    n: u16,
    gid_by_row: *mut u32,
    uniq: *mut *mut c_void,
    all_cnt: *mut i64,
) -> u32 {
    unsafe {
        if usize::from(n) <= SMALL_N {
            gid_map_ptrs_ht::<{ 2 * SMALL_N }>(ptrs, sel, n, gid_by_row, uniq, all_cnt, true)
        } else {
            gid_map_ptrs_ht::<{ 2 * VEC_LEN }>(ptrs, sel, n, gid_by_row, uniq, all_cnt, false)
        }
    }
}
unsafe fn gid_map_ptrs_ht<const HT_CAP: usize>(
    ptrs: *const *mut c_void,
    sel: *const u16,
    n: u16,
    gid_by_row: *mut u32,
    uniq: *mut *mut c_void,
    all_cnt: *mut i64,
    try_linear: bool,
) -> u32 {
    unsafe {
        let (pointers, rows) = {
            use sift_pg_base::guard::opt_slice;
            (
                opt_slice(ptrs, usize::from(n)),
                opt_slice(sel, usize::from(n)),
            )
        };
        let mut ng = 0u32;
        let mut start = 0usize;
        if try_linear {
            for (idx, &p) in pointers.iter().enumerate() {
                let mut found = None;
                for bg in 0..(ng as usize) {
                    if *uniq.add(bg) == p {
                        found = Some(bg);
                        break;
                    }
                }
                let bg = match found {
                    Some(bg) => bg,
                    None if (ng as usize) < SMALL_LINEAR => {
                        let bg = ng as usize;
                        *uniq.add(bg) = p;
                        *all_cnt.add(bg) = 0;
                        ng += 1;
                        bg
                    }
                    None => break,
                };
                *gid_by_row.add(usize::from(rows[idx])) = bg as u32;
                *all_cnt.add(bg) += 1;
                start = idx + 1;
            }
            if start == pointers.len() {
                return ng;
            }
        }
        let bits = ceil_log2_u32(2 * u32::from(n)).max(5);
        let ht_cap = 1usize << bits;
        let mask = (ht_cap - 1) as u32;
        let mut ht_ptr_buf = [MaybeUninit::<usize>::uninit(); HT_CAP];
        let mut ht_id_buf = [MaybeUninit::<u16>::uninit(); HT_CAP];
        ht_ptr_buf[..ht_cap].fill(MaybeUninit::new(0));
        let ht_ptr = ht_ptr_buf.as_mut_ptr().cast::<usize>();
        let ht_id = ht_id_buf.as_mut_ptr().cast::<u16>();
        for bg in 0..(ng as usize) {
            let p = *uniq.add(bg) as usize;
            let mut h =
                (((p >> 4) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - bits)) as u32;
            while *ht_ptr.add(h as usize) != 0 {
                h = (h + 1) & mask;
            }
            *ht_ptr.add(h as usize) = p;
            *ht_id.add(h as usize) = bg as u16;
        }
        for (&p_raw, &row) in pointers[start..].iter().zip(&rows[start..]) {
            let p = p_raw as usize;
            let mut h =
                (((p >> 4) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - bits)) as u32;
            while *ht_ptr.add(h as usize) != 0 && *ht_ptr.add(h as usize) != p {
                h = (h + 1) & mask;
            }
            if *ht_ptr.add(h as usize) == 0 {
                *ht_ptr.add(h as usize) = p;
                *ht_id.add(h as usize) = ng as u16;
                *all_cnt.add(ng as usize) = 0;
                *uniq.add(ng as usize) = p_raw;
                ng += 1;
            }
            let bg = u32::from(*ht_id.add(h as usize));
            *gid_by_row.add(usize::from(row)) = bg;
            *all_cnt.add(bg as usize) += 1;
        }
        ng
    }
}
#[inline]
pub unsafe fn gid_compact_sel(
    sel: *const u16,
    n: u16,
    m0: *const u64,
    m1: *const u64,
    out: &mut [u16],
) -> u16 {
    unsafe {
        let rows = sift_pg_base::guard::opt_slice(sel, usize::from(n));
        if rows.first() == Some(&0) && rows.last() == Some(&(n - 1)) {
            let to_sel = crate::common::aggk().mask_to_sel16;
            if !m0.is_null() && !m1.is_null() {
                let mut comb = [0u64; VEC_WORDS];
                (crate::common::aggk().mask_and)(comb.as_mut_ptr(), m0, m1, n);
                return to_sel(out.as_mut_ptr(), comb.as_ptr(), n);
            }
            let m = if !m0.is_null() { m0 } else { m1 };
            return to_sel(out.as_mut_ptr(), m, n);
        }
        let mut nv = 0usize;
        for &r in rows {
            let ru = usize::from(r);
            let ok0 = m0.is_null() || (((*m0.add(ru >> 6)) >> (ru & 63)) & 1) != 0;
            let ok1 = m1.is_null() || (((*m1.add(ru >> 6)) >> (ru & 63)) & 1) != 0;
            if ok0 && ok1 {
                out[nv] = r;
                nv += 1;
            }
        }
        nv as u16
    }
}
pub unsafe fn gid_sum_f64_try(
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
pub unsafe fn gid_sum_i128(
    sum: &mut [CSiftI128],
    v: &CSiftVec,
    gid_by_row: *const u32,
    sel: *const u16,
    nv: u16,
    ng: usize,
) {
    unsafe {
        if v.r#type == SVEC_I32 {
            let mut sum64_buf = [MaybeUninit::<i64>::uninit(); VEC_LEN];
            sum64_buf[..ng].fill(MaybeUninit::new(0));
            let sum64 = {
                let ptr: *mut i64 = sum64_buf.as_mut_ptr().cast();
                sift_pg_base::guard::opt_slice_mut(ptr, ng)
            };
            (crate::common::aggk().sum_gid_i32)(
                sum64.as_mut_ptr(),
                gid_by_row,
                v.data.cast(),
                sel,
                nv,
            );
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
        (crate::common::aggk().sum_gid_i64_to_i128)(
            sum.as_mut_ptr().cast(),
            gid_by_row,
            v.data.cast(),
            sel,
            nv,
        );
    }
}
#[inline]
pub(crate) unsafe fn set_slot_ext(set: &CAggSet, slot: *const CSiftAggSlot64) -> *mut u8 {
    unsafe {
        let tlht: *const CSiftTwoLevelHT = set.tlht.cast::<CSiftTwoLevelHT>();
        if !tlht.is_null() {
            let t = &*tlht;
            if !t.two_level {
                sift_ht_ext_ptr(&t.single, slot)
            } else {
                let b = ((*slot).hash64 >> 56) as usize;
                sift_ht_ext_ptr(&t.buckets[b], slot)
            }
        } else {
            sift_ht_ext_ptr(&set.ht, slot)
        }
    }
}
unsafe fn gid_fold_fallback_or_count_star(
    set: &CAggSet,
    gslots: *const *mut CSiftAggSlot64,
    n: u16,
    j: usize,
    kind: u32,
    fclause: i32,
    off: usize,
    fb_out: *mut CSliceFoldFallback,
    fb_cap: usize,
    n_fb: &mut usize,
) {
    unsafe {
        if kind == SAGG_COUNT_STAR && fclause == 0 {
            for k in 0..usize::from(n) {
                let slot = *gslots.add(k);
                let acc = &mut *set_slot_ext(set, slot).add(off).cast::<CAggAcc>();
                acc.n += 1;
            }
            return;
        }
        if *n_fb < fb_cap {
            *fb_out.add(*n_fb) = CSliceFoldFallback {
                agg_idx: j as i32,
                kind: u8::from(agg_is_gen(kind)),
                fc: 0,
                vbits: ptr::null(),
            };
            *n_fb += 1;
        }
    }
}
#[inline(never)]
unsafe fn gid_fold_slice_noscratch(
    g: &CSiftAggGroup,
    set: &CAggSet,
    n: u16,
    dist_tiers: bool,
    fb_out: *mut CSliceFoldFallback,
    fb_cap: usize,
) -> usize {
    unsafe {
        let spec = &*g.spec;
        let (naggs, aggs, offs) = (spec.naggs as usize, spec.agg, g.off);
        let gslots = g.slots.as_ptr();
        let mut n_fb = 0usize;
        for (j, a) in sift_pg_base::guard::opt_slice(aggs, naggs)
            .iter()
            .enumerate()
        {
            let cls = agg_col_class(a.arg.typid, a.arg.scale);
            let dist_fusable = a.kind == SAGG_COUNT_DISTINCT
                && a.nxcols == 0
                && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL);
            if dist_tiers && dist_fusable {
                continue;
            }
            gid_fold_fallback_or_count_star(
                set,
                gslots,
                n,
                j,
                a.kind,
                a.fclause,
                (*offs.add(j)) as usize,
                fb_out,
                fb_cap,
                &mut n_fb,
            );
        }
        n_fb
    }
}
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn gid_fold_slice_with_cap<const CAP: usize, const SEL_CAP: usize>(
    g: &CSiftAggGroup,
    set: &mut CAggSet,
    n: u16,
    argvec: *const *mut CSiftVec,
    dist_tiers: bool,
    exact_float: bool,
    fb_out: *mut CSliceFoldFallback,
    fb_cap: usize,
) -> usize {
    unsafe {
        let spec = &*g.spec;
        let (naggs, aggs, offs) = (spec.naggs as usize, spec.agg, g.off);
        let (gsel, gslots) = (g.sel.as_ptr(), g.slots.as_ptr());
        let filters_active = g.filters_active;
        let fmasks = g.fmasks.cast_const();
        let mut gid_by_row_buf = [MaybeUninit::<u32>::uninit(); VEC_LEN];
        let mut uniq_buf = [MaybeUninit::<*mut CSiftAggSlot64>::uninit(); CAP];
        let mut all_cnt_buf = [MaybeUninit::<i64>::uninit(); CAP];
        let mut cnt_buf = [MaybeUninit::<i64>::uninit(); CAP];
        let mut sel_v = [0u16; SEL_CAP];
        let mut cached_fclause = -1i32;
        let mut cached_valid: *const u64 = ptr::null();
        let (mut cached_nv, mut cached_cnt_ok, mut mm_fclause) = (0u16, false, -1i32);
        let mut mm_vec: *const CSiftVec = ptr::null();
        let mut fmn_buf = [MaybeUninit::<f64>::uninit(); CAP];
        let mut fmx_buf = [MaybeUninit::<f64>::uninit(); CAP];
        let mut imn_buf = [MaybeUninit::<i64>::uninit(); CAP];
        let mut imx_buf = [MaybeUninit::<i64>::uninit(); CAP];
        let (mut ng, mut mapped, mut n_fb) = (0usize, false, 0usize);
        let gid_by_row = gid_by_row_buf.as_mut_ptr().cast::<u32>();
        let sel_v = &mut sel_v[..];
        for (j, a) in sift_pg_base::guard::opt_slice(aggs, naggs)
            .iter()
            .enumerate()
        {
            let (kind, typid, scale, derive) = (a.kind, a.arg.typid, a.arg.scale, a.arg.derive);
            let (nxcols, fclause) = (a.nxcols, a.fclause);
            let off = (*offs.add(j)) as usize;
            let v_ptr = (*argvec.add(j)).cast_const();
            let cls = agg_col_class(typid, scale);
            let dist_fusable = kind == SAGG_COUNT_DISTINCT
                && nxcols == 0
                && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL);
            if dist_tiers && dist_fusable {
                continue;
            }
            let sum_wide =
                (kind == SAGG_SUM || kind == SAGG_AVG) && derive > 0 && typid == NUMERICOID;
            let vec_ok = if kind == SAGG_COUNT_STAR {
                true
            } else if !v_ptr.is_null() {
                let v = &*v_ptr;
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
            let use_gid = !agg_is_gen(kind)
                && !agg_kind_distinct(kind)
                && !agg_is_ext(kind, typid)
                && kind != SAGG_ARG_MIN
                && kind != SAGG_ARG_MAX
                && kind != SAGG_GROUPING
                && vec_ok;
            if use_gid && !mapped {
                ng = gid_map_ptrs_raw(
                    gslots.cast(),
                    gsel,
                    n,
                    gid_by_row,
                    uniq_buf.as_mut_ptr().cast(),
                    all_cnt_buf.as_mut_ptr().cast(),
                ) as usize;
                set.last_ng = ng as u16;
                set.last_n = n;
                mapped = true;
            }
            let v_is_f64 = !v_ptr.is_null() && (*v_ptr).r#type == SVEC_F64;
            if use_gid && (ng * 2 <= usize::from(n) || v_is_f64) {
                let uniq = sift_pg_base::guard::opt_slice(
                    uniq_buf.as_ptr().cast::<*mut CSiftAggSlot64>(),
                    ng,
                );
                let all_cnt = {
                    let ptr: *const i64 = all_cnt_buf.as_ptr().cast();
                    sift_pg_base::guard::opt_slice(ptr, ng)
                };
                let fc = if filters_active { fclause } else { 0 };
                let vbits = if kind == SAGG_COUNT_STAR || (*v_ptr).all_valid {
                    ptr::null()
                } else {
                    (*v_ptr).valid.cast_const()
                };
                let (sel_use, cnt_use, nv): (*const u16, &[i64], u16) = if fc == 0
                    && vbits.is_null()
                {
                    (gsel, all_cnt, n)
                } else {
                    if fc != cached_fclause || vbits != cached_valid {
                        let fbits = if fc > 0 {
                            sift_fmasks_bits(fmasks, fc - 1)
                        } else {
                            ptr::null()
                        };
                        cached_nv = gid_compact_sel(gsel, n, fbits, vbits, sel_v);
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
                                let slot = uniq[*gid_by_row.add(usize::from(r)) as usize];
                                let acc = &mut *set_slot_ext(set, slot).add(off).cast::<CAggAcc>();
                                acc.n += 1;
                            }
                        } else if n_fb < fb_cap {
                            *fb_out.add(n_fb) = CSliceFoldFallback {
                                agg_idx: j as i32,
                                kind: 2,
                                fc,
                                vbits,
                            };
                            n_fb += 1;
                        }
                        continue;
                    }
                    if !cached_cnt_ok {
                        cnt_buf[..ng].fill(MaybeUninit::new(0));
                        (crate::common::aggk().count_gid)(
                            cnt_buf.as_mut_ptr().cast(),
                            gid_by_row,
                            sel_v.as_ptr(),
                            nv_cur,
                        );
                        cached_cnt_ok = true;
                    }
                    let cnt = {
                        let ptr: *const i64 = cnt_buf.as_ptr().cast();
                        sift_pg_base::guard::opt_slice(ptr, ng)
                    };
                    (sel_v.as_ptr(), cnt, nv_cur)
                };
                if kind == SAGG_COUNT_STAR || kind == SAGG_COUNT {
                    for (bg, &c_bg) in cnt_use.iter().enumerate() {
                        let acc = &mut *set_slot_ext(set, uniq[bg]).add(off).cast::<CAggAcc>();
                        acc.n += c_bg;
                    }
                } else if kind == SAGG_SUM || kind == SAGG_AVG {
                    let v = &*v_ptr;
                    if v.r#type == SVEC_F64 {
                        let try_ok = gid_try_fast_f64_sum(
                            false,
                            v.data.cast(),
                            gid_by_row,
                            sel_use,
                            nv,
                            cnt_use,
                            ng,
                            |bg| set_slot_ext(set, uniq[bg]).add(off).cast::<CAggAcc>(),
                        );
                        if !try_ok && n_fb < fb_cap {
                            *fb_out.add(n_fb) = CSliceFoldFallback {
                                agg_idx: j as i32,
                                kind: 3,
                                fc,
                                vbits,
                            };
                            n_fb += 1;
                        }
                        continue;
                    }
                    let mut sum128_buf = [MaybeUninit::<CSiftI128>::uninit(); CAP];
                    sum128_buf[..ng].fill(MaybeUninit::new(CSiftI128::default()));
                    let sum128 = {
                        let ptr: *mut CSiftI128 = sum128_buf.as_mut_ptr().cast();
                        sift_pg_base::guard::opt_slice_mut(ptr, ng)
                    };
                    gid_sum_i128(sum128, v, gid_by_row, sel_use, nv, ng);
                    for (bg, &c_bg) in cnt_use.iter().enumerate() {
                        if c_bg > 0 {
                            let acc = &mut *set_slot_ext(set, uniq[bg]).add(off).cast::<CAggAcc>();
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
                } else {
                    let is_min = kind == SAGG_MIN;
                    let v = &*v_ptr;
                    let is_f64 = v.r#type == SVEC_F64;
                    if mm_fclause != fc || mm_vec != v_ptr {
                        gid_compute_minmax(
                            is_f64,
                            ng,
                            fmn_buf.as_mut_ptr().cast(),
                            fmx_buf.as_mut_ptr().cast(),
                            imn_buf.as_mut_ptr().cast(),
                            imx_buf.as_mut_ptr().cast(),
                            gid_by_row,
                            v.data.cast(),
                            sel_use,
                            nv,
                        );
                        mm_fclause = fc;
                        mm_vec = v_ptr;
                    }
                    for (bg, &c_bg) in cnt_use.iter().enumerate() {
                        if c_bg > 0 {
                            let acc = &mut *set_slot_ext(set, uniq[bg]).add(off).cast::<CAggAcc>();
                            if is_f64 {
                                let buf = if is_min { &fmn_buf } else { &fmx_buf };
                                let cand =
                                    core::ptr::read_unaligned(buf.as_ptr().cast::<f64>().add(bg));
                                if acc.n == 0 || f8_takes(cand, f64::from_bits(acc.v0), is_min) {
                                    acc.v0 = cand.to_bits();
                                }
                            } else {
                                let buf = if is_min { &imn_buf } else { &imx_buf };
                                let cand =
                                    core::ptr::read_unaligned(buf.as_ptr().cast::<i64>().add(bg));
                                let cur = acc.v0 as i64;
                                if acc.n == 0 || if is_min { cand < cur } else { cand > cur } {
                                    acc.v0 = cand as u64;
                                }
                            }
                            acc.n += c_bg;
                        }
                    }
                }
                continue;
            }
            gid_fold_fallback_or_count_star(
                set, gslots, n, j, kind, fclause, off, fb_out, fb_cap, &mut n_fb,
            );
        }
        n_fb
    }
}
pub unsafe fn sift_rs_group_gid_fold_slice(
    g_raw: *mut CSiftAggGroup,
    set_raw: *mut CAggSet,
    n: u16,
    argvec: *const *mut CSiftVec,
    fb_out: *mut CSliceFoldFallback,
    fb_cap: usize,
) -> usize {
    unsafe {
        if n == 0 {
            return 0;
        }
        let g = &*g_raw;
        let set = &mut *set_raw;
        let dist_tiers = !g.dist_done && g.dist_count_pieces == 0;
        let exact_float = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
        let (last_n, last_ng, gid_skip) = (set.last_n, set.last_ng, set.gid_skip);
        let high_card = last_n >= 16 && u32::from(last_ng) * 2 > u32::from(last_n);
        let skip_gid = high_card && (gid_skip & 15) != 0;
        set.gid_skip = if high_card {
            gid_skip.wrapping_add(1)
        } else {
            0
        };
        if n < 16 || skip_gid {
            return gid_fold_slice_noscratch(g, set, n, dist_tiers, fb_out, fb_cap);
        }
        if usize::from(n) <= SMALL_N {
            return gid_fold_slice_with_cap::<SMALL_N, { SMALL_N + SEL_SLACK }>(
                g,
                set,
                n,
                argvec,
                dist_tiers,
                exact_float,
                fb_out,
                fb_cap,
            );
        }
        gid_fold_slice_with_cap::<VEC_LEN, { VEC_LEN + SEL_SLACK }>(
            g,
            set,
            n,
            argvec,
            dist_tiers,
            exact_float,
            fb_out,
            fb_cap,
        )
    }
}
