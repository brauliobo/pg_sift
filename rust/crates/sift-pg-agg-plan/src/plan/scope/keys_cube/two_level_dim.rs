use super::two_level::{ST_VAR, addr_ptr};
use super::{derived_dim_match, derived_dim_rewrite};
use crate::plan::abi::scope::{CScopeDimGroup, CScopePlan};
use crate::plan::scope::dim_compose::scalar_dim;
use crate::plan::scope::dim_map::add_dim_group_entry;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{expr_eq, expr_type_mod_coll, strip_relabel, tag};
use core::ptr;
use sift_host::SiftError;

const KIND_DIM: i32 = 0;
const SLC_GRP_HAS_DIM: u8 = 8;
const SIFT_SDIM_INT: u8 = 0;
const SIFT_SDIM_DICT: u8 = 1;

#[derive(Copy, Clone, Debug)]
pub(super) struct FactDimMatch {
    pub(super) dim_idx: i32,
    pub(super) is_derived: bool,
    pub(super) expr: u64,
    pub(super) out_type: u32,
    pub(super) coll: u32,
}

fn layout_dim_supported(cand: &CScopePlan, dim_idx: i32) -> bool {
    let gi = usize::from(cand.spec.lc_group_idx);
    if gi >= usize::from(cand.layout.nlist_cubes)
        || (cand.layout.list_cubes[gi].complete & SLC_GRP_HAS_DIM) == 0
    {
        return false;
    }
    let Ok(di) = usize::try_from(dim_idx) else {
        return false;
    };
    if di >= cand.layout.ndims.max(0) as usize || di >= cand.layout.dims.len() {
        return false;
    }
    matches!(cand.layout.dims[di].kind, SIFT_SDIM_INT | SIFT_SDIM_DICT)
}

pub(super) fn match_fact_dim_expr(
    cand: &CScopePlan,
    expr: u64,
) -> Result<Option<FactDimMatch>, SiftError> {
    if expr == 0 || cand.layout.ndims <= 0 {
        return Ok(None);
    }
    let gi = usize::from(cand.spec.lc_group_idx);
    if gi >= usize::from(cand.layout.nlist_cubes)
        || (cand.layout.list_cubes[gi].complete & SLC_GRP_HAS_DIM) == 0
    {
        return Ok(None);
    }
    let mut kind = 0u8;
    let d = scalar_dim(cand, addr_ptr(expr), &mut kind)?;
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
        return Ok(Some(FactDimMatch {
            dim_idx: d,
            is_derived: false,
            expr,
            out_type: ty,
            coll,
        }));
    }
    let mut dd = -1i32;
    let mut dmask = 0u32;
    if derived_dim_match(cand, addr_ptr(expr), &mut dd, &mut dmask)?
        && dd >= 0
        && dmask == (1u32 << (dd as u32))
        && layout_dim_supported(cand, dd)
    {
        let (ty, _, coll) = expr_type_mod_coll(expr)?;
        if nodes::collation_deterministic(u64::from(coll))? == 0 {
            return Ok(None);
        }
        return Ok(Some(FactDimMatch {
            dim_idx: dd,
            is_derived: true,
            expr,
            out_type: ty,
            coll,
        }));
    }
    Ok(None)
}

pub(super) fn fact_dim_compatible(
    a: Option<&FactDimMatch>,
    b: Option<&FactDimMatch>,
) -> Result<bool, SiftError> {
    match (a, b) {
        (None, None) => Ok(true),
        (Some(x), Some(y)) => {
            if x.dim_idx != y.dim_idx
                || x.is_derived != y.is_derived
                || x.out_type != y.out_type
                || x.coll != y.coll
            {
                return Ok(false);
            }
            if !x.is_derived || expr_eq(addr_ptr(x.expr), addr_ptr(y.expr))? {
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
    cand: &mut CScopePlan,
    gexpr: *mut sift_abi::PgNode,
    fd: Option<&FactDimMatch>,
) -> Result<bool, SiftError> {
    let Some(fd) = fd else {
        return Ok(false);
    };
    register_outer_fact_dim(cand, gexpr, fd)
}

pub(super) fn register_outer_fact_dim(
    cand: &mut CScopePlan,
    gexpr: *mut sift_abi::PgNode,
    fd: &FactDimMatch,
) -> Result<bool, SiftError> {
    if cand.spec.ngroup_dims > 0 {
        let existing = crate::plan::views::ScopePlanView::new(cand).dim_groups()[0];
        if existing.dim != fd.dim_idx {
            return Ok(false);
        }
        add_dim_group_entry(cand, existing, ptr::null_mut(), gexpr, KIND_DIM, true)?;
        return Ok(true);
    }
    let (join, derived_node) = if fd.is_derived {
        let re = derived_dim_rewrite(cand, addr_ptr(fd.expr))?;
        if re.is_null() {
            return Ok(false);
        }
        (-2i32, re)
    } else {
        (-1i32, ptr::null_mut())
    };
    add_dim_group_entry(
        cand,
        CScopeDimGroup {
            dim: fd.dim_idx,
            r#type: fd.out_type,
            coll: fd.coll,
            join,
            attr: -1,
            expr: ptr::null_mut(),
        },
        derived_node,
        gexpr,
        KIND_DIM,
        false,
    )?;
    cand.spec.has_dim_usage = true;
    cand.spec.dim_mask |= 1u32 << (fd.dim_idx as u32);
    Ok(true)
}
