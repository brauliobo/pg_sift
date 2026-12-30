use super::abi::SpecView;
use super::summary_read::{SCOPE_COL_LC_STR, build_lc_filters};
use crate::f2::scope::common::{Datum, Oid, check_interrupts_rs};
use crate::scope::exec::run::core::{bucket_datum, bucket_ok, int_key_of, scope_key_datum};
use crate::scope::exec::run::exec::dim_push_row;
use crate::scope::exec::run::pg::{
    child_next, child_rescan, css_meta, cstring_to_text, datum_copy, eq2_coll, f2s_pg_datum_op, hash1_coll, list_nth,
    pg_mcxt_create, pg_mcxt_delete, pg_mcxt_reset, slot_col, state_tail, type_ops,
};
use crate::scope::leaf::call_host_init;
use crate::shared::SCOPE_LAYOUT_LC_STR;
use core::ffi::c_char;
use core::ptr;
use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::pg::{FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID};
use sift_f2_agg::scope::exec::{
    FoldCellsArgs, FoldPfCellsArgs, LC_ATT_ELEM_VAL_NN_BASE, LC_ATT_PF_BIN_BASE, LC_ATT_PF_DISTINCT_MEMBER,
    LC_ATT_PF_FACT_COUNT, LC_ATT_PF_VAL_BASE, LcAggAccC, LcAggDescC, LcCellC, LcFilterDescC, LcGroupKeyC,
    ListCubeExecTable, SLC_FLT_ROLLUP_ARM, SLC_FLT_VAL_NOT_NULL,
};
use sift_f2_agg::scope::merge_lookup::{SCOPE_COL_KEY, SCOPE_COL_LOOKUP, SCOPE_COL_MONTH, scope_col_decode};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::list_cube::{ListCubeReader, SiftScopeListCubeCell};
use sift_f2_cube::shape::{scope_day_end, scope_day_of, scope_day_start, scope_month_end, scope_month_first};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::cube::list::{slc_read_key_cells, slc_read_pf_key};
use std::collections::HashMap;

const MAX_MEMBER_LC_MEMBERS: usize = 65_536;

struct DimGroup {
    vals: Vec<Datum>,
    nulls: Vec<bool>,
    members: Vec<i64>,
}

struct DimColOps {
    typlen: i16,
    typbyval: bool,
    eq_fn: *mut u8,
    hash_fn: *mut u8,
}

struct MemberArmPlan {
    agi: u8,
    amask: u8,
    gstrs: Vec<u8>,
    aflts: Vec<LcFilterDescC>,
}

struct MemberLcPlan {
    is_day: bool,
    t_lo: i32,
    t_hi: i32,
    need_elem: bool,
    need_pf: bool,
    pf_str_mask: u8,
    val_nn_vidx: Option<usize>,
    aggs: Vec<LcAggDescC>,
    rollup_arms: Vec<(u8, u8)>,
}

fn to_lc_cell(c: SiftScopeListCubeCell) -> LcCellC {
    let SiftScopeListCubeCell { group_idx, month, str_id, elem_count, val_count, val_sum, val_min, val_max, .. } = c;
    LcCellC { group_idx, pad: [0; 3], month, str_id, elem_count, val_count, val_sum, val_min, val_max }
}

fn resolve_time_bounds(w: &ScopeMonthWindowC, is_day: bool) -> Result<(i32, i32), *const c_char> {
    if !w.ranged || w.empty {
        return Ok((i32::MIN, i32::MAX));
    }
    if is_day {
        let lo = if w.has_lo { scope_day_of(w.lo) } else { i32::MIN };
        let hi = if w.hi_max { i32::MAX } else { scope_day_of(w.hi - 1) };
        if (w.has_lo && scope_day_start(lo) != w.lo) || (!w.hi_max && scope_day_end(hi) != w.hi) {
            return Err(c"member list cube time window is not day aligned".as_ptr());
        }
        return Ok((lo, hi));
    }
    if (w.has_lo && scope_month_first(w.first) != w.lo) || (!w.hi_max && scope_month_end(w.last) != w.hi) {
        return Err(c"member list cube time window is not month aligned".as_ptr());
    }
    Ok((w.first, w.last))
}

