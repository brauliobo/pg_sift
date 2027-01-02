use crate::hooks::{
    agg_class_of_oid, sift_agg_two_fact_probe, sift_rs_two_is_mapped_pres_rcol, sift_rs_two_mapping_entity_dim,
};
use crate::ile::host_spec::xdim_key_col_impl as xdim_key_col;
use crate::pg::{NodeOpt, planner_node, required_node};
use crate::plan::abi::unnest::{
    AND_EXPR, CSiftTwoExtPlan, F_TEXTEQ, INDEX_VAR, IS_FALSE, IS_NOT_NULL, IS_NULL, IS_TRUE, NOT_EXPR,
    SAGG_J_LEFT_EQUI, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SIFT_AGG_PGX_RELID;
use crate::plan::fuse::exec_safety::lookup_skip_unsafe;
use crate::plan::host::unnest::ops::{set_op_lhs, set_saop_lhs};
use crate::plan::pb::card::const_array_len_rs;
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use crate::plan::unnest::PlanResult;
pub use crate::plan::unnest::cells::two_bind::{elem_single_eq_slot_inner, jexpr_injective_dim_pay_inner};
use crate::plan::unnest::host::{
    TAG_BOOLEANTEST, TAG_BOOLEXPR, TAG_CASEEXPR, TAG_CONST, TAG_NULLTEST, TAG_OPEXPR, TAG_SAOP, TAG_VAR,
    contain_volatile, expr_collation, get_opcode, lappend, list_first, list_len, list_nth, list_ptrs, make_var,
    mcxt_alloc, node_inspect, pg_copy, strip_relabel,
};
use crate::plan::unnest::host_plan::agg_node_may_raise;
use core::ffi::c_int;

use sift_abi::pg::TEXTOID;
use sift_abi::{PgList, PgNode};
use sift_agg_exec::unnest::dead::{
    TwoFilterDimMeta, classify_two_filter_dims, find_dead_left_dim, find_unused_left_dim,
};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
fn strip_bool_is_true<'un>(n: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    let mut cur = strip_relabel(n)?.as_ptr();
    while !cur.is_null() {
        let ni = node_inspect(unsafe { PgRef::from_raw(cur.cast()) })?;
        if ni.tag == TAG_BOOLEANTEST && ni.i32s[0] == IS_TRUE {
            cur = strip_relabel(ni.child(0))?.as_ptr();
        } else {
            break;
        }
    }
    Ok(unsafe { PgRef::from_raw(cur.cast()) })
}
unsafe fn expr_true_when_mapped(n: NodeOpt<'_>, x: &CSiftAggExt, mapped_rcol_io: &mut c_int) -> PlanResult<bool> {
    let s = strip_bool_is_true(n)?;
    if s.is_none() {
        return Ok(false);
    }
    let ni = node_inspect(s)?;
    if ni.tag == TAG_VAR {
        if ni.i32s[0] as u32 != SIFT_AGG_PGX_RELID
            || ni.i32s[2] != 0
            || ni.i32s[1] < 1
            || ni.i32s[1] > x.nrcol
            || !{ sift_rs_two_is_mapped_pres_rcol(x, ni.i32s[1] - 1) }
        {
            return Ok(false);
        }
        if *mapped_rcol_io >= 0 && *mapped_rcol_io != ni.i32s[1] - 1 {
            return Ok(false);
        }
        *mapped_rcol_io = ni.i32s[1] - 1;
        return Ok(true);
    }
    if ni.tag == TAG_BOOLEXPR && ni.i32s[0] == AND_EXPR {
        let args = list_ptrs(ni.ptrs[0].cast());
        let alen = args.len();
        for arg in args {
            if !unsafe { expr_true_when_mapped(PgRef::from_raw(arg.cast()), x, mapped_rcol_io)? } {
                return Ok(false);
            }
        }
        return Ok(alen > 0);
    }
    Ok(false)
}
unsafe fn expr_false_when_mapped(
    n: NodeOpt<'_>,
    x: &CSiftAggExt,
    mapped_rcol_io: &mut c_int,
    exact: bool,
) -> PlanResult<bool> {
    unsafe {
        let s = strip_bool_is_true(n)?;
        if s.is_none() {
            return Ok(false);
        }
        let ni = node_inspect(s)?;
        if ni.tag == TAG_BOOLEXPR && ni.i32s[0] == NOT_EXPR && list_len(ni.child(0))? > 0 {
            return expr_true_when_mapped(list_first(ni.child(0))?, x, mapped_rcol_io);
        }
        if ni.tag == TAG_BOOLEANTEST && ni.i32s[0] == IS_FALSE {
            return expr_true_when_mapped(ni.child(0), x, mapped_rcol_io);
        }
        if !exact && ni.tag == TAG_BOOLEXPR && ni.i32s[0] == AND_EXPR {
            if agg_node_may_raise(planner_node(&s.as_ptr().cast()))? || contain_volatile(s)? {
                return Ok(false);
            }
            for item in list_ptrs(ni.ptrs[0].cast()) {
                if expr_false_when_mapped(PgRef::from_raw(item.cast()), x, mapped_rcol_io, false)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
fn direct_col<'a>(x: &'a CSiftAggExt, expr: NodeOpt<'_>) -> PlanResult<Option<&'a CSiftAggCol>> {
    let vn = node_inspect(strip_relabel(expr)?)?;
    if vn.tag != TAG_VAR
        || vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID
        || vn.i32s[2] != 0
        || vn.i32s[1] < 1
        || vn.i32s[1] > x.nrcol
    {
        return Ok(None);
    }
    let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
    if rc.derive != 0 { Ok(None) } else { Ok(Some(rc)) }
}
unsafe fn gated_key<'un>(
    expr: NodeOpt<'un>,
    x: &CSiftAggExt,
    mapped_rcol: &mut c_int,
    exact: bool,
) -> PlanResult<NodeOpt<'un>> {
    let ce = node_inspect(strip_relabel(expr)?)?;
    if ce.tag != TAG_CASEEXPR || !ce.ptrs[0].is_null() || list_len(ce.child(1))? != 1 {
        return Ok(None);
    }
    let def = node_inspect(strip_relabel(ce.child(2))?)?;
    if def.tag != TAG_CONST || def.i32s[2] == 0 {
        return Ok(None);
    }
    let w = node_inspect(list_first(ce.child(1))?)?;
    if unsafe { expr_false_when_mapped(w.child(0), x, mapped_rcol, exact)? } {
        Ok(unsafe { PgRef::from_raw(w.ptrs[1].cast()) })
    } else {
        Ok(None)
    }
}
fn dead_left_ok(x: &CSiftAggExt, d: usize, mapped_rcol_io: &mut c_int) -> PlanResult<bool> {
    let xd = &x.dim[d];
    if xd.mode != SAGG_J_LEFT_EQUI || xd.nkeys < 1 {
        return Ok(false);
    }
    if agg_node_may_raise(planner_node(&x.on[d].cast()))?
        || contain_volatile(unsafe { PgRef::from_raw(x.on[d].cast_const().cast()) })?
    {
        return Ok(false);
    }
    let klen = list_len(unsafe { PgRef::from_raw(x.kexpr.cast()) })?;
    for k in 0..xd.nkeys as usize {
        if xd.kx[k] > 0 && xd.kx[k] <= klen {
            let ke = list_nth(unsafe { PgRef::from_raw(x.kexpr.cast()) }, xd.kx[k] - 1)?.as_ptr();
            if agg_node_may_raise(planner_node(&ke.cast()))? || contain_volatile(unsafe { PgRef::from_raw(ke) })? {
                return Ok(false);
            }
        }
    }
    for item in list_ptrs(x.on[d].cast()) {
        if unsafe { expr_false_when_mapped(PgRef::from_raw(item.cast()), x, mapped_rcol_io, false)? } {
            return Ok(true);
        }
    }
    for k in 0..xd.nkeys as usize {
        if ((xd.null_safe >> k) & 1) == 0 && xd.kx[k] > 0 && xd.kx[k] <= klen {
            let ke = list_nth(unsafe { PgRef::from_raw(x.kexpr.cast()) }, xd.kx[k] - 1)?.as_ptr();
            if !unsafe { gated_key(PgRef::from_raw(ke.cast()), x, mapped_rcol_io, false)?.as_ptr() }.is_null() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(crate) fn two_dead_left_dim_impl(x: Option<&CSiftAggExt>) -> PlanResult<c_int> {
    let Some(x) = x else { return Ok(-1) };
    if !x.unnest {
        return Ok(-1);
    }
    let nd = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
    let mut ok_mask = 0u32;
    let mut guards = [0u32; SIFT_STAR_MAX_DIMS];
    for d in 0..nd {
        let mut mapped_rcol = -1;
        guards[d] = x.dim[d].guard_dims;
        if dead_left_ok(x, d, &mut mapped_rcol)? && mapped_rcol >= 0 {
            ok_mask |= 1u32 << (d as u32);
        }
    }
    Ok(find_dead_left_dim(nd, ok_mask, &guards[..nd]))
}
pub unsafe extern "C" fn sift_agg_two_dead_left_dim(x_ptr: *const CSiftAggExt) -> c_int {
    // SAFETY: C caller passes null or a live `CSiftAggExt`.
    pg_call_ret(-1, || two_dead_left_dim_impl(unsafe { x_ptr.as_ref() }))
}
pub extern "C" fn sift_two_unused_left_dim(
    x_ptr: Option<PgRef<'_, CSiftAggExt>>,
    states: Option<PgRef<'_, PgList>>,
) -> c_int {
    let Some(x_ptr) = x_ptr else { return -1 };
    let (x_ptr, states) = (x_ptr.as_ptr().cast_const(), states.as_ptr().cast_const());
    pg_call_ret(-1, || unsafe {
        let x = &*x_ptr;
        let nd = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
        let mut elig = 0u32;
        let mut guards = [0u32; SIFT_STAR_MAX_DIMS];
        for (d, state) in list_ptrs(states.cast()).take(nd).enumerate() {
            let xd = &x.dim[d];
            guards[d] = xd.guard_dims;
            if xd.at_most_one
                && xd.npay == 0
                && x.on[d].is_null()
                && !lookup_skip_unsafe(crate::pg::borrow_node(state), xd.probed, None)?
            {
                elig |= 1u32 << (d as u32);
            }
        }
        Ok(find_unused_left_dim(x.key_raises, nd, &guards[..nd], elig))
    })
}
pub fn classify_mapping_dim_inner(ext: &mut CSiftTwoExtPlan, key_lookup_dims: u32) {
    if ext.mapping_entity_dim < 0 && key_lookup_dims == 0 && ext.lookup_dims.count_ones() == 1 {
        ext.mapping_entity_dim = unsafe {
            sift_rs_two_mapping_entity_dim(ext.dead_lookup.key_mask, ext.dead_lookup.key.as_ptr(), ext.lookup_dims)
        };
        if ext.mapping_entity_dim >= 0 {
            ext.lookup_dims = 0;
        }
    }
}
pub extern "C" fn sift_agg_two_classify_mapping_dim(ext: Option<PgRef<'_, CSiftTwoExtPlan>>, key_lookup_dims: u32) {
    if let Some(ext) = ext {
        unsafe { classify_mapping_dim_inner(&mut *ext.as_ptr(), key_lookup_dims) };
    }
}
unsafe fn mapped_elem<'un, 'a>(
    x: &'a CSiftAggExt,
    mapped_rcol: c_int,
    expr: NodeOpt<'un>,
    other: &mut NodeOpt<'un>,
    exact: bool,
) -> PlanResult<Option<&'a CSiftAggCol>> {
    let ce = node_inspect(strip_relabel(expr)?)?;
    if ce.tag != TAG_CASEEXPR || !ce.ptrs[0].is_null() || list_len(ce.child(1))? != 1 {
        return Ok(None);
    }
    let w = node_inspect(list_first(ce.child(1))?)?;
    let mut mr1 = mapped_rcol;
    let mut mr2 = mapped_rcol;
    let branch = if unsafe { expr_true_when_mapped(w.child(0), x, &mut mr1)? } {
        *other = unsafe { PgRef::from_raw(ce.ptrs[2].cast()) };
        w.ptrs[1]
    } else if unsafe { expr_false_when_mapped(w.child(0), x, &mut mr2, exact)? } {
        *other = unsafe { PgRef::from_raw(w.ptrs[1].cast()) };
        ce.ptrs[2]
    } else {
        return Ok(None);
    };
    let col = direct_col(x, unsafe { PgRef::from_raw(branch.cast()) })?;
    Ok(col.filter(|c| c.src == SAGG_SRC_ELEM))
}
pub unsafe fn dead_jexpr_elem_inner(
    x_ptr: &CSiftAggExt,
    mapped_rcol: c_int,
    expr: NodeOpt<'_>,
) -> PlanResult<Option<c_int>> {
    let mut other = None;
    Ok(unsafe { mapped_elem(x_ptr, mapped_rcol, expr, &mut other, false)? }.map(|col| col.slot))
}
pub fn coll_det(collid: u32) -> PlanResult<bool> {
    if collid == 0 {
        return Ok(true);
    }
    Ok(crate::plan::host::pg::deterministic(collid)? != 0)
}
fn resid_arg<'un>(q_raw: NodeOpt<'un>) -> PlanResult<NodeOpt<'un>> {
    let q = strip_relabel(q_raw)?;
    let qn = node_inspect(q)?;
    if qn.tag == TAG_NULLTEST && qn.i32s[1] == 0 && (qn.i32s[0] == IS_NOT_NULL || qn.i32s[0] == IS_NULL) {
        return Ok(unsafe { PgRef::from_raw(qn.ptrs[0].cast()) });
    }
    if qn.tag == TAG_OPEXPR
        && list_len(qn.child(0))? == 2
        && get_opcode(qn.u32s[0])? == F_TEXTEQ
        && qn.u32s[3] != 0
        && coll_det(qn.u32s[3])?
        && node_inspect(list_nth(qn.child(0), 1)?)?.tag == TAG_CONST
    {
        return list_first(unsafe { PgRef::from_raw(qn.ptrs[0].cast()) });
    }
    if qn.tag == TAG_SAOP
        && qn.i32s[0] != 0
        && list_len(qn.child(0))? == 2
        && get_opcode(qn.u32s[0])? == F_TEXTEQ
        && qn.u32s[2] != 0
        && coll_det(qn.u32s[2])?
        && node_inspect(list_nth(qn.child(0), 1)?)?.tag == TAG_CONST
    {
        return list_first(unsafe { PgRef::from_raw(qn.ptrs[0].cast()) });
    }
    Ok(None)
}
fn build_dead_lookup(x: &CSiftAggExt, d: c_int, mut mapped_rcol: c_int, ext: &mut CSiftTwoExtPlan) -> PlanResult<()> {
    unsafe {
        let njexpr = list_len(PgRef::from_raw(x.jexpr.cast()))?;
        ext.dead_left_dim = d;
        ext.njexpr = njexpr;
        let out = &mut ext.dead_lookup;
        out.jexpr_dead_pay = mcxt_alloc(None, njexpr.max(1) as usize, false)?.as_ptr().cast();
        sift_pg_base::guard::opt_slice_mut(out.jexpr_dead_pay, njexpr.max(0) as usize).fill(-1);
        out.resid_dead_pay.fill(-1);
        if d < 0 || mapped_rcol < 0 {
            return Ok(());
        }
        for i_item in list_iter_ptr::<PgNode>((x.on[d as usize]).cast()) {
            if !expr_false_when_mapped(PgRef::from_raw(i_item.cast()), x, &mut mapped_rcol, true)? {
                return Ok(());
            }
        }
        let dim = &x.dim[d as usize];
        for k in 0..dim.nkeys as usize {
            if dim.kx[k] == 0 {
                out.key[k] = xdim_key_col(dim, k as usize)?;
                out.key_mask |= 1u32 << (k as u32);
                continue;
            }
            let expr = list_nth(PgRef::from_raw(x.kexpr.cast()), dim.kx[k] - 1)?.as_ptr();
            let mut mr = mapped_rcol;
            let key = gated_key(PgRef::from_raw(expr.cast()), x, &mut mr, true)?.as_ptr();
            if let Some(col) = direct_col(x, PgRef::from_raw(if !key.is_null() { key.cast() } else { expr.cast() }))? {
                out.key[k] = *col;
                out.key_mask |= 1u32 << (k as u32);
            }
        }
        for (s, expr) in list_ptrs(x.jexpr.cast()).take(njexpr.max(0) as usize).enumerate() {
            let mut other = None;
            if mapped_elem(x, mapped_rcol, PgRef::from_raw(expr.cast()), &mut other, true)?.is_none() {
                continue;
            }
            if let Some(col) = direct_col(x, PgRef::from_raw(other.as_ptr().cast()))?
                && col.src == SAGG_SRC_DIM
                && col.dim == d
            {
                crate::guard::opt_slice_mut(out.jexpr_dead_pay, njexpr as usize)[s] = col.slot as i8;
            }
        }
        for q in list_ptrs(x.resid.cast()) {
            let expr = resid_arg(PgRef::from_raw(q.cast()))?.as_ptr();
            let mut other = None;
            let raw_opt = mapped_elem(x, mapped_rcol, PgRef::from_raw(expr.cast()), &mut other, true)?;
            let mapped_opt =
                if raw_opt.is_some() { direct_col(x, PgRef::from_raw(other.as_ptr().cast()))? } else { None };
            if let (Some(raw), Some(mapped)) = (raw_opt, mapped_opt)
                && mapped.src == SAGG_SRC_DIM
                && mapped.dim == d
            {
                let pay = &mut out.resid_dead_pay[raw.slot as usize];
                if *pay >= 0 && i32::from(*pay) != mapped.slot {
                    out.key_mask = 0;
                    return Ok(());
                }
                *pay = mapped.slot as i8;
            } else if let Some(raw) = direct_col(x, PgRef::from_raw(expr.cast()))? {
                out.raw_elem_cols |= 1u64 << (raw.slot as u32);
            } else {
                out.key_mask = 0;
                return Ok(());
            }
        }
        Ok(())
    }
}
fn dead_resid_ok(x: &CSiftAggExt, mapped_rcol: c_int, ext: &mut CSiftTwoExtPlan) -> PlanResult<bool> {
    for item in list_ptrs(x.resid.cast()) {
        let q = strip_relabel(unsafe { PgRef::from_raw(item.cast()) })?;
        let arg = resid_arg(q)?;
        if arg.is_none() {
            return Ok(false);
        }
        let qn = node_inspect(q)?;
        let slot = if let Some(slot) = unsafe { dead_jexpr_elem_inner(x, mapped_rcol, arg)? } {
            slot
        } else {
            let Some(col) = direct_col(x, arg)? else { return Ok(false) };
            if qn.tag != TAG_NULLTEST || col.src != SAGG_SRC_ELEM {
                return Ok(false);
            }
            col.slot
        };
        if qn.tag == TAG_NULLTEST {
            if qn.i32s[0] == IS_NOT_NULL {
                ext.mapped_notnull_elem_mask |= 1u64 << (slot as u32);
            } else {
                ext.mapped_null_elem_mask |= 1u64 << (slot as u32);
            }
        } else {
            let is_op = qn.tag == TAG_OPEXPR;
            let copy = pg_copy(q)?.as_ptr();
            let v =
                make_var(INDEX_VAR as u32, SIFT_AGG_ELEM_VATT + slot, TEXTOID, -1, expr_collation(arg)?, 0)?.as_ptr();
            if is_op {
                set_op_lhs(required_node(&copy)?, planner_node(&v.cast()))?;
            } else {
                set_saop_lhs(required_node(&copy)?, planner_node(&v.cast()))?;
            }
            ext.mapped_elem_quals = lappend(ext.mapped_elem_quals.cast(), copy)?.cast();
            ext.mapped_elem_where_cols |= 1u64 << (slot as u32);
            if !is_op && qn.i32s[0] != 0 {
                if const_array_len_rs(crate::pg::tagged(list_nth(qn.child(0), 1)?))? as i32 > 1 {
                    ext.mapped_elem_multi_in_cols |= 1u64 << (slot as u32);
                }
            }
        }
    }
    Ok(true)
}
pub unsafe fn filter_dims_ok_inner(
    inner: &CSiftAggSpec,
    unused_left_dim: c_int,
    ext: &mut CSiftTwoExtPlan,
    lookup_dims_out: &mut u32,
    dead_left_out: &mut c_int,
    mapped_rcol_out: &mut c_int,
) -> PlanResult<bool> {
    unsafe {
        let x = &*inner.ext;
        let route = inner.route.cast::<CSiftAggScopeRoute>();
        let nd = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
        let mut meta = [TwoFilterDimMeta {
            mode: 0,
            nkeys: 0,
            npay: 0,
            ftype0_cls: 0,
            fatt0: 0,
            first_row: false,
            probed: false,
            has_on: false,
            is_routed: false,
            is_dead_candidate: false,
            fact_probe_normal: false,
            fact_probe_repeated: false,
            _pad: 0,
        }; SIFT_STAR_MAX_DIMS];
        let mut found_dead = false;
        *dead_left_out = -1;
        *mapped_rcol_out = -1;
        for d in 0..nd {
            let xd = &x.dim[d];
            let dead_cand = !found_dead && (d as i32 == unused_left_dim || dead_left_ok(x, d, mapped_rcol_out)?);
            if dead_cand {
                found_dead = true;
            }
            meta[d] = TwoFilterDimMeta {
                mode: xd.mode,
                nkeys: xd.nkeys,
                npay: xd.npay,
                ftype0_cls: agg_class_of_oid(xd.ftype[0]),
                fatt0: xd.fatt[0],
                first_row: xd.first_row,
                probed: xd.probed,
                has_on: !x.on[d].is_null(),
                is_routed: !route.is_null() && (*route).joined && (*route).dim == d as i32,
                is_dead_candidate: dead_cand,
                fact_probe_normal: !dead_cand && sift_agg_two_fact_probe(xd, false),
                fact_probe_repeated: !dead_cand && sift_agg_two_fact_probe(xd, true),
                _pad: 0,
            };
        }
        let res = classify_two_filter_dims(&meta[..nd], unused_left_dim);
        if !res.ok {
            return Ok(false);
        }
        let (dl, mut lookup_dims) = (res.dead_left, res.lookup_dims);
        *dead_left_out = dl;
        if !x.resid.is_null() && (dl < 0 || *mapped_rcol_out < 0 || !dead_resid_ok(x, *mapped_rcol_out, ext)?) {
            return Ok(false);
        }
        build_dead_lookup(x, dl, *mapped_rcol_out, ext)?;
        if lookup_dims.count_ones() > 1 {
            ext.mapping_entity_dim =
                sift_rs_two_mapping_entity_dim(ext.dead_lookup.key_mask, ext.dead_lookup.key.as_ptr(), lookup_dims);
            if ext.mapping_entity_dim >= 0 {
                lookup_dims &= !(1u32 << (ext.mapping_entity_dim as u32));
            }
        }
        *lookup_dims_out = lookup_dims;
        Ok(true)
    }
}
/* ---- Dead lookup plan inspection & binding ---- */
pub unsafe fn sift_agg_two_dead_jexpr_elem(
    x: &CSiftAggExt,
    mapped_rcol: c_int,
    expr: NodeOpt<'_>,
    elem_slot_out: &mut c_int,
) -> bool {
    pg_call_ret(false, || unsafe {
        let Some(slot) = dead_jexpr_elem_inner(x, mapped_rcol, expr)? else { return Ok(false) };
        *elem_slot_out = slot;
        Ok(true)
    })
}
pub unsafe fn sift_agg_two_filter_dims_ok(
    inner: &CSiftAggSpec,
    unused_left_dim: c_int,
    ext: &mut CSiftTwoExtPlan,
    lookup_dims_out: &mut u32,
    dead_left_out: &mut c_int,
    mapped_rcol_out: &mut c_int,
) -> bool {
    pg_call_ret(false, || unsafe {
        filter_dims_ok_inner(inner, unused_left_dim, ext, lookup_dims_out, dead_left_out, mapped_rcol_out)
    })
}
