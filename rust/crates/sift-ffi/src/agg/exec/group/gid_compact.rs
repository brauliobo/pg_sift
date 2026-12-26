//! Vectorized per-group fold over `SiftCompact` (`sift_rs_group_compact_gid_fold`).

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::ptr;

use sift_agg_vexpr::group_ops::{Acc, agg_nan_op_index, fsum_add};
use sift_vec::{SEL_SLACK, VEC_LEN};

use crate::agg::exec::abi::vec::{CSiftI128, CSiftVec, SVEC_F64, SVEC_I32, SVEC_I64};
use crate::agg::exec::group::cmp::CSiftCompact;
use crate::r3_apv_ffi::group_ffi::nan_mask;

use crate::agg::exec::abi::agg::CSiftAggGroup;
use crate::agg::exec::{
    abi::agg::CAggAcc,
    common::f8_takes,
    consts::{INT8OID, SAGG_AVG, SAGG_COUNT, SAGG_MAX, SAGG_MIN, SAGG_SUM},
};
use crate::agg::exec::{
    abi::misc::sift_agg_exact_float,
    group::gid_fold::{
        CCompactFoldFallback, gid_compact_sel, gid_compute_minmax, gid_map_ptrs_raw, gid_sum_i128,
        gid_try_fast_f64_sum, i128_add,
    },
};

