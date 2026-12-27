//! Replaces `src/host_pg/plan_bridge_scope.c`:
//! scope bin-band histograms & member rollup, scope shape refusal explanations,
//! scope candidate readiness & float NaN check, and scope marker conjuncts.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{pb_slice_mut, pb_slice_ro};
use core::ffi::{c_char, c_void};
use core::ptr;

use crate::plan::cost::scope::sift_rs_scope_readiness_refusal as scope_readiness_refusal;
use crate::plan::cte::decisions::sift_rs_f6_marker_join_reason;
use sift_host::SiftError;
use sift_scope_plan::{bin_band_arm_eff, bin_band_finalize, bin_band_remainder};

use super::refuse::{arm_candidate_refused_rs, arms_noted};
use super::{
    PB_TAG_AGGREF as TAG_AGGREF, list_len, list_nth, node_tag, pg_copy_object, pg_expr_walk,
    pg_lappend, pg_list_make1,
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
    let mut sa = backend::win_scope::ScopeClause {
        plan: p,
        clause: clause.cast_mut(),
        ..Default::default()
    };
    sa.execute()?;
    Ok(sa.flags != 0)
}

pub fn scope_compile_bin_band_rs(p: *mut c_void, g: *mut c_void) -> Result<bool, SiftError> {
    let mut sa = backend::win_scope::BandExpr {
        plan: p,
        group: g,
        ..Default::default()
    };
    sa.execute()?;
    if sa.found == 0 {
        return Ok(false);
    }
    let map_mode = (sa.found & 2) != 0;
    let args = sa.plan;
    let defresult = sa.group;
    let casetype = sa.flags as u32;
    let casecollid = sa.value as u32;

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
            let mut eq = backend::win_scope::BandEqual {
                left: list_nth(*vals, i as i32),
                right: one,
                ..Default::default()
            };
            eq.execute()?;
            if eq.equal != 0 {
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
        let mut wa = backend::win_scope::BandFilter::default();

        wa.plan = p;
        wa.clause = list_nth(args, i);
        wa.mode = u64::from(map_mode);
        wa.execute()?;
        if wa.accepted == 0 {
            return Ok(false);
        }
        let m = wa.measure as i32;
        let pm = wa.position as u8;
        if !map_mode {
            if meas >= 0 && meas != m {
                return Ok(false);
            }
            meas = m;
        }
        let eff = bin_band_arm_eff(pm, map_mode, &mut seen);
        if !add_band(&mut vals, &mut masks, &mut nbands, wa.plan, eff)? {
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
            crate::plan::host::pg_leaf::null_const(casetype as u64, -1, casecollid as u64)?
        };
        if !add_band(&mut vals, &mut masks, &mut nbands, dc, rem)? {
            return Ok(false);
        }
    }
    if nbands == 0 {
        return Ok(false);
    }
    backend::win_scope::SetBands {
        plan: p,
        values: vals.cast(),
        group: g,
        masks: masks.as_ptr().cast_mut().cast(),
        count: nbands as i64,
        measure: if map_mode { -1 } else { i64::from(meas) },
    }
    .execute()?;
    Ok(true)
}

pub fn scope_finalize_bin_bands_rs(p: *mut c_void) -> Result<bool, SiftError> {
    let mut sa = backend::win_scope::BandDetails {
        plan: p,
        ..Default::default()
    };
    sa.execute()?;
    let nbin_bands = sa.flags as usize;
    let na = sa.columns as usize;
    let flags = sa.bands;
    let map_agg_mask = sa.masks as u32;
    let bin_qual_mask = (sa.keys & 0xff) as u8;
    let bin_qual_meas = sa.measure as i32;
    let bin_band_meas = sa.band as i32;
    let nlookups = sa.limit as i32;
    // SAFETY: `backend::win_scope::op_scope` op 7 populates `na` entries in p[0..3] and `nbin_bands` in p[3].
    let kinds = unsafe { pb_slice_ro::<u32>(sa.plan, na) };
    let fclauses = unsafe { pb_slice_ro::<i32>(sa.values.cast(), na) };
    let attnos = unsafe { pb_slice_ro::<i32>(sa.group, na) };
    let band_masks = unsafe { pb_slice_mut::<u8>(sa.filters, nbin_bands) };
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
    tlist: *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    super::rollup_markers::scope_compile_member_rollup_rs(p, tlist)
}

// ============================================================================
// 2. Scope Shape Refusals (`sift_agg_scope_shape_why`)
// ============================================================================

pub fn scope_shape_why_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<*const c_char, SiftError> {
    super::rollup_markers::scope_shape_why_rs(root, rels)
}

// ============================================================================
// 3. Scope Candidate Readiness & Float NaN Check
// ============================================================================

pub fn scope_open_rs(p: *mut c_void) -> Result<(), SiftError> {
    let mut sa = backend::win_scope::ScopeRelation::default();

    sa.plan = p;
    sa.execute()
}

