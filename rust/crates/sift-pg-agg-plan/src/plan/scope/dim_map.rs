//! Direct C-ABI exports and Rust helpers for scope dimensions, backed by
//! `#![forbid(unsafe_code)]` `sift_scope_plan::dim_core` and `scope_dim_rt`.

use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::abi::scope::{
    CScopeDimFilter, CScopeDimGroup, CScopeDimJoin, CScopePlan, CScopeSpec, CSiftScopeLayout,
    pg_palloc_map, pg_regrow_array,
};
use crate::plan::fuse::show::sift_agg_scope_compile_dim_set;
use crate::plan::scope::dim_compose::dimension_groups::expr_hashable_det;
use crate::plan::scope::dim_compose::{
    add_dim_str, dim_build_join_path, dim_extract_pred, dim_fk_col, scalar_dim,
};
use crate::plan::scope::dimension_filters::{
    sift_agg_scope_compile_dim_join_filter, sift_agg_scope_dim_out_slot,
};
use crate::plan::scope::keys_cube::{derived_dim_match, derived_dim_rewrite};
use crate::plan::scope::periods::window::expr_grain;
use crate::plan::scope::pg_leaf::{
    expr_eq, expr_type_mod_coll, lappend, lappend_int, list_len, list_nth, list_nth_int, p2u,
    scope_pg_call, tag, u2p,
};
use sift_host::SiftError;
use sift_scope_plan::dim::DimAggCheck;
use sift_scope_plan::dim::DimFilterPack;
use sift_scope_plan::dim::DimGroupPack;
use sift_scope_plan::dim::DimJoinPack;
use sift_scope_plan::dim::DimPackHdr;
use sift_scope_plan::dim::DimPredKind;
use sift_scope_plan::dim::LayoutDimDesc;
use sift_scope_plan::dim::LayoutRollupDesc;
use sift_scope_plan::dim::compile_dim_filter_pred;
use sift_scope_plan::dim::compile_dim_qual_pred;
use sift_scope_plan::dim::finalize_dims;
use sift_scope_plan::dim::find_layout_dim;
use sift_scope_plan::dim::is_dim_col;
use sift_scope_plan::dim::make_dim_fclause;
use sift_scope_plan::dim::pack_dims;
use sift_scope_plan::dim::unpack_dims;

pub fn layout_dims_vec(layout: &CSiftScopeLayout) -> Vec<LayoutDimDesc> {
    let n = (layout.ndims.max(0) as usize).min(layout.dims.len());
    layout.dims[..n]
        .iter()
        .map(|d| LayoutDimDesc {
            col: d.col,
            path: d.path,
            kind: d.kind,
        })
        .collect()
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

pub unsafe fn sift_agg_scope_find_layout_dim(
    p: *const CScopePlan,
    col: c_int,
    path: c_int,
    kind: u8,
) -> c_int {
    let mut res = -1;
    {
        if let Some(plan) = unsafe { p.as_ref() } {
            let dims = layout_dims_vec(&plan.layout);
            res = find_layout_dim(&dims, col, path, kind);
        }
    }
    res
}

pub unsafe fn sift_agg_scope_is_dim_col(p: *const CScopePlan, col: c_int) -> bool {
    let mut ok = false;
    {
        if let Some(plan) = unsafe { p.as_ref() } {
            let dims = layout_dims_vec(&plan.layout);
            ok = is_dim_col(&dims, col);
        }
    }
    ok
}

pub unsafe fn sift_agg_scope_add_dim_group(p: *mut CScopePlan) -> c_int {
    let mut slot = 0;
    {
        if let Some(plan) = unsafe { p.as_mut() } {
            unsafe {
                pg_regrow_array(
                    &mut plan.spec.dim_groups,
                    plan.spec.ngroup_dims,
                    &mut plan.cap_groups,
                    4,
                );
            }
            slot = plan.spec.ngroup_dims;
            plan.spec.ngroup_dims += 1;
        }
    }
    slot
}

/// Direct C-ABI export of `sift_agg_scope_add_dim_filter` (`src/agg/star/ffi.h`).
///
/// # Safety
/// `p` must be a valid writable `CScopePlan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_add_dim_filter(
    p: *mut CScopePlan,
    flt: CScopeDimFilter,
) -> bool {
    let mut ok = false;
    sift_pg_base::ffi_catch_or!((), {
        if let Some(plan) = unsafe { p.as_mut() } {
            unsafe {
                pg_regrow_array(
                    &mut plan.spec.dim_filters,
                    plan.spec.ndim_filters,
                    &mut plan.cap_filters,
                    4,
                );
            }
            let idx = plan.spec.ndim_filters as usize;
            let dst = unsafe { opt_slice_mut(plan.spec.dim_filters, idx + 1) };
            dst[idx] = flt;
            plan.spec.ndim_filters += 1;
            if (0..32).contains(&flt.dim) {
                plan.spec.dim_mask |= 1u32 << (flt.dim as u32);
            }
            ok = true;
        }
    });
    ok
}

