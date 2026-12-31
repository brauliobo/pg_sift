pub use super::rollup_markers::scope_shape_why_rs;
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
