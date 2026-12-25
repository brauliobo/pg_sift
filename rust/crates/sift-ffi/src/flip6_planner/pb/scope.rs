//! Replaces `src/host_pg/plan_bridge_scope.c`:
//! scope bin-band histograms & member rollup, scope shape refusal explanations,
//! scope candidate readiness & float NaN check, and scope marker conjuncts.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use crate::flip6_planner::cte_scope_ffi::{
    sift_rs_f6_marker_join_reason, sift_rs_f6_scope_shape_reason,
};
use crate::planner_ir_ffi::cost_scope_ffi::sift_rs_scope_readiness_refusal as scope_readiness_refusal;
use sift_host::SiftError;
use sift_scope_plan::{bin_band_arm_eff, bin_band_finalize, bin_band_remainder};

use super::core_bridge::{scope_legs_rs, scope_specs_rs};
use super::refuse::{arm_candidate_refused_rs, arms_noted};
use super::{
    PB_CALL_MARKER_BEGIN, PB_CALL_MARKER_EXPLAIN, PB_CALL_MARKER_JOINS, PB_CALL_MARKER_PACK,
    PB_CALL_MARKER_TAKE, PB_CALL_MARKER_UNPACK, PB_CALL_SCOPE_CANDIDATE, PB_CALL_SCOPE_CLOSE,
    PB_CALL_SCOPE_COMPILE_ROLLUP, PB_CALL_SCOPE_COUNT, PB_CALL_SCOPE_INDEX_USABLE,
    PB_CALL_SCOPE_OPEN, PB_CALL_SCOPE_OUT_NAN, PB_CALL_SCOPE_UNION_KEY_COL, PBO_BMS, PBO_CAT_OID,
    PBO_CAT_STR, PBO_EXPR_BUILD, PBO_EXPR_EXTRACT, PBO_SCOPE_PG, PBO_SIFT_PLAN_CALL, PBO_SYSCACHE,
    PBQ_AGGREF_INFO, PBQ_CATALOG_OIDS, PBQ_GUC_FLAGS, PBQ_INDEX_INFO, PBQ_MISC_NODE_INFO,
    PBQ_PLANNER_INFO, PBQ_PLANNER_REL, PBQ_PLANNER_RT, PBQ_QUERY_INFO, PBQ_QUERY_LISTS,
    PBQ_REL_INFO, PBQ_REL_LISTS, PBQ_RESTRICT_INFO, PBQ_RTE_INFO, PBQ_SGC_INFO, PBQ_TLE_INFO,
    PBQ_VAR_INFO, SiftPbLeafArgs, TAG_AGGREF, TAG_CASEEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_NULLTEST,
    TAG_VAR, bms_is_empty, bms_is_member, bms_next_member, list_len, list_nth, list_nth_int,
    node_tag, pb_op, pb_q, pg_cat_str, pg_copy_object, pg_expr_walk, pg_lappend, pg_list_make1,
    pg_pstrdup,
};

const SCOPE_MAX_BIN_BANDS: usize = 6;
const AGG_REFUSE_NONE: u32 = 0;
const AGG_REFUSE_PREDICATE: u32 = 15;
const AGG_REFUSE_DETACHED: u32 = 17;
const RTE_RELATION: u64 = 0;
const RTE_SUBQUERY: u64 = 1;
const RELKIND_RELATION: u64 = b'r' as u64;
const RELKIND_VIEW: u64 = b'v' as u64;
const RELKIND_MATVIEW: u64 = b'm' as u64;
const RELKIND_FOREIGN_TABLE: u64 = b'f' as u64;
const JOIN_SEMI: u64 = 4;
const IS_NULL: u64 = 0;
const F_SUM_FLOAT4: u64 = 2110;
const F_SUM_FLOAT8: u64 = 2111;
const F_AVG_FLOAT4: u64 = 2104;
const F_AVG_FLOAT8: u64 = 2105;

// ============================================================================
// 1. Scope Bin-Band Histogram & Member Rollup (called directly from Rust too!)
// ============================================================================

pub(crate) fn scope_compile_bin_qual_rs(
    p: *mut c_void,
    clause: *const c_void,
) -> Result<bool, SiftError> {
    let sa = super::pb_op2(PBO_SCOPE_PG, 0, p, clause.cast_mut())?;
    Ok(sa.u[0] != 0)
}