pub fn scope_table_usable_rs(p: *mut c_void) -> Result<bool, SiftError> {
    let mut sa = backend::win_scope::TableOps {
        plan: p,
        ..Default::default()
    };
    sa.execute()?;
    Ok(sa.bound != 0)
}

pub(super) fn scope_index_usable_rs(
    p: *mut c_void,
    ix: *const sift_abi::HostIndexOptInfo,
) -> Result<bool, SiftError> {
    let mut sa = backend::win_scope::ScopeIndex {
        plan: p,
        index: ix.cast_mut(),
        ..Default::default()
    };
    sa.execute()?;
    Ok(sa.valid != 0)
}

fn refuse_scope_index(ix_oid: u32, ix_relam: u32, why: u32) -> Result<bool, SiftError> {
    if arms_noted() {
        let rname = pg_leaf::relation_name(ix_oid as u64)?.cast::<core::ffi::c_char>();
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
    ix: *mut sift_abi::HostIndexOptInfo,
) -> Result<bool, SiftError> {
    let ii = query::index_info(ix.cast());
    let ix_oid = ii.oid as u32;
    let ix_relam = ii.am as u32;
    let cat = query::catalog_oids();
    let is_scope_am = ix_relam == cat.scope_am as u32;

    if is_scope_am {
        let mut ca = backend::win_scope::BindIndex {
            plan: p,
            relation: rel,
            index: ix,
            ..Default::default()
        };
        ca.execute()?;
        match ca.status {
            0 => return Ok(false),
            1 => return refuse_scope_index(ix_oid, ix_relam, AGG_REFUSE_PREDICATE),
            2 => return refuse_scope_index(ix_oid, ix_relam, AGG_REFUSE_DETACHED),
            3 => {
                let refusal = scope_readiness_refusal(ca.flags as u8);
                if refusal != AGG_REFUSE_NONE {
                    return refuse_scope_index(ix_oid, ix_relam, refusal);
                }
                let mut fin = backend::win_scope::FinishScope::default();

                fin.plan = p;
                fin.index = ca.plan.cast(); // base
                fin.context = ix.cast();
                fin.execute()?;
                return Ok(fin.valid != 0);
            }
            _ => return Ok(false),
        }
    }
    if !scope_index_usable_rs(p, ix)? {
        return Ok(false);
    }
    let mut fin = backend::win_scope::FinishScope {
        plan: p,
        index: ix,
        context: ptr::null_mut(),
        ..Default::default()
    };
    fin.execute()?;
    Ok(fin.valid != 0)
}

fn scope_float_nan_walk(
    node: *mut c_void,
    root: *const sift_abi::HostPlannerInfo,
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
                let pi = query::planner_info(root.cast_mut());
                if vi.levelsup == 0
                    && vi.varno > 0
                    && (vi.varno as i64) < pi.array_size
                    && vi.attno > 0
                {
                    let rta = query::planner_rt(root.cast_mut(), vi.varno);
                    if !rta.is_null() {
                        let rti = query::rte_info(rta);
                        if rti.kind == RTE_RELATION {
                            let stats =
                                pg_leaf::lookup_column_stats(rti.relid, vi.attno, vi.typid)?;
                            if stats.found != 0 && stats.nan != 0 {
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
    root: *const sift_abi::HostPlannerInfo,
    out: *const sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    if root.is_null() || out.is_null() {
        return Ok(false);
    }
    let ri = query::rel_info(out.cast_mut().cast());
    if ri.target.is_null() {
        return Ok(false);
    }
    let mut found = false;
    let _ = scope_float_nan_walk(ri.target_exprs.cast(), root, &mut found)?;
    Ok(found)
}

// ============================================================================
// 4. Scope Marker Conjuncts
// ============================================================================

pub(super) fn marker_joins_rs(p: *mut c_void) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    let api = query::node_fields::aggplan_info(p);
    let rli = query::rel_lists(api.rel.cast());
    for i in 0..list_len(rli.joins) {
        let ri = list_nth(rli.joins, i);
        let rii = query::restrict_info(ri);
        let mut hm = backend::win_scope::scope_summary::MarkerFlags {
            clause: rii.clause,
            ..Default::default()
        };
        hm.execute()?;
        if hm.marker != 0 {
            let why = sift_rs_f6_marker_join_reason(scope_en, (rii.flags & 2) != 0);
            backend::win_scope::scope_summary::MarkerNote {
                plan: p,
                reason: why.cast_mut().cast(),
            }
            .execute()?;
        }
    }
    Ok(())
}

pub(super) fn export_scope_union_key_col(
    u: *mut c_void,
    lg: *mut c_void,
) -> Result<i64, SiftError> {
    let mut sa = backend::win_scope::UnionColumn {
        query: u,
        group: lg,
        ..Default::default()
    };
    sa.execute()?;
    Ok(sa.column)
}
