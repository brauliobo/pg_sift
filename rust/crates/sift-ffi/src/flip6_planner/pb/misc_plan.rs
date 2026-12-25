//! Split from `pb/misc.rs`: plan & arm identity helpers, derived OID collection,
//! date-shift helpers, window-subquery primitives, and misc dispatcher.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::agg2_planner_ffi::plan_tail_ops_ffi::sift_rs_pt_date_shift_place_keys;
use crate::flip6_planner::plan_tail_ffi::sift_rs_pt_run;
use crate::planner_ir_ffi::cte_window_ffi::sift_rs_cte_window_subquery_props;

use super::misc::{
    cut_desc_rs, cut_find_rs, hybrid_par_add_partial_rs, hybrid_par_can_parallel_rs,
    hybrid_par_shape_ok_rs, scope_memo_evict_oldest_rs, scope_memo_oldest_rs,
    scope_memo_publish_rs, scope_memo_register_rs, slice_cuts_rs, text_qual_of_rs,
};
use super::{
    PB_CALL_CTE_WINDOW_SUBQ_PROPS, PB_CALL_CUT_DESC, PB_CALL_CUT_FIND,
    PB_CALL_HYBRID_PAR_ADD_PARTIAL, PB_CALL_HYBRID_PAR_CAN_PAR, PB_CALL_HYBRID_PAR_SHAPE_OK,
    PB_CALL_MAKE_DATE_PLI, PB_CALL_PLACE_DATE_SHIFT_KEY, PB_CALL_SCOPE_MEMO_EVICT,
    PB_CALL_SCOPE_MEMO_OLDEST, PB_CALL_SCOPE_MEMO_PUBLISH, PB_CALL_SCOPE_MEMO_REGISTER,
    PB_CALL_SLICE_CUTS, PB_CALL_TEXT_QUAL_OF, PB_CALL_UNION_DAY_SHIFTS, PBO_DATE_SHIFT_EXT,
    PBO_MEM, PBO_SIFT_PLAN_CALL, PBO_WIN_PG_OP, PBQ_CATALOG_OIDS, PBQ_MISC_NODE_INFO,
    PBQ_PLAN_EXTRA, PBQ_PLAN_INFO, PBQ_PSTMT_INFO, PBQ_SIFT_ID_CHECK, SiftPbLeafArgs, TAG_AGG,
    TAG_APPEND, TAG_BITMAP_AND, TAG_BITMAP_OR, TAG_CONST, TAG_CUSTOM_SCAN, TAG_GATHER,
    TAG_GATHER_MERGE, TAG_GROUP, TAG_INCSORT, TAG_LIMIT, TAG_MATERIAL, TAG_MERGE_APPEND,
    TAG_PROJECTSET, TAG_RESULT, TAG_SORT, TAG_SUBQUERY_SCAN, TAG_UNIQUE, TAG_VAR, TAG_WINDOWAGG,
    list_len, list_nth, list_nth_oid, node_tag, pb_op, pb_q, pg_mcxt_delete, pg_mcxt_reset,
    pg_mcxt_switch,
};

// ============================================================================
// 5. Plan & Arm Identity Helpers (`agg/plan_id.h`, non-throwing direct exports)
// ============================================================================

#[inline]
fn id_check(kind: u64, ptr: *const c_void) -> u64 {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = kind;
    a.p[0] = ptr.cast_mut();
    pb_q(PBQ_SIFT_ID_CHECK, &mut a)
}

pub(crate) fn is_agg_path_rs(cp: *const c_void) -> bool {
    id_check(0, cp) != 0
}

pub(crate) fn is_scope_scan_rs(cs: *const c_void) -> bool {
    id_check(1, cs) != 0
}

pub(crate) fn has_agg_spec_rs(cs: *const c_void) -> bool {
    id_check(2, cs) != 0
}

pub(crate) fn is_agg_scan_excl_join_filter_rs(cs: *const c_void) -> bool {
    id_check(3, cs) != 0
}

pub(crate) fn is_agg_family_scan_rs(cs: *const c_void) -> bool {
    id_check(4, cs) != 0
}

