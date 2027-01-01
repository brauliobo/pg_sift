use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::NodeOpt;
use crate::plan::abi::scope::{
    CScopeDimFilter, CScopeDimGroup, CScopeDimJoin, CScopeSpec, CSiftScopeLayout, ScopePlan, pg_palloc_map,
    pg_regrow_array,
};
use crate::plan::scope::dim_compose::dimension_groups::expr_hashable_det;
use crate::plan::scope::dim_compose::{add_dim_str, dim_build_join_path, dim_extract_pred, dim_fk_col, scalar_dim};
use crate::plan::scope::dim_set::compile_dim_set;
use crate::plan::scope::dimension_filters::{sift_agg_scope_compile_dim_join_filter, sift_agg_scope_dim_out_slot};
use crate::plan::scope::keys_cube::dim_expr::{derived_dims, derived_over_scan};
use crate::plan::scope::pg_leaf::{expr_eq, expr_type_mod_coll, lappend, lappend_int, list_len, tag, u2p};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{Node, ScalarArrayOpExpr};
use sift_scope_plan::dim::{
    DimAggCheck, DimFilterPack, DimGroupPack, DimJoinPack, DimPackHdr, DimPredKind, LayoutDimDesc, LayoutRollupDesc,
    compile_dim_filter_pred, compile_dim_qual_pred, finalize_dims, find_layout_dim, is_dim_col, make_dim_fclause,
    pack_dims, unpack_dims,
};
pub fn layout_dims_vec(layout: &CSiftScopeLayout) -> Vec<LayoutDimDesc> {
    let n = (layout.ndims.max(0) as usize).min(layout.dims.len());
    layout.dims[..n].iter().map(|d| LayoutDimDesc { col: d.col, path: d.path, kind: d.kind }).collect()
}
fn parse_pred_kind(kind: u8) -> Option<DimPredKind> {
    match kind {
        0 => Some(DimPredKind::NullTest),
        1 => Some(DimPredKind::BoolVar),
        2 => Some(DimPredKind::KeyExists),
        3 => Some(DimPredKind::ArrFlag),
        4 => Some(DimPredKind::CmpInt),
        5 => Some(DimPredKind::CmpStr),
        _ => None,
    }
}
pub fn sift_agg_scope_find_layout_dim(p: &ScopePlan<'_>, col: c_int, path: c_int, kind: u8) -> c_int {
    find_layout_dim(&layout_dims_vec(&p.layout), col, path, kind)
}
pub fn sift_agg_scope_is_dim_col(p: &ScopePlan<'_>, col: c_int) -> bool {
    is_dim_col(&layout_dims_vec(&p.layout), col)
}
pub(crate) fn add_dim_group_entry(
    plan: &mut ScopePlan<'_>,
    dg: CScopeDimGroup,
    derived_node: NodeOpt<'_>,
    gexpr: NodeOpt<'_>,
    col_slot_base: c_int,
    reuse_existing: bool,
) -> Result<c_int, SiftError> {
    let mut entry = dg;
    if !reuse_existing && derived_node.is_some() {
        entry.attr = append_dim_str_node(plan, derived_node)?;
    }
    let slot = unsafe {
        let s = if reuse_existing {
            0
        } else {
            let s = sift_agg_scope_add_dim_group(plan);
            let ng = plan.spec.ngroup_dims.max(0) as usize;
            opt_slice_mut(plan.spec.dim_groups, ng)[s as usize] = entry;
            s
        };
        crate::plan::scope::plan_driver::sift_rs_scope_plan_add_col(
            plan,
            gexpr,
            crate::plan::scope::compile::scope_col_slot(col_slot_base, s),
        )?;
        s
    };
    Ok(slot)
}
fn append_dim_str_node(plan: &mut ScopePlan<'_>, node: NodeOpt<'_>) -> Result<c_int, SiftError> {
    let idx = list_len((plan.spec.dim_strs) as usize as u64)?;
    plan.spec.dim_strs = u2p(lappend((plan.spec.dim_strs) as usize as u64, (node.as_ptr()) as usize as u64)?);
    Ok(idx)
}
pub unsafe fn sift_agg_scope_add_dim_group(plan: &mut ScopePlan<'_>) -> c_int {
    unsafe { pg_regrow_array(&mut plan.spec.dim_groups, plan.spec.ngroup_dims, &mut plan.cap_groups, 4) };
    plan.spec.ngroup_dims += 1;
    plan.spec.ngroup_dims - 1
}
pub fn add_dim_filter(plan: &mut ScopePlan<'_>, filter: CScopeDimFilter) {
    let at = plan.spec.ndim_filters as usize;
    // SAFETY: the array of a plan holds its filters, and now one more.
    unsafe {
        pg_regrow_array(&mut plan.spec.dim_filters, plan.spec.ndim_filters, &mut plan.cap_filters, 4);
        opt_slice_mut(plan.spec.dim_filters, at + 1)[at] = filter;
    }
    plan.spec.ndim_filters += 1;
    if (0..32).contains(&filter.dim) {
        plan.spec.dim_mask |= 1u32 << (filter.dim as u32);
    }
}
pub unsafe fn sift_agg_scope_compile_dim_out_group(p: &mut ScopePlan<'_>, g: NodeOpt<'_>) -> bool {
    unsafe { sift_agg_scope_dim_out_slot(p, g) >= 0 }
}
pub unsafe fn sift_agg_scope_compile_dim_joins(plan: &mut ScopePlan<'_>) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            plan.spec.ndim_joins = 0;
            plan.dim_flt_null_exprs = ptr::null_mut();
            let n = plan.ndim_rels.max(0) as usize;
            let dims = layout_dims_vec(&plan.layout);
            for k in 0..n {
                let col = dim_fk_col(plan, k as i32)?;
                let d = if col > 0 { find_layout_dim(&dims, col, 0, 0) } else { -1 };
                if d < 0 {
                    return Ok(());
                }
                let dr = plan.dim_rels()[k];
                let dj = &mut opt_slice_mut(plan.spec.dim_joins, n)[k];
                dj.dim = d;
                dj.left = dr.left;
                dj.check_dup = dr.check_dup;
                dj.nout = list_len((dj.out_exprs) as usize as u64)?;
                if !dr.left {
                    let flt =
                        CScopeDimFilter { dim: d, op: 4, neg: 0, ival: k as i64, str_idx: 0, funcid: 0, collid: 0 };
                    add_dim_filter(plan, flt);
                } else if dr.check_dup && (0..32).contains(&d) {
                    plan.spec.dim_mask |= 1u32 << (d as u32);
                }
            }
            plan.spec.ndim_joins = plan.ndim_rels;
            ok = true;
            Ok(())
        })();
        ok
    }
}
pub unsafe fn sift_agg_scope_finalize_dims(plan: &mut ScopePlan<'_>) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let grain = if plan.spec.by_month { plan.spec.month_grain } else { 0 };
            let aggs: Vec<DimAggCheck> = plan
                .spec
                .aggs()
                .iter()
                .map(|a| DimAggCheck { kind: a.kind, attno: a.arg.attno, fclause: a.fclause })
                .collect();
            let nrollups = (plan.layout.nrollups.max(0) as usize).min(plan.layout.rollups.len());
            let rollups: Vec<LayoutRollupDesc> = plan.layout.rollups[..nrollups]
                .iter()
                .map(|r| {
                    let mut m = 0u32;
                    for &di in &r.dim[..(r.nd as usize).min(3)] {
                        m |= 1u32 << u32::from(di);
                    }
                    LayoutRollupDesc { dim_mask: m }
                })
                .collect();
            let Some((used, use_rollup)) = finalize_dims(
                plan.spec.dim_mask,
                plan.leaf.is_some(),
                plan.spec.by_month,
                grain,
                plan.spec.map_each,
                plan.map_has_cuts,
                plan.spec.map_agg_mask,
                plan.layout.bin_meas.w,
                &aggs,
                &rollups,
            ) else {
                return Ok(());
            };
            plan.spec.has_dim_usage = used;
            plan.spec.use_rollup = use_rollup;
            let ng = plan.spec.ngroup_dims.max(0) as usize;
            for s in 0..ng {
                let dg = &mut opt_slice_mut(plan.spec.dim_groups, ng)[s];
                if dg.join == -2 {
                    let Some(expr) = PgRef::from_raw(dg.expr.cast()) else { return Ok(()) };
                    let Some(expr) = derived_over_scan(plan, expr)? else { return Ok(()) };
                    let idx = append_dim_str_node(plan, PgRef::from_raw(expr.as_ptr().cast()))?;
                    opt_slice_mut(plan.spec.dim_groups, ng)[s].attr = idx;
                }
            }
            ok = true;
            Ok(())
        })();
        ok
    }
}
impl From<&CScopeDimGroup> for DimGroupPack {
    fn from(g: &CScopeDimGroup) -> Self {
        Self { dim: g.dim, ty: g.r#type, coll: g.coll, join: g.join, attr: g.attr }
    }
}
impl From<&CScopeDimJoin> for DimJoinPack {
    fn from(j: &CScopeDimJoin) -> Self {
        Self { dim: j.dim, nout: j.nout, nfilters: j.nfilters, left: j.left, check_dup: j.check_dup }
    }
}
fn map_opt_vec<S, T>(p: &[S]) -> Vec<T>
where
    for<'a> &'a S: Into<T>,
{
    p.iter().map(Into::into).collect()
}
/// The dimensions of `spec` as a list that a plan can keep.
pub fn pack_dimensions(spec: &CScopeSpec) -> Result<*mut PgNode, SiftError> {
    let fs: Vec<DimFilterPack> = map_opt_vec(spec.dim_filters());
    let gs: Vec<DimGroupPack> = map_opt_vec(spec.dim_groups());
    let js: Vec<DimJoinPack> = map_opt_vec(spec.dim_joins());
    let hdr = DimPackHdr {
        group_dim: spec.group_dim,
        group_dim_type: spec.group_dim_type,
        use_rollup: spec.use_rollup,
        ndim_filters: spec.ndim_filters,
        ndim_joins: spec.ndim_joins,
        dim_mask: spec.dim_mask,
        has_dim_usage: spec.has_dim_usage,
        ngroup_dims: spec.ngroup_dims,
        ngroup_key_dims: spec.ngroup_key_dims,
    };
    let mut ints_list = ptr::null_mut::<PgNode>();
    for v in pack_dims(&hdr, &fs, &gs, &js) {
        ints_list = lappend_int(ints_list.cast(), v)?.cast();
    }
    let l1 = lappend(0, (ints_list) as usize as u64)?;
    Ok(u2p(lappend(lappend(l1, (spec.dim_strs) as usize as u64)?, (spec.join_filter_refs) as usize as u64)?))
}
/// Gives `spec` the dimensions that [`pack_dimensions`] made; an empty list says that there are none.
pub fn unpack_dimensions(packed: PgListRef<'_, Node>, spec: &mut CScopeSpec) -> Result<(), SiftError> {
    spec.group_dim = -1;
    spec.use_rollup = -1;
    if packed.is_empty() {
        return Ok(());
    }
    spec.dim_strs = packed.get(1).as_ptr().cast();
    spec.join_filter_refs = packed.get(2).as_ptr().cast();
    let ints = packed.get(0).and_then(|ints| ints.cells::<c_int>());
    let buf: Vec<i32> = ints.map_or_else(Vec::new, |ints| ints.iter().collect());
    let Some((hdr, fs, gs, js)) = unpack_dims(&buf) else {
        return Err(SiftError::invariant("corrupt packed scope dimensions"));
    };
    spec.group_dim = hdr.group_dim;
    spec.group_dim_type = hdr.group_dim_type;
    spec.use_rollup = hdr.use_rollup;
    spec.ndim_filters = hdr.ndim_filters;
    spec.ndim_joins = hdr.ndim_joins;
    spec.dim_mask = hdr.dim_mask;
    spec.has_dim_usage = hdr.has_dim_usage;
    spec.ngroup_dims = hdr.ngroup_dims;
    spec.ngroup_key_dims = hdr.ngroup_key_dims;
    spec.dim_filters = pg_palloc_map(&fs, |src| CScopeDimFilter {
        dim: src.dim,
        op: src.op,
        neg: src.neg,
        ival: src.ival,
        str_idx: src.str_idx,
        funcid: src.funcid,
        collid: src.collid,
    })?;
    spec.dim_groups = pg_palloc_map(&gs, |src| CScopeDimGroup {
        expr: ptr::null_mut(),
        dim: src.dim,
        r#type: src.ty,
        coll: src.coll,
        join: src.join,
        attr: src.attr,
    })?;
    spec.dim_joins = pg_palloc_map(&js, |src| CScopeDimJoin {
        dim: src.dim,
        nout: src.nout,
        nfilters: src.nfilters,
        left: src.left,
        check_dup: src.check_dup,
        out_exprs: ptr::null_mut(),
        filter_exprs: ptr::null_mut(),
    })?;
    Ok(())
}
pub unsafe fn sift_agg_scope_compile_dim_filter(
    plan: &mut ScopePlan<'_>,
    filter: NodeOpt<'_>,
    fclause_out: *mut c_int,
) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let Some(fc_slot) = fclause_out.as_mut() else {
                return Ok(());
            };
            if plan.ndim_rels > 0 && sift_agg_scope_compile_dim_join_filter(plan, filter, fclause_out) {
                ok = true;
                return Ok(());
            }
            let Some(pred) = dim_extract_pred(plan, filter, false)? else {
                return Ok(());
            };
            let Some(pk) = parse_pred_kind(pred.kind) else {
                return Ok(());
            };
            let s_opt = if pred.sval.is_null() { None } else { CStr::from_ptr(pred.sval).to_str().ok() };
            let Some(res) = compile_dim_filter_pred(pk, pred.dim, pred.neg, pred.ival, s_opt) else {
                return Ok(());
            };
            plan.spec.dim_mask |= res.dim_bit;
            if let Some(need_s) = res.need_str {
                let sidx = add_dim_str(plan, &need_s)?;
                *fc_slot = make_dim_fclause(res.tag, res.dim, res.neg, sidx);
            } else {
                *fc_slot = res.fclause;
            }
            ok = true;
            Ok(())
        })();
        ok
    }
}
pub unsafe fn sift_agg_scope_compile_dim_qual(p: &mut ScopePlan<'_>, clause: *mut PgNode) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            if tag((clause) as usize as u64)? == 5 {
                let test = PgRef::<Node>::from_raw(clause.cast()).and_then(|clause| clause.cast::<ScalarArrayOpExpr>());
                ok = match test {
                    Some(test) => compile_dim_set(p, test)?,
                    None => false,
                };
                return Ok(());
            }
            let Some(pred) = dim_extract_pred(p, PgRef::from_raw(clause), true)? else {
                return Ok(());
            };
            let Some(pk) = parse_pred_kind(pred.kind) else {
                return Ok(());
            };
            let Some(r) = compile_dim_qual_pred(pk, pred.dim, pred.neg, pred.ival, pred.bit) else {
                return Ok(());
            };
            let str_idx = if r.need_str && !pred.sval.is_null() {
                let s = crate::guard::cstr_or_empty(pred.sval);
                add_dim_str(p, s)?
            } else {
                0
            };
            let flt = CScopeDimFilter { dim: r.dim, op: r.op, neg: r.neg, ival: r.ival, str_idx, funcid: 0, collid: 0 };
            add_dim_filter(p, flt);
            ok = true;
            Ok(())
        })();
        ok
    }
}
pub unsafe fn sift_agg_scope_compile_dim_group(plan: &mut ScopePlan<'_>, g: NodeOpt<'_>) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = (|| {
            let ng = plan.spec.ngroup_dims.max(0) as usize;
            let dgs = opt_slice(plan.spec.dim_groups, ng);
            for dg in dgs {
                if dg.join < 0 && expr_eq(dg.expr.cast(), g.as_ptr())? {
                    ok = true;
                    return Ok(());
                }
            }
            if !expr_hashable_det(g.as_ptr())? {
                return Ok(());
            }
            let mut kind = 0u8;
            let d = scalar_dim(plan, g.as_ptr(), &mut kind)?;
            let (d, dmask, derived) = if d < 0 {
                let Some(expr) = PgRef::from_raw(g.as_ptr().cast()) else { return Ok(()) };
                let Some(dims) = derived_dims(plan, expr)? else { return Ok(()) };
                (dims.first, dims.mask, true)
            } else {
                (d, 1u32 << (d as u32), false)
            };
            let slot = sift_agg_scope_add_dim_group(plan);
            let (ty, _, coll) = expr_type_mod_coll((g.as_ptr()) as usize as u64)?;
            plan.spec.ngroup_key_dims += 1;
            let dst = opt_slice_mut(plan.spec.dim_groups, (slot + 1).max(0) as usize);
            dst[slot as usize] = CScopeDimGroup {
                expr: g.as_ptr().cast(),
                dim: d,
                r#type: ty,
                coll,
                join: if derived { -2 } else { -1 },
                attr: 0,
            };
            plan.spec.dim_mask |= dmask;
            if slot == 0 {
                plan.spec.group_dim = d;
                plan.spec.group_dim_type = ty;
                plan.dim_group_expr = g.as_ptr().cast();
            }
            ok = true;
            Ok(())
        })();
        ok
    }
}
pub unsafe fn sift_agg_scope_dim_join_paths(plan: &ScopePlan<'_>) -> *mut PgNode {
    crate::plan::scope::lookup_graph::collect_paths(plan.ndim_rels, |index| dim_build_join_path(plan, index))
}
