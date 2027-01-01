use super::dim_expr::{DerivedDims, derived_dims, derived_over_scan};
use super::two_level::{ST_VAR, addr_ptr};
use crate::pg::NodeOpt;
use crate::plan::abi::scope::{CScopeDimGroup, ScopePlan};
use crate::plan::consts::{SIFT_SLDIM_DICT_BYTE, SIFT_SLDIM_INT_BYTE};
use crate::plan::scope::compile::KIND_DIM;
use crate::plan::scope::dim_compose::scalar_dim;
use crate::plan::scope::dim_map::add_dim_group_entry;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{expr_eq, expr_type_mod_coll, strip_relabel, tag};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;

const SLC_GRP_HAS_DIM: u8 = 8;

#[derive(Copy, Clone, Debug)]
pub(super) struct FactDimMatch {
    pub(super) dim_idx: i32,
    pub(super) is_derived: bool,
    pub(super) expr: u64,
    pub(super) out_type: u32,
    pub(super) coll: u32,
}

fn layout_dim_supported(cand: &ScopePlan<'_>, dim_idx: i32) -> bool {
    let gi = usize::from(cand.spec.lc_group_idx);
    if gi >= usize::from(cand.layout.nlist_cubes) || (cand.layout.list_cubes[gi].complete & SLC_GRP_HAS_DIM) == 0 {
        return false;
    }
    let Ok(di) = usize::try_from(dim_idx) else {
        return false;
    };
    if di >= cand.layout.ndims.max(0) as usize || di >= cand.layout.dims.len() {
        return false;
    }
    matches!(cand.layout.dims[di].kind, SIFT_SLDIM_INT_BYTE | SIFT_SLDIM_DICT_BYTE)
}

pub(super) fn match_fact_dim_expr(cand: &ScopePlan<'_>, expr: u64) -> Result<Option<FactDimMatch>, SiftError> {
    if expr == 0 || cand.layout.ndims <= 0 {
        return Ok(None);
    }
    let gi = usize::from(cand.spec.lc_group_idx);
    if gi >= usize::from(cand.layout.nlist_cubes) || (cand.layout.list_cubes[gi].complete & SLC_GRP_HAS_DIM) == 0 {
        return Ok(None);
    }
    let mut kind = 0u8;
    let d = scalar_dim(
        cand,
        crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::Node>(&crate::pg::node_ptr(expr))),
        &mut kind,
    )?;
    if d >= 0 && layout_dim_supported(cand, d) {
        let (ty, _, coll) = if tag(expr)? == ST_VAR {
            let v1 = scope_pg::variable(expr, 1)?;
            (v1[0] as u32, v1[1] as i64 as i32, v1[2] as u32)
        } else {
            expr_type_mod_coll(expr)?
        };
        if nodes::collation_deterministic(u64::from(coll))? == 0 {
            return Ok(None);
        }
        return Ok(Some(FactDimMatch { dim_idx: d, is_derived: false, expr, out_type: ty, coll }));
    }
    // SAFETY: the expression is a live part of the query.
    let dims = unsafe { PgRef::from_raw(addr_ptr(expr)) }.map_or(Ok(None), |expr| derived_dims(cand, expr))?;
    if let Some(DerivedDims { first, mask }) = dims
        && mask == 1 << first
        && layout_dim_supported(cand, first)
    {
        let (ty, _, coll) = expr_type_mod_coll(expr)?;
        if nodes::collation_deterministic(u64::from(coll))? == 0 {
            return Ok(None);
        }
        return Ok(Some(FactDimMatch { dim_idx: first, is_derived: true, expr, out_type: ty, coll }));
    }
    Ok(None)
}

pub(super) fn fact_dim_compatible(a: Option<&FactDimMatch>, b: Option<&FactDimMatch>) -> Result<bool, SiftError> {
    match (a, b) {
        (None, None) => Ok(true),
        (Some(x), Some(y)) => {
            if x.dim_idx != y.dim_idx || x.is_derived != y.is_derived || x.out_type != y.out_type || x.coll != y.coll {
                return Ok(false);
            }
            if !x.is_derived
                || expr_eq(crate::pg::planner_node(&addr_ptr(x.expr)), crate::pg::planner_node(&addr_ptr(y.expr)))?
            {
                return Ok(true);
            }
            let (tx, _) = strip_relabel(x.expr)?;
            let (ty, _) = strip_relabel(y.expr)?;
            Ok(tx == ty)
        }
        _ => Ok(false),
    }
}

pub(super) fn register_outer_fact_dim_opt(
    cand: &mut ScopePlan<'_>,
    gexpr: NodeOpt<'_>,
    fd: Option<&FactDimMatch>,
) -> Result<bool, SiftError> {
    let Some(fd) = fd else {
        return Ok(false);
    };
    register_outer_fact_dim(cand, gexpr, fd)
}

pub(super) fn register_outer_fact_dim(
    cand: &mut ScopePlan<'_>,
    gexpr: NodeOpt<'_>,
    fd: &FactDimMatch,
) -> Result<bool, SiftError> {
    if cand.spec.ngroup_dims > 0 {
        let existing = cand.spec.dim_groups()[0];
        if existing.dim != fd.dim_idx {
            return Ok(false);
        }
        add_dim_group_entry(cand, existing, None, gexpr, KIND_DIM, true)?;
        return Ok(true);
    }
    let (join, derived_node) = if fd.is_derived {
        // SAFETY: the expression is a live part of the query.
        let expr = unsafe { PgRef::from_raw(addr_ptr(fd.expr)) };
        let Some(expr) = expr.map_or(Ok(None), |expr| derived_over_scan(cand, expr))? else { return Ok(false) };
        (-2i32, expr.as_ptr().cast())
    } else {
        (-1i32, ptr::null_mut())
    };
    add_dim_group_entry(
        cand,
        CScopeDimGroup { dim: fd.dim_idx, r#type: fd.out_type, coll: fd.coll, join, attr: -1, expr: ptr::null_mut() },
        unsafe { PgRef::from_raw(derived_node) },
        gexpr,
        KIND_DIM,
        false,
    )?;
    cand.spec.has_dim_usage = true;
    cand.spec.dim_mask |= 1u32 << (fd.dim_idx as u32);
    Ok(true)
}
