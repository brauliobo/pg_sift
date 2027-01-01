use super::backend::query;
use super::refuse::{arm_candidate_refused_rs, arms_noted};
use super::{PB_TAG_AGGREF as TAG_AGGREF, backend};
use super::{list_first, list_len, node_tag, pg_copy_object, pg_expr_walk, pg_lappend, pg_list_make1};
use crate::abi::consts::SCOPE_MAX_BIN_BANDS;
use crate::plan::consts::{
    AGG_REFUSE_DETACHED, AGG_REFUSE_NONE, AGG_REFUSE_PREDICATE, F_SUM_FLOAT4, F_SUM_FLOAT8, TAG_CONST, TAG_VAR,
};
use crate::plan::consts::{F_AVG_FLOAT4_WORD as F_AVG_FLOAT4, F_AVG_FLOAT8_WORD as F_AVG_FLOAT8};
use crate::plan::cost::scope::sift_rs_scope_readiness_refusal as scope_readiness_refusal;
use crate::plan::cte::decisions::sift_rs_f6_marker_join_reason;
use crate::plan::host::pg;
use core::ffi::CStr;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
use sift_scope_plan::{BinBandFinalizeArgs, bin_band_arm_eff, bin_band_finalize, bin_band_remainder};

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

pub fn scope_compile_bin_qual_rs(p: *mut PgNode, clause: *const PgNode) -> Result<bool, SiftError> {
    // SAFETY: `p` and `clause` are null or live planner nodes passed by `plan/scope`.
    unsafe { backend::win_scope::scope_clause(PgRef::from_raw(p), PgRef::from_raw(clause)) }
}
pub fn scope_compile_bin_band_rs(p: *mut PgNode, g: *mut PgNode) -> Result<bool, SiftError> {
    // SAFETY: `p` and `g` are null or live planner nodes passed by `plan/scope`.
    let (p, g) = unsafe { (PgRef::from_raw(p), PgRef::from_raw(g)) };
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
    let mut vals: PgListRef<'_, sys::Node> = PgListRef::NIL;
    let mut nbands = 0usize;
    let mut meas = -1i32;
    let add_band = |vals: &mut PgListRef<'_, sys::Node>,
                    masks: &mut [u8; SCOPE_MAX_BIN_BANDS],
                    nbands: &mut usize,
                    c: NodeOpt<'_>,
                    eff: u8|
     -> Result<bool, SiftError> {
        if eff == 0 {
            return Ok(true);
        }
        // SAFETY: `pg_list_make1` / `pg_lappend` return live PG lists and `vals` holds live `Const` nodes.
        unsafe {
            let one = PgRef::from_raw(pg_list_make1(ptr_of(c))?);
            for (i, v) in vals.iter().flatten().take(*nbands).enumerate() {
                if backend::win_scope::band_equal(PgRef::from_raw(v.as_ptr().cast()), one)? {
                    masks[i] |= eff;
                    return Ok(true);
                }
            }
            if *nbands >= SCOPE_MAX_BIN_BANDS {
                return Ok(false);
            }
            masks[*nbands] = eff;
            *nbands += 1;
            let next = pg_lappend(vals.as_ptr().cast(), pg_copy_object(ptr_of(c))?)?;
            *vals = PgListRef::from_raw(next.cast());
        }
        Ok(true)
    };
    for item in args.iter().flatten() {
        // SAFETY: `item` is a live `CaseWhen` node.
        let item_node = unsafe { PgRef::from_raw(item.as_ptr().cast()) };
        let Some((res, m, pm)) = backend::win_scope::band_filter(p, item_node, map_mode)? else {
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
        let dc = if let Some(def) = defresult {
            if node_tag(def.as_ptr()) != TAG_CONST {
                return Ok(false);
            }
            Some(def)
        } else {
            // SAFETY: `null_const` returns a live `Const` node.
            unsafe { PgRef::from_raw(crate::plan::host::pg::null_const(casetype as u64, -1, casecollid as u64)?) }
        };
        if !add_band(&mut vals, &mut masks, &mut nbands, dc, rem)? {
            return Ok(false);
        }
    }
    if nbands == 0 {
        return Ok(false);
    }
    backend::win_scope::set_bands(p, vals, g, &masks[..nbands], if map_mode { -1 } else { i64::from(meas) });
    Ok(true)
}
pub fn scope_finalize_bin_bands_rs(p: *mut PgNode) -> Result<bool, SiftError> {
    // SAFETY: `p` is a live `ScopePlan` passed by `plan/scope`.
    let sa = backend::win_scope::band_details(unsafe { PgRef::from_raw(p) })?;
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
        agg_kinds: &sa.kinds,
        agg_fclauses: &sa.fclauses,
        agg_attnos: &sa.attnos,
        band_masks: sa.band_masks,
    }))
}
pub(super) use super::rollup_markers::scope_compile_member_rollup_rs;
pub use super::rollup_markers::scope_shape_why_rs;
pub fn scope_open_rs(p: *mut PgNode) -> Result<(), SiftError> {
    // SAFETY: `p` is a live `ScopePlan` passed by `plan/scope`.
    backend::win_scope::scope_relation(unsafe { PgRef::from_raw(p) })
}
pub fn scope_table_usable_rs(p: *mut PgNode) -> Result<bool, SiftError> {
    // SAFETY: `p` is a live `ScopePlan` passed by `plan/scope`.
    backend::win_scope::table_ops(unsafe { PgRef::from_raw(p) })
}
pub(super) fn scope_index_usable_rs(
    p: NodeOpt<'_>,
    ix: Option<PgRef<'_, sys::IndexOptInfo>>,
) -> Result<bool, SiftError> {
    backend::win_scope::scope_index(p, ix)
}
fn refuse_scope_index(ix_oid: u32, ix_relam: u32, why: u32) -> Result<bool, SiftError> {
    if arms_noted() {
        let rname = pg::relation_name(ix_oid as u64)?.cast::<core::ffi::c_char>();
        let det = unsafe { super::cstr_opt(rname) };
        arm_candidate_refused_rs("sift_scope", ix_oid, ix_relam, -1, -1.0, -1.0, why, det, false)?;
    }
    Ok(false)
}
pub(super) fn scope_candidate_rs(
    p: NodeOpt<'_>,
    rel: Option<PgRef<'_, sys::RelOptInfo>>,
    ix: Option<PgRef<'_, sys::IndexOptInfo>>,
) -> Result<bool, SiftError> {
    let Some(ix) = ix else {
        return Ok(false);
    };
    let ix_oid = ix.indexoid();
    let ix_relam = ix.relam();
    let cat = query::catalog_oids();
    let is_scope_am = ix_relam == cat.scope_am as u32;
    if is_scope_am {
        return match backend::win_scope::bind_index(p, rel, Some(ix))? {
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
                backend::win_scope::finish_scope(p, base, Some(ix))
            }
        };
    }
    if !scope_index_usable_rs(p, Some(ix))? {
        return Ok(false);
    }
    backend::win_scope::finish_scope(p, Some(ix), None)
}
fn scope_float_nan_walk(
    node: NodeOpt<'_>,
    root: PgRef<'_, sys::PlannerInfo>,
    found: &mut bool,
) -> Result<bool, SiftError> {
    let Some(node) = node else {
        return Ok(*found);
    };
    if *found {
        return Ok(true);
    }
    let np = node.as_ptr();
    if node_tag(np) == TAG_AGGREF {
        let ai = query::tail::aggref_info(np);
        if matches!(ai.function, F_SUM_FLOAT4 | F_SUM_FLOAT8 | F_AVG_FLOAT4 | F_AVG_FLOAT8) && list_len(ai.args) == 1 {
            let ti = query::tail::tle_info(list_first(ai.args).cast());
            let st = backend::sift_range::strip_operands(ti.expr.cast(), ptr::null_mut())?;
            let arg = st.left;
            if !arg.is_null() && node_tag(arg.cast()) == TAG_VAR {
                let vi = query::var_info(arg.cast());
                if vi.levelsup == 0
                    && vi.varno > 0
                    && vi.attno > 0
                    && let Some(rte) = root.rte(vi.varno as u32)
                    && rte.rtekind() == sys::RTEKind::RTE_RELATION
                {
                    let stats = pg::lookup_column_stats(u64::from(rte.relid()), vi.attno, vi.typid)?;
                    if stats.found != 0 && stats.nan != 0 {
                        *found = true;
                        return Ok(true);
                    }
                }
            }
        }
    }
    pg_expr_walk(np, &mut |child| {
        // SAFETY: `child` is null or a live PG node passed by `pg_expr_walk`.
        scope_float_nan_walk(unsafe { PgRef::from_raw(child) }, root, found)
    })
}
pub(super) fn scope_out_float_sum_has_nan_rs(
    root: Option<PgRef<'_, sys::PlannerInfo>>,
    out: Option<PgRef<'_, sys::RelOptInfo>>,
) -> Result<bool, SiftError> {
    let (Some(root), Some(out)) = (root, out) else {
        return Ok(false);
    };
    let Some(target) = out.reltarget() else {
        return Ok(false);
    };
    let mut found = false;
    // SAFETY: `target.exprs()` is NIL or a live PG list node.
    let exprs = unsafe { PgRef::from_raw(target.exprs().as_ptr().cast()) };
    let _ = scope_float_nan_walk(exprs, root, &mut found)?;
    Ok(found)
}
pub(super) fn marker_joins_rs(p: NodeOpt<'_>) -> Result<(), SiftError> {
    let gf = query::guc_flags();
    let scope_en = (gf.flags & (1 << 3)) != 0;
    let api = query::node_fields::aggplan_info(ptr_of(p));
    // SAFETY: `api.rel` is null or a live `RelOptInfo`, and its join clauses are live nodes.
    unsafe {
        let Some(rel) = PgRef::<sys::RelOptInfo>::from_raw(api.rel.cast()) else {
            return Ok(());
        };
        for ri in rel.joininfo().of::<sys::RestrictInfo>() {
            let clause = ri.clause().and_then(|c| PgRef::from_raw(c.as_ptr().cast()));
            if backend::win_scope::scope_summary::marker_flags(clause)?.0 {
                let why = sift_rs_f6_marker_join_reason(scope_en, ri.is_pushed_down());
                let reason = (!why.is_null()).then(|| CStr::from_ptr(why));
                backend::win_scope::scope_summary::marker_note(p, reason)?;
            }
        }
    }
    Ok(())
}