pub(crate) fn is_agg_scan_rs(cs: *const c_void) -> bool {
    id_check(5, cs) != 0
}

pub(crate) fn plan_arm_rs(cs: *const c_void) -> u32 {
    id_check(6, cs) as u32
}

/// Direct C-ABI replacements for `agg/plan_id.h` non-throwing predicates.
#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_path(cp: *const c_void) -> bool {
    is_agg_path_rs(cp)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_scope_scan(cs: *const c_void) -> bool {
    is_scope_scan_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_has_agg_spec(cs: *const c_void) -> bool {
    has_agg_spec_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_scan_excl_join_filter(cs: *const c_void) -> bool {
    is_agg_scan_excl_join_filter_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_family_scan(cs: *const c_void) -> bool {
    is_agg_family_scan_rs(cs)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_is_agg_scan(cs: *const c_void) -> bool {
    is_agg_scan_rs(cs)
}

pub(crate) fn plan_top_arm_used_rs(p: *const c_void, arm: u32) -> bool {
    if p.is_null() {
        return false;
    }
    let tag = node_tag(p);
    let pi = super::pb_q1(PBQ_PLAN_INFO, p.cast_mut());
    let lefttree = pi.p[0];
    let kids: *mut c_void = if tag == TAG_CUSTOM_SCAN {
        if plan_arm_rs(p) == arm {
            return true;
        }
        if id_check(7, p) != 0 {
            // rank_plan_methods
            return plan_top_arm_used_rs(lefttree, arm);
        }
        if !is_scope_scan_rs(p) {
            return false;
        }
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, p.cast_mut());
        pe.p[0]
    } else {
        match tag {
            TAG_AGG | TAG_GROUP | TAG_SORT | TAG_INCSORT | TAG_LIMIT | TAG_RESULT
            | TAG_WINDOWAGG | TAG_PROJECTSET | TAG_UNIQUE | TAG_MATERIAL | TAG_GATHER
            | TAG_GATHER_MERGE => return plan_top_arm_used_rs(lefttree, arm),
            TAG_APPEND | TAG_MERGE_APPEND => {
                let pe = super::pb_q1(PBQ_PLAN_EXTRA, p.cast_mut());
                pe.p[0]
            }
            _ => return false,
        }
    };
    for i in 0..list_len(kids) {
        if plan_top_arm_used_rs(list_nth(kids, i), arm) {
            return true;
        }
    }
    false
}

fn push_unique_u32(v: &mut Vec<u32>, x: u32) {
    if x != 0 && !v.contains(&x) {
        v.push(x);
    }
}

fn collect_derived_scan(
    scan: *const c_void,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    let cat = super::pb_q0(PBQ_CATALOG_OIDS);
    let scope_am = cat.u[1] as u32;
    let preagg_am = cat.u[3] as u32;
    let proj_am = cat.u[4] as u32;

    let da = super::pb_op1(PBO_SIFT_PLAN_CALL, 7, scan.cast_mut())?;
    let proj_oid = da.u[0] as u32;
    let der_preagg = da.u[1] as u32;
    let der_list = da.u[2] as u32;
    let spec_scope = da.u[3] as u32;
    let scope_oids_list = da.p[0];

    if proj_oid != 0 {
        push_unique_u32(oids, proj_oid);
        push_unique_u32(ams, proj_am);
    }
    for i in 0..list_len(scope_oids_list) {
        let oid = list_nth_oid(scope_oids_list, i);
        if oid != 0 {
            push_unique_u32(oids, oid);
            push_unique_u32(ams, scope_am);
        }
    }
    if der_preagg != 0 {
        push_unique_u32(oids, der_preagg);
        push_unique_u32(ams, preagg_am);
    }
    if der_list != 0 {
        push_unique_u32(oids, der_list);
        push_unique_u32(ams, preagg_am);
    }
    if spec_scope != 0 {
        push_unique_u32(oids, spec_scope);
        push_unique_u32(ams, scope_am);
    }
    Ok(())
}

fn collect_derived_node(
    plan: *const c_void,
    subplans: *const c_void,
    scratch: *mut c_void,
    oids: &mut Vec<u32>,
    ams: &mut Vec<u32>,
) -> Result<(), SiftError> {
    if plan.is_null() {
        return Ok(());
    }
    let tag = node_tag(plan);
    let pi = super::pb_q1(PBQ_PLAN_INFO, plan.cast_mut());
    let lefttree = pi.p[0];
    let righttree = pi.p[1];
    let init_plan = pi.p[4];

    let mut kids: *mut c_void = ptr::null_mut();
    if tag == TAG_CUSTOM_SCAN {
        let old = pg_mcxt_switch(scratch)?;
        let res = collect_derived_scan(plan, oids, ams);
        let _ = pg_mcxt_switch(old);
        let _ = pg_mcxt_reset(scratch);
        res?;
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, plan.cast_mut());
        kids = pe.p[0];
    } else if tag == TAG_SUBQUERY_SCAN {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, plan.cast_mut());
        collect_derived_node(pe.p[0], subplans, scratch, oids, ams)?;
    } else if tag == TAG_APPEND
        || tag == TAG_MERGE_APPEND
        || tag == TAG_BITMAP_AND
        || tag == TAG_BITMAP_OR
    {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, plan.cast_mut());
        kids = pe.p[0];
    }
    for i in 0..list_len(kids) {
        collect_derived_node(list_nth(kids, i), subplans, scratch, oids, ams)?;
    }
    for i in 0..list_len(init_plan) {
        let sp = list_nth(init_plan, i);
        let mut mi = SiftPbLeafArgs::default();
        mi.p[0] = sp;
        mi.u[0] = 4;
        let plan_id = pb_q(super::PBQ_MISC_NODE_INFO, &mut mi) as i32;
        if plan_id > 0 {
            collect_derived_node(
                list_nth(subplans, plan_id - 1),
                subplans,
                scratch,
                oids,
                ams,
            )?;
        }
    }
    collect_derived_node(lefttree, subplans, scratch, oids, ams)?;
    collect_derived_node(righttree, subplans, scratch, oids, ams)
}