pub(crate) fn scope_compile_bin_band_rs(p: *mut c_void, g: *mut c_void) -> Result<bool, SiftError> {
    let sa = super::pb_op2(PBO_SCOPE_PG, 1, p, g)?;
    if sa.u[0] == 0 {
        return Ok(false);
    }
    let map_mode = (sa.u[0] & 2) != 0;
    let args = sa.p[0];
    let defresult = sa.p[1];
    let casetype = sa.u[1] as u32;
    let casecollid = sa.u[2] as u32;

    let mut seen = 0u8;
    let mut masks = [0u8; SCOPE_MAX_BIN_BANDS];
    let mut vals: *mut c_void = ptr::null_mut();
    let mut nbands = 0usize;
    let mut meas = -1i32;

    let add_band = |vals: &mut *mut c_void,
                    masks: &mut [u8; SCOPE_MAX_BIN_BANDS],
                    nbands: &mut usize,
                    c: *mut c_void,
                    eff: u8|
     -> Result<bool, SiftError> {
        if eff == 0 {
            return Ok(true);
        }
        let one = pg_list_make1(c)?;
        for i in 0..*nbands {
            let eq = super::pb_op2(PBO_SCOPE_PG, 2, list_nth(*vals, i as i32), one)?;
            if eq.u[0] != 0 {
                masks[i] |= eff;
                return Ok(true);
            }
        }
        if *nbands >= SCOPE_MAX_BIN_BANDS {
            return Ok(false);
        }
        masks[*nbands] = eff;
        *nbands += 1;
        *vals = pg_lappend(*vals, pg_copy_object(c)?)?;
        Ok(true)
    };

    for i in 0..list_len(args) {
        let mut wa = SiftPbLeafArgs::default();
        wa.u[0] = 3; // evaluate CaseWhen arm via map_bin_filter or bin_filter
        wa.p[0] = p;
        wa.p[1] = list_nth(args, i);
        wa.u[1] = u64::from(map_mode);
        pb_op(PBO_SCOPE_PG, &mut wa)?;
        if wa.u[0] == 0 {
            return Ok(false);
        }
        let m = wa.i[0] as i32;
        let pm = wa.i[1] as u8;
        if !map_mode {
            if meas >= 0 && meas != m {
                return Ok(false);
            }
            meas = m;
        }
        let eff = bin_band_arm_eff(pm, map_mode, &mut seen);
        if !add_band(&mut vals, &mut masks, &mut nbands, wa.p[0], eff)? {
            return Ok(false);
        }
    }
    if !map_mode && meas < 0 {
        return Ok(false);
    }
    let rem = bin_band_remainder(map_mode, seen);
    if rem != 0 {
        let dc = if !defresult.is_null() {
            if node_tag(defresult) != TAG_CONST {
                return Ok(false);
            }
            defresult
        } else {
            let mut b = SiftPbLeafArgs::default();
            b.u[0] = 2; // makeNullConst(casetype, -1, casecollid)
            b.u[1] = casetype as u64;
            b.i[0] = -1;
            b.u[2] = casecollid as u64;
            pb_op(PBO_EXPR_BUILD, &mut b)?;
            b.p[0]
        };
        if !add_band(&mut vals, &mut masks, &mut nbands, dc, rem)? {
            return Ok(false);
        }
    }
    if nbands == 0 {
        return Ok(false);
    }
    let _fin = super::pb_op_run(
        PBO_SCOPE_PG,
        SiftPbLeafArgs {
            u: [4, 0, 0, 0, 0, 0, 0, 0],
            p: [
                p,
                vals,
                g,
                masks.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            i: [
                nbands as i64,
                if map_mode { -1 } else { i64::from(meas) },
                0,
                0,
            ],
            ..Default::default()
        },
    )?;
    Ok(true)
}

pub(crate) fn scope_finalize_bin_bands_rs(p: *mut c_void) -> Result<bool, SiftError> {
    let sa = super::pb_op1(PBO_SCOPE_PG, 5, p)?;
    let nbin_bands = sa.u[0] as usize;
    let na = sa.u[1] as usize;
    let flags = sa.u[2];
    let map_agg_mask = sa.u[3] as u32;
    let bin_qual_mask = (sa.u[4] & 0xff) as u8;
    let bin_qual_meas = sa.i[0] as i32;
    let bin_band_meas = sa.i[1] as i32;
    let nlookups = sa.i[2] as i32;
    // SAFETY: `PBO_SCOPE_PG` op 7 populates `na` entries in p[0..3] and `nbin_bands` in p[3].
    let kinds = unsafe { super::pb_slice_ro::<u32>(sa.p[0], na) };
    let fclauses = unsafe { super::pb_slice_ro::<i32>(sa.p[1], na) };
    let attnos = unsafe { super::pb_slice_ro::<i32>(sa.p[2], na) };
    let band_masks = unsafe { super::pb_slice_mut::<u8>(sa.p[3], nbin_bands) };
    Ok(bin_band_finalize(
        nbin_bands,
        bin_qual_meas,
        bin_band_meas,
        bin_qual_mask,
        (flags & 1) != 0,
        (flags & 2) != 0,
        nlookups,
        (flags & 4) != 0,
        (flags & 8) != 0,
        map_agg_mask,
        kinds,
        fclauses,
        attnos,
        band_masks,
    ))
}

fn scope_compile_member_rollup_rs(p: *mut c_void, tlist: *mut c_void) -> Result<bool, SiftError> {
    super::scope_ext::scope_compile_member_rollup_rs(p, tlist)
}

// ============================================================================
// 2. Scope Shape Refusals (`sift_agg_scope_shape_why`)
// ============================================================================

pub(crate) fn scope_shape_why_rs(
    root: *mut c_void,
    rels: *mut c_void,
) -> Result<*const c_char, SiftError> {
    super::scope_ext::scope_shape_why_rs(root, rels)
}

// ============================================================================
// 3. Scope Candidate Readiness & Float NaN Check
// ============================================================================

pub(crate) fn scope_open_rs(p: *mut c_void) -> Result<(), SiftError> {
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 8; // sift_agg_scope_open(p)
    sa.p[0] = p;
    pb_op(PBO_SCOPE_PG, &mut sa)
}

pub(crate) fn scope_table_usable_rs(p: *mut c_void) -> Result<bool, SiftError> {
    let sa = super::pb_op1(PBO_SCOPE_PG, 9, p)?;
    Ok(sa.u[0] != 0)
}

fn scope_index_usable_rs(p: *mut c_void, ix: *const c_void) -> Result<bool, SiftError> {
    let sa = super::pb_op2(PBO_SCOPE_PG, 10, p, ix.cast_mut())?;
    Ok(sa.u[0] != 0)
}

fn refuse_scope_index(ix_oid: u32, ix_relam: u32, why: u32) -> Result<bool, SiftError> {
    if arms_noted() {
        let rname = pg_cat_str(2, ix_oid as u64, 0, ptr::null())?;
        // SAFETY: `get_rel_name` returns null or NUL-terminated string.
        let det = unsafe { super::cstr_opt(rname) };
        arm_candidate_refused_rs(
            "sift_scope",
            ix_oid,
            ix_relam,
            -1,
            -1.0,
            -1.0,
            why,
            det,
            false,
        )?;
    }
    Ok(false)
}

fn scope_candidate_rs(
    p: *mut c_void,
    rel: *mut c_void,
    ix: *mut c_void,
) -> Result<bool, SiftError> {
    let ii = super::pb_q1(PBQ_INDEX_INFO, ix);
    let ix_oid = ii.u[0] as u32;
    let ix_relam = ii.u[1] as u32;
    let cat = super::pb_q0(PBQ_CATALOG_OIDS);
    let is_scope_am = ix_relam == cat.u[1] as u32;

    if is_scope_am {
        let ca = super::pb_op3(PBO_SCOPE_PG, 11, p, rel, ix)?;
        match ca.u[0] {
            0 => return Ok(false),
            1 => return refuse_scope_index(ix_oid, ix_relam, AGG_REFUSE_PREDICATE),
            2 => return refuse_scope_index(ix_oid, ix_relam, AGG_REFUSE_DETACHED),
            3 => {
                let refusal = scope_readiness_refusal(ca.u[1] as u8);
                if refusal != AGG_REFUSE_NONE {
                    return refuse_scope_index(ix_oid, ix_relam, refusal);
                }
                let mut fin = SiftPbLeafArgs::default();
                fin.u[0] = 12; // finish scope_candidate parent mapping
                fin.p[0] = p;
                fin.p[1] = ca.p[0]; // base
                fin.p[2] = ix;
                pb_op(PBO_SCOPE_PG, &mut fin)?;
                return Ok(fin.u[0] != 0);
            }
            _ => return Ok(false),
        }
    }
    if !scope_index_usable_rs(p, ix)? {
        return Ok(false);
    }
    let fin = super::pb_op3(PBO_SCOPE_PG, 12, p, ix, ptr::null_mut())?;
    Ok(fin.u[0] != 0)
}

fn scope_float_nan_walk(
    node: *mut c_void,
    root: *const c_void,
    found: &mut bool,
) -> Result<bool, SiftError> {
    if node.is_null() || *found {
        return Ok(*found);
    }
    if node_tag(node) == TAG_AGGREF {
        let ai = super::pb_q1(PBQ_AGGREF_INFO, node);
        if matches!(
            ai.u[0],
            F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8
        ) && list_len(ai.p[0]) == 1
        {
            let ti = super::pb_q1(PBQ_TLE_INFO, list_nth(ai.p[0], 0));
            let st = super::pb_op1(PBO_SIFT_PLAN_CALL, 5, ti.p[0])?;
            let arg = st.p[0];
            if !arg.is_null() && node_tag(arg) == TAG_VAR {
                let vi = super::pb_q1(PBQ_VAR_INFO, arg);
                let pi = super::pb_q1(PBQ_PLANNER_INFO, root.cast_mut());
                if vi.u[2] == 0 && vi.u[0] > 0 && (vi.u[0] as i64) < pi.i[0] && vi.i[0] > 0 {
                    let rta = super::pb_q_sub(PBQ_PLANNER_RT, root.cast_mut(), vi.u[0]);
                    if !rta.p[0].is_null() {
                        let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
                        if rti.u[0] == RTE_RELATION {
                            let mut na = SiftPbLeafArgs::default();
                            na.u[0] = 6; // check STATRELATTINH MCV+HISTOGRAM for NaN
                            na.u[1] = rti.u[3];
                            na.u[2] = vi.u[1];
                            na.i[0] = vi.i[0];
                            pb_op(PBO_SYSCACHE, &mut na)?;
                            if na.u[0] != 0 {
                                *found = true;
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
    }
    pg_expr_walk(node, &mut |child| scope_float_nan_walk(child, root, found))
}

fn scope_out_float_sum_has_nan_rs(
    root: *const c_void,
    out: *const c_void,
) -> Result<bool, SiftError> {
    if root.is_null() || out.is_null() {
        return Ok(false);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, out.cast_mut());
    if ri.p[1].is_null() {
        return Ok(false);
    }
    let mut found = false;
    let _ = scope_float_nan_walk(ri.p[7], root, &mut found)?;
    Ok(found)
}

// ============================================================================
// 4. Scope Marker Conjuncts
// ============================================================================

fn marker_joins_rs(p: *mut c_void) -> Result<(), SiftError> {
    let gf = super::pb_q0(PBQ_GUC_FLAGS);
    let scope_en = (gf.u[0] & (1 << 3)) != 0;
    let api = super::pb_q1(super::PBQ_AGGPLAN_INFO, p);
    let rli = super::pb_q1(PBQ_REL_LISTS, api.p[1]);
    for i in 0..list_len(rli.p[1]) {
        let ri = list_nth(rli.p[1], i);
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, ri);
        let hm = super::pb_op1(PBO_SCOPE_PG, 16, rii.p[0])?;
        if hm.u[0] != 0 {
            let why = sift_rs_f6_marker_join_reason(scope_en, (rii.u[0] & 2) != 0);
            let ms = super::pb_op2(PBO_SCOPE_PG, 17, p, why.cast_mut().cast())?;
        }
    }
    Ok(())
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_SCOPE_COMPILE_ROLLUP => {
            a.u[0] = u64::from(scope_compile_member_rollup_rs(a.p[0], a.p[1])?);
            Ok(())
        }
        PB_CALL_SCOPE_UNION_KEY_COL => {
            let sa = super::pb_op2(PBO_SCOPE_PG, 13, a.p[0], a.p[1])?;
            a.i[0] = sa.i[0];
            Ok(())
        }
        PB_CALL_SCOPE_OPEN => scope_open_rs(a.p[0]),
        PB_CALL_SCOPE_INDEX_USABLE => {
            a.u[0] = u64::from(scope_index_usable_rs(a.p[0], a.p[1])?);
            Ok(())
        }
        PB_CALL_SCOPE_CLOSE | PB_CALL_SCOPE_COUNT => {
            let sub = if op == PB_CALL_SCOPE_CLOSE { 14 } else { 15 };
            super::set_i(a, super::pb_op1(PBO_SCOPE_PG, sub, a.p[0]).map(|r| r.i[0]))
        }
        PB_CALL_SCOPE_CANDIDATE => super::set_b(a, scope_candidate_rs(a.p[0], a.p[1], a.p[2])),
        PB_CALL_SCOPE_OUT_NAN => super::set_b(a, scope_out_float_sum_has_nan_rs(a.p[0], a.p[1])),
        PB_CALL_MARKER_TAKE => super::set_b(a, super::scope_ext::marker_take_rs(a.p[0], a.p[1])),
        PB_CALL_MARKER_JOINS => marker_joins_rs(a.p[0]),
        PB_CALL_MARKER_PACK => super::set_p(a, super::scope_ext::marker_pack_rs(a.p[0])),
        PB_CALL_MARKER_UNPACK => {
            a.p[0] = super::scope_ext::marker_unpack_rs(a.p[0])?;
            Ok(())
        }
        PB_CALL_MARKER_BEGIN | PB_CALL_MARKER_EXPLAIN => {
            let mut sa = SiftPbLeafArgs::default();
            sa.u[0] = if op == PB_CALL_MARKER_BEGIN { 21 } else { 22 };
            sa.p = a.p;
            sa.u[1] = a.u[0];
            sa.i = a.i;
            pb_op(PBO_SCOPE_PG, &mut sa)?;
            a.p[0] = sa.p[0];
            Ok(())
        }
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown scope op {op}"),
        }),
    }
}
