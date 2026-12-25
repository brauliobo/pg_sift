//! Two-scope eligibility predicates, join checks, and key/agg/dim binding
//! split from `exec_plan.rs` (<= 1000 LOC).

use core::ffi::c_void;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_MAX,
    SAGG_MIN, SAGG_SUM,
};
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::pg::DATEOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::two_scope::{
    COLOP_ISNULL as SIFT_COLOP_ISNULL, DaySpan, intersect_day_spans, parse_date_pred_spans,
};

use crate::agg1_exec_ffi::agg_class_of_oid;
use crate::agg2_planner_ffi::star_abi::{CSiftStarDim, SSC_INT};
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2e_f2agg_ffi::preagg_dist::CSiftPreaggVqual;
use crate::f2f_scope_unnest_ffi::scope_core::SiftScopeDimSetC;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute;
use crate::r3_f2su_ffi::scope_run::abi::{CSiftF2ScopeCfg, CSiftScopeMembers};
use crate::r3_f2su_ffi::scope_run::core_bridge::int_key_of;
use crate::r3_f2su_ffi::scope_run::pg_leaf::{
    deconstruct_array_raw, f2s_pg_two_op, list_len, list_nth, sift_f2e_pg_collation_deterministic,
    two_star_dim, tz_is_utc,
};
use crate::r3_f2su_ffi::{Datum, Oid};

use super::exec_collect::{
    AggSlotPlan, CSiftTwoKeyPlan, DATEVAL_NOBEGIN, DATEVAL_NOEND, DimFilter, KeySlotBind,
    SAGG_J_INNER_EQUI, SAGG_J_RANGE_SMALL, SAGG_J_SEMI_EQUI, SAGG_SRC_ATTR, SIFT_DATEBIN_MONTH,
    SIFT_MUNIT_MONTH, SIFT_PREAGG_VQUAL_MAX_SPANS, SIFT_SDIM_DICT, SIFT_SDIM_INT,
    STWO_AGG_BIN_COUNT, STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_FACT_AVG,
    STWO_AGG_FACT_COUNT, STWO_AGG_FACT_NONNULL, STWO_AGG_GROUPING, STWO_KEY_ATTR, STWO_KEY_CONST,
    STWO_KEY_MONTH, STWO_KEY_RDIM_PAY, STWO_KEY_SPINE, TWO_SCOPE_MAX_DIM_FILTERS, TwoScopePlan,
    find_scope_dim, mm_set,
};