fn validate_pf_plan(
    sp: &crate::shared::CScopeSpec,
    reader: &ListCubeReader<'_>,
    rollup_arms: &[(u8, u8)],
    aggs: &[LcAggDescC],
) -> Result<(u8, Option<usize>), *const c_char> {
    let gi = usize::from(sp.lc_group_idx);
    let pf_groups = if reader.is_day_bucketed() && reader.has_per_fact() {
        reader.pf_groups().ok_or(c"member list cube per-fact section is unavailable".as_ptr())?
    } else {
        return Err(c"member list cube per-fact section is unavailable".as_ptr());
    };
    let active_gis: Vec<usize> =
        if rollup_arms.is_empty() { vec![gi] } else { rollup_arms.iter().map(|&(a, _)| usize::from(a)).collect() };
    let spec_v = SpecView::new(sp);
    let (mut pf_mask, mut null_mask) = (0u8, 0u8);
    for &lf in spec_v.lc_filters() {
        match lf.op {
            op if op == SLC_FLT_ROLLUP_ARM => {}
            op if op == SLC_FLT_VAL_NOT_NULL => {
                let v = usize::from(lf.str_idx);
                if v >= 2 {
                    return Err(c"member list cube per-fact value column contains NULLs".as_ptr());
                }
                if active_gis.iter().any(|&g| pf_groups[g].val_has_null[v] != 0) {
                    null_mask |= 1u8 << v;
                }
            }
            _ if lf.is_where != 0 && lf.str_idx < 3 => pf_mask |= 1u8 << lf.str_idx,
            _ => {}
        }
    }
    let val_nn_vidx = if null_mask != 0 {
        let sv = (null_mask.count_ones() == 1).then(|| null_mask.trailing_zeros() as i32);
        let all_ok = sv.is_some_and(|v| {
            aggs.iter().all(|a| {
                matches!(a.attno, LC_ATT_PF_FACT_COUNT | LC_ATT_PF_DISTINCT_MEMBER)
                    || a.attno == LC_ATT_PF_VAL_BASE + v
                    || a.attno == LC_ATT_ELEM_VAL_NN_BASE + v
                    || (LC_ATT_PF_BIN_BASE + v * 32..LC_ATT_PF_BIN_BASE + (v + 1) * 32).contains(&a.attno)
            })
        });
        if !all_ok {
            return Err(c"member list cube per-fact value column contains NULLs".as_ptr());
        }
        sv.map(|v| v as usize)
    } else {
        None
    };
    for &gs in spec_v.lc_group_strs() {
        if gs < 3 {
            pf_mask |= 1u8 << gs;
        }
    }
    if !matches!(pf_mask, 0b000 | 0b001 | 0b011 | 0b111) {
        return Err(c"member list cube per-fact group mask is not materialized".as_ptr());
    }
    for a in aggs {
        if (LC_ATT_PF_BIN_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.attno) {
            let v = ((a.attno - LC_ATT_PF_BIN_BASE) as usize) >> 5;
            if v >= 2 || active_gis.iter().any(|&g| pf_groups[g].has_bins[v] == 0) {
                return Err(c"member list cube per-fact bins are unavailable".as_ptr());
            }
        }
    }
    Ok((pf_mask, val_nn_vidx))
}

fn prepare_member_plan(
    sp: &crate::shared::CScopeSpec,
    reader: &ListCubeReader<'_>,
    w: &ScopeMonthWindowC,
) -> Result<MemberLcPlan, *const c_char> {
    let gi = usize::from(sp.lc_group_idx);
    let spec_v = SpecView::new(sp);
    let rollup_arms: Vec<(u8, u8)> = spec_v
        .lc_filters()
        .iter()
        .filter(|lf| lf.op == SLC_FLT_ROLLUP_ARM)
        .map(|lf| (lf.val_idx as u8, lf.str_idx))
        .collect();
    let grp_ok = |idx: usize| idx < reader.groups.len() && reader.groups[idx].is_complete();
    if !grp_ok(gi) || rollup_arms.iter().any(|&(agi, _)| !grp_ok(usize::from(agi))) {
        return Err(c"member list cube section is missing or incomplete".as_ptr());
    }
    let is_day = reader.is_day_bucketed();
    let (t_lo, t_hi) = resolve_time_bounds(w, is_day)?;

    let aggs: Vec<LcAggDescC> =
        spec_v.aggs().iter().map(|a| LcAggDescC { kind: a.kind, attno: a.arg.attno, fclause: a.fclause }).collect();
    let need_pf = aggs.iter().any(|a| (LC_ATT_PF_VAL_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.attno));
    let need_elem = aggs.iter().any(|a| !(LC_ATT_PF_VAL_BASE..LC_ATT_ELEM_VAL_NN_BASE).contains(&a.attno)) || !need_pf;

    let (pf_str_mask, val_nn_vidx) =
        if need_pf { validate_pf_plan(sp, reader, &rollup_arms, &aggs)? } else { (0, None) };
    Ok(MemberLcPlan { is_day, t_lo, t_hi, need_elem, need_pf, pf_str_mask, val_nn_vidx, aggs, rollup_arms })
}

