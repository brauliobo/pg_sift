use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::svec_typed::{SvecPtr, SvecSlice};
use crate::abi::vec::{CSiftAggSlot64, CSiftI128, CSiftTwoLevelHT, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64};
use crate::common::{agg_col_class, agg_is_ext, agg_is_gen, agg_kind_distinct};
use crate::consts::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT, SAGG_COUNT_DISTINCT,
    SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use crate::shared::exec_abi_vec::CSiftVec;
use sift_abi::acc::Acc;
use sift_host::SiftError;

use core::ptr;
use sift_abi::pg::NUMERICOID;
use sift_agg_vexpr::gid::{SMALL_N, map_slots, try_fast_f64_sum};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_simd::bits::{mask_and, mask_to_sel16};
use sift_vec::{SEL_SLACK, VEC_LEN, VEC_WORDS};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSliceFoldFallback {
    pub agg_idx: i32,
    pub kind: u8, // 0 = fold_row all, 1 = agg_gen_fold all, 2 = fold_row filtered(sel_v), 3 = f64_sum fallback
    pub fc: i32,
    pub vbits: *const u64,
}
#[inline]
pub(super) fn selected_float(v: &CSiftVec, row: usize) -> Result<f64, SiftError> {
    match SvecSlice::selected(v, row) {
        Some(SvecSlice::F64(bits)) => Ok(f64::from_bits(bits[0])),
        _ => Err(SiftError::invariant("invalid float vector lane")),
    }
}