pub unsafe fn sift_agg_scope_compile_dim_out_group(p: *mut CScopePlan, g: *mut c_void) -> bool {
    unsafe { sift_agg_scope_dim_out_slot(p, g) >= 0 }
}

pub unsafe fn sift_agg_scope_compile_dim_joins(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        plan.spec.ndim_joins = 0;
        plan.dim_flt_null_exprs = ptr::null_mut();
        let n = plan.ndim_rels.max(0) as usize;
        let dims = layout_dims_vec(&plan.layout);
        for k in 0..n {
            let col = dim_fk_col(p, k as c_int)?;
            let d = if col > 0 {
                find_layout_dim(&dims, col, 0, 0)
            } else {
                -1
            };
            if d < 0 {
                return Ok(());
            }
            let dr = unsafe { opt_slice(plan.dim_rels, n) }[k];
            let dj = &mut unsafe { opt_slice_mut(plan.spec.dim_joins, n) }[k];
            dj.dim = d;
            dj.left = dr.left;
            dj.check_dup = dr.check_dup;
            dj.nout = list_len(p2u(dj.out_exprs))?;
            if !dr.left {
                let flt = CScopeDimFilter {
                    dim: d,
                    op: 4,
                    neg: 0,
                    ival: k as i64,
                    str_idx: 0,
                    funcid: 0,
                    collid: 0,
                };
                if !unsafe { sift_agg_scope_add_dim_filter(p, flt) } {
                    return Ok(());
                }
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

pub unsafe fn sift_agg_scope_finalize_dims(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let grain = if plan.spec.by_month && !plan.month_expr.is_null() {
            expr_grain(plan.month_expr)? as u8
        } else {
            0
        };
        let naggs = plan.spec.naggs.max(0) as usize;
        let aggs: Vec<DimAggCheck> = unsafe { opt_slice(plan.spec.agg, naggs) }
            .iter()
            .map(|a| DimAggCheck {
                kind: a.kind,
                attno: a.arg.attno,
                fclause: a.fclause,
            })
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
            !plan.leaf.is_null(),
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
            let dg = &mut unsafe { opt_slice_mut(plan.spec.dim_groups, ng) }[s];
            if dg.join == -2 {
                let re = derived_dim_rewrite(p, dg.expr)?;
                if re.is_null() {
                    return Ok(());
                }
                dg.attr = list_len(p2u(plan.spec.dim_strs))?;
                plan.spec.dim_strs = u2p(lappend(p2u(plan.spec.dim_strs), p2u(re))?);
            }
        }
        ok = true;
        Ok(())
    })();
    ok
}

impl From<&CScopeDimFilter> for DimFilterPack {
    fn from(f: &CScopeDimFilter) -> Self {
        Self {
            dim: f.dim,
            op: f.op,
            neg: f.neg,
            str_idx: f.str_idx,
            ival: f.ival,
            funcid: f.funcid,
            collid: f.collid,
        }
    }
}

impl From<&CScopeDimGroup> for DimGroupPack {
    fn from(g: &CScopeDimGroup) -> Self {
        Self {
            dim: g.dim,
            ty: g.r#type,
            coll: g.coll,
            join: g.join,
            attr: g.attr,
        }
    }
}

