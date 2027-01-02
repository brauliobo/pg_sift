use crate::abi::agg::CSiftAggGroup;
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::spec::CSiftAggCall;
use crate::abi::svec_typed::SvecPtr;
use crate::abi::vec::{CSiftI128, SVEC_F64, SVEC_I64};
use crate::consts::{INT8OID, SAGG_AVG, SAGG_COUNT, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use crate::group::compact::CompactGroups;
use crate::group::gid_fold::{
    fold_groups, gid_compact_sel, gid_compute_minmax, gid_sum_i128, selected_float, sum_groups,
};
use crate::host::nan_rule;
use crate::views::VecView;
use core::cell::Cell;
use core::ptr;
use sift_abi::acc::Acc;
use sift_abi::float::f8_takes;
use sift_agg_vexpr::gid::{map_slots, try_fast_f64_sum};
use sift_agg_vexpr::group::agg_nan_op_index;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_vec::{SEL_SLACK, VEC_LEN};
#[derive(Clone, Copy)]
pub(crate) struct CompactInput<'a> {
    pub call: &'a CSiftAggCall,
    pub vector: VecView<'a>,
    pub offset: usize,
}
fn state_of<const N: usize>(words: &[Cell<u64>], at: usize) -> &[Cell<u64>; N] {
    &words[at..at + N].as_chunks::<N>().0[0]
}
fn update_float(state: &[Cell<u64>; 4], change: impl FnOnce(&mut Acc)) {
    let mut acc = Acc::from_words(state.each_ref().map(Cell::get));
    change(&mut acc);
    state.iter().zip(acc.words()).for_each(|(cell, word)| cell.set(word));
}
crate::pg_safe_fns! {
    pub(crate) sift_rs_group_compact_gid_fold(
    c: &mut CompactGroups,
    g: &CSiftAggGroup,
    slots: &[usize],
    inputs: &[CompactInput<'_>],
    gid_buf: &mut [u32; VEC_LEN],
    uniq_buf: &mut [usize; VEC_LEN],
    fallback: &mut [usize],
) -> Result<usize, SiftError> => {
        let n = slots.len() as u16;
        let words = Cell::from_mut(c.table.words_mut()).as_slice_of_cells();
        let gsel = g.sel.as_ptr();
        let gsel_s = &g.sel[..usize::from(n)];
        let mut all_cnt_buf = [0i64; VEC_LEN];
        let mut cnt_buf = [0i64; VEC_LEN];
        let mut sel_v_buf = [0u16; VEC_LEN + SEL_SLACK];
        let mut cached_valid: *const u64 = ptr::null();
        let mut cached_nv = 0u16;
        let mut mm_vec: Option<&crate::shared::exec_abi_vec::CSiftVec> = None;
        let mut fmn_buf = [0.0f64; VEC_LEN];
        let mut fmx_buf = [0.0f64; VEC_LEN];
        let mut imn_buf = [0i64; VEC_LEN];
        let mut imx_buf = [0i64; VEC_LEN];
        let mut n_fb = 0usize;
        let ng = map_slots(slots, gsel_s, gid_buf, uniq_buf, &mut all_cnt_buf, |slot| slot * size_of::<u64>());
        let gid_by_row = gid_buf.as_ptr();
        let (uniq, all_cnt) = (&uniq_buf[..ng], &all_cnt_buf[..ng]);
        let exact_float = sift_agg_exact_float.load(core::sync::atomic::Ordering::Relaxed);
        for (j, input) in inputs.iter().enumerate() {
            let wo_u = input.offset;
            let (kind, typid) = (input.call.kind, input.call.arg.typid);
            let v = input.vector.raw();
            let (sel_use, cnt_use, nv): (*const u16, &[i64], u16) = if v.all_valid {
                (gsel, all_cnt, n)
            } else {
                if v.valid_mut_ptr().cast_const() != cached_valid {
                    let vslice = (!v.valid_mut_ptr().is_null())
                        .then(|| opt_slice(v.valid_mut_ptr().cast_const(), sift_vec::VEC_WORDS));
                    cached_nv = gid_compact_sel(opt_slice(gsel, usize::from(n)), vslice, None, &mut sel_v_buf);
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
                let try_ok = !exact_float
                    && try_fast_f64_sum(
                        gid_buf,
                        crate::guard::opt_slice(sel_use, usize::from(nv)),
                        cnt_use,
                        |r| selected_float(v, r),
                        |bg| Acc::from_words(state(bg).each_ref().map(Cell::get)).fsum_has_nan(),
                        |bg, sum, bin, zero, n| update_float(state(bg), |acc| acc.fsum_add_bin(sum, bin, zero, n)),
                    )?;
                if !try_ok {
                    if !exact_float {
                        let nan = nan_rule(agg_nan_op_index(kind, typid));
                        let sel_slice = opt_slice(sel_use, usize::from(nv));
                        for &r16 in sel_slice {
                            let r = usize::from(r16);
                            let bg = gid_buf[r] as usize;
                            let value = selected_float(v, r)?;
                            update_float(state(bg), |acc| {
                                acc.add_f64(value, nan);
                                acc.n += 1;
                            });
                        }
                    } else {
                        fallback[n_fb] = j;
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
                    gid_sum_i128(&mut sum128[..ng], v, gid_buf, opt_slice(sel_use, usize::from(nv)))?;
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
                if mm_vec.is_none_or(|previous| !ptr::eq(previous, v)) {
                    gid_compute_minmax(
                        v,
                        &mut fmn_buf[..ng],
                        &mut fmx_buf[..ng],
                        &mut imn_buf[..ng],
                        &mut imx_buf[..ng],
                        gid_buf,
                        opt_slice(sel_use, usize::from(nv)),
                    )?;
                    mm_vec = Some(v);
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
            } else {
                fallback[n_fb] = j;
                n_fb += 1;
            }
        }
        Ok(n_fb)
    };
}