#[inline(always)]
pub(crate) unsafe fn fold_groups<T: Copy>(
    acc: *mut T,
    gid: *const u32,
    sel: *const u16,
    n: u16,
    fold: impl Fn(T, usize) -> T,
) {
    unsafe {
        let sel_s = opt_slice(sel, usize::from(n));
        let max_r = sel_s.iter().copied().map(usize::from).max().map_or(0, |m| m + 1);
        let gids = opt_slice(gid, max_r);
        let max_g = sel_s.iter().map(|&r| gids[usize::from(r)] as usize).max().map_or(0, |m| m + 1);
        let accs = opt_slice_mut(acc, max_g);
        for &row in sel_s {
            let row = usize::from(row);
            let slot = &mut accs[gids[row] as usize];
            *slot = fold(*slot, row);
        }
    }
}
pub(crate) unsafe fn sum_groups<V: Copy + Into<i64>>(
    acc: *mut i64,
    gid: *const u32,
    values: *const V,
    sel: *const u16,
    n: u16,
) {
    unsafe {
        let sel_s = opt_slice(sel, usize::from(n));
        let max_r = sel_s.iter().copied().map(usize::from).max().map_or(0, |m| m + 1);
        let vals = opt_slice(values, max_r);
        fold_groups(acc, gid, sel, n, |sum, row| sum.wrapping_add(vals[row].into()));
    }
}
crate::pg_safe_fns! {
    pub(super) gid_compute_minmax(
    v: &CSiftVec,
    fmn: &mut [f64],
    fmx: &mut [f64],
    imn: &mut [i64],
    imx: &mut [i64],
    gid_by_row: &[u32],
    sel_use: &[u16],
) -> Result<(), SiftError> => {
    {
        let max_r = sel_use.iter().copied().map(usize::from).max().map_or(0, |m| m + 1);
        match SvecPtr::from_vec(v) {
            Some(SvecPtr::F64(data)) => {
                let vals = opt_slice(data, max_r);
                fmn.fill(f64::INFINITY);
                fmx.fill(f64::NEG_INFINITY);
                for &row in sel_use {
                    let row = usize::from(row);
                    let group = gid_by_row[row] as usize;
                    let x = f64::from_bits(vals[row]);
                    let (lo, hi) = (&mut fmn[group], &mut fmx[group]);
                    let (a, b) = (*lo, *hi);
                    if !(a < x) && (!x.is_nan() || a.is_nan() || a > b) {
                        *lo = x;
                    }
                    if !(x < b) && (x.is_nan() || !b.is_nan()) {
                        *hi = x;
                    }
                }
            }
            Some(SvecPtr::I64(data) | SvecPtr::Num64(data)) => {
                let vals = opt_slice(data, max_r);
                imn.fill(i64::MAX);
                imx.fill(i64::MIN);
                for &row in sel_use {
                    let row = usize::from(row);
                    let group = gid_by_row[row] as usize;
                    let x = vals[row];
                    imn[group] = imn[group].min(x);
                    imx[group] = imx[group].max(x);
                }
            }
            _ => return Err(SiftError::invariant("invalid group minmax vector")),
        }
    }
    Ok(())
};
}
#[inline]
pub fn gid_compact_sel(rows: &[u16], m0: Option<&[u64]>, m1: Option<&[u64]>, out: &mut [u16]) -> u16 {
    let n = rows.len() as u16;
    if rows.first() == Some(&0) && rows.last() == Some(&(n - 1)) {
        let words = rows.len().div_ceil(64);
        let (m0, m1) = if m0.is_none() { (m1, m0) } else { (m0, m1) };
        let mut both = [0u64; VEC_WORDS];
        if let Some(m0) = m0 {
            both[..words].copy_from_slice(&m0[..words]);
        }
        if let Some(m1) = m1 {
            mask_and(&mut both, &m1[..words], rows.len());
        }
        return mask_to_sel16(out, &both, n);
    }
    let mut nv = 0usize;
    for &r in rows {
        let ru = usize::from(r);
        let ok0 = m0.is_none_or(|m| ((m[ru >> 6] >> (ru & 63)) & 1) != 0);
        let ok1 = m1.is_none_or(|m| ((m[ru >> 6] >> (ru & 63)) & 1) != 0);
        if ok0 && ok1 {
            out[nv] = r;
            nv += 1;
        }
    }
    nv as u16
}
crate::pg_safe_fns! {
    pub(super) gid_sum_i128(
    sum: &mut [CSiftI128],
    v: &CSiftVec,
    gid_by_row: &[u32],
    sel: &[u16],
) -> Result<(), SiftError> => {
    let nv = sel.len() as u16;
    {
        match SvecPtr::from_vec(v) {
            Some(SvecPtr::I32(data)) => {
                let mut sum64 = [0i64; VEC_LEN];
                sum_groups(sum64.as_mut_ptr(), gid_by_row.as_ptr(), data, sel.as_ptr(), nv);
                for (dst, &x) in sum.iter_mut().zip(&sum64) {
                    *dst = CSiftI128 { lo: x as u64, hi: x >> 63 };
                }
            }
            Some(SvecPtr::I64(data) | SvecPtr::Num64(data)) => {
                let max_r = sel.iter().copied().map(usize::from).max().map_or(0, |m| m + 1);
                let vals = opt_slice(data, max_r);
                fold_groups(sum.as_mut_ptr(), gid_by_row.as_ptr(), sel.as_ptr(), nv, |total, row| {
                    i128::from(total).wrapping_add(i128::from(vals[row])).into()
                });
            }
            _ => return Err(SiftError::invariant("invalid group sum vector")),
        }
    }
    Ok(())
};
}
#[inline]
pub(crate) unsafe fn set_slot_ext(set: &CAggSet, slot: *const CSiftAggSlot64) -> *mut u8 {
    unsafe {
        let tlht: *const CSiftTwoLevelHT = set.tlht.cast::<CSiftTwoLevelHT>();
        if !tlht.is_null() {
            let t = &*tlht;
            if !t.two_level {
                t.single.state_ptr(slot)
            } else {
                let b = ((*slot).hash64 >> 56) as usize;
                t.buckets[b].state_ptr(slot)
            }
        } else {
            set.ht.state_ptr(slot)
        }
    }
}
crate::pg_safe_fns! {
    gid_fold_fallback_or_count_star(
    set: &CAggSet,
    gslots: &[*mut CSiftAggSlot64],
    j: usize,
    kind: u32,
    fclause: i32,
    off: usize,
    fb_out: &mut [CSliceFoldFallback],
    n_fb: &mut usize,
) => {
        if kind == SAGG_COUNT_STAR && fclause == 0 {
            for &slot in gslots {
                let st = opt_slice_mut(set_slot_ext(set, slot), off + core::mem::size_of::<Acc>());
                let acc = &mut *st[off..].as_mut_ptr().cast::<Acc>();
                acc.n += 1;
            }
            return;
        }
        if *n_fb < fb_out.len() {
            fb_out[*n_fb] =
                CSliceFoldFallback { agg_idx: j as i32, kind: u8::from(agg_is_gen(kind)), fc: 0, vbits: ptr::null() };
            *n_fb += 1;
        }
    };
#[inline(never)]
    gid_fold_slice_noscratch(
    g: &CSiftAggGroup,
    set: &CAggSet,
    n: u16,
    dist_tiers: bool,
    fb_out: &mut [CSliceFoldFallback],
) -> usize => {
        let spec = &*g.spec;
        let (naggs, offs) = (spec.calls.len(), opt_slice(g.off, spec.calls.len()));
        let gslots = &g.slots[..usize::from(n)];
        let mut n_fb = 0usize;
        for (j, a) in spec.calls[..naggs].iter().enumerate() {
            let cls = agg_col_class(a.arg.typid, a.arg.scale);
            let dist_fusable = a.kind == SAGG_COUNT_DISTINCT
                && a.nxcols == 0
                && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL);
            if dist_tiers && dist_fusable {
                continue;
            }
            gid_fold_fallback_or_count_star(set, gslots, j, a.kind, a.fclause, offs[j] as usize, fb_out, &mut n_fb);
        }
        n_fb
    };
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
    fb_out: &mut [CSliceFoldFallback],
) -> Result<usize, SiftError> {
    unsafe {
        let spec = &*g.spec;
        let (naggs, offs) = (spec.calls.len(), g.off);
        let (gsel, gslots) = (g.sel.as_ptr(), &g.slots[..usize::from(n)]);
        let filters_active = g.filters_active;
        let fmasks = g.fmasks.cast_const();
        let mut gid_by_row_buf = [0u32; VEC_LEN];
        let mut uniq_buf = [ptr::null_mut(); CAP];
        let mut all_cnt_buf = [0i64; CAP];
        let mut cnt_buf = [0i64; CAP];
        let mut sel_v = [0u16; SEL_CAP];
        let mut cached_fclause = -1i32;
        let mut cached_valid: *const u64 = ptr::null();
        let (mut cached_nv, mut cached_cnt_ok, mut mm_fclause) = (0u16, false, -1i32);
        let mut mm_vec: *const CSiftVec = ptr::null();
        let mut fmn_buf = [0.0; CAP];
        let mut fmx_buf = [0.0; CAP];
        let mut imn_buf = [0i64; CAP];
        let mut imx_buf = [0i64; CAP];
        let (mut ng, mut mapped, mut n_fb) = (0usize, false, 0usize);
        let sel_v = &mut sel_v[..];
        let (offs_s, argvec_s) = (opt_slice(offs, naggs), opt_slice(argvec, naggs));
        for (j, a) in spec.calls[..naggs].iter().enumerate() {
            let (kind, typid, scale, derive) = (a.kind, a.arg.typid, a.arg.scale, a.arg.derive);
            let (nxcols, fclause) = (a.nxcols, a.fclause);
            let off = offs_s[j] as usize;
            let v_ptr = argvec_s[j].cast_const();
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
                let v = &*v_ptr;
                v.nan_ptr().is_null()
                    && (kind == SAGG_COUNT
                        || ((kind == SAGG_SUM || kind == SAGG_AVG)
                            && !sum_wide
                            && (v.ty() == SVEC_I32
                                || v.ty() == SVEC_I64
                                || v.ty() == SVEC_NUM64
                                || (v.ty() == SVEC_F64 && !exact_float)))
                        || ((kind == SAGG_MIN || kind == SAGG_MAX)
                            && (v.ty() == SVEC_I64 || v.ty() == SVEC_NUM64 || v.ty() == SVEC_F64)))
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
                let len = usize::from(n);
                ng = map_slots(
                    gslots,
                    &g.sel[..len],
                    &mut gid_by_row_buf,
                    &mut uniq_buf,
                    &mut all_cnt_buf,
                    <*mut _>::addr,
                );
                set.last_ng = ng as u16;
                set.last_n = n;
                mapped = true;
            }
            let v_is_f64 = !v_ptr.is_null() && (*v_ptr).ty() == SVEC_F64;
            if use_gid && (ng * 2 <= usize::from(n) || v_is_f64) {
                let gid_by_row = gid_by_row_buf.as_ptr();
                let uniq = &uniq_buf[..ng];
                let all_cnt = &all_cnt_buf[..ng];
                let fc = if filters_active { fclause } else { 0 };
                let vbits = if kind == SAGG_COUNT_STAR || (*v_ptr).all_valid {
                    ptr::null()
                } else {
                    (*v_ptr).valid_mut_ptr().cast_const()
                };
                let (sel_use, cnt_use, nv): (*const u16, &[i64], u16) = if fc == 0 && vbits.is_null() {
                    (gsel, all_cnt, n)
                } else {
                    if fc != cached_fclause || vbits != cached_valid {
                        let fbits = if fc > 0 { Some((*fmasks).bits(fc - 1).as_slice()) } else { None };
                        let vslice = (!vbits.is_null()).then(|| opt_slice(vbits, VEC_WORDS));
                        cached_nv = gid_compact_sel(opt_slice(gsel, usize::from(n)), fbits, vslice, sel_v);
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
                                let slot = uniq[gid_by_row_buf[usize::from(r)] as usize];
                                let st = opt_slice_mut(set_slot_ext(set, slot), off + core::mem::size_of::<Acc>());
                                let acc = &mut *st[off..].as_mut_ptr().cast::<Acc>();
                                acc.n += 1;
                            }
                        } else if n_fb < fb_out.len() {
                            fb_out[n_fb] = CSliceFoldFallback { agg_idx: j as i32, kind: 2, fc, vbits };
                            n_fb += 1;
                        }
                        continue;
                    }
                    if !cached_cnt_ok {
                        cnt_buf[..ng].fill(0);
                        fold_groups(cnt_buf.as_mut_ptr(), gid_by_row, sel_v.as_ptr(), nv_cur, |count, _| count + 1);
                        cached_cnt_ok = true;
                    }
                    (sel_v.as_ptr(), &cnt_buf[..ng], nv_cur)
                };
                let acc_at = |bg: usize| -> *mut Acc {
                    opt_slice_mut(set_slot_ext(set, uniq[bg]), off + core::mem::size_of::<Acc>())[off..]
                        .as_mut_ptr()
                        .cast()
                };
                if kind == SAGG_COUNT_STAR || kind == SAGG_COUNT {
                    for (bg, &c_bg) in cnt_use.iter().enumerate() {
                        (*acc_at(bg)).n += c_bg;
                    }
                } else if kind == SAGG_SUM || kind == SAGG_AVG {
                    let v = &*v_ptr;
                    if v.ty() == SVEC_F64 {
                        let try_ok = try_fast_f64_sum(
                            &gid_by_row_buf,
                            crate::guard::opt_slice(sel_use, usize::from(nv)),
                            cnt_use,
                            |r| selected_float(v, r),
                            |bg| (*acc_at(bg)).fsum_has_nan(),
                            |bg, sum, bin, zero, n| (*acc_at(bg)).fsum_add_bin(sum, bin, zero, n),
                        )?;
                        if !try_ok && n_fb < fb_out.len() {
                            fb_out[n_fb] = CSliceFoldFallback { agg_idx: j as i32, kind: 3, fc, vbits };
                            n_fb += 1;
                        }
                        continue;
                    }
                    let mut sum128 = [CSiftI128::default(); CAP];
                    gid_sum_i128(&mut sum128[..ng], v, &gid_by_row_buf, opt_slice(sel_use, usize::from(nv)))?;
                    for (bg, &c_bg) in cnt_use.iter().enumerate() {
                        if c_bg > 0 {
                            let acc = &mut *acc_at(bg);
                            acc.add_int(sum128[bg].into());
                            acc.n += c_bg;
                        }
                    }
                } else {
                    let is_min = kind == SAGG_MIN;
                    let v = &*v_ptr;
                    let is_f64 = v.ty() == SVEC_F64;
                    if mm_fclause != fc || mm_vec != v_ptr {
                        gid_compute_minmax(
                            v,
                            &mut fmn_buf[..ng],
                            &mut fmx_buf[..ng],
                            &mut imn_buf[..ng],
                            &mut imx_buf[..ng],
                            &gid_by_row_buf,
                            opt_slice(sel_use, usize::from(nv)),
                        )?;
                        mm_fclause = fc;
                        mm_vec = v_ptr;
                    }
                    for (bg, &c_bg) in cnt_use.iter().enumerate() {
                        if c_bg > 0 {
                            let acc = &mut *acc_at(bg);
                            if is_f64 {
                                let buf = if is_min { &fmn_buf } else { &fmx_buf };
                                acc.offer_f64(is_min, buf[bg]);
                            } else {
                                let buf = if is_min { &imn_buf } else { &imx_buf };
                                acc.offer_int(is_min, buf[bg]);
                            }
                            acc.n += c_bg;
                        }
                    }
                }
                continue;
            }
            gid_fold_fallback_or_count_star(set, gslots, j, kind, fclause, off, fb_out, &mut n_fb);
        }
        Ok(n_fb)
    }
}
pub(crate) unsafe fn sift_rs_group_gid_fold_slice(
    g: &CSiftAggGroup,
    set: &mut CAggSet,
    n: u16,
    argvec: *const *mut CSiftVec,
    fb_out: &mut [CSliceFoldFallback],
) -> Result<usize, SiftError> {
    unsafe {
        if n == 0 {
            return Ok(0);
        }
        let dist_tiers = !g.dist_done && g.dist_count_pieces == 0;
        let exact_float = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
        let (last_n, last_ng, gid_skip) = (set.last_n, set.last_ng, set.gid_skip);
        let high_card = last_n >= 16 && u32::from(last_ng) * 2 > u32::from(last_n);
        let skip_gid = high_card && (gid_skip & 15) != 0;
        set.gid_skip = if high_card { gid_skip.wrapping_add(1) } else { 0 };
        if n < 16 || skip_gid {
            return Ok(gid_fold_slice_noscratch(g, set, n, dist_tiers, fb_out));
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
            );
        }
        gid_fold_slice_with_cap::<VEC_LEN, { VEC_LEN + SEL_SLACK }>(g, set, n, argvec, dist_tiers, exact_float, fb_out)
    }
}
