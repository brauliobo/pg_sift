use crate::abi::agg::CSiftAggGroup;
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::svec_typed::SvecPtr;
use crate::abi::vec::{CSiftI128, SVEC_F64, SVEC_I64};
use crate::consts::{INT8OID, SAGG_AVG, SAGG_COUNT, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use crate::group::compact::CompactGroups;
use crate::group::gid_fold::{
    CCompactFoldFallback, fold_groups, gid_compact_sel, gid_compute_minmax, gid_sum_i128, selected_float, sum_groups,
};
use crate::host::nan_rule;
use crate::shared::exec_abi_vec::CSiftVec;
use core::cell::Cell;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::float::f8_takes;
use sift_agg_vexpr::gid::{map_slots, try_fast_f64_sum};
use sift_agg_vexpr::group::agg_nan_op_index;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_vec::{SEL_SLACK, VEC_LEN};
fn state_of<const N: usize>(words: &[Cell<u64>], at: usize) -> &[Cell<u64>; N] {
    &words[at..at + N].as_chunks::<N>().0[0]
}
pub(crate) unsafe fn sift_rs_group_compact_gid_fold(
    c: &mut CompactGroups,
    g: &CSiftAggGroup,
    slots: &[usize],
    argvec: *const *mut CSiftVec,
    gid_buf: &mut [u32; VEC_LEN],
    uniq_buf: &mut [usize; VEC_LEN],
    fb_s: &mut [CCompactFoldFallback],
) -> Result<usize, SiftError> {
    unsafe {
        let spec = &*g.spec;
        let n = slots.len() as u16;
        let (naggs, aggs) = (spec.calls.len(), &*spec.calls);
        let words = Cell::from_mut(c.table.words_mut()).as_slice_of_cells();
        let argvecs = opt_slice(argvec, naggs);
        let gsel = g.sel.as_ptr();
        let gsel_s = &g.sel[..usize::from(n)];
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
        let ng = map_slots(slots, gsel_s, gid_buf, uniq_buf, &mut all_cnt_buf, |slot| slot);
        let gid_by_row = gid_buf.as_ptr();
        let (uniq, all_cnt) = (&uniq_buf[..ng], &all_cnt_buf[..ng]);
        let exact_float = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
        for j in 0..naggs {
            let wo = c.state_at[j] as i32;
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
                if v.valid_mut_ptr().cast_const() != cached_valid {
                    cached_nv = gid_compact_sel(gsel, n, v.valid_mut_ptr(), ptr::null(), &mut sel_v_buf);
                    if cached_nv > 0 {
                        cnt_buf[..ng].fill(0);
                        fold_groups(cnt_buf.as_mut_ptr(), gid_by_row, sel_v_buf.as_ptr(), cached_nv, |count, _| {
                            count + 1
                        });
                    }
                    cached_valid = v.valid_mut_ptr().cast_const();
                }
                (sel_v_buf.as_ptr(), &cnt_buf[..ng], cached_nv)
            };
            if nv == 0 {
                continue;
            }
            if v.ty() == SVEC_F64 && (kind == SAGG_SUM || kind == SAGG_AVG) {
                let state = |bg: usize| state_of::<4>(words, uniq[bg] + wo_u);
                let change = |bg: usize, change: &mut dyn FnMut(&mut Acc)| {
                    let mut acc = Acc::from_words(state(bg).each_ref().map(Cell::get));
                    change(&mut acc);
                    state(bg).iter().zip(acc.words()).for_each(|(cell, word)| cell.set(word));
                };
                let try_ok = !exact_float
                    && try_fast_f64_sum(
                        gid_buf,
                        crate::guard::opt_slice(sel_use, usize::from(nv)),
                        cnt_use,
                        |r| selected_float(v, r),
                        |bg| Acc::from_words(state(bg).each_ref().map(Cell::get)).fsum_has_nan(),
                        |bg, sum, bin, zero, n| change(bg, &mut |acc| acc.fsum_add_bin(sum, bin, zero, n)),
                    )?;
                if !try_ok {
                    if !exact_float {
                        let nan = nan_rule(agg_nan_op_index(kind, typid));
                        let sel_slice = opt_slice(sel_use, usize::from(nv));
                        for &r16 in sel_slice {
                            let r = usize::from(r16);
                            let bg = gid_buf[r] as usize;
                            let value = selected_float(v, r)?;
                            change(bg, &mut |acc| {
                                acc.add_f64(value, nan);
                                acc.n += 1;
                            });
                        }
                    } else if n_fb < fb_s.len() {
                        fb_s[n_fb] =
                            CCompactFoldFallback { agg_idx: j as i32, wo, is_f64_sum: true, all_valid: v.all_valid };
                        n_fb += 1;
                    }
                }
                continue;
            }
            if kind == SAGG_COUNT {
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    {
                        let count = &words[uniq[bg] + wo_u];
                        count.set(count.get().wrapping_add(c_bg as u64));
                    }
                }
            } else if kind == SAGG_SUM || kind == SAGG_AVG {
                if typid == INT8OID {
                    let mut sum128 = [CSiftI128::default(); VEC_LEN];
                    gid_sum_i128(&mut sum128[..ng], v, gid_by_row, sel_use, nv)?;
                    for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                        if c_bg > 0 {
                            {
                                let state = state_of::<3>(words, uniq[bg] + wo_u);
                                let st = state.each_ref().map(Cell::get);
                                let mut acc = Acc::from_words([st[0].wrapping_add(c_bg as u64), st[1], st[2], 0]);
                                acc.add_int(sum128[bg].into());
                                state.iter().zip(acc.words()).for_each(|(cell, word)| cell.set(word));
                            }
                        }
                    }
                } else {
                    let mut sum64 = [0i64; VEC_LEN];
                    match SvecPtr::from_vec(v) {
                        Some(SvecPtr::I32(data)) => sum_groups(sum64.as_mut_ptr(), gid_by_row, data, sel_use, nv),
                        Some(SvecPtr::I64(data) | SvecPtr::Num64(data)) => {
                            sum_groups(sum64.as_mut_ptr(), gid_by_row, data, sel_use, nv)
                        }
                        _ => return Err(SiftError::invariant("invalid compact sum vector")),
                    }
                    for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                        if c_bg > 0 {
                            {
                                let [rows, sum] = state_of(words, uniq[bg] + wo_u);
                                rows.set(rows.get().wrapping_add(c_bg as u64));
                                sum.set(sum.get().wrapping_add(sum64[bg] as u64));
                            }
                        }
                    }
                }
            } else if (kind == SAGG_MIN || kind == SAGG_MAX) && (v.ty() == SVEC_F64 || v.ty() == SVEC_I64) {
                let is_min = kind == SAGG_MIN;
                let is_f64 = v.ty() == SVEC_F64;
                if mm_vec != v_ptr {
                    gid_compute_minmax(
                        v,
                        &mut fmn_buf[..ng],
                        &mut fmx_buf[..ng],
                        &mut imn_buf[..ng],
                        &mut imx_buf[..ng],
                        gid_by_row,
                        sel_use,
                        nv,
                    )?;
                    mm_vec = v_ptr;
                }
                for (bg, &c_bg) in cnt_use.iter().enumerate().take(ng) {
                    if c_bg > 0 {
                        {
                            let [rows, best] = state_of(words, uniq[bg] + wo_u);
                            if is_f64 {
                                let cand = if is_min { fmn_buf[bg] } else { fmx_buf[bg] };
                                let cur = f64::from_bits(best.get());
                                if rows.get() == 0 || f8_takes(cand, cur, is_min) {
                                    best.set(cand.to_bits());
                                }
                            } else {
                                let cand = if is_min { imn_buf[bg] } else { imx_buf[bg] };
                                let cur = best.get() as i64;
                                if rows.get() == 0 || if is_min { cand < cur } else { cand > cur } {
                                    best.set(cand as u64);
                                }
                            }
                            rows.set(rows.get().wrapping_add(c_bg as u64));
                        }
                    }
                }
            } else if n_fb < fb_s.len() {
                fb_s[n_fb] = CCompactFoldFallback { agg_idx: j as i32, wo, is_f64_sum: false, all_valid: v.all_valid };
                n_fb += 1;
            }
        }
        Ok(n_fb)
    }
}