impl From<&CScopeDimJoin> for DimJoinPack {
    fn from(j: &CScopeDimJoin) -> Self {
        Self {
            dim: j.dim,
            nout: j.nout,
            nfilters: j.nfilters,
            left: j.left,
            check_dup: j.check_dup,
        }
    }
}

unsafe fn map_opt_vec<S, T>(p: *const S, n: c_int) -> Vec<T>
where
    for<'a> &'a S: Into<T>,
{
    unsafe { opt_slice(p, n.max(0) as usize) }
        .iter()
        .map(Into::into)
        .collect()
}

/// Direct C-ABI export of `sift_agg_scope_dim_pack` (`src/agg/star/ffi.h`).
///
/// # Safety
/// `s` must be a valid readable `CScopeSpec`.
pub unsafe extern "C" fn sift_agg_scope_dim_pack(s: *const CScopeSpec) -> *mut c_void {
    unsafe {
        scope_pg_call(ptr::null_mut(), || {
            let Some(spec) = s.as_ref() else {
                return Ok(ptr::null_mut());
            };
            let fs: Vec<DimFilterPack> = map_opt_vec(spec.dim_filters, spec.ndim_filters);
            let gs: Vec<DimGroupPack> = map_opt_vec(spec.dim_groups, spec.ngroup_dims);
            let js: Vec<DimJoinPack> = map_opt_vec(spec.dim_joins, spec.ndim_joins);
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
            let mut ints_list = 0u64;
            for v in pack_dims(&hdr, &fs, &gs, &js) {
                ints_list = lappend_int(ints_list, v)?;
            }
            let l1 = lappend(0, ints_list)?;
            Ok(u2p(lappend(
                lappend(l1, p2u(spec.dim_strs))?,
                p2u(spec.join_filter_refs),
            )?))
        })
    }
}

/// Direct C-ABI export of `sift_agg_scope_dim_unpack` (`src/agg/star/ffi.h`).
///
/// # Safety
/// `packed` must be null or a valid PG `List*`; `s` must be a valid writable `CScopeSpec`.
pub unsafe extern "C" fn sift_agg_scope_dim_unpack(packed: *const c_void, s: *mut CScopeSpec) {
    unsafe {
        scope_pg_call((), || {
            let Some(spec) = s.as_mut() else {
                return Ok(());
            };
            spec.group_dim = -1;
            spec.use_rollup = -1;
            if packed.is_null() {
                return Ok(());
            }
            let ints_list = list_nth(p2u(packed), 0)?;
            spec.dim_strs = u2p(list_nth(p2u(packed), 1)?);
            spec.join_filter_refs = u2p(list_nth(p2u(packed), 2)?);
            let n = list_len(ints_list)?.max(0) as usize;
            let mut buf = Vec::with_capacity(n);
            for i in 0..n {
                buf.push(list_nth_int(ints_list, i as c_int)?);
            }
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
            });
            spec.dim_groups = pg_palloc_map(&gs, |src| CScopeDimGroup {
                expr: ptr::null_mut(),
                dim: src.dim,
                r#type: src.ty,
                coll: src.coll,
                join: src.join,
                attr: src.attr,
            });
            spec.dim_joins = pg_palloc_map(&js, |src| CScopeDimJoin {
                dim: src.dim,
                nout: src.nout,
                nfilters: src.nfilters,
                left: src.left,
                check_dup: src.check_dup,
                out_exprs: ptr::null_mut(),
                filter_exprs: ptr::null_mut(),
            });
            Ok(())
        });
    }
}

