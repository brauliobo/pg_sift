use super::abi::{SIFT_SMETA_DUAL_EXCL, ScopeViewBorrowed, SpecView, to_f2b_span};
use super::dim_fetch::read_cube;
use super::time_member::read_member;
use crate::f2::cube::abi::{SiftScopeL2RootC, SiftScopeMonthTableC};
use crate::f2::scope::common::{Datum, Oid, check_interrupts_rs};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::core::{
    PfreeGuard, bucket_datum, bucket_ok, scope_group_kr, scope_key_datum,
};
use crate::scope::exec::run::exec::{add_row, dim_push_row};
use crate::scope::exec::run::pg::{
    cstring_to_text, f2s_pg_datum_op, list_str, pg_mcxt_create, pg_mcxt_delete, pg_mcxt_reset,
    scope_l2_find, scope_need, scope_root_at, scube_free, scube_none, state_tail,
};
use crate::scope::leaf::call_host_init;
use crate::shared::{SCOPE_LAYOUT_LC_STR, SiftScopeCubeAccC};
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID};
use sift_f2_agg::scope::exec::{
    FoldCellsArgs, FoldPfCellsArgs, LC_ATT_ELEM_VAL_NN_BASE, LC_ATT_PF_BIN_BASE,
    LC_ATT_PF_DISTINCT_MEMBER, LC_ATT_PF_FACT_COUNT, LC_ATT_PF_VAL_BASE, LcAggAccC, LcAggDescC,
    LcCellC, LcFilterDescC, LcGroupKeyC, ListCubeExecTable, SLC_FLT_EQ, SLC_FLT_IS_NOT_NULL,
    SLC_FLT_NE, SLC_FLT_ROLLUP_ARM, SLC_FLT_VAL_NOT_NULL, lc_passes_where,
};
use sift_f2_agg::scope::exec_ext::window_to_span;
use sift_f2_agg::scope::merge_lookup::{SCOPE_COL_KEY, SCOPE_COL_MONTH, scope_col_decode};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::list_cube::ListCubeReader;
use sift_f2_cube::shape::{
    SIFT_SCOPE_NO_MONTH, scope_day_end, scope_day_of, scope_day_start, scope_month_end,
    scope_month_first,
};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::cube::list::{slc_read_key_cells, slc_read_pf_key};

const SCOPE_COL_LC_STR: i32 = 7;