fn remap_filter_for_arm(
    f: LcFilterDescC,
    pg: &sift_f2_cube::list_cube::SiftScopeListCubeGroup,
    ag: &sift_f2_cube::list_cube::SiftScopeListCubeGroup,
) -> LcFilterDescC {
    let mut out = f;
    if f.op != SLC_FLT_VAL_NOT_NULL && usize::from(f.str_idx) < usize::from(pg.nstr) {
        let leaf = pg.str_leaf[usize::from(f.str_idx)];
        if let Some(pos) = ag.str_leaf[..usize::from(ag.nstr)].iter().position(|&l| l == leaf) {
            out.str_idx = pos as u8;
        }
    }
    out
}

fn build_member_arm_plans(
    sp: &crate::shared::CScopeSpec,
    reader: &ListCubeReader<'_>,
    flts: &[LcFilterDescC],
    plan: &MemberLcPlan,
) -> Vec<MemberArmPlan> {
    let gi = usize::from(sp.lc_group_idx);
    let group_strs = SpecView::new(sp).lc_group_strs();
    let arms: Vec<(u8, u8)> =
        if plan.rollup_arms.is_empty() { vec![(sp.lc_group_idx, plan.pf_str_mask)] } else { plan.rollup_arms.clone() };
    arms.into_iter()
        .map(|(agi, amask)| {
            let gstrs = if plan.rollup_arms.is_empty() {
                group_strs.to_vec()
            } else {
                group_strs.iter().map(|&gs| if gs < 3 && (amask & (1u8 << gs)) != 0 { gs } else { 255 }).collect()
            };
            let aflts = if agi == sp.lc_group_idx {
                flts.to_vec()
            } else {
                let (pg, ag) = (&reader.groups[gi], &reader.groups[usize::from(agi)]);
                flts.iter().map(|&f| remap_filter_for_arm(f, pg, ag)).collect()
            };
            MemberArmPlan { agi, amask, gstrs, aflts }
        })
        .collect()
}

fn fold_member_cells(
    tab: &mut ListCubeExecTable,
    reader: &ListCubeReader<'_>,
    mid: i64,
    w: &ScopeMonthWindowC,
    sp: &crate::shared::CScopeSpec,
    grain: u32,
    plan: &MemberLcPlan,
    arm_plans: &[MemberArmPlan],
    check_sub_overlap: bool,
) -> Result<bool, *const c_char> {
    if plan.need_elem {
        let Ok(cells) = slc_read_key_cells(reader, mid) else {
            return Ok(false);
        };
        if !cells.is_empty() {
            let lc_cells: Vec<LcCellC> = cells.into_iter().map(to_lc_cell).collect();
            for ap in arm_plans {
                let args = FoldCellsArgs {
                    agg_descs: &plan.aggs,
                    filters: &ap.aflts,
                    group_strs: &ap.gstrs,
                    grain,
                    by_month: sp.by_month,
                    by_key: false,
                    last_month: plan.t_hi,
                    first_month: plan.t_lo,
                    ranged: w.ranged,
                    lc_group_idx: ap.agi,
                    cells: &lc_cells,
                    scope_key: mid,
                };
                tab.fold_cells_ex(args, plan.is_day);
            }
        }
    }
    if plan.need_pf {
        let Ok(pf_opt) = slc_read_pf_key(reader, mid) else {
            return Ok(false);
        };
        if let Some(pk) = pf_opt {
            for ap in arm_plans {
                let overlap = check_sub_overlap
                    && ap.amask == 0b011
                    && pk.cells.iter().any(|c| {
                        c.group_idx == ap.agi
                            && c.str_mask == 0b011
                            && (!w.ranged || (c.day >= plan.t_lo && c.day <= plan.t_hi))
                            && c.str_id[1] < 0
                    });
                if overlap {
                    return Ok(false);
                }
                let pf_args = FoldPfCellsArgs {
                    scope_key: mid,
                    members: &pk.members,
                    cells: &pk.cells,
                    lc_group_idx: ap.agi,
                    str_mask: ap.amask,
                    ranged: w.ranged,
                    lo_day: plan.t_lo,
                    hi_day: plan.t_hi,
                    by_key: false,
                    by_month: sp.by_month,
                    grain,
                    group_strs: &ap.gstrs,
                    filters: &ap.aflts,
                    agg_descs: &plan.aggs,
                    val_nn_vidx: plan.val_nn_vidx,
                };
                if !tab.fold_pf_cells(pf_args) {
                    return Err(c"member list cube per-fact value column contains NULLs".as_ptr());
                }
            }
        }
    }
    Ok(true)
}

