use super::backend::query;
use super::refuse::{arm_candidate_refused_rs, arms_noted};
use super::{PB_TAG_AGGREF as TAG_AGGREF, backend};
use super::{
    list_first, list_len, node_tag, pg_copy_object, pg_expr_walk, pg_lappend, pg_list_make1,
};
use crate::abi::consts::SCOPE_MAX_BIN_BANDS;
use crate::plan::consts::{
    AGG_REFUSE_DETACHED, AGG_REFUSE_NONE, AGG_REFUSE_PREDICATE, F_SUM_FLOAT4, F_SUM_FLOAT8,
    TAG_CONST, TAG_VAR,
};
use crate::plan::consts::{
    F_AVG_FLOAT4_WORD as F_AVG_FLOAT4, F_AVG_FLOAT8_WORD as F_AVG_FLOAT8,
    RTE_RELATION_WORD as RTE_RELATION,
};
use crate::plan::cost::scope::sift_rs_scope_readiness_refusal as scope_readiness_refusal;
use crate::plan::cte::decisions::sift_rs_f6_marker_join_reason;
use crate::plan::host::pg;
use crate::plan::pb::leaf::{pb_slice_mut, pb_slice_ro};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_scope_plan::{
    BinBandFinalizeArgs, bin_band_arm_eff, bin_band_finalize, bin_band_remainder,
};
pub fn scope_compile_bin_qual_rs(
    p: *mut sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    backend::win_scope::scope_clause(p, clause.cast_mut())
}
pub fn scope_compile_bin_band_rs(
    p: *mut sift_abi::PgNode,
    g: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let Some(sa) = backend::win_scope::band_expr(p, g) else {
        return Ok(false);
    };
    let map_mode = sa.map_mode;
    let args = sa.args;
    let defresult = sa.defresult;
    let casetype = sa.casetype;
    let casecollid = sa.casecollid;
    let mut seen = 0u8;
    let mut masks = [0u8; SCOPE_MAX_BIN_BANDS];
    let mut vals = core::ptr::null_mut();
    let mut nbands = 0usize;
    let mut meas = -1i32;
    let add_band = |vals: &mut *mut sift_abi::PgNode,
                    masks: &mut [u8; SCOPE_MAX_BIN_BANDS],
                    nbands: &mut usize,
                    c: *mut sift_abi::PgNode,
                    eff: u8|
     -> Result<bool, SiftError> {
        if eff == 0 {
            return Ok(true);
        }
        let one = pg_list_make1(c)?;
        for (i, v) in unsafe { list_iter_ptr::<sift_abi::PgNode>((*vals).cast()) }
            .take(*nbands)
            .enumerate()
        {
            if backend::win_scope::band_equal(v, one)? {
                masks[i] |= eff;
                return Ok(true);
            }
        }
        if *nbands >= SCOPE_MAX_BIN_BANDS {
            return Ok(false);
        }
        masks[*nbands] = eff;
        *nbands += 1;
        *vals = pg_lappend(*vals, pg_copy_object(c.cast())?)?;
        Ok(true)
    };
    for item in unsafe { list_iter_ptr::<sift_abi::PgNode>((args).cast()) } {
        let Some((res, m, pm)) = backend::win_scope::band_filter(p, item.cast(), map_mode)? else {
            return Ok(false);
        };
        if !map_mode {
            if meas >= 0 && meas != m {
                return Ok(false);
            }
            meas = m;
        }
        let eff = bin_band_arm_eff(pm, map_mode, &mut seen);
        if !add_band(&mut vals, &mut masks, &mut nbands, res, eff)? {
            return Ok(false);
        }
    }
    if !map_mode && meas < 0 {
        return Ok(false);
    }
    let rem = bin_band_remainder(map_mode, seen);
    if rem != 0 {
        let dc = if !defresult.is_null() {
            if node_tag(defresult.cast()) != TAG_CONST {
                return Ok(false);
            }
            defresult
        } else {
            crate::plan::host::pg::null_const(casetype as u64, -1, casecollid as u64)?
        };
        if !add_band(&mut vals, &mut masks, &mut nbands, dc, rem)? {
            return Ok(false);
        }
    }
    if nbands == 0 {
        return Ok(false);
    }
    backend::win_scope::set_bands(
        p,
        vals.cast(),
        g,
        &masks[..nbands],
        if map_mode { -1 } else { i64::from(meas) },
    );
    Ok(true)
}
pub fn scope_finalize_bin_bands_rs(p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let sa = backend::win_scope::band_details(p)?;
    let kinds = unsafe { pb_slice_ro::<u32>(sa.kinds.cast(), sa.na) };
    let fclauses = unsafe { pb_slice_ro::<i32>(sa.fclauses.cast(), sa.na) };
    let attnos = unsafe { pb_slice_ro::<i32>(sa.attnos.cast(), sa.na) };
    let band_masks = unsafe { pb_slice_mut::<u8>(sa.band_masks.cast(), sa.nbin_bands) };
    Ok(bin_band_finalize(BinBandFinalizeArgs {
        nbin_bands: sa.nbin_bands,
        bin_qual_meas: sa.bin_qual_meas,
        bin_band_meas: sa.bin_band_meas,
        bin_qual_mask: sa.bin_qual_mask,
        map_each: (sa.flags & 1) != 0,
        has_dim_usage: (sa.flags & 2) != 0,
        nlookups: sa.nlookups,
        has_distinct_agg: (sa.flags & 4) != 0,
        has_keys_col: (sa.flags & 8) != 0,
        map_agg_mask: sa.map_agg_mask,
        agg_kinds: kinds,
        agg_fclauses: fclauses,
        agg_attnos: attnos,
        band_masks,
    }))
}
pub(super) use super::rollup_markers::scope_compile_member_rollup_rs;
pub use super::rollup_markers::scope_shape_why_rs;
pub fn scope_open_rs(p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    backend::win_scope::scope_relation(p)
}
pub fn scope_table_usable_rs(p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    backend::win_scope::table_ops(p)
}
pub(super) fn scope_index_usable_rs(
    p: *mut sift_abi::PgNode,
    ix: *const sift_abi::HostIndexOptInfo,
) -> Result<bool, SiftError> {
    backend::win_scope::scope_index(p, ix.cast_mut())
}
fn refuse_scope_index(ix_oid: u32, ix_relam: u32, why: u32) -> Result<bool, SiftError> {
    if arms_noted() {
        let rname = pg::relation_name(ix_oid as u64)?.cast::<core::ffi::c_char>();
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
    p: *mut sift_abi::PgNode,
    rel: *mut sift_abi::HostRel,
    ix: *mut sift_abi::HostIndexOptInfo,
) -> Result<bool, SiftError> {
    let ii = query::index_info(ix.cast());
    let ix_oid = ii.oid as u32;
    let ix_relam = ii.am as u32;
    let cat = query::catalog_oids();
    let is_scope_am = ix_relam == cat.scope_am as u32;
    if is_scope_am {
        return match backend::win_scope::bind_index(p, rel.cast(), ix)? {
            backend::win_scope::BindIndexResult::Skip => Ok(false),
            backend::win_scope::BindIndexResult::PredicateRefused => {
                refuse_scope_index(ix_oid, ix_relam, AGG_REFUSE_PREDICATE)
            }
            backend::win_scope::BindIndexResult::DetachedRefused => {
                refuse_scope_index(ix_oid, ix_relam, AGG_REFUSE_DETACHED)
            }
            backend::win_scope::BindIndexResult::Ready { base, readiness } => {
                let refusal = scope_readiness_refusal(readiness);
                if refusal != AGG_REFUSE_NONE {
                    return refuse_scope_index(ix_oid, ix_relam, refusal);
                }
                backend::win_scope::finish_scope(p, base.cast(), ix.cast())
            }
        };
    }
    if !scope_index_usable_rs(p, ix)? {
        return Ok(false);
    }
    backend::win_scope::finish_scope(p, ix, ptr::null_mut())
}
fn scope_float_nan_walk(
    node: *mut sift_abi::PgNode,
    root: *const sift_abi::HostPlannerInfo,
    found: &mut bool,
) -> Result<bool, SiftError> {
    if node.is_null() || *found {
        return Ok(*found);
    }
    if node_tag(node.cast()) == TAG_AGGREF {
        let ai = query::tail::aggref_info(node.cast());
        if matches!(
            ai.function,
            F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8
        ) && list_len(ai.args) == 1
        {
            let ti = query::tail::tle_info(list_first(ai.args).cast());
            let st = backend::sift_range::strip_operands(ti.expr.cast(), core::ptr::null_mut())?;
            let arg = st.left;
            if !arg.is_null() && node_tag(arg.cast()) == TAG_VAR {
                let vi = query::var_info(arg.cast());
                let pi = query::planner_info(root.cast_mut());
                if vi.levelsup == 0
                    && vi.varno > 0
                    && (vi.varno as i64) < pi.array_size
                    && vi.attno > 0
                {
                    let rta = query::planner_rt(root.cast_mut(), vi.varno);
                    if !rta.is_null() {
                        let rti = query::rte_info(rta.cast());
                        if rti.kind == RTE_RELATION {
                            let stats = pg::lookup_column_stats(rti.relid, vi.attno, vi.typid)?;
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
    pg_expr_walk(node.cast(), &mut |child| {
        scope_float_nan_walk(child.cast(), root, found)
    })
}
pub(super) fn scope_out_float_sum_has_nan_rs(
    root: *const sift_abi::HostPlannerInfo,
    out: *const sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    if root.is_null() || out.is_null() {
        return Ok(false);
    }
    let ri = query::rel_info(out.cast());
    if ri.target.is_null() {
        return Ok(false);
    }
    let mut found = false;
    let _ = scope_float_nan_walk(ri.target_exprs.cast(), root, &mut found)?;
    Ok(found)
}
pub(super) fn marker_joins_rs(p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    let api = query::node_fields::aggplan_info(p);
    let rli = query::rel_lists(api.rel.cast());
    for ri in unsafe { list_iter_ptr::<sift_abi::PgNode>((rli.joins).cast()) } {
        let rii = query::restrict_info(ri.cast());
        if backend::win_scope::scope_summary::marker_flags(rii.clause)?.0 {
            let why = sift_rs_f6_marker_join_reason(scope_en, (rii.flags & 2) != 0);
            backend::win_scope::scope_summary::marker_note(p, why as *mut sift_abi::PgNode)?;
        }
    }
    Ok(())
}
pub(super) fn export_scope_union_key_col(
    u: *mut sift_abi::PgNode,
    lg: *mut sift_abi::PgNode,
) -> Result<i64, SiftError> {
    Ok(backend::win_scope::union_column(u, lg))
}
