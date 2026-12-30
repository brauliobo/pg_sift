use crate::abi::agg::{CAggAcc, CSiftAggGroup};
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::vec::{CSiftI128, SVEC_F64, SVEC_I32, SVEC_I64};
use crate::common::f8_takes;
use crate::consts::{INT8OID, SAGG_AVG, SAGG_COUNT, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use crate::group::cmp::CSiftCompact;
use crate::group::gid_fold::{
    CCompactFoldFallback, gid_compact_sel, gid_compute_minmax, gid_map_ptrs_raw, gid_sum_i128,
    gid_try_fast_f64_sum, i128_add,
};
use crate::host::nan_mask;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::VecView;
use core::ffi::c_void;
use core::ptr;
use sift_agg_vexpr::group::{Acc, agg_nan_op_index, fsum_add};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::{SEL_SLACK, VEC_LEN};
pub unsafe fn sift_rs_group_compact_gid_fold(
    c_raw: *mut CSiftCompact,
    g_raw: *mut CSiftAggGroup,
    cslots: *const *mut u64,
    n: u16,
    argvec: *const *mut CSiftVec,
    gid_out: *mut u32,
    uniq_out: *mut *mut u64,
    fb_out: *mut CCompactFoldFallback,
    fb_cap: usize,
) -> usize {
    unsafe {
        let (c, g, spec) = {
            let g = &*g_raw.cast::<CSiftAggGroup>();
            (c_raw, g, &*g.spec)
        };
        let (naggs, aggs) = (
            spec.naggs as usize,
            opt_slice(spec.agg, spec.naggs as usize),
        );
        let words_s = opt_slice((*c).word, naggs);
        let argvecs = opt_slice(argvec, naggs);
        let fb_s = opt_slice_mut(fb_out, fb_cap);
        let gsel = g.sel.as_ptr();
        let gsel_s = &g.sel[..usize::from(n)];
        let mut gid_buf = [0u32; VEC_LEN];
        let mut uniq_buf: [*mut c_void; VEC_LEN] = [ptr::null_mut(); VEC_LEN];
        let mut all_cnt_buf = [0i64; VEC_LEN];
        let mut cnt_buf = [0i64; VEC_LEN];
        let mut sel_v_buf = [0u16; VEC_LEN + SEL_SLACK];
        let mut cached_valid: *const u64 = ptr::null();
        let mut cached_nv = 0u16;
        let mut mm_vec: *const CSiftVec = ptr::null();
        let mut fmn_buf = [0.0f64; VEC_LEN];
        let mut fmx_buf = [0.0f64; VEC_LEN];
        let mut imn_buf = [0i64; VEC_LEN];
        let mut imx_buf = [0i64; VEC_LEN];
        let mut n_fb = 0usize;
        let ng = gid_map_ptrs_raw(
            cslots.cast(),
            gsel,
            n,
            gid_buf.as_mut_ptr(),
            uniq_buf.as_mut_ptr(),
            all_cnt_buf.as_mut_ptr(),
        ) as usize;
        let gid_by_row = gid_buf.as_ptr();
        let (uniq, all_cnt) = (&uniq_buf[..ng], &all_cnt_buf[..ng]);
        let exact_float = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
        for j in 0..naggs {
            let wo = words_s[j] as i32;
            if wo < 0 {
                continue;
            }
            let wo_u = wo as usize;
            let a = &aggs[j];
            let (kind, typid) = (a.kind, a.arg.typid);
            let v_ptr = argvecs[j].cast_const();
            let v = &*v_ptr;
            let (sel_use, cnt_use, nv): (*const u16, &[i64], u16) = if v.all_valid {
                (gsel, all_cnt, n)
            } else {
                if v.valid.cast_const() != cached_valid {
                    cached_nv = gid_compact_sel(gsel, n, v.valid, ptr::null(), &mut sel_v_buf);
                    if cached_nv > 0 {
                        cnt_buf[..ng].fill(0);
                        (crate::common::aggk().count_gid)(
                            cnt_buf.as_mut_ptr(),
                            gid_by_row,
                            sel_v_buf.as_ptr(),
                            cached_nv,
                        );
                    }
                    cached_valid = v.valid.cast_const();
                }
                (sel_v_buf.as_ptr(), &cnt_buf[..ng], cached_nv)
            };
            if nv == 0 {
                continue;
            }
            if v.r#type == SVEC_F64 && (kind == SAGG_SUM || kind == SAGG_AVG) {
                let try_ok = gid_try_fast_f64_sum(
                    exact_float,
                    v.data.cast(),
                    gid_by_row,
                    sel_use,
                    nv,
                    cnt_use,
                    ng,
                    |bg| uniq[bg].cast::<u64>().add(wo_u).cast::<CAggAcc>(),
                );
                if !try_ok {
                    if !exact_float {
                        let nmask = nan_mask(agg_nan_op_index(kind, typid));
                        let sel_slice = opt_slice(sel_use, usize::from(nv));
                        let vv = VecView::with_len(v, VEC_LEN);
                        let data = vv.f64s();
                        for &r16 in sel_slice {
                            let r = usize::from(r16);
                            let bg = gid_buf[r] as usize;
                            let acc_c = &mut *uniq[bg].cast::<u64>().add(wo_u).cast::<CAggAcc>();
                            let mut acc = Acc {
                                n: acc_c.n,
                                v0: acc_c.v0,
                                v1: acc_c.v1,
                                aux: acc_c.aux,
                            };
                            fsum_add(&mut acc, data[r], nmask);
                            acc.n += 1;
                            acc_c.n = acc.n;
                            acc_c.v0 = acc.v0;
                            acc_c.v1 = acc.v1;
                            acc_c.aux = acc.aux;
                        }
                    } else if n_fb < fb_cap {
                        fb_s[n_fb] = CCompactFoldFallback {
                            agg_idx: j as i32,
                            wo,
                            is_f64_sum: true,
                            all_valid: v.all_valid,
                        };
                        n_fb += 1;
                    }
                }
                continue;
            }
            if kind == SAGG_COUNT {
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    {
                        let st = uniq[bg].cast::<u64>().add(wo_u);
                        *st = (*st).wrapping_add(c_bg as u64);
                    }
                }
            } else if kind == SAGG_SUM || kind == SAGG_AVG {
                if typid == INT8OID {
                    let mut sum128 = [CSiftI128::default(); VEC_LEN];
                    gid_sum_i128(&mut sum128, v, gid_by_row, sel_use, nv, ng);
                    for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                        if c_bg > 0 {
                            {
                                let st = &mut *uniq[bg].cast::<u64>().add(wo_u).cast::<[u64; 3]>();
                                let mut acc = CSiftI128 {
                                    lo: st[1],
                                    hi: st[2] as i64,
                                };
                                i128_add(&mut acc, sum128[bg]);
                                st[0] = st[0].wrapping_add(c_bg as u64);
                                st[1] = acc.lo;
                                st[2] = acc.hi as u64;
                            }
                        }
                    }
                } else {
                    let mut sum64 = [0i64; VEC_LEN];
                    if v.r#type == SVEC_I32 {
                        (crate::common::aggk().sum_gid_i32)(
                            sum64.as_mut_ptr(),
                            gid_by_row,
                            v.data.cast(),
                            sel_use,
                            nv,
                        );
                    } else {
                        (crate::common::aggk().sum_gid_i64)(
                            sum64.as_mut_ptr(),
                            gid_by_row,
                            v.data.cast(),
                            sel_use,
                            nv,
                        );
                    }
                    for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                        if c_bg > 0 {
                            {
                                let st = &mut *uniq[bg].cast::<u64>().add(wo_u).cast::<[u64; 2]>();
                                st[0] = st[0].wrapping_add(c_bg as u64);
                                st[1] = st[1].wrapping_add(sum64[bg] as u64);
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
                    mm_vec = v_ptr;
                }
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    if c_bg > 0 {
                        {
                            let st = &mut *uniq[bg].cast::<u64>().add(wo_u).cast::<[u64; 2]>();
                            if is_f64 {
                                let cand = if is_min { fmn_buf[bg] } else { fmx_buf[bg] };
                                let cur = f64::from_bits(st[1]);
                                if st[0] == 0 || f8_takes(cand, cur, is_min) {
                                    st[1] = cand.to_bits();
                                }
                            } else {
                                let cand = if is_min { imn_buf[bg] } else { imx_buf[bg] };
                                let cur = st[1] as i64;
                                if st[0] == 0 || if is_min { cand < cur } else { cand > cur } {
                                    st[1] = cand as u64;
                                }
                            }
                            st[0] = st[0].wrapping_add(c_bg as u64);
                        }
                    }
                }
            } else if n_fb < fb_cap {
                fb_s[n_fb] = CCompactFoldFallback {
                    agg_idx: j as i32,
                    wo,
                    is_f64_sum: false,
                    all_valid: v.all_valid,
                };
                n_fb += 1;
            }
        }
        if n_fb > 0 {
            let gid_out_s = opt_slice_mut(gid_out, VEC_LEN);
            for &r16 in gsel_s {
                let r = usize::from(r16);
                gid_out_s[r] = gid_buf[r];
            }
            let uniq_out_s = opt_slice_mut(uniq_out, ng);
            for (dst, &u) in uniq_out_s.iter_mut().zip(uniq) {
                *dst = u.cast();
            }
        }
        n_fb
    }
}
