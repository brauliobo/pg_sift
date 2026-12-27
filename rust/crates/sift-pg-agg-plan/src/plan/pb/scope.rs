//! Replaces `src/host_pg/plan_bridge_scope.c`:
//! scope bin-band histograms & member rollup, scope shape refusal explanations,
//! scope candidate readiness & float NaN check, and scope marker conjuncts.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::{
    pb_op_run, pb_op1, pb_op2, pb_op3, pb_slice_mut, pb_slice_ro, set_i,
};
use core::ffi::{c_char, c_void};
use core::ptr;

use crate::plan::cost::scope::sift_rs_scope_readiness_refusal as scope_readiness_refusal;
use crate::plan::cte::decisions::sift_rs_f6_marker_join_reason;
use sift_host::SiftError;
use sift_scope_plan::{bin_band_arm_eff, bin_band_finalize, bin_band_remainder};

use super::refuse::{arm_candidate_refused_rs, arms_noted};
use super::{
    PB_TAG_AGGREF as TAG_AGGREF, SiftPbLeafArgs, list_len, list_nth, node_tag, pg_cat_str,
    pg_copy_object, pg_expr_walk, pg_lappend, pg_list_make1,
};
use crate::plan::consts::{TAG_CONST, TAG_VAR};

#[allow(unused_imports)]
use crate::abi::consts::SCOPE_MAX_BIN_BANDS;
use crate::plan::consts::F_AVG_FLOAT4_WORD as F_AVG_FLOAT4;
use crate::plan::consts::F_AVG_FLOAT8_WORD as F_AVG_FLOAT8;
use crate::plan::consts::{
    AGG_REFUSE_DETACHED, AGG_REFUSE_NONE, AGG_REFUSE_PREDICATE, F_SUM_FLOAT4, F_SUM_FLOAT8,
    RTE_RELATION_WORD as RTE_RELATION,
};

// ============================================================================
// 1. Scope Bin-Band Histogram & Member Rollup (called directly from Rust too!)
// ============================================================================

pub fn scope_compile_bin_qual_rs(p: *mut c_void, clause: *const c_void) -> Result<bool, SiftError> {
    let sa = pb_op2(backend::win_scope::op_scope, 0, p, clause.cast_mut())?;
    Ok(sa.u[0] != 0)
}

pub fn scope_compile_bin_band_rs(p: *mut c_void, g: *mut c_void) -> Result<bool, SiftError> {
    let sa = pb_op2(backend::win_scope::op_scope, 1, p, g)?;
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
            let eq = pb_op2(
                backend::win_scope::op_scope,
                2,
                list_nth(*vals, i as i32),
                one,
            )?;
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
        backend::win_scope::op_scope(&mut wa)?;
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
            backend::core_ops::expr_build(&mut b)?;
            b.p[0]
        };
        if !add_band(&mut vals, &mut masks, &mut nbands, dc, rem)? {
            return Ok(false);
        }
    }
    if nbands == 0 {
        return Ok(false);
    }
    let _fin = pb_op_run(
        backend::win_scope::op_scope,
        SiftPbLeafArgs::default()
            .with_u(&[4])
            .ptrs((p, vals, g, masks.as_ptr().cast_mut()))
            .with_i(&[nbands as i64, if map_mode { -1 } else { i64::from(meas) }]),
    )?;
    Ok(true)
}

pub fn scope_finalize_bin_bands_rs(p: *mut c_void) -> Result<bool, SiftError> {
    let sa = pb_op1(backend::win_scope::op_scope, 5, p)?;
    let nbin_bands = sa.u[0] as usize;
    let na = sa.u[1] as usize;
    let flags = sa.u[2];
    let map_agg_mask = sa.u[3] as u32;
    let bin_qual_mask = (sa.u[4] & 0xff) as u8;
    let bin_qual_meas = sa.i[0] as i32;
    let bin_band_meas = sa.i[1] as i32;
    let nlookups = sa.i[2] as i32;
    // SAFETY: `backend::win_scope::op_scope` op 7 populates `na` entries in p[0..3] and `nbin_bands` in p[3].
    let kinds = unsafe { pb_slice_ro::<u32>(sa.p[0], na) };
    let fclauses = unsafe { pb_slice_ro::<i32>(sa.p[1], na) };
    let attnos = unsafe { pb_slice_ro::<i32>(sa.p[2], na) };
    let band_masks = unsafe { pb_slice_mut::<u8>(sa.p[3], nbin_bands) };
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

pub(super) fn scope_compile_member_rollup_rs(
    p: *mut c_void,
    tlist: *mut c_void,
) -> Result<bool, SiftError> {
    super::rollup_markers::scope_compile_member_rollup_rs(p, tlist)
}

// ============================================================================
// 2. Scope Shape Refusals (`sift_agg_scope_shape_why`)
// ============================================================================

pub fn scope_shape_why_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut c_void,
) -> Result<*const c_char, SiftError> {
    super::rollup_markers::scope_shape_why_rs(root, rels)
}