fn eval_agg_float(kind: u32, acc: &LcAggAccC) -> Option<f64> {
    match kind {
        SAGG_SUM => Some(acc.sum + acc.comp),
        SAGG_AVG => Some((acc.sum + acc.comp) / (acc.cnt as f64)),
        SAGG_MIN => Some(acc.mn),
        SAGG_MAX => Some(acc.mx),
        _ => None,
    }
}

pub fn list_cube_member_run(
    st_ptr: *mut sift_abi::PgCustomScanState,
    sc: *mut sift_abi::HostScope,
    w: &ScopeMonthWindowC,
    _keys: &[i64],
) -> Result<bool, SiftError> {
    unsafe {
        let st = state_tail(st_ptr);
        let sp = &*st.spec;
        let fail = |st: &mut crate::scope::exec::run::abi::CScopeStateTail, msg: *const c_char| {
            st.inexact = true;
            st.fallback = msg;
            Ok(false)
        };
        if !st.merge.is_null() {
            return fail(st, c"member list cube summary has unrefreshed overlay changes".as_ptr());
        }
        if !crate::f2::scope::store::list::cube::sift_f2_scope_list_cube_clean(sc) {
            return fail(st, c"member list cube requires clean summary".as_ptr());
        }
        let Some(raw) = crate::f2::scope::store::list::cube::sift_f2_scope_member_list_cube_read_raw(sc) else {
            return fail(st, c"member list cube section is missing or incomplete".as_ptr());
        };
        let Ok(reader) = ListCubeReader::open(&raw) else {
            return fail(st, c"member list cube section is corrupt".as_ptr());
        };
        let plan = match prepare_member_plan(sp, &reader, w) {
            Ok(p) => p,
            Err(msg) => return fail(st, msg),
        };
        let Ok(dict) = reader.read_dict() else {
            st.inexact = true;
            return Ok(false);
        };

        let spec_v = SpecView::new(sp);
        let ndim_cols = spec_v
            .cols()
            .iter()
            .filter_map(|&c| match scope_col_decode(c) {
                Some((SCOPE_COL_LOOKUP, didx)) => Some(didx + 1),
                _ => None,
            })
            .max()
            .unwrap_or(0);

        let work_cx = pg_mcxt_create(ptr::null_mut(), c"sift scope member list cube run".as_ptr())?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(work_cx);
        let res = (|| -> Result<bool, SiftError> {
            let cm = css_meta(st_ptr);
            let layout = crate::scope::exec::run::abi::scope_input_layout(sp, cm.nps, -1);
            let ps = if layout.ps_member_rel >= 0 {
                list_nth(cm.ps_list.cast(), layout.ps_member_rel)
            } else {
                ptr::null_mut()
            };
            if ps.is_null() {
                st.inexact = true;
                return Ok(false);
            }
            child_rescan(ps)?;

            let mut col_ops: Vec<Option<DimColOps>> = (0..ndim_cols).map(|_| None).collect();
            let mut member_groups: Vec<DimGroup> = if ndim_cols == 0 {
                vec![DimGroup { vals: Vec::new(), nulls: Vec::new(), members: Vec::new() }]
            } else {
                Vec::new()
            };
            let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
            let mut total_rows = 0usize;
            while let Some(sl) = {
                check_interrupts_rs()?;
                let p = child_next(ps)?;
                (!p.is_null()).then_some(p)
            } {
                let (md, mnull, mtypid, _, _) = slot_col(sl.cast(), 1)?;
                if mnull {
                    continue;
                }
                total_rows += 1;
                if total_rows > MAX_MEMBER_LC_MEMBERS {
                    st.inexact = true;
                    st.fallback = c"member list cube exceeded member bound".as_ptr();
                    return Ok(false);
                }
                let mid = int_key_of(mtypid, md);
                if ndim_cols == 0 {
                    member_groups[0].members.push(mid);
                    continue;
                }
                let mut rvals = vec![0usize; ndim_cols];
                let mut rnulls = vec![false; ndim_cols];
                let mut h = 0xcbf2_9ce4_8422_2325u64;
                for j in 0..ndim_cols {
                    let (d, isnull, typid, typlen, typbyval) = slot_col(sl.cast(), (j + 2) as i32)?;
                    if col_ops[j].is_none() && typid != 0 {
                        let (eq, hash, _, _, ok) = type_ops(typid)?;
                        if !ok {
                            st.inexact = true;
                            return Ok(false);
                        }
                        col_ops[j] = Some(DimColOps { typlen, typbyval, eq_fn: eq.cast(), hash_fn: hash.cast() });
                    }
                    rnulls[j] = isnull;
                    let part = if isnull {
                        0x9e37_79b9_7f4a_7c15u64
                    } else {
                        let Some(info) = col_ops[j].as_ref() else {
                            st.inexact = true;
                            return Ok(false);
                        };
                        let (copied, _) = datum_copy(d, info.typbyval, info.typlen)?;
                        rvals[j] = copied;
                        u64::from(hash1_coll(info.hash_fn.cast(), 0, copied)?)
                    };
                    h = (h ^ part).wrapping_mul(0x100_0000_01b3);
                }
                let entry = buckets.entry(h).or_default();
                let mut matched = None;
                for &gidx in entry.iter() {
                    let g = &member_groups[gidx];
                    let mut eq_all = true;
                    for j in 0..ndim_cols {
                        if g.nulls[j] != rnulls[j] {
                            eq_all = false;
                            break;
                        }
                        if !rnulls[j] {
                            let Some(info) = col_ops[j].as_ref() else {
                                st.inexact = true;
                                return Ok(false);
                            };
                            if !eq2_coll(info.eq_fn.cast(), 0, g.vals[j], rvals[j])? {
                                eq_all = false;
                                break;
                            }
                        }
                    }
                    if eq_all {
                        matched = Some(gidx);
                        break;
                    }
                }
                if let Some(gidx) = matched {
                    member_groups[gidx].members.push(mid);
                } else {
                    let gidx = member_groups.len();
                    member_groups.push(DimGroup { vals: rvals, nulls: rnulls, members: vec![mid] });
                    entry.push(gidx);
                }
            }

            let flts = build_lc_filters(sp, &dict);
            let arm_plans = build_member_arm_plans(sp, &reader, &flts, &plan);
            let check_sub_overlap =
                arm_plans.iter().any(|a| a.amask == 0b011) && arm_plans.iter().any(|a| a.amask == 0b001);
            let stride = plan.aggs.len().max(1);

            let float_datum = |fv: f64, restype: Oid| -> Result<Datum, SiftError> {
                match restype {
                    FLOAT8OID => Ok(fv.to_bits() as Datum),
                    INT8OID => Ok((fv.round_ties_even() as i64) as Datum),
                    INT4OID => Ok((fv.round_ties_even() as i32 as u32) as Datum),
                    INT2OID => Ok((fv.round_ties_even() as i16 as u16) as Datum),
                    FLOAT4OID | NUMERICOID => {
                        let op = if restype == FLOAT4OID { 1 } else { 2 };
                        call_host_init(0usize, |out, err| f2s_pg_datum_op(op, fv, 0, 0, 0, 0, 0, ptr::null(), out, err))
                    }
                    _ => Ok(fv.to_bits() as Datum),
                }
            };

            let emit_row = |gk: &LcGroupKeyC,
                            aggs: &[LcAggAccC],
                            dm: u64,
                            empty_scalar: bool,
                            dvals: &[Datum],
                            dnulls: &[bool]|
             -> Result<(), SiftError> {
                let _rcx = sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx);
                let out_res = (|| -> Result<(), SiftError> {
                    let ncols = sp.ncols.max(0) as usize;
                    let mut v = vec![0usize; ncols.max(1)];
                    let mut n = vec![false; ncols.max(1)];
                    let aggs_sl = spec_v.aggs();
                    for (i, &c) in spec_v.cols().iter().enumerate() {
                        match c {
                            SCOPE_COL_KEY => {
                                v[i] = scope_key_datum(sp.key_type, st.km.cast(), gk.scope_key)?;
                            }
                            SCOPE_COL_MONTH => {
                                v[i] = bucket_datum(sp, st.time_grain, gk.bucket)?;
                            }
                            _ => match scope_col_decode(c) {
                                Some((SCOPE_COL_LC_STR, lcs)) => {
                                    let sid = gk.str_id[lcs];
                                    if sid >= 0 && (sid as usize) < dict.len() {
                                        let s = dict[sid as usize];
                                        v[i] = cstring_to_text(s.as_ptr().cast(), s.len() as i32)?;
                                    } else {
                                        n[i] = true;
                                    }
                                }
                                Some((SCOPE_COL_LOOKUP, didx)) => {
                                    if didx < dvals.len() && !dnulls[didx] {
                                        v[i] = dvals[didx];
                                    } else {
                                        n[i] = true;
                                    }
                                }
                                _ => {
                                    if let Ok(ci) = usize::try_from(c)
                                        && let Some(a) = aggs_sl.get(ci)
                                    {
                                        let acc = &aggs[ci];
                                        let att = a.arg.attno;
                                        if att == LC_ATT_PF_DISTINCT_MEMBER {
                                            v[i] = dm as Datum;
                                        } else if att == LC_ATT_PF_FACT_COUNT || att >= LC_ATT_PF_BIN_BASE {
                                            if empty_scalar && a.kind == SAGG_SUM {
                                                n[i] = true;
                                            } else {
                                                v[i] = if a.restype == INT8OID {
                                                    acc.cnt as Datum
                                                } else {
                                                    float_datum(acc.cnt as f64, a.restype)?
                                                };
                                            }
                                        } else if matches!(a.kind, SAGG_COUNT_STAR | SAGG_COUNT) {
                                            v[i] = acc.cnt as Datum;
                                        } else if acc.cnt > 0
                                            && let Some(fv) = eval_agg_float(a.kind, acc)
                                        {
                                            v[i] = float_datum(fv, a.restype)?;
                                        } else {
                                            n[i] = true;
                                        }
                                    } else {
                                        n[i] = true;
                                    }
                                }
                            },
                        }
                    }
                    dim_push_row(st_ptr, &mut v, &mut n)
                })();
                drop(_rcx);
                pg_mcxt_reset(st.row_cx);
                out_res
            };

            let mut any_emitted = false;
            if !w.empty {
                for dg in &member_groups {
                    if dg.members.is_empty() {
                        continue;
                    }
                    let mut tab = ListCubeExecTable::new(stride);
                    for &mid in &dg.members {
                        check_interrupts_rs()?;
                        st.keys_read += 1;
                        match fold_member_cells(
                            &mut tab,
                            &reader,
                            mid,
                            w,
                            sp,
                            st.time_grain,
                            &plan,
                            &arm_plans,
                            check_sub_overlap,
                        ) {
                            Ok(true) => {}
                            Ok(false) => {
                                st.inexact = true;
                                return Ok(false);
                            }
                            Err(msg) => {
                                st.inexact = true;
                                st.fallback = msg;
                                return Ok(false);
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
                    for (i, gk) in tab.keys.iter().enumerate() {
                        let dm = tab.distinct_members.get(i).map_or(0, |s| s.len() as u64);
                        emit_row(gk, &tab.aggs[i * stride..(i + 1) * stride], dm, false, &dg.vals, &dg.nulls)?;
                        any_emitted = true;
                    }
                }
            }
            if !any_emitted
                && !sp.by_key
                && !sp.by_month
                && (sp.lc_ngroup_strs == 0 || arm_plans.iter().any(|a| a.amask == 0))
                && !sp.grouped_const
            {
                let gk = LcGroupKeyC { scope_key: 0, bucket: 0, str_id: [-1; SCOPE_LAYOUT_LC_STR] };
                let zeros = vec![LcAggAccC::default(); stride];
                let evals = vec![0usize; ndim_cols];
                let enulls = vec![true; ndim_cols];
                emit_row(&gk, &zeros, 0, true, &evals, &enulls)?;
            }
            Ok(true)
        })();
        drop(_mcxt);
        pg_mcxt_delete(work_cx);
        res
    }
}