pub unsafe fn sift_agg_scope_compile_dim_filter(
    p: *mut CScopePlan,
    filter: *const c_void,
    fclause_out: *mut c_int,
) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let (Some(plan), Some(fc_slot)) = (unsafe { p.as_mut() }, unsafe { fclause_out.as_mut() })
        else {
            return Ok(());
        };
        if plan.ndim_rels > 0
            && unsafe { sift_agg_scope_compile_dim_join_filter(p, filter, fclause_out) }
        {
            ok = true;
            return Ok(());
        }
        let Some(pred) = dim_extract_pred(p, filter, false)? else {
            return Ok(());
        };
        let Some(pk) = parse_pred_kind(pred.kind) else {
            return Ok(());
        };
        let s_opt = if pred.sval.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(pred.sval) }.to_str().ok()
        };
        let Some(res) = compile_dim_filter_pred(pk, pred.dim, pred.neg, pred.ival, s_opt) else {
            return Ok(());
        };
        plan.spec.dim_mask |= res.dim_bit;
        if let Some(need_s) = res.need_str {
            let sidx = add_dim_str(p, &need_s)?;
            *fc_slot = make_dim_fclause(res.tag, res.dim, res.neg, sidx);
        } else {
            *fc_slot = res.fclause;
        }
        ok = true;
        Ok(())
    })();
    ok
}

pub unsafe fn sift_agg_scope_compile_dim_qual(p: *mut CScopePlan, clause: *mut c_void) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        if tag(p2u(clause))? == 5 {
            ok = unsafe { sift_agg_scope_compile_dim_set(p.cast(), clause) };
            return Ok(());
        }
        let Some(pred) = dim_extract_pred(p, clause, true)? else {
            return Ok(());
        };
        let Some(pk) = parse_pred_kind(pred.kind) else {
            return Ok(());
        };
        let Some(r) = compile_dim_qual_pred(pk, pred.dim, pred.neg, pred.ival, pred.bit) else {
            return Ok(());
        };
        let str_idx = if r.need_str && !pred.sval.is_null() {
            let s = unsafe { crate::guard::cstr_or_empty(pred.sval) };
            add_dim_str(p, s)?
        } else {
            0
        };
        let flt = CScopeDimFilter {
            dim: r.dim,
            op: r.op,
            neg: r.neg,
            ival: r.ival,
            str_idx,
            funcid: 0,
            collid: 0,
        };
        ok = unsafe { sift_agg_scope_add_dim_filter(p, flt) };
        Ok(())
    })();
    ok
}

pub unsafe fn sift_agg_scope_compile_dim_group(p: *mut CScopePlan, g: *mut c_void) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let ng = plan.spec.ngroup_dims.max(0) as usize;
        let dgs = unsafe { opt_slice(plan.spec.dim_groups, ng) };
        for dg in dgs {
            if dg.join < 0 && expr_eq(p2u(dg.expr), p2u(g))? {
                ok = true;
                return Ok(());
            }
        }
        if !expr_hashable_det(p2u(g))? {
            return Ok(());
        }
        let mut kind = 0u8;
        let mut d = scalar_dim(p, g, &mut kind)?;
        let (dmask, derived) = if d < 0 {
            let mut dm = 0u32;
            if !derived_dim_match(p, g, &mut d, &mut dm)? {
                return Ok(());
            }
            (dm, true)
        } else {
            (1u32 << (d as u32), false)
        };
        let slot = unsafe { sift_agg_scope_add_dim_group(p) };
        let (ty, _, coll) = expr_type_mod_coll(p2u(g))?;
        plan.spec.ngroup_key_dims += 1;
        let dst = unsafe { opt_slice_mut(plan.spec.dim_groups, (slot + 1) as usize) };
        dst[slot as usize] = CScopeDimGroup {
            expr: g,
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
            plan.dim_group_expr = g;
        }
        ok = true;
        Ok(())
    })();
    ok
}

pub unsafe fn sift_agg_scope_dim_join_paths(p: *mut CScopePlan) -> *mut c_void {
    let mut paths = 0u64;
    let _: Result<(), sift_host::SiftError> = (|| {
        let Some(plan) = (unsafe { p.as_ref() }) else {
            return Ok(());
        };
        for k in 0..plan.ndim_rels {
            let path = dim_build_join_path(p, k)?;
            paths = lappend(paths, p2u(path))?;
        }
        Ok(())
    })();
    u2p(paths)
}