// ============================================================================
// 3. Scope Candidate Readiness & Float NaN Check
// ============================================================================

pub fn scope_open_rs(p: *mut c_void) -> Result<(), SiftError> {
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 8; // sift_agg_scope_open(p)
    sa.p[0] = p;
    backend::win_scope::op_scope(&mut sa)
}

pub fn scope_table_usable_rs(p: *mut c_void) -> Result<bool, SiftError> {
    let sa = pb_op1(backend::win_scope::op_scope, 9, p)?;
    Ok(sa.u[0] != 0)
}

pub(super) fn scope_index_usable_rs(p: *mut c_void, ix: *const c_void) -> Result<bool, SiftError> {
    let sa = pb_op2(backend::win_scope::op_scope, 10, p, ix.cast_mut())?;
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

pub(super) fn scope_candidate_rs(
    p: *mut c_void,
    rel: *mut c_void,
    ix: *mut c_void,
) -> Result<bool, SiftError> {
    let ii = query::index_info(ix);
    let ix_oid = ii.oid as u32;
    let ix_relam = ii.am as u32;
    let cat = query::catalog_oids();
    let is_scope_am = ix_relam == cat.scope_am as u32;

    if is_scope_am {
        let ca = pb_op3(backend::win_scope::op_scope, 11, p, rel, ix)?;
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
                backend::win_scope::op_scope(&mut fin)?;
                return Ok(fin.u[0] != 0);
            }
            _ => return Ok(false),
        }
    }
    if !scope_index_usable_rs(p, ix)? {
        return Ok(false);
    }
    let fin = pb_op3(backend::win_scope::op_scope, 12, p, ix, ptr::null_mut())?;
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
        let ai = query::tail::aggref_info(node);
        if matches!(
            ai.function,
            F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8
        ) && list_len(ai.args) == 1
        {
            let ti = query::tail::tle_info(list_nth(ai.args, 0));
            let st = backend::sift_range::strip_operands(ti.expr, core::ptr::null_mut())?;
            let arg = st.left;
            if !arg.is_null() && node_tag(arg) == TAG_VAR {
                let vi = query::var_info(arg);
                let pi = query::planner_info(root.cast_mut().cast());
                if vi.levelsup == 0
                    && vi.varno > 0
                    && (vi.varno as i64) < pi.array_size
                    && vi.attno > 0
                {
                    let rta = query::planner_rt(root.cast_mut().cast(), vi.varno);
                    if !rta.is_null() {
                        let rti = query::rte_info(rta);
                        if rti.kind == RTE_RELATION {
                            let mut na = SiftPbLeafArgs::default();
                            na.u[0] = 6; // check STATRELATTINH MCV+HISTOGRAM for NaN
                            na.u[1] = rti.relid;
                            na.u[2] = vi.typid;
                            na.i[0] = vi.attno;
                            backend::core_ops::tail::syscache(&mut na)?;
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

pub(super) fn scope_out_float_sum_has_nan_rs(
    root: *const c_void,
    out: *const c_void,
) -> Result<bool, SiftError> {
    if root.is_null() || out.is_null() {
        return Ok(false);
    }
    let ri = query::rel_info(out.cast_mut());
    if ri.target.is_null() {
        return Ok(false);
    }
    let mut found = false;
    let _ = scope_float_nan_walk(ri.target_exprs, root, &mut found)?;
    Ok(found)
}

// ============================================================================
// 4. Scope Marker Conjuncts
// ============================================================================

pub(super) fn marker_joins_rs(p: *mut c_void) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    let api = query::node_fields::aggplan_info(p);
    let rli = query::rel_lists(api.rel);
    for i in 0..list_len(rli.joins) {
        let ri = list_nth(rli.joins, i);
        let rii = query::restrict_info(ri);
        let hm = pb_op1(backend::win_scope::op_scope, 16, rii.clause)?;
        if hm.u[0] != 0 {
            let why = sift_rs_f6_marker_join_reason(scope_en, (rii.flags & 2) != 0);
            let _ms = pb_op2(backend::win_scope::op_scope, 17, p, why.cast_mut().cast())?;
        }
    }
    Ok(())
}

pub(super) fn scope_close(a: &mut SiftPbLeafArgs, sub: u64) -> Result<(), SiftError> {
    set_i(
        a,
        pb_op1(backend::win_scope::op_scope, sub, a.p[0]).map(|r| r.i[0]),
    )
}
pub(super) fn marker_begin(a: &mut SiftPbLeafArgs, sub: u64) -> Result<(), SiftError> {
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = sub;
    sa.p = a.p;
    sa.u[1] = a.u[0];
    sa.i = a.i;
    backend::win_scope::op_scope(&mut sa)?;
    a.p[0] = sa.p[0];
    Ok(())
}

pub(super) fn export_scope_union_key_col(
    u: *mut c_void,
    lg: *mut c_void,
) -> Result<i64, SiftError> {
    let sa = pb_op2(backend::win_scope::op_scope, 13, u, lg)?;
    Ok(sa.i[0])
}