pub(crate) fn stmt_collect_derived_rs(
    ps: *const c_void,
) -> Result<(Vec<u32>, Vec<u32>), SiftError> {
    let mut ma = SiftPbLeafArgs::default();
    ma.u[0] = 6; // sift_mem_allocset_create(CurrentMemoryContext, "sift explain derived")
    pb_op(PBO_MEM, &mut ma)?;
    let scratch = ma.p[0];
    let mut oids = Vec::new();
    let mut ams = Vec::new();

    let psi = super::pb_q1(PBQ_PSTMT_INFO, ps.cast_mut());
    let plan_tree = psi.p[0];
    let subplans = psi.p[1];

    let res = (|| -> Result<(), SiftError> {
        collect_derived_node(plan_tree, subplans, scratch, &mut oids, &mut ams)?;
        for i in 0..list_len(subplans) {
            collect_derived_node(
                list_nth(subplans, i),
                subplans,
                scratch,
                &mut oids,
                &mut ams,
            )?;
        }
        Ok(())
    })();
    let _ = pg_mcxt_delete(scratch);
    res?;
    Ok((oids, ams))
}

// ============================================================================
// 6. Date-Shift & Window-Subquery CTE Primitives
// ============================================================================

fn make_date_pli_rs(base: *mut c_void, shift: *mut c_void) -> Result<*mut c_void, SiftError> {
    let a = super::pb_op2(PBO_DATE_SHIFT_EXT, 0, base, shift)?;
    Ok(a.p[0])
}