unsafe fn lc_float_to_datum(val: f64, restype: Oid) -> Result<Datum, SiftError> {
    match restype {
        FLOAT8OID => Ok(val.to_bits() as Datum),
        INT8OID => Ok((val.round_ties_even() as i64) as Datum),
        INT4OID => Ok((val.round_ties_even() as i32 as u32) as Datum),
        INT2OID => Ok((val.round_ties_even() as i16 as u16) as Datum),
        FLOAT4OID | NUMERICOID => {
            let op = if restype == FLOAT4OID { 1 } else { 2 };
            call_host_init(0usize, |out, err| unsafe {
                f2s_pg_datum_op(op, val, 0, 0, 0, 0, 0, ptr::null(), out, err)
            })
        }
        _ => Ok(val.to_bits() as Datum),
    }
}
pub(super) unsafe fn lc_emit_group(
    st_ptr: *mut sift_abi::PgCustomScanState,
    gk: &LcGroupKeyC,
    aggs: &[LcAggAccC],
    dist_mem_cnt: u64,
    is_empty_scalar: bool,
    dict: &[&[u8]],
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let spec_v = SpecView::new(sp);
        let aggs_sl = spec_v.aggs();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx);
        let res = (|| -> Result<(), SiftError> {
            let ncols = sp.ncols.max(0) as usize;
            let mut v = vec![0usize; ncols.max(1)];
            let mut n = vec![false; ncols.max(1)];
            for (i, &c) in spec_v.cols().iter().enumerate() {
                if c == SCOPE_COL_KEY {
                    v[i] = scope_key_datum(sp.key_type, st.km.cast(), gk.scope_key)?;
                } else if c == SCOPE_COL_MONTH {
                    v[i] = bucket_datum(sp, st.time_grain, gk.bucket)?;
                } else if let Some((SCOPE_COL_LC_STR, lcs)) = scope_col_decode(c) {
                    let sid = gk.str_id[lcs];
                    if sid < 0 || (sid as usize) >= dict.len() {
                        n[i] = true;
                    } else {
                        let s = dict[sid as usize];
                        v[i] = cstring_to_text(s.as_ptr().cast(), s.len() as i32)?;
                    }
                } else if let Ok(ci) = usize::try_from(c)
                    && let Some(a) = aggs_sl.get(ci)
                {
                    let acc = &aggs[ci];
                    let att = a.arg.attno;
                    let is_count_out = att == LC_ATT_PF_FACT_COUNT
                        || att == LC_ATT_PF_DISTINCT_MEMBER
                        || att >= LC_ATT_PF_BIN_BASE;
                    if att == LC_ATT_PF_DISTINCT_MEMBER {
                        v[i] = dist_mem_cnt as Datum;
                    } else if is_count_out {
                        if is_empty_scalar && a.kind == SAGG_SUM {
                            n[i] = true;
                        } else if a.restype == INT8OID {
                            v[i] = acc.cnt as Datum;
                        } else {
                            v[i] = lc_float_to_datum(acc.cnt as f64, a.restype)?;
                        }
                    } else if a.kind == SAGG_COUNT_STAR || a.kind == SAGG_COUNT {
                        v[i] = acc.cnt as Datum;
                    } else if acc.cnt == 0 {
                        n[i] = true;
                    } else {
                        let val = match a.kind {
                            SAGG_SUM => Some(acc.sum + acc.comp),
                            SAGG_AVG => Some((acc.sum + acc.comp) / (acc.cnt as f64)),
                            SAGG_MIN => Some(acc.mn),
                            SAGG_MAX => Some(acc.mx),
                            _ => None,
                        };
                        if let Some(fv) = val {
                            v[i] = lc_float_to_datum(fv, a.restype)?;
                        } else {
                            n[i] = true;
                        }
                    }
                } else {
                    n[i] = true;
                }
            }
            dim_push_row(st_ptr, &mut v, &mut n)
        })();
        drop(_mcxt);
        pg_mcxt_reset(st.row_cx);
        res
    }
}
pub(super) unsafe fn build_lc_filters(
    sp: &crate::shared::CScopeSpec,
    dict: &[&[u8]],
) -> Vec<LcFilterDescC> {
    let lc_filters = SpecView::new(sp).lc_filters();
    let mut flts: Vec<LcFilterDescC> = Vec::with_capacity(lc_filters.len());
    for &lf in lc_filters {
        if lf.op == SLC_FLT_ROLLUP_ARM {
            continue;
        }
        let tid = if lf.op == SLC_FLT_EQ || lf.op == SLC_FLT_NE {
            // SAFETY: `sp.lc_filter_vals` is a valid PG string list indexed by `lf.val_idx`.
            let (s_p, s_len) = unsafe { list_str(sp.lc_filter_vals.cast(), i32::from(lf.val_idx)) };
            // SAFETY: `s_p` points to `s_len` valid bytes from PG string list.
            let s_sl = unsafe { crate::guard::opt_slice(s_p.cast::<u8>(), s_len as usize) };
            dict.iter()
                .position(|&entry| entry == s_sl)
                .map_or(-2, |idx| idx as i32)
        } else {
            -1
        };
        flts.push(LcFilterDescC {
            str_idx: lf.str_idx,
            op: lf.op,
            is_where: lf.is_where != 0,
            target_id: tid,
        });
    }
    flts
}
pub unsafe fn list_cube_run(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    w: &ScopeMonthWindowC,
    keys: &[i64],
) -> Result<bool, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        if !st.merge.is_null() {
            st.inexact = true;
            st.fallback = c"list cube summary has unrefreshed overlay changes".as_ptr();
            return Ok(false);
        }
        let clean = crate::f2::scope::store::list::cube::sift_f2_scope_list_cube_clean(sc);
        let Some(raw) = crate::f2::scope::store::list::cube::sift_f2_scope_list_cube_read_raw(sc)
        else {
            st.inexact = true;
            st.fallback = c"list cube section is missing or incomplete".as_ptr();
            return Ok(false);
        };
        let Ok(reader) = ListCubeReader::open(&raw) else {
            st.inexact = true;
            st.fallback = c"list cube section is corrupt".as_ptr();
            return Ok(false);
        };
        let gi = usize::from(sp.lc_group_idx);
        let spec_v = SpecView::new(sp);
        let mut rollup_arms: Vec<(u8, u8, u8)> = Vec::new();
        for &lf in spec_v.lc_filters() {
            if lf.op == SLC_FLT_ROLLUP_ARM {
                rollup_arms.push((lf.val_idx as u8, lf.str_idx, lf.is_where));
            }
        }
        if gi >= reader.groups.len()
            || !reader.groups[gi].is_complete()
            || rollup_arms.iter().any(|&(agi, _, _)| {
                usize::from(agi) >= reader.groups.len()
                    || !reader.groups[usize::from(agi)].is_complete()
            })
        {
            st.inexact = true;
            st.fallback = c"list cube section is missing or incomplete".as_ptr();
            return Ok(false);
        }
        let is_day = reader.is_day_bucketed();
        let (t_lo, t_hi) = if w.ranged && !w.empty {
            if is_day {
                let d_lo = if w.has_lo {
                    scope_day_of(w.lo)
                } else {
                    i32::MIN
                };
                let d_hi = if !w.hi_max {
                    scope_day_of(w.hi - 1)
                } else {
                    i32::MAX
                };
                if (w.has_lo && scope_day_start(d_lo) != w.lo)
                    || (!w.hi_max && scope_day_end(d_hi) != w.hi)
                {
                    st.inexact = true;
                    st.fallback = c"list cube time window is not day aligned".as_ptr();
                    return Ok(false);
                }
                (d_lo, d_hi)
            } else {
                if (w.has_lo && scope_month_first(w.first) != w.lo)
                    || (!w.hi_max && scope_month_end(w.last) != w.hi)
                {
                    st.inexact = true;
                    st.fallback = c"list cube time window is not calendar-month aligned".as_ptr();
                    return Ok(false);
                }
                (w.first, w.last)
            }
        } else {
            (i32::MIN, i32::MAX)
        };
        let aggs_sl = spec_v.aggs();
        let naggs = aggs_sl.len();
        let mut aggs: Vec<LcAggDescC> = Vec::with_capacity(naggs);
        let mut need_pf = false;
        let mut need_elem = false;
        for a in aggs_sl {
            if (LC_ATT_PF_VAL_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.arg.attno) {
                need_pf = true;
            } else {
                need_elem = true;
            }
            aggs.push(LcAggDescC {
                kind: a.kind,
                attno: a.arg.attno,
                fclause: a.fclause,
            });
        }
        if !need_pf && !need_elem {
            need_elem = true;
        }
        let mut pf_str_mask = 0u8;
        let mut val_nn_vidx: Option<usize> = None;
        if need_pf {
            if !is_day || !reader.has_per_fact() {
                st.inexact = true;
                st.fallback = c"list cube per-fact section is unavailable".as_ptr();
                return Ok(false);
            }
            let Some(pf_groups) = reader.pf_groups() else {
                st.inexact = true;
                return Ok(false);
            };
            let mut val_nn_null_mask = 0u8;
            for &lf in spec_v.lc_filters() {
                if lf.op == SLC_FLT_ROLLUP_ARM {
                    continue;
                }
                if lf.op == SLC_FLT_VAL_NOT_NULL {
                    let vidx = usize::from(lf.str_idx);
                    if vidx >= 2 {
                        st.inexact = true;
                        st.fallback = c"list cube per-fact value column contains NULLs".as_ptr();
                        return Ok(false);
                    }
                    let any_null = if rollup_arms.is_empty() {
                        pf_groups[gi].val_has_null[vidx] != 0
                    } else {
                        rollup_arms
                            .iter()
                            .any(|&(agi, _, _)| pf_groups[usize::from(agi)].val_has_null[vidx] != 0)
                    };
                    if any_null {
                        val_nn_null_mask |= 1u8 << vidx;
                    }
                } else if lf.is_where != 0 && lf.str_idx < 3 {
                    pf_str_mask |= 1u8 << lf.str_idx;
                }
            }
            if val_nn_null_mask != 0 {
                // PfBuilder skips NULL val[v] elements in val_fact_{count,sum,min,max,bins}
                // and element-level val_count[v]. For a single `val[v] IS NOT NULL`
                // predicate, LC_ATT_PF_FACT_COUNT is exact via val_fact_count[v], and
                // LC_ATT_PF_DISTINCT_MEMBER is exact whenever every matched cell has
                // val_fact_count[v] == fact_count (checked per-cell in fold_pf_cells).
                let single_v = if val_nn_null_mask.count_ones() == 1 {
                    Some(val_nn_null_mask.trailing_zeros() as i32)
                } else {
                    None
                };
                let all_exact = single_v.is_some_and(|v| {
                    aggs.iter().all(|a| {
                        a.attno == LC_ATT_PF_VAL_BASE + v
                            || (a.attno >= LC_ATT_PF_BIN_BASE + v * 32
                                && a.attno < LC_ATT_PF_BIN_BASE + (v + 1) * 32)
                            || a.attno == LC_ATT_ELEM_VAL_NN_BASE + v
                            || a.attno == LC_ATT_PF_FACT_COUNT
                            || a.attno == LC_ATT_PF_DISTINCT_MEMBER
                    })
                });
                if !all_exact {
                    st.inexact = true;
                    st.fallback = c"list cube per-fact value column contains NULLs".as_ptr();
                    return Ok(false);
                }
                val_nn_vidx = single_v.map(|v| v as usize);
            }
            for &gs in spec_v.lc_group_strs() {
                if gs < 3 {
                    pf_str_mask |= 1u8 << gs;
                }
            }
            if !matches!(pf_str_mask, 0b000 | 0b001 | 0b011 | 0b111) {
                st.inexact = true;
                st.fallback = c"list cube per-fact group mask is not materialized".as_ptr();
                return Ok(false);
            }
            for a in &aggs {
                if a.attno >= LC_ATT_PF_BIN_BASE && a.attno < LC_ATT_ELEM_VAL_NN_BASE {
                    let vidx = ((a.attno - LC_ATT_PF_BIN_BASE) as usize) >> 5;
                    let bins_ok = vidx < 2
                        && if rollup_arms.is_empty() {
                            pf_groups[gi].has_bins[vidx] != 0
                        } else {
                            rollup_arms
                                .iter()
                                .all(|&(agi, _, _)| pf_groups[usize::from(agi)].has_bins[vidx] != 0)
                        };
                    if !bins_ok {
                        st.inexact = true;
                        st.fallback = c"list cube per-fact bins are unavailable".as_ptr();
                        return Ok(false);
                    }
                }
            }
        }
        let Ok(base_dict) = reader.read_dict() else {
            st.inexact = true;
            return Ok(false);
        };
        let bound = sp.key_given || sp.key_rel;
        if !clean && !w.empty {
            if !rollup_arms.is_empty()
                || (reader.groups[gi].complete & 2) != 0
                || (val_nn_vidx.is_some()
                    && aggs.iter().any(|a| {
                        a.attno == LC_ATT_PF_FACT_COUNT || a.attno == LC_ATT_PF_DISTINCT_MEMBER
                    }))
            {
                st.inexact = true;
                st.fallback = c"list cube lookup group requires clean summary".as_ptr();
                return Ok(false);
            }
            return super::list_cube_overlay::run_list_cube_overlay(
                st_ptr,
                sc,
                &reader,
                base_dict,
                keys,
                bound,
                need_elem,
                need_pf,
                pf_str_mask,
                w.ranged,
                t_lo,
                t_hi,
                is_day,
                &aggs,
            );
        }
        let dict = base_dict;
        let work_cx = pg_mcxt_create(ptr::null_mut(), c"sift scope list cube run".as_ptr())?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work_cx);
        let res = (|| -> Result<bool, SiftError> {
            let flts = build_lc_filters(sp, &dict);
            let group_strs = spec_v.lc_group_strs();
            let arms: Vec<(u8, u8, u8)> = if rollup_arms.is_empty() {
                vec![(sp.lc_group_idx, pf_str_mask, 0)]
            } else {
                rollup_arms.clone()
            };
            let has_001_arm = arms.iter().any(|&(_, m, _)| m == 0b001);
            let has_unfiltered_011_arm = arms
                .iter()
                .any(|&(_, m, nn)| m == 0b011 && (nn & (1u8 << 1)) == 0);
            let has_dist_bin_agg = aggs.iter().any(|a| {
                a.attno >= LC_ATT_PF_BIN_BASE
                    && a.attno < LC_ATT_ELEM_VAL_NN_BASE
                    && a.fclause != 0
            });
            let check_sub_overlap = has_001_arm && has_unfiltered_011_arm && has_dist_bin_agg;
            let skip_null_sub_dist_fact_base = has_001_arm && has_unfiltered_011_arm;
            let arm_plans: Vec<(u8, u8, u8, Vec<u8>, Vec<LcFilterDescC>)> = arms
                .iter()
                .map(|&(agi, amask, ann_mask)| {
                    let gstrs: Vec<u8> = if rollup_arms.is_empty() {
                        group_strs.to_vec()
                    } else {
                        group_strs
                            .iter()
                            .map(|&gs| if gs < 3 && (amask & (1u8 << gs)) != 0 { gs } else { 255 })
                            .collect()
                    };
                    let mut aflts: Vec<LcFilterDescC> = if agi == sp.lc_group_idx {
                        flts.clone()
                    } else {
                        let pg = &reader.groups[gi];
                        let ag = &reader.groups[usize::from(agi)];
                        flts.iter()
                            .map(|f| {
                                let mut c = *f;
                                if f.op != SLC_FLT_VAL_NOT_NULL
                                    && usize::from(f.str_idx) < usize::from(pg.nstr)
                                {
                                    let leaf = pg.str_leaf[usize::from(f.str_idx)];
                                    if let Some(pos) = ag.str_leaf[..usize::from(ag.nstr)]
                                        .iter()
                                        .position(|&l| l == leaf)
                                    {
                                        c.str_idx = pos as u8;
                                    }
                                }
                                c
                            })
                            .collect()
                    };
                    for sidx in 0..3u8 {
                        if (ann_mask & (1u8 << sidx)) != 0 {
                            aflts.push(LcFilterDescC {
                                str_idx: sidx,
                                op: SLC_FLT_IS_NOT_NULL,
                                is_where: true,
                                target_id: -1,
                            });
                        }
                    }
                    (agi, amask, ann_mask, gstrs, aflts)
                })
                .collect();
            let mut tab = ListCubeExecTable::new(naggs.max(1));
            if !w.empty {
                let niter = if bound {
                    keys.len()
                } else {
                    reader.hdr.nkeys as usize
                };
                for ki in 0..niter {
                    check_interrupts_rs()?;
                    let sk = if bound {
                        keys[ki]
                    } else {
                        let Ok(ke) = reader.key_entry(ki as u32) else {
                            st.inexact = true;
                            return Ok(false);
                        };
                        ke.scope_key
                    };
                    st.keys_read += 1;
                    if need_elem {
                        let Ok(cells) = slc_read_key_cells(&reader, sk) else {
                            st.inexact = true;
                            return Ok(false);
                        };
                        if !cells.is_empty() {
                            let lc_cells: Vec<LcCellC> = cells
                                .into_iter()
                                .map(|c| LcCellC {
                                    group_idx: c.group_idx,
                                    pad: [0; 3],
                                    month: c.month,
                                    str_id: c.str_id,
                                    elem_count: c.elem_count,
                                    val_count: c.val_count,
                                    val_sum: c.val_sum,
                                    val_min: c.val_min,
                                    val_max: c.val_max,
                                })
                                .collect();
                            for &(agi, _, _, ref agstrs, ref aflts) in &arm_plans {
                                tab.fold_cells_ex(
                                    FoldCellsArgs {
                                        scope_key: sk,
                                        cells: &lc_cells,
                                        lc_group_idx: agi,
                                        ranged: w.ranged,
                                        first_month: t_lo,
                                        last_month: t_hi,
                                        by_key: sp.by_key,
                                        by_month: sp.by_month,
                                        grain: st.time_grain,
                                        group_strs: agstrs,
                                        filters: aflts,
                                        agg_descs: &aggs,
                                    },
                                    is_day,
                                );
                            }
                        }
                    }
                    if need_pf {
                        let Ok(pf_opt) = slc_read_pf_key(&reader, sk) else {
                            st.inexact = true;
                            return Ok(false);
                        };
                        if let Some(pk) = pf_opt {
                            let (ranged, by_key, by_month, grain) =
                                (w.ranged, sp.by_key, sp.by_month, st.time_grain);
                            for &(agi, amask, ann_mask, ref agstrs, ref aflts) in &arm_plans {
                                let arm_unfiltered_011 =
                                    amask == 0b011 && (ann_mask & (1u8 << 1)) == 0;
                                if check_sub_overlap
                                    && arm_unfiltered_011
                                    && pk.cells.iter().any(|c| {
                                        c.group_idx == agi
                                            && c.str_mask == 0b011
                                            && (!ranged || (c.day >= t_lo && c.day <= t_hi))
                                            && c.str_id[1] < 0
                                            && lc_passes_where(aflts, &c.str_id)
                                    })
                                {
                                    st.inexact = true;
                                    return Ok(false);
                                }
                                if !tab.fold_pf_cells_ex(
                                    FoldPfCellsArgs {
                                        scope_key: sk,
                                        members: &pk.members,
                                        cells: &pk.cells,
                                        lc_group_idx: agi,
                                        str_mask: amask,
                                        ranged,
                                        lo_day: t_lo,
                                        hi_day: t_hi,
                                        by_key,
                                        by_month,
                                        grain,
                                        group_strs: agstrs,
                                        filters: aflts,
                                        agg_descs: &aggs,
                                        val_nn_vidx,
                                    },
                                    skip_null_sub_dist_fact_base && arm_unfiltered_011,
                                ) {
                                    st.inexact = true;
                                    st.fallback =
                                        c"list cube per-fact value column contains NULLs".as_ptr();
                                    return Ok(false);
                                }
                            }
                        }
                    }
                }
            }
            if sp.by_month {
                for gk in &tab.keys {
                    if !bucket_ok(sp, st.time_grain, gk.bucket)? {
                        st.inexact = true;
                        return Ok(false);
                    }
                }
            }
            let stride = naggs.max(1);
            if !tab.keys.is_empty() {
                for (i, gk) in tab.keys.iter().enumerate() {
                    let dm = tab.distinct_members.get(i).map_or(0, |s| s.len() as u64);
                    lc_emit_group(
                        st_ptr,
                        gk,
                        &tab.aggs[i * stride..(i + 1) * stride],
                        dm,
                        false,
                        &dict,
                    )?;
                }
            } else if !sp.by_key
                && !sp.by_month
                && (sp.lc_ngroup_strs == 0 || arms.iter().any(|&(_, m, _)| m == 0))
                && !sp.grouped_const
            {
                let gk = LcGroupKeyC {
                    scope_key: 0,
                    bucket: 0,
                    str_id: [-1; SCOPE_LAYOUT_LC_STR],
                };
                let zeros = vec![LcAggAccC::default(); stride];
                lc_emit_group(st_ptr, &gk, &zeros, 0, true, &dict)?;
            }
            Ok(true)
        })();
        drop(_mcxt);
        pg_mcxt_delete(work_cx);
        res
    }
}