pub(super) fn two_scope_spec_ok(s: *const CSiftAggSpec) -> bool {
    if s.is_null() {
        return false;
    }
    let sr = unsafe { &*s };
    if sr.route.is_null() || sr.ext.is_null() {
        return false;
    }
    let route = unsafe { &*sr.route.cast::<CSiftAggScopeRoute>() };
    let x = unsafe { &*sr.ext };
    !route.keys.is_null()
        && x.unnest
        && sr.par_strategy == 0
        && !sr.rows
        && sr.topk == 0
        && !sr.tid_range
        && !sr.affine
        && !sr.constant_groups
        && sr.lock_k == 0
        && sr.nsets == 0
        && sr.nfuncs == 0
        && sr.nbins <= 1
        && sr.nderive == 0
        && sr.genref.is_null()
        && sr.text_queries.is_null()
        && sr.jsonqual.is_null()
        && sr.indexqual.is_null()
        && sr.marker.is_null()
        && x.nstreams == 0
        && !x.quals_first
        && x.ntests == 0
        && x.nrcol == 0
        && x.jexpr.is_null()
        && x.kexpr.is_null()
        && x.resid.is_null()
        && x.late_probe.is_null()
        && x.elem.group_leaf >= 0
        && x.late_where.is_null()
        && x.test_quals.is_null()
        && x.first_quals.is_null()
        && x.series.lo == 0
        && !x.late_joined
        && !x.elem.left
        && !x.elem.semi
        && crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_fn_ok(x.elem.r#fn)
        && !crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_fn_map(x.elem.r#fn)
}

pub(super) unsafe fn count_single_int_array(
    arr: Datum,
    elem: Oid,
    key_out: &mut i64,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let (_, elems, nulls, n_d) = unsafe { deconstruct_array_raw(arr, err)? };
    let mut n = 0i32;
    for i in 0..n_d {
        if unsafe { *nulls.add(i) } {
            continue;
        }
        let v = int_key_of(elem, unsafe { *elems.add(i) });
        if n > 0 && *key_out != v {
            return Ok(2);
        }
        *key_out = v;
        n = 1;
    }
    Ok(n)
}

pub(super) unsafe fn check_inner_joins_common(
    inner_spec: &CSiftAggSpec,
    store: &CSiftF2Store,
    cfg: &CSiftF2ScopeCfg,
    star: *mut c_void,
    mut tp: Option<&mut TwoScopePlan>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let x = unsafe { &*inner_spec.ext };
    let route = unsafe { &*inner_spec.route.cast::<CSiftAggScopeRoute>() };
    let (mut saw_route, mut saw_rdim) = (false, false);
    if let Some(t) = tp.as_deref_mut() {
        t.rdim_idx = -1;
    }
    let cols = unsafe { (*store.schema).cols };
    for d in 0..(x.ndims.max(0) as usize) {
        let xd = &x.dim[d];
        let routed = (d as i32) == route.dim;
        let att0 = xd.fatt[0];
        let leaf = if att0 >= 1 && att0 <= store.natts {
            unsafe { *store.att_first.add(att0 as usize) }
        } else {
            -1
        };
        if xd.first_row
            || xd.probed
            || !unsafe {
                crate::r3_aex_ffi::unnest_cells::sift_agg_two_fact_probe(
                    (xd as *const crate::r3_aex_ffi::agg_abi::CSiftAggXDim).cast(),
                    routed && route.joined,
                )
            }
            || leaf < 0
        {
            return Ok(false);
        }
        if routed
            && (xd.mode == SAGG_J_INNER_EQUI || (xd.mode == SAGG_J_SEMI_EQUI && route.once))
            && xd.kres[0] == 0
            && leaf == cfg.member_leaf
        {
            if let Some(t) = tp.as_deref_mut() {
                let dim = unsafe { two_star_dim(star, d as i32, err)? }.cast::<CSiftStarDim>();
                let verify = route.joined || (route.once && xd.mode == SAGG_J_INNER_EQUI);
                if (xd.mode == SAGG_J_INNER_EQUI
                    && (dim.is_null() || !unsafe { (*dim).unique_keys }))
                    || (verify && (dim.is_null() || unsafe { (*dim).nexact != (*dim).ndistinct }))
                {
                    return Ok(false);
                }
                t.scope_dim = if verify { dim } else { ptr::null() };
            }
            saw_route = true;
        } else if xd.mode == SAGG_J_RANGE_SMALL
            && !saw_rdim
            && cfg.time_leaf >= 0
            && unsafe { (*cols.add(cfg.time_leaf as usize)).r#type } == SIFT_COLT_DATE
            && leaf == cfg.time_leaf
        {
            saw_rdim = true;
            if let Some(t) = tp.as_deref_mut() {
                if star.is_null() {
                    return Ok(false);
                }
                let dp = unsafe { two_star_dim(star, d as i32, err)? };
                if dp.is_null() {
                    return Ok(false);
                }
                t.rdim = dp.cast();
                t.rdim_idx = d as i32;
            }
        } else {
            return Ok(false);
        }
    }
    if !saw_route {
        return Ok(false);
    }
    if let Some(t) = tp {
        if !t.rdim.is_null() && unsafe { (*t.rdim).nrng > 1 } {
            let dim = unsafe { &*t.rdim };
            let outer = unsafe { &*t.outer_spec };
            let ext = unsafe { &*t.ext };
            let mut mask = 0u32;
            for i in 0..(outer.nkeys.max(0) as usize) {
                if ext.keys[i].kind == STWO_KEY_RDIM_PAY {
                    mask |= 1u32 << (ext.keys[i].idx as u32);
                }
            }
            for i in 0..(ext.n_spine_keys.max(0) as usize) {
                if ext.spine_keys[i].kind == STWO_KEY_RDIM_PAY {
                    mask |= 1u32 << (ext.spine_keys[i].idx as u32);
                }
            }
            if mask == 0 {
                return Ok(false);
            }
            for a in 0..dim.nrng {
                let (mut la, mut ha) = (0i64, 0i64);
                if !unsafe {
                    crate::agg2_planner_ffi::star_push::sift_star_dim_range(
                        t.rdim.cast(),
                        a,
                        &mut la,
                        &mut ha,
                    )
                } {
                    continue;
                }
                for b in (a + 1)..dim.nrng {
                    let (mut lb, mut hb) = (0i64, 0i64);
                    if unsafe {
                        crate::agg2_planner_ffi::star_push::sift_star_dim_range(
                            t.rdim.cast(),
                            b,
                            &mut lb,
                            &mut hb,
                        )
                    } && la.max(lb) <= ha.min(hb)
                    {
                        let mut peq = false;
                        let oa = unsafe { *dim.rng_ord.add(a as usize) } as i32;
                        let ob = unsafe { *dim.rng_ord.add(b as usize) } as i32;
                        let st = unsafe {
                            f2s_pg_two_op(
                                7,
                                t.rdim.cast_mut().cast(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                oa,
                                ob,
                                i64::from(mask),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                &mut peq,
                                err,
                            )
                        };
                        if st != SiftStatus::Ok {
                            return Err(st);
                        }
                        if peq {
                            return Ok(false);
                        }
                    }
                }
            }
        }
    }
    Ok(true)
}

pub(super) unsafe fn check_key_plan(
    tp: &mut TwoScopePlan,
    kp: &CSiftTwoKeyPlan,
    typid: Oid,
    allow_spine: bool,
) -> Option<KeySlotBind> {
    let mut kb = KeySlotBind {
        dim: -1,
        is_str: false,
    };
    if kp.kind == STWO_KEY_SPINE {
        return allow_spine.then_some(kb);
    }
    if kp.kind == STWO_KEY_CONST {
        return Some(kb);
    }
    if kp.kind == STWO_KEY_RDIM_PAY {
        let ok = !tp.rdim.is_null()
            && unsafe {
                crate::f2e_f2agg_ffi::preagg_elem_month::plan::sift_agg_preagg_star_vec_type(
                    tp.rdim.cast(),
                    kp.idx,
                )
            } != crate::agg_exec_f2_ffi::SVEC_DATUM;
        return ok.then_some(kb);
    }
    let inner = unsafe { &*tp.inner_spec };
    let ext = unsafe { &*tp.ext };
    let store = unsafe { &*tp.store };
    if kp.kind == STWO_KEY_MONTH {
        for b in 0..(inner.nbins.max(0) as usize) {
            if inner.bin[b].stride_us != SIFT_DATEBIN_MONTH {
                return None;
            }
        }
        let cols = unsafe { (*store.schema).cols };
        if ext.month_shifted
            || ext.month_unit != SIFT_MUNIT_MONTH
            || tp.cfg.time_leaf < 0
            || unsafe { (*cols.add(tp.cfg.time_leaf as usize)).r#type } != SIFT_COLT_DATE
            || ext.month_date_col.src != SAGG_SRC_ATTR
            || ext.month_date_col.jleaf != 0
            || ext.month_date_col.attno < 1
            || ext.month_date_col.attno > store.natts
            || unsafe { *store.att_first.add(ext.month_date_col.attno as usize) }
                != tp.cfg.time_leaf
            || !unsafe { tz_is_utc() }
        {
            return None;
        }
        tp.has_month_key = true;
        return Some(kb);
    }
    if kp.kind == STWO_KEY_ATTR {
        let ik = unsafe { &*inner.key.add(kp.idx as usize) };
        let leaf = if ik.jleaf > 0 {
            ik.jleaf - 1
        } else if ik.attno >= 1 && ik.attno <= store.natts {
            unsafe { *store.att_first.add(ik.attno as usize) }
        } else {
            -1
        };
        if ik.src != SAGG_SRC_ATTR
            || ik.derive != 0
            || ik.scale != 0
            || ik.jtype
            || ik.jsonb_cast
            || ik.jmember != 0
            || ik.jint
            || (ik.jleaf > 0 && agg_class_of_oid(ik.typid) != SAGG_C_TEXT)
            || leaf < 0
        {
            return None;
        }
        let d = find_scope_dim(&tp.cfg, leaf);
        if d < 0 {
            return None;
        }
        let dk = tp.cfg.dim_desc[d as usize].kind;
        if dk == SIFT_SDIM_DICT {
            if agg_class_of_oid(ik.typid) != SAGG_C_TEXT || agg_class_of_oid(typid) != SAGG_C_TEXT {
                return None;
            }
            kb.is_str = true;
        } else if dk == SIFT_SDIM_INT {
            let cls = agg_class_of_oid(ik.typid);
            if cls != SAGG_C_I32 && cls != SAGG_C_I64 && cls != SAGG_C_BOOL {
                return None;
            }
        } else {
            return None;
        }
        kb.dim = d;
        tp.dim_mask |= 1u32 << (d as u32);
        return Some(kb);
    }
    None
}

pub(super) unsafe fn bind_list_and_aggs(
    tp: &mut TwoScopePlan,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let inner = unsafe { &*tp.inner_spec };
    let outer = unsafe { &*tp.outer_spec };
    let ext = unsafe { &*tp.ext };
    let store = unsafe { &*tp.store };
    let el = &unsafe { &*inner.ext }.elem;
    if tp.cfg.list_meas.is_null() {
        return Ok(false);
    }
    let lists = unsafe { &*tp.cfg.list_meas };
    if lists.n == 0
        || ext.elem_where_cols != 0
        || ext.elem_notnull_cols.count_ones() != 1
        || unsafe { list_len((*inner.ext).elem_where) } != 1
    {
        return Ok(false);
    }
    let val_ecol = ext.elem_notnull_cols.trailing_zeros() as i32;
    let w0 = unsafe { list_nth((*inner.ext).elem_where, 0) };
    if !unsafe { crate::r3_f2su_ffi::unnest_where::sift_f2_unnest_nn_elem(w0, val_ecol) }
        || val_ecol >= el.ncols
    {
        return Ok(false);
    }
    let val_leaf = el.col_leaf[val_ecol as usize];
    if val_leaf < 0 {
        return Ok(false);
    }
    for i in 0..usize::from(lists.n) {
        if i32::from(lists.entry[i].val_leaf) == val_leaf {
            tp.lm = &lists.entry[i];
            tp.val_ecol = val_ecol;
            break;
        }
    }
    if tp.lm.is_null() {
        return Ok(false);
    }
    let lm = unsafe { &*tp.lm };
    mm_set(&mut tp.measures, u32::from(lm.avg_slot));
    tp.list_need_mask |= 1u32 << u32::from(lm.avg_slot);
    for j in 0..(outer.naggs.max(0) as usize) {
        let am = &ext.base.agg[j];
        let oa = unsafe { &*outer.agg.add(j) };
        tp.aplan[j] = AggSlotPlan {
            enum_idx: -1,
            ..AggSlotPlan::default()
        };
        if am.src == STWO_AGG_GROUPING || am.src == STWO_AGG_FACT_COUNT {
            continue;
        }
        if am.src == STWO_AGG_FACT_NONNULL || am.src == STWO_AGG_FACT_AVG {
            if am.ecol != tp.val_ecol || el.col_leaf[am.ecol as usize] != i32::from(lm.val_leaf) {
                return Ok(false);
            }
            if oa.kind == SAGG_MIN || oa.kind == SAGG_MAX {
                tp.need_minmax = true;
            }
        } else if am.src == STWO_AGG_ELEM_CNT_STAR {
            if ext.agg_fclause[j] > 0 {
                if ext.filter_ecol < 0 || ext.filter_ecol >= el.ncols {
                    return Ok(false);
                }
                let eleaf = el.col_leaf[ext.filter_ecol as usize];
                if eleaf < 0 {
                    return Ok(false);
                }
                let mut sp_bytes = ptr::null_mut();
                let mut sp_len = 0i64;
                let mut cl_ok = false;
                let st = unsafe {
                    f2s_pg_two_op(
                        11,
                        tp.inner_spec.cast_mut().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ext.agg_fclause[j],
                        0,
                        0,
                        &mut sp_bytes,
                        &mut sp_len,
                        &mut cl_ok,
                        err,
                    )
                };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
                if !cl_ok {
                    return Ok(false);
                }
                let needle =
                    unsafe { crate::guard::opt_slice(sp_bytes.cast::<u8>(), sp_len as usize) };
                let mut eidx = -1i32;
                for e in 0..usize::from(lm.nenums) {
                    let ev = &lm.enums[e].val;
                    let elen = ev.iter().position(|&b| b == 0).unwrap_or(ev.len());
                    if i32::from(lm.enums[e].leaf) == eleaf && &ev[..elen] == needle {
                        eidx = e as i32;
                        break;
                    }
                }
                if eidx < 0 {
                    return Ok(false);
                }
                tp.aplan[j].enum_idx = eidx as i8;
                tp.used_enum_mask |= 1u32 << (eidx as u32);
                let eslot = u32::from(lm.enums[eidx as usize].slot);
                mm_set(&mut tp.measures, eslot);
                tp.list_need_mask |= 1u32 << eslot;
            } else {
                mm_set(&mut tp.measures, u32::from(lm.cnt_slot));
                tp.list_need_mask |= 1u32 << u32::from(lm.cnt_slot);
            }
        } else if am.src == STWO_AGG_BIN_COUNT {
            if (oa.kind != SAGG_SUM && oa.kind != SAGG_COUNT && oa.kind != SAGG_COUNT_STAR)
                || am.map_only_bin
                || am.bin.ecol != tp.val_ecol
                || lm.has_bins == 0
                || !unsafe {
                    crate::f2f_scope_unnest_ffi::unnest_core::sift_f2_unnest_bin_mask(
                        lm.bin_cut.as_ptr(),
                        &am.bin,
                        31,
                        &mut tp.aplan[j].bin_mask,
                    )
                }
            {
                return Ok(false);
            }
            tp.aplan[j].need_bins = true;
            tp.need_bins = true;
        } else if am.src == STWO_AGG_DIST_ATTR {
            let cls = agg_class_of_oid(oa.arg.typid);
            if am.has_bin
                || am.inner_key < 0
                || am.inner_key >= inner.nkeys
                || (cls != SAGG_C_I32 && cls != SAGG_C_I64)
            {
                return Ok(false);
            }
            let ik = unsafe { &*inner.key.add(am.inner_key as usize) };
            if ik.src != SAGG_SRC_ATTR
                || ik.derive != 0
                || ik.jleaf > 0
                || ik.jtype
                || ik.jsonb_cast
                || ik.jmember != 0
                || ik.jint
            {
                return Ok(false);
            }
            let leaf = if ik.attno >= 1 && ik.attno <= store.natts {
                unsafe { *store.att_first.add(ik.attno as usize) }
            } else {
                -1
            };
            if leaf < 0 || leaf != tp.cfg.member_leaf {
                return Ok(false);
            }
            tp.aplan[j].is_dist_ent = true;
            tp.need_dist_ent = true;
        } else {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) unsafe fn bind_quals_and_dims(
    tp: &mut TwoScopePlan,
    heap: *mut c_void,
    keys: *mut c_void,
    nkeys: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    tp.base_spans.clear();
    tp.base_spans.push(DaySpan {
        lo: i64::MIN,
        hi: i64::MAX,
    });
    let mut p_arr = [ptr::null_mut(), ptr::null_mut(), tp.cfg.predicate, keys];
    let mut npred_i = 0i64;
    let mut ok_q = false;
    let st = unsafe {
        f2s_pg_two_op(
            12,
            tp.index,
            heap,
            tp.store.cast_mut().cast(),
            tp.inner_spec.cast_mut().cast(),
            nkeys,
            0,
            0,
            p_arr.as_mut_ptr(),
            &mut npred_i,
            &mut ok_q,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !ok_q {
        return Ok(false);
    }
    tp.preds = p_arr[0].cast();
    tp.npred = npred_i.max(0) as usize;
    let vq_ptr = p_arr[1].cast::<CSiftPreaggVqual>();
    let store = unsafe { &*tp.store };
    let cols = unsafe { (*store.schema).cols };
    for i in 0..tp.npred {
        let pr = unsafe { &*tp.preds.add(i) };
        if pr.op == SIFT_COLOP_ISNULL
            && pr.col >= 0
            && pr.col < store.ncols
            && unsafe { (*cols.add(pr.col as usize)).parent } < 0
            && tp.excl_col == 0
            && tp.cfg.owner.is_null()
        {
            let attno = i32::from(unsafe { (*cols.add(pr.col as usize)).attno });
            let mut ex_ok = false;
            let st = unsafe {
                f2s_pg_two_op(
                    5,
                    tp.index,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    tp.ord,
                    attno,
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut ex_ok,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if ex_ok {
                tp.excl_col = attno;
                continue;
            }
        }
        if tp.cfg.time_leaf >= 0
            && pr.col == tp.cfg.time_leaf
            && unsafe { (*cols.add(tp.cfg.time_leaf as usize)).r#type } == SIFT_COLT_DATE
        {
            if pr.nvals <= 0 || (pr.nvals as usize) > SIFT_PREAGG_VQUAL_MAX_SPANS {
                return Ok(false);
            }
            let mut vbuf = Vec::with_capacity(pr.nvals as usize);
            for k in 0..(pr.nvals as usize) {
                vbuf.push(unsafe { (*pr.vals.add(k)).v.i });
            }
            let Some(ps) = parse_date_pred_spans(
                pr.op,
                &vbuf,
                i64::from(DATEVAL_NOBEGIN),
                i64::from(DATEVAL_NOEND),
                SIFT_PREAGG_VQUAL_MAX_SPANS,
            ) else {
                return Ok(false);
            };
            let Some(isect) = intersect_day_spans(&tp.base_spans, &ps, SIFT_PREAGG_VQUAL_MAX_SPANS)
            else {
                return Ok(false);
            };
            tp.base_spans = isect;
            continue;
        }
        let d = find_scope_dim(&tp.cfg, pr.col);
        if d < 0 || tp.dflt.len() >= TWO_SCOPE_MAX_DIM_FILTERS {
            return Ok(false);
        }
        let is_dict = tp.cfg.dim_desc[d as usize].kind == SIFT_SDIM_DICT;
        let tbe = unsafe { sift_f2e_pg_collation_deterministic(pr.collid, err) };
        if !super::sift_rs_two_scope_dim_op_ok(pr.op, is_dict, tbe) {
            return Ok(false);
        }
        tp.dflt.push(DimFilter {
            dim: d,
            pred_idx: i,
            is_str: is_dict,
            str_code: -1,
            str_missing: false,
            set: SiftScopeDimSetC {
                vals: ptr::null_mut(),
                n: 0,
                has_null: false,
                missing: false,
                empty: false,
            },
        });
        tp.dim_mask |= 1u32 << (d as u32);
    }
    if !vq_ptr.is_null() {
        let vq = unsafe { &*vq_ptr };
        if !vq.always_true {
            if tp.cfg.time_leaf < 0
                || vq.leaf != tp.cfg.time_leaf
                || vq.vartype != DATEOID
                || unsafe { (*cols.add(tp.cfg.time_leaf as usize)).r#type } != SIFT_COLT_DATE
            {
                return Ok(false);
            }
            let nsp = vq.nspans.max(0) as usize;
            let vs: Vec<DaySpan> = (0..nsp)
                .map(|i| DaySpan {
                    lo: vq.lo[i],
                    hi: vq.hi[i],
                })
                .collect();
            let Some(isect) = intersect_day_spans(&tp.base_spans, &vs, SIFT_PREAGG_VQUAL_MAX_SPANS)
            else {
                return Ok(false);
            };
            tp.base_spans = isect;
        }
    }
    Ok(true)
}

pub(super) unsafe fn scope_members_match(
    dim: &CSiftStarDim,
    sc: *const c_void,
    key: i64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if dim.shape.null_safe != 0
        || dim.shape.date_to_ts_mask != 0
        || dim.shape.dim_date_to_ts_mask != 0
    {
        return Ok(false);
    }
    for k in 0..(dim.shape.nkeys.max(0) as usize) {
        if dim.shape.kcls[k] != SSC_INT {
            return Ok(false);
        }
    }
    for k in 1..(dim.shape.nkeys.max(0) as usize) {
        for i in 0..(dim.nrows as usize) {
            let mut is_null = false;
            for j in 0..(dim.shape.nkeys as usize) {
                if !dim.null[j].is_null() && unsafe { *dim.null[j].add(i) != 0 } {
                    is_null = true;
                    break;
                }
            }
            if !is_null && unsafe { *dim.col[k].add(i) != *dim.col[0].add(i) } {
                return Ok(false);
            }
        }
    }
    let mut members = CSiftScopeMembers {
        n: 0,
        member: ptr::null_mut(),
        nkeys: ptr::null_mut(),
    };
    let st = unsafe {
        f2s_pg_two_op(
            8,
            sc.cast_mut(),
            (&raw mut members).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            key,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if members.member.is_null() || members.n != dim.nexact {
        return Ok(false);
    }
    for i in 0..(members.n as usize) {
        if unsafe { (*members.member.add(i) as i64) != *dim.exact.add(i) } {
            return Ok(false);
        }
    }
    Ok(true)
}