/// Vectorized per-group fold for `SiftCompact` (`sift_rs_group_compact_gid_fold`).
/// Returns the number of fallback aggregates written to `fb_out` (up to `fb_cap`).
///
/// # Safety
/// All pointers must be valid for their respective counts.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_compact_gid_fold(
    c_raw: *mut CSiftCompact,
    g_raw: *mut c_void,
    cslots: *const *mut u64,
    n: u16,
    argvec: *const *mut CSiftVec,
    gid_out: *mut u32,
    uniq_out: *mut *mut u64,
    fb_out: *mut CCompactFoldFallback,
    fb_cap: usize,
) -> usize {
    // SAFETY: `c_raw`, `g_raw`, and `g->spec` are valid.
    let (c, g, spec) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        (&*c_raw, g, &*g.spec)
    };
    let naggs = spec.naggs as usize;
    let aggs = spec.agg;
    let gsel = g.sel.as_ptr();

    let mut gid_buf = [MaybeUninit::<u32>::uninit(); VEC_LEN];
    let mut uniq_buf = [MaybeUninit::<*mut c_void>::uninit(); VEC_LEN];
    let mut all_cnt_buf = [MaybeUninit::<i64>::uninit(); VEC_LEN];
    let mut cnt_buf = [MaybeUninit::<i64>::uninit(); VEC_LEN];
    let mut sel_v_buf = [MaybeUninit::<u16>::uninit(); VEC_LEN + SEL_SLACK];
    let mut cached_valid: *const u64 = ptr::null();
    let mut cached_nv: u16 = 0;
    let mut mm_vec: *const CSiftVec = ptr::null();
    let mut fmn_buf = [MaybeUninit::<f64>::uninit(); VEC_LEN];
    let mut fmx_buf = [MaybeUninit::<f64>::uninit(); VEC_LEN];
    let mut imn_buf = [MaybeUninit::<i64>::uninit(); VEC_LEN];
    let mut imx_buf = [MaybeUninit::<i64>::uninit(); VEC_LEN];
    let mut n_fb = 0usize;

    // SAFETY: `cslots` and `gsel` cover `n`; `gid_map_ptrs_raw` initializes `uniq[..ng]`,
    // `all_cnt[..ng]`, and `gid_by_row[r]` for every active row `r` in `gsel[..n]`.
    let ng = unsafe {
        gid_map_ptrs_raw(
            cslots.cast(),
            gsel,
            n,
            gid_buf.as_mut_ptr().cast(),
            uniq_buf.as_mut_ptr().cast(),
            all_cnt_buf.as_mut_ptr().cast(),
        )
    } as usize;
    let gid_by_row = gid_buf.as_ptr().cast::<u32>();
    // SAFETY: `uniq[..ng]` and `all_cnt[..ng]` were initialized by `gid_map_ptrs_raw`.
    let (uniq, all_cnt) = unsafe {
        (
            core::slice::from_raw_parts(uniq_buf.as_ptr().cast::<*mut c_void>(), ng),
            core::slice::from_raw_parts(all_cnt_buf.as_ptr().cast::<i64>(), ng),
        )
    };
    let cnt_ptr = cnt_buf.as_mut_ptr().cast::<i64>();
    let sel_v_ptr = sel_v_buf.as_mut_ptr().cast::<[u16; VEC_LEN + SEL_SLACK]>();

    // SAFETY: reads `sift_agg_exact_float`.
    let exact_float = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);

    for j in 0..naggs {
        // SAFETY: `c.word` covers `naggs`.
        let wo = unsafe { *c.word.add(j) } as i32;
        if wo < 0 {
            continue;
        }
        let wo_u = wo as usize;
        // SAFETY: indexes `spec->agg[j]` and `argvec[j]`.
        let a = unsafe { &*aggs.add(j) };
        let kind = a.kind;
        let typid = a.arg.typid;
        // SAFETY: `argvec[j]` is valid.
        let v_ptr = unsafe { *argvec.add(j) }.cast_const();
        // SAFETY: `v_ptr` is valid.
        let v = unsafe { &*v_ptr };

        let (sel_use, cnt_use, nv): (*const u16, &[i64], u16) = if v.all_valid {
            (gsel, all_cnt, n)
        } else {
            if v.valid.cast_const() != cached_valid {
                // SAFETY: compacts selection vector against `v.valid`; initializes `sel_v[..cached_nv]`.
                cached_nv =
                    unsafe { gid_compact_sel(gsel, n, v.valid, ptr::null(), &mut *sel_v_ptr) };
                if cached_nv > 0 {
                    // SAFETY: zeroes `cnt[..ng]` and populates per-group counts.
                    unsafe {
                        ptr::write_bytes(cnt_ptr, 0, ng);
                        (crate::agg::exec::common::aggk().count_gid)(
                            cnt_ptr,
                            gid_by_row,
                            sel_v_ptr.cast(),
                            cached_nv,
                        );
                    }
                }
                cached_valid = v.valid.cast_const();
            }
            // SAFETY: `cnt[..ng]` was initialized when `cached_nv > 0` (and not read if `cached_nv == 0`).
            (
                sel_v_ptr.cast(),
                unsafe { core::slice::from_raw_parts(cnt_ptr, ng) },
                cached_nv,
            )
        };
        if nv == 0 {
            continue;
        }

        if v.r#type == SVEC_F64 && (kind == SAGG_SUM || kind == SAGG_AVG) {
            // SAFETY: `uniq[bg] + wo_u` points to a 4-word `CAggAcc` in compact slot.
            let try_ok = unsafe {
                gid_try_fast_f64_sum(
                    exact_float,
                    v.data.cast(),
                    gid_by_row,
                    sel_use,
                    nv,
                    cnt_use,
                    ng,
                    |bg| uniq[bg].cast::<u64>().add(wo_u).cast::<CAggAcc>(),
                )
            };
            if !try_ok {
                if !exact_float {
                    let nmask = nan_mask(agg_nan_op_index(kind, typid));
                    let data = v.data.cast::<f64>();
                    for k in 0..usize::from(nv) {
                        // SAFETY: `sel_use` covers `nv`, `r < VEC_LEN`, `bg < ng`, and `uniq[bg] + wo_u` is a 4-word `CAggAcc`.
                        unsafe {
                            let r = usize::from(*sel_use.add(k));
                            let bg = *gid_by_row.add(r) as usize;
                            let acc_c = &mut *uniq[bg].cast::<u64>().add(wo_u).cast::<CAggAcc>();
                            let mut acc = Acc {
                                n: acc_c.n,
                                v0: acc_c.v0,
                                v1: acc_c.v1,
                                aux: acc_c.aux,
                            };
                            fsum_add(&mut acc, *data.add(r), nmask);
                            acc.n += 1;
                            acc_c.n = acc.n;
                            acc_c.v0 = acc.v0;
                            acc_c.v1 = acc.v1;
                            acc_c.aux = acc.aux;
                        }
                    }
                } else if n_fb < fb_cap {
                    // SAFETY: records fallback for thin C shell.
                    unsafe {
                        *fb_out.add(n_fb) = CCompactFoldFallback {
                            agg_idx: j as i32,
                            wo,
                            is_f64_sum: true,
                            all_valid: v.all_valid,
                        };
                    }
                    n_fb += 1;
                }
            }
            continue;
        }

        if kind == SAGG_COUNT {
            for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                // SAFETY: `uniq[bg] + wo_u` is writable.
                unsafe {
                    let st = uniq[bg].cast::<u64>().add(wo_u);
                    *st = (*st).wrapping_add(c_bg as u64);
                }
            }
        } else if kind == SAGG_SUM || kind == SAGG_AVG {
            if typid == INT8OID {
                let mut sum128 = [CSiftI128::default(); VEC_LEN];
                // SAFETY: runs 128-bit grouped sum.
                unsafe { gid_sum_i128(&mut sum128, v, gid_by_row, sel_use, nv, ng) };
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    if c_bg > 0 {
                        // SAFETY: `st[0..3]` is writable in compact slot.
                        unsafe {
                            let st = uniq[bg].cast::<u64>().add(wo_u);
                            let mut acc = CSiftI128 {
                                lo: *st.add(1),
                                hi: *st.add(2) as i64,
                            };
                            i128_add(&mut acc, sum128[bg]);
                            *st = (*st).wrapping_add(c_bg as u64);
                            *st.add(1) = acc.lo;
                            *st.add(2) = acc.hi as u64;
                        }
                    }
                }
            } else {
                let mut sum64 = [0i64; VEC_LEN];
                if v.r#type == SVEC_I32 {
                    // SAFETY: invokes `sum_gid_i32` with valid arrays.
                    unsafe {
                        (crate::agg::exec::common::aggk().sum_gid_i32)(
                            sum64.as_mut_ptr(),
                            gid_by_row,
                            v.data.cast(),
                            sel_use,
                            nv,
                        )
                    };
                } else {
                    // SAFETY: invokes `sum_gid_i64` with valid arrays.
                    unsafe {
                        (crate::agg::exec::common::aggk().sum_gid_i64)(
                            sum64.as_mut_ptr(),
                            gid_by_row,
                            v.data.cast(),
                            sel_use,
                            nv,
                        )
                    };
                }
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    if c_bg > 0 {
                        // SAFETY: `st[0..2]` is writable in compact slot.
                        unsafe {
                            let st = uniq[bg].cast::<u64>().add(wo_u);
                            *st = (*st).wrapping_add(c_bg as u64);
                            *st.add(1) = (*st.add(1)).wrapping_add(sum64[bg] as u64);
                        }
                    }
                }
            }
        } else if (kind == SAGG_MIN || kind == SAGG_MAX)
            && (v.r#type == SVEC_F64 || v.r#type == SVEC_I64)
        {
            let is_min = kind == SAGG_MIN;
            let is_f64 = v.r#type == SVEC_F64;
            if mm_vec != v_ptr {
                // SAFETY: `gid_compute_minmax` initializes `[..ng]` of the active min/max buffers before reading.
                unsafe {
                    gid_compute_minmax(
                        is_f64,
                        ng,
                        fmn_buf.as_mut_ptr().cast(),
                        fmx_buf.as_mut_ptr().cast(),
                        imn_buf.as_mut_ptr().cast(),
                        imx_buf.as_mut_ptr().cast(),
                        gid_by_row,
                        v.data,
                        sel_use,
                        nv,
                    );
                }
                mm_vec = v_ptr;
            }
            for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                if c_bg > 0 {
                    // SAFETY: `st[0..2]` is writable; `bg < ng` was initialized by `gid_compute_minmax`.
                    unsafe {
                        let st = uniq[bg].cast::<u64>().add(wo_u);
                        if is_f64 {
                            let cand = if is_min {
                                fmn_buf[bg].assume_init()
                            } else {
                                fmx_buf[bg].assume_init()
                            };
                            let cur = f64::from_bits(*st.add(1));
                            if *st == 0 || f8_takes(cand, cur, is_min) {
                                *st.add(1) = cand.to_bits();
                            }
                        } else {
                            let cand = if is_min {
                                imn_buf[bg].assume_init()
                            } else {
                                imx_buf[bg].assume_init()
                            };
                            let cur = *st.add(1) as i64;
                            if *st == 0 || if is_min { cand < cur } else { cand > cur } {
                                *st.add(1) = cand as u64;
                            }
                        }
                        *st = (*st).wrapping_add(c_bg as u64);
                    }
                }
            }
        } else if n_fb < fb_cap {
            // SAFETY: records fallback for thin C shell.
            unsafe {
                *fb_out.add(n_fb) = CCompactFoldFallback {
                    agg_idx: j as i32,
                    wo,
                    is_f64_sum: false,
                    all_valid: v.all_valid,
                };
            }
            n_fb += 1;
        }
    }

    if n_fb > 0 {
        // SAFETY: exports `gid_by_row` for every active row and `uniq[..ng]` when C fallback needs them.
        unsafe {
            for k in 0..usize::from(n) {
                let r = usize::from(*gsel.add(k));
                *gid_out.add(r) = *gid_by_row.add(r);
            }
            for (i, &u) in uniq.iter().enumerate().take(ng) {
                *uniq_out.add(i) = u.cast();
            }
        }
    }
    n_fb
}