unsafe fn read_key(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
) -> Result<(), SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        st.keys_read += 1;
        let mut cube = SiftScopeCubeAccC::default();
        if read_cube(sc, root, key, *q, w, &mut cube, &mut st.inexact)? {
            let res = add_row(st_ptr, &cube, key, 0);
            scube_free(&mut cube);
            res
        } else if SpecView::from_ptr(st.spec).is_some_and(|v| v.is_scalar()) {
            add_row(st_ptr, &*scube_none(), 0, 0)
        } else {
            Ok(())
        }
    }
}

enum ScopeReadOp {
    Months(*const SiftScopeL2RootC, i64),
    Merged(*const i64, u32),
}

unsafe fn read_scope_op(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
    op: ScopeReadOp,
) -> Result<bool, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp_p = st.spec.cast();
        let q_p = core::ptr::from_ref(q).cast();
        let (mut inexact, mut fallback) = (false, ptr::null());
        let ok = match op {
            ScopeReadOp::Months(root, key) => {
                crate::f2::scope::exec::read::sift_rs_scope_read_months(
                    sc,
                    sp_p,
                    st.time_grain,
                    !st.merge.is_null(),
                    root.cast(),
                    key,
                    q_p,
                    w,
                    ptr::null(),
                    st_ptr,
                    &mut st.keys_read,
                    &mut inexact,
                    &mut fallback,
                )?
            }
            ScopeReadOp::Merged(keys_ptr, nkeys) => {
                crate::f2::scope::exec::read::sift_rs_scope_read_merged(
                    sc,
                    sp_p,
                    keys_ptr,
                    nkeys,
                    q_p,
                    w,
                    ptr::null(),
                    st_ptr,
                    &mut st.keys_read,
                    &mut st.merged_keys,
                    &mut inexact,
                )?
            }
        };
        let st = state_tail(st_ptr);
        st.inexact |= inexact;
        if !fallback.is_null() {
            st.fallback = fallback;
        }
        Ok(ok && !st.inexact)
    }
}