fn union_day_shifts_rs(
    exprs: *mut *mut c_void,
    narms: i32,
    shifts: *mut *mut c_void,
    base_out: *mut *mut c_void,
) -> Result<bool, SiftError> {
    let n = narms.max(0) as usize;
    let mut args = vec![0u64; n.max(1)];
    for i in 0..n {
        // SAFETY: caller provides `narms` readable pointers.
        args[i] = unsafe { *exprs.add(i) } as usize as u64;
    }
    let mut out = vec![0u64; n + 2];
    unsafe extern "C" {
        fn sift_pt_pg_cb(
            ctx: *mut c_void,
            op: u32,
            a: u64,
            b: u64,
            c: u64,
            d: c_int,
            in_u64: *const u64,
            n_u64: c_int,
            out: *mut u64,
            err: *mut sift_abi::SiftErrBuf,
        ) -> sift_abi::SiftStatus;
    }
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_pt_run` takes valid slice pointers and `sift_pt_pg_cb`.
    let st = unsafe {
        sift_rs_pt_run(
            7,
            ptr::null_mut(),
            sift_pt_pg_cb,
            None,
            args.as_ptr(),
            narms,
            out.as_mut_ptr(),
            narms + 2,
            &raw mut eb,
        )
    };
    if st != sift_abi::SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    let ok = out[0] != 0;
    if ok {
        // SAFETY: caller provides writable `base_out` and `shifts[0..n]`.
        unsafe {
            *base_out = out[1] as usize as *mut c_void;
            for i in 0..n {
                *shifts.add(i) = out[2 + i] as usize as *mut c_void;
            }
        }
    }
    Ok(ok)
}

pub(crate) fn date_shift_ext_cb(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let op = a.u[0] as u32;
    let out = a.p[4].cast::<u64>();
    if op == 4 {
        let mut da = SiftPbLeafArgs::default();
        da.u[0] = 4; // read bc, sc, has_var(base), has_var(shift)
        da.p[0] = a.p[0]; // DateShiftCx*
        da.p[1] = a.u[1] as usize as *mut c_void; // base
        da.p[2] = a.u[2] as usize as *mut c_void; // shift
        pb_op(PBO_DATE_SHIFT_EXT, &mut da)?;
        if da.u[0] == 0 {
            return Ok(());
        }
        let spec = da.p[0];
        let bc = da.p[1];
        let sc = da.p[2];
        let has_base = (da.u[1] & 1) != 0;
        let has_shift = (da.u[1] & 2) != 0;
        let mut add_base = false;
        let mut add_shift = false;
        // SAFETY: pointers from `PBO_DATE_SHIFT_EXT` are valid.
        let ok = unsafe {
            sift_rs_pt_date_shift_place_keys(
                spec.cast(),
                bc.cast(),
                has_base,
                sc.cast(),
                has_shift,
                &raw mut add_base,
                &raw mut add_shift,
            )
        };
        if !ok {
            return Ok(());
        }
        let mut ad = SiftPbLeafArgs::default();
        ad.u[0] = 5; // invoke add_var for base/shift
        ad.p[0] = a.p[0];
        ad.p[1] = a.u[1] as usize as *mut c_void;
        ad.p[2] = a.u[2] as usize as *mut c_void;
        ad.u[1] = u64::from(add_base) | (u64::from(add_shift) << 1);
        pb_op(PBO_DATE_SHIFT_EXT, &mut ad)?;
        // SAFETY: `out` points to caller's output buffer.
        unsafe { *out = 1 };
        return Ok(());
    }
    // Ops 1, 2, 3 delegate straight to PG helpers
    pb_op(PBO_DATE_SHIFT_EXT, a)
}

fn place_date_shift_key_rs(
    p: *mut c_void,
    out_e: *mut c_void,
    group_exprs: *const c_void,
    has_var: *mut c_void,
    add_var: *mut c_void,
) -> Result<bool, SiftError> {
    if out_e.is_null() {
        return Ok(false);
    }
    let tag = node_tag(out_e);
    if tag == TAG_VAR || tag == TAG_CONST {
        return Ok(false);
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 6; // run sift_pt_run(8, &cx, pb_date_shift_ext_cb, ...)
    a.p[0] = p;
    a.p[1] = out_e;
    a.p[2] = group_exprs.cast_mut();
    a.p[3] = has_var;
    a.p[4] = add_var;
    pb_op(PBO_DATE_SHIFT_EXT, &mut a)?;
    Ok(a.u[0] != 0)
}

pub(crate) fn pg_win_op_rs(
    op: u8,
    a_ptr: *mut c_void,
    b_ptr: *mut c_void,
    i1: i32,
) -> Result<(bool, bool, u32, *mut c_void), SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = op as u64;
    a.p[0] = a_ptr;
    a.p[1] = b_ptr;
    a.i[0] = i1 as i64;
    pb_op(PBO_WIN_PG_OP, &mut a)?;
    Ok(((a.u[0] & 1) != 0, (a.u[0] & 2) != 0, a.u[1] as u32, a.p[0]))
}

fn cte_window_subq_props_rs(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut matched = false;
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: arguments forwarded from `sift_cte_window_subquery_props`.
    let st = unsafe {
        sift_rs_cte_window_subquery_props(
            a.p[0],
            a.p[1],
            a.p[2],
            a.u[0] != 0,
            a.p[3].cast(),
            a.i[0] as i32,
            a.p[4],
            a.p[5].cast(),
            &raw mut matched,
            &raw mut eb,
        )
    };
    if st != sift_abi::SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    a.u[0] = u64::from(matched);
    Ok(())
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_SLICE_CUTS => {
            a.p[0] = slice_cuts_rs(a.p[0], a.p[1])?;
            Ok(())
        }
        PB_CALL_CUT_FIND => super::set_p(a, cut_find_rs(a.p[0], a.p[1])),
        PB_CALL_CUT_DESC => cut_desc_rs(a.p[0], a.p[1]),
        PB_CALL_HYBRID_PAR_SHAPE_OK => super::set_b(
            a,
            hybrid_par_shape_ok_rs(a.p[0], a.p[1], a.p[2], a.u[0] != 0),
        ),
        PB_CALL_HYBRID_PAR_CAN_PAR => super::set_b(
            a,
            hybrid_par_can_parallel_rs(
                a.p[0],
                a.p[1],
                (a.u[0] & 1) != 0,
                (a.u[0] & 2) != 0,
                a.i[0],
                a.p[2],
                a.p[3],
                a.p[4],
                a.p[5],
            ),
        ),
        PB_CALL_HYBRID_PAR_ADD_PARTIAL => {
            hybrid_par_add_partial_rs(a.p[0], a.p[1], a.p[2], a.p[3], a.d[0], a.d[1])
        }
        PB_CALL_TEXT_QUAL_OF => {
            a.u[0] = u64::from(text_qual_of_rs(
                a.p[0],
                a.u[0] as u32,
                a.p[1],
                a.p[2].cast(),
            )?);
            Ok(())
        }
        PB_CALL_SCOPE_MEMO_PUBLISH => {
            a.u[0] = u64::from(scope_memo_publish_rs(a.p[0], a.p[1])?);
            Ok(())
        }
        PB_CALL_SCOPE_MEMO_OLDEST => {
            a.u[0] = scope_memo_oldest_rs(a.p[0])?;
            Ok(())
        }
        PB_CALL_SCOPE_MEMO_EVICT => {
            a.u[0] = u64::from(scope_memo_evict_oldest_rs(a.p[0])?);
            Ok(())
        }
        PB_CALL_SCOPE_MEMO_REGISTER => scope_memo_register_rs(a.p[0].cast(), a.p[1]),
        PB_CALL_MAKE_DATE_PLI => {
            a.p[0] = make_date_pli_rs(a.p[0], a.p[1])?;
            Ok(())
        }
        PB_CALL_UNION_DAY_SHIFTS => {
            a.u[0] = u64::from(union_day_shifts_rs(
                a.p[0].cast(),
                a.i[0] as i32,
                a.p[1].cast(),
                a.p[2].cast(),
            )?);
            Ok(())
        }
        PB_CALL_PLACE_DATE_SHIFT_KEY => {
            a.u[0] = u64::from(place_date_shift_key_rs(
                a.p[0], a.p[1], a.p[2], a.p[3], a.p[4],
            )?);
            Ok(())
        }
        PB_CALL_CTE_WINDOW_SUBQ_PROPS => cte_window_subq_props_rs(a),
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown misc op {op}"),
        }),
    }
}