#[inline]
unsafe fn read_months_for(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    root: *const SiftScopeL2RootC,
    key: i64,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
) -> Result<bool, SiftError> {
    unsafe { read_scope_op(st_ptr, sc, q, w, ScopeReadOp::Months(root, key)) }
}

#[inline]
unsafe fn read_merged_call(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    keys_ptr: *const i64,
    nkeys: u32,
    q: &CSiftScopeQueryNeeds,
    w: &ScopeMonthWindowC,
) -> Result<bool, SiftError> {
    unsafe { read_scope_op(st_ptr, sc, q, w, ScopeReadOp::Merged(keys_ptr, nkeys)) }
}

pub unsafe fn read_summary(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    w: &ScopeMonthWindowC,
    keys: &[i64],
) -> Result<bool, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let spec_v = SpecView::new(sp);
        let sv = ScopeViewBorrowed::from_scope(sc);
        let Some(meta) = sv.meta else {
            return Ok(false);
        };
        let meta_flags = sv.meta_flags();
        let need = scope_need(sc);
        let q = CSiftScopeQueryNeeds {
            minmax: spec_v.has_agg_kind(false),
            distinct: spec_v.has_agg_kind(true),
            dim_bins: sp.has_dim_usage && need.dim_bins,
            month: SIFT_SCOPE_NO_MONTH,
            has_need: true,
            need,
            unfiltered_excl: sp.excl_col == 0 && (meta_flags & SIFT_SMETA_DUAL_EXCL) != 0,
            ..CSiftScopeQueryNeeds::default()
        };
        let keys_bound = sp.key_given || sp.key_rel;
        let keys_listed = sp.key_array || sp.key_rel;
        if !w.empty && (!keys_bound || !keys.is_empty()) {
            let mut pe_ok = false;
            crate::f2::scope::store::over::dv::sift_rs_f2b_prepare_exclusions(
                sc,
                to_f2b_span(window_to_span(w)),
                &mut pe_ok,
            )?;
            if !pe_ok {
                st.fallback = c"the exclusion overlay exceeds its row limit".as_ptr();
                return Ok(false);
            }
        }
        if sp.nbin_bands > 0 && spec_v.has_agg_kind(true) {
            return crate::scope::exec::run::gsets::read_bin_band_distinct(st_ptr, sc, w, keys);
        }
        if sp.by_member || spec_v.has_member_lookup() {
            if sp.nlookups > 0 {
                let kd = if st.emit_key && !keys.is_empty() {
                    scope_key_datum(sp.key_type, st.km.cast(), keys[0])?
                } else {
                    0
                };
                return crate::f2::scope::exec::lookup_exec::sift_rs_scope_lookup_read_member(
                    sc,
                    st.spec.cast(),
                    (&raw const st.dx).cast(),
                    &raw const st.dim_ext,
                    st.time_grain,
                    w,
                    if keys.is_empty() { 0 } else { keys[0] },
                    kd,
                    keys.len() as u32,
                    ptr::null(),
                    st_ptr,
                    &mut st.keys_read,
                    &mut st.inexact,
                    &mut st.fallback,
                );
            }
            let mut rollup = SiftScopeCubeAccC::default();
            let mut has_rollup = false;
            let ok = if keys.is_empty() {
                true
            } else {
                let mut cb = |c: &SiftScopeCubeAccC, k: i64, mo: i32| add_row(st_ptr, c, k, mo);
                read_member(
                    sc,
                    sp,
                    st.time_grain,
                    w,
                    keys[0],
                    None,
                    if sp.member_rollup {
                        Some(&mut rollup)
                    } else {
                        None
                    },
                    if sp.member_rollup {
                        Some(&mut has_rollup)
                    } else {
                        None
                    },
                    &mut st.keys_read,
                    &mut st.inexact,
                    &mut st.fallback,
                    &mut cb,
                )?
            };
            if ok && sp.member_rollup {
                st.member_is_null = true;
                let res = if has_rollup {
                    let r = add_row(st_ptr, &rollup, 0, 0);
                    scube_free(&mut rollup);
                    r
                } else if sp.nperiods == 0 {
                    add_row(st_ptr, &*scube_none(), 0, 0)
                } else {
                    Ok(())
                };
                st.member_is_null = false;
                res?;
            } else if has_rollup {
                scube_free(&mut rollup);
            }
            return Ok(ok && !st.inexact);
        }
        if sp.nkey_rel_groups > 0 && !sp.by_key {
            let kv_sl = crate::guard::opt_slice(st.kr_vals, keys.len());
            let kn_sl = crate::guard::opt_slice(st.kr_nulls, keys.len());
            let groups = scope_group_kr(sp, keys, kv_sl, kn_sl)?;
            let read_grp_months = |keys: &[i64], ok: &mut bool| -> Result<(), SiftError> {
                for &k in keys {
                    if !*ok {
                        break;
                    }
                    let mut rbuf = SiftScopeL2RootC::default();
                    let r = scope_l2_find(meta, k, &mut rbuf)?;
                    *ok = read_months_for(st_ptr, sc, r, k, &q, w)?;
                }
                Ok(())
            };
            let mut ok = true;
            for grp in groups {
                if !ok || st.inexact {
                    break;
                }
                st.cur_kr_vals = grp.vals;
                st.dim_ext.cur_kr_vals = grp.vals;
                st.cur_kr_nulls = grp.nulls;
                st.dim_ext.cur_kr_nulls = grp.nulls;
                if !sp.by_month {
                    ok = read_merged_call(
                        st_ptr,
                        sc,
                        grp.keys.as_ptr(),
                        grp.keys.len() as u32,
                        &q,
                        w,
                    )?;
                } else if sp.has_dim_usage {
                    let mut mt = SiftScopeMonthTableC::default();
                    crate::f2::cube::cube::sift_smonth_init(&raw mut mt);
                    st.kr_mt = &mut mt;
                    let run_res = read_grp_months(&grp.keys, &mut ok);
                    st.kr_mt = ptr::null_mut();
                    let emit_res = run_res.and_then(|()| {
                        if ok && !st.inexact {
                            crate::f2::cube::cube::sift_smonth_sort(&raw const mt);
                            for i in 0..(mt.n as usize) {
                                if st.inexact {
                                    break;
                                }
                                let e = &*mt.e.add(i);
                                if e.cube.row_count > 0 {
                                    add_row(st_ptr, &e.cube, 0, e.month_id)?;
                                }
                            }
                        }
                        Ok(())
                    });
                    crate::f2::cube::cube::sift_smonth_free(&raw mut mt);
                    emit_res?;
                } else {
                    let saved = st.merge;
                    let km_ptr =
                        crate::f2::scope::exec::merge::sift_rs_scope_merge_begin(st.spec.cast())?;
                    st.merge = km_ptr;
                    let loop_res = read_grp_months(&grp.keys, &mut ok);
                    st.merge = saved;
                    if let Err(e) = loop_res {
                        crate::f2::scope::exec::merge::sift_scope_merge_free(km_ptr.cast());
                        return Err(e);
                    }
                    if ok && !st.inexact {
                        crate::f2::scope::exec::merge::sift_rs_scope_merge_emit_counted(
                            km_ptr.cast(),
                            (1usize as *const u8).cast(),
                            st_ptr,
                            &mut st.merged_keys,
                        )?;
                    } else {
                        crate::f2::scope::exec::merge::sift_scope_merge_free(km_ptr.cast());
                    }
                }
            }
            return Ok(ok && !st.inexact);
        }
        if !keys_bound && !sp.by_key {
            let n_all = sv.nkeys();
            return read_merged_call(st_ptr, sc, ptr::null(), n_all, &q, w);
        }
        if keys_listed && !sp.by_key {
            return read_merged_call(st_ptr, sc, keys.as_ptr(), keys.len() as u32, &q, w);
        }
        if keys_bound {
            if keys.is_empty() {
                if spec_v.is_scalar() {
                    add_row(st_ptr, &*scube_none(), 0, 0)?;
                }
                return Ok(!st.inexact);
            }
            let mut ok = true;
            for (i, &k) in keys.iter().enumerate() {
                let mut rbuf = SiftScopeL2RootC::default();
                let root = scope_l2_find(meta, k, &mut rbuf)?;
                if !st.kr_vals.is_null() {
                    let (kv, kn) = (*st.kr_vals.add(i), *st.kr_nulls.add(i));
                    st.cur_kr_vals = kv;
                    st.dim_ext.cur_kr_vals = kv;
                    st.cur_kr_nulls = kn;
                    st.dim_ext.cur_kr_nulls = kn;
                }
                if sp.by_month {
                    ok = ok && read_months_for(st_ptr, sc, root, k, &q, w)?;
                } else {
                    read_key(st_ptr, sc, root, k, &q, w)?;
                }
            }
            return Ok(ok && !st.inexact);
        }
        let mut ak_p = ptr::null_mut();
        let mut na = 0u32;
        crate::f2::scope::store::added_rows::sift_rs_f2b_added_keys(sc, &mut ak_p, &mut na)?;
        let _ak_guard = PfreeGuard(ak_p);
        let ak = crate::guard::opt_slice(ak_p, na as usize);
        let n_meta = sv.nkeys();
        let mut i = 0u32;
        let mut ak_rest = ak;
        let mut ok = true;
        loop {
            if i >= n_meta && ak_rest.is_empty() {
                break;
            }
            let mut rbuf = SiftScopeL2RootC::default();
            let r = if i < n_meta {
                scope_root_at(sv.meta_ptr(), i, &mut rbuf)?
            } else {
                ptr::null()
            };
            let (key, root) =
                if !r.is_null() && ak_rest.first().is_none_or(|&ak0| (*r).scope_key <= ak0) {
                    let k = (*r).scope_key;
                    i += 1;
                    if ak_rest.first() == Some(&k) {
                        ak_rest = &ak_rest[1..];
                    }
                    (k, r)
                } else {
                    let (&k, tail) = ak_rest.split_first().unwrap_or((&0, &[]));
                    ak_rest = tail;
                    (k, ptr::null())
                };
            if sp.by_month {
                ok &= read_months_for(st_ptr, sc, root, key, &q, w)?;
            } else {
                read_key(st_ptr, sc, root, key, &q, w)?;
            }
        }
        Ok(ok && !st.inexact)
    }
}
