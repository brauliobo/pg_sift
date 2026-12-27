//! Rust port of `src/host_pg/agg_plan_unnest_cells_two_dead.c`.
//!
//! Dead-LEFT JOIN mapped-granule recognition, dead lookup plan binding,
//! injective `jsonb_build_object` detection, and single-equality elem slots.

use crate::plan::unnest::host::requests;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::TEXTOID;
use sift_agg_exec::unnest::dead::TwoFilterDimMeta;
use sift_agg_exec::unnest::dead::classify_two_filter_dims;
use sift_agg_exec::unnest::dead::find_dead_left_dim;
use sift_agg_exec::unnest::dead::find_unused_left_dim;
use sift_host::SiftError;

use crate::hooks::agg_class_of_oid;
use crate::hooks::sift_agg_two_fact_probe;
use crate::hooks::{sift_rs_two_is_mapped_pres_rcol, sift_rs_two_mapping_entity_dim};
use crate::plan::abi::unnest::{
    AND_EXPR, CSiftTwoExtPlan, F_TEXTEQ, INDEX_VAR, IS_FALSE, IS_NOT_NULL, IS_NULL, IS_TRUE,
    NOT_EXPR, SAGG_J_LEFT_EQUI, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SIFT_AGG_PGX_RELID;
use crate::plan::scope::route_cache::CSiftAggScopeRoute;
use crate::plan::unnest::host::{
    UNNEST_TAG_BOOLEANTEST as TAG_BOOLEANTEST, UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR,
    UNNEST_TAG_CASEEXPR as TAG_CASEEXPR, UNNEST_TAG_CONST as TAG_CONST,
    UNNEST_TAG_NULLTEST as TAG_NULLTEST, UNNEST_TAG_OPEXPR as TAG_OPEXPR,
    UNNEST_TAG_SAOP as TAG_SAOP, UNNEST_TAG_VAR as TAG_VAR, ast_set_lhs, contain_volatile,
    expr_collation, get_opcode, lappend, list_len, list_nth, make_var, mcxt_alloc, node_inspect,
    pg_copy, strip_relabel_const,
};
use crate::plan::unnest::host_plan::{agg_node_may_raise, safety_flag, xdim_key_col};
use sift_pg_agg_abi::agg::{CSiftAggExt, CSiftAggSpec, SIFT_STAR_MAX_DIMS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

pub use crate::plan::unnest::cells::two_bind::{
    elem_single_eq_slot_inner, jexpr_injective_dim_pay_inner,
};
fn strip_bool_is_true(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut cur = strip_relabel_const(n)?;
    while !cur.is_null() {
        let ni = node_inspect(cur)?;
        if ni.tag == TAG_BOOLEANTEST && ni.i32s[0] == IS_TRUE {
            cur = strip_relabel_const(ni.ptrs[0])?;
        } else {
            break;
        }
    }
    Ok(cur)
}

unsafe fn expr_true_when_mapped(
    n: *const c_void,
    x: &CSiftAggExt,
    mapped_rcol_io: &mut c_int,
) -> Result<bool, SiftError> {
    let s = strip_bool_is_true(n)?;
    if s.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(s)?;
    if ni.tag == TAG_VAR {
        if ni.i32s[0] as u32 != SIFT_AGG_PGX_RELID
            || ni.i32s[2] != 0
            || ni.i32s[1] < 1
            || ni.i32s[1] > x.nrcol
            // SAFETY: `x` is valid.
            || !unsafe { sift_rs_two_is_mapped_pres_rcol(x, ni.i32s[1] - 1) }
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
        let alen = list_len(ni.ptrs[0])?;
        for i in 0..alen {
            // SAFETY: valid `x`.
            if !unsafe { expr_true_when_mapped(list_nth(ni.ptrs[0], i)?, x, mapped_rcol_io)? } {
                return Ok(false);
            }
        }
        return Ok(alen > 0);
    }
    Ok(false)
}

unsafe fn expr_false_when_mapped(
    n: *const c_void,
    x: &CSiftAggExt,
    mapped_rcol_io: &mut c_int,
    exact: bool,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = strip_bool_is_true(n)?;
        if s.is_null() {
            return Ok(false);
        }
        let ni = node_inspect(s)?;
        if ni.tag == TAG_BOOLEXPR && ni.i32s[0] == NOT_EXPR && list_len(ni.ptrs[0])? > 0 {
            return expr_true_when_mapped(list_nth(ni.ptrs[0], 0)?, x, mapped_rcol_io);
        }
        if ni.tag == TAG_BOOLEANTEST && ni.i32s[0] == IS_FALSE {
            return expr_true_when_mapped(ni.ptrs[0], x, mapped_rcol_io);
        }
        if !exact && ni.tag == TAG_BOOLEXPR && ni.i32s[0] == AND_EXPR {
            if agg_node_may_raise(s)? || contain_volatile(s)? {
                return Ok(false);
            }
            for i in 0..list_len(ni.ptrs[0])? {
                if expr_false_when_mapped(list_nth(ni.ptrs[0], i)?, x, mapped_rcol_io, false)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

fn direct_col<'a>(
    x: &'a CSiftAggExt,
    expr: *const c_void,
) -> Result<Option<&'a CSiftAggCol>, SiftError> {
    let vn = node_inspect(strip_relabel_const(expr)?)?;
    if vn.tag != TAG_VAR
        || vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID
        || vn.i32s[2] != 0
        || vn.i32s[1] < 1
        || vn.i32s[1] > x.nrcol
    {
        return Ok(None);
    }
    let rc = &x.rcol[(vn.i32s[1] - 1) as usize];
    if rc.derive != 0 {
        Ok(None)
    } else {
        Ok(Some(rc))
    }
}

unsafe fn gated_key(
    expr: *const c_void,
    x: &CSiftAggExt,
    mapped_rcol: &mut c_int,
    exact: bool,
) -> Result<*mut c_void, SiftError> {
    let ce = node_inspect(strip_relabel_const(expr)?)?;
    if ce.tag != TAG_CASEEXPR || !ce.ptrs[0].is_null() || list_len(ce.ptrs[1])? != 1 {
        return Ok(ptr::null_mut());
    }
    let def = node_inspect(strip_relabel_const(ce.ptrs[2])?)?;
    if def.tag != TAG_CONST || def.i32s[2] == 0 {
        return Ok(ptr::null_mut());
    }
    let w = node_inspect(list_nth(ce.ptrs[1], 0)?)?;
    // SAFETY: valid `x`.
    if unsafe { expr_false_when_mapped(w.ptrs[0], x, mapped_rcol, exact)? } {
        Ok(w.ptrs[1])
    } else {
        Ok(ptr::null_mut())
    }
}

fn dead_left_ok(x: &CSiftAggExt, d: usize, mapped_rcol_io: &mut c_int) -> Result<bool, SiftError> {
    let xd = &x.dim[d];
    if xd.mode != SAGG_J_LEFT_EQUI || xd.nkeys < 1 {
        return Ok(false);
    }
    if agg_node_may_raise(x.on[d])? || contain_volatile(x.on[d])? {
        return Ok(false);
    }
    let klen = list_len(x.kexpr)?;
    for k in 0..xd.nkeys as usize {
        if xd.kx[k] > 0 && xd.kx[k] <= klen {
            let ke = list_nth(x.kexpr, xd.kx[k] - 1)?;
            if agg_node_may_raise(ke)? || contain_volatile(ke)? {
                return Ok(false);
            }
        }
    }
    for i in 0..list_len(x.on[d])? {
        // SAFETY: valid `x`.
        if unsafe { expr_false_when_mapped(list_nth(x.on[d], i)?, x, mapped_rcol_io, false)? } {
            return Ok(true);
        }
    }
    for k in 0..xd.nkeys as usize {
        if ((xd.null_safe >> k) & 1) == 0 && xd.kx[k] > 0 && xd.kx[k] <= klen {
            let ke = list_nth(x.kexpr, xd.kx[k] - 1)?;
            // SAFETY: valid `x`.
            if !unsafe { gated_key(ke, x, mapped_rcol_io, false)? }.is_null() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Exported C-ABI replacement for `sift_agg_two_dead_left_dim`.
///
/// # Safety
/// `x` may be null or a valid `SiftAggExt`.
pub unsafe extern "C" fn sift_agg_two_dead_left_dim(x_ptr: *const CSiftAggExt) -> c_int {
    pg_call_ret(-1, || {
        if x_ptr.is_null() {
            return Ok(-1);
        }
        // SAFETY: `x_ptr` is valid.
        unsafe {
            let x = &*x_ptr;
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
    })
}

/// Exported C-ABI replacement for `sift_two_unused_left_dim`.
///
/// # Safety
/// `x` and `states` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_unused_left_dim(
    x_ptr: *const CSiftAggExt,
    states: *const c_void,
) -> c_int {
    pg_call_ret(-1, || {
        // SAFETY: `x_ptr` is valid.
        unsafe {
            let x = &*x_ptr;
            let nd = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
            let mut elig = 0u32;
            let mut guards = [0u32; SIFT_STAR_MAX_DIMS];
            for d in 0..nd {
                let xd = &x.dim[d];
                guards[d] = xd.guard_dims;
                if xd.at_most_one
                    && xd.npay == 0
                    && x.on[d].is_null()
                    && !safety_flag(
                        14,
                        list_nth(states, d as i32)?,
                        ptr::null(),
                        i32::from(xd.probed),
                    )?
                {
                    elig |= 1u32 << (d as u32);
                }
            }
            Ok(find_unused_left_dim(x.key_raises, nd, &guards[..nd], elig))
        }
    })
}

pub fn classify_mapping_dim_inner(ext: &mut CSiftTwoExtPlan, key_lookup_dims: u32) {
    if ext.mapping_entity_dim < 0 && key_lookup_dims == 0 && ext.lookup_dims.count_ones() == 1 {
        // SAFETY: `ext.dead_lookup.key` is valid for `SIFT_STAR_MAX_KEYS`.
        ext.mapping_entity_dim = unsafe {
            sift_rs_two_mapping_entity_dim(
                ext.dead_lookup.key_mask,
                ext.dead_lookup.key.as_ptr(),
                ext.lookup_dims,
            )
        };
        if ext.mapping_entity_dim >= 0 {
            ext.lookup_dims = 0;
        }
    }
}

/// Exported C-ABI replacement for `sift_agg_two_classify_mapping_dim`.
///
/// # Safety
/// `ext` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_two_classify_mapping_dim(
    ext: *mut CSiftTwoExtPlan,
    key_lookup_dims: u32,
) {
    // SAFETY: `ext` is valid.
    unsafe { classify_mapping_dim_inner(&mut *ext, key_lookup_dims) };
}

unsafe fn mapped_elem<'a>(
    x: &'a CSiftAggExt,
    mapped_rcol: c_int,
    expr: *const c_void,
    other: &mut *mut c_void,
    exact: bool,
) -> Result<Option<&'a CSiftAggCol>, SiftError> {
    let ce = node_inspect(strip_relabel_const(expr)?)?;
    if ce.tag != TAG_CASEEXPR || !ce.ptrs[0].is_null() || list_len(ce.ptrs[1])? != 1 {
        return Ok(None);
    }
    let w = node_inspect(list_nth(ce.ptrs[1], 0)?)?;
    let mut mr1 = mapped_rcol;
    let mut mr2 = mapped_rcol;
    // SAFETY: valid `x`.
    let branch = if unsafe { expr_true_when_mapped(w.ptrs[0], x, &mut mr1)? } {
        *other = ce.ptrs[2];
        w.ptrs[1]
    } else if unsafe { expr_false_when_mapped(w.ptrs[0], x, &mut mr2, exact)? } {
        *other = w.ptrs[1];
        ce.ptrs[2]
    } else {
        return Ok(None);
    };
    let col = direct_col(x, branch)?;
    Ok(col.filter(|c| c.src == SAGG_SRC_ELEM))
}

pub unsafe fn dead_jexpr_elem_inner(
    x_ptr: *const CSiftAggExt,
    mapped_rcol: c_int,
    expr: *const c_void,
    elem_slot_out: &mut c_int,
) -> Result<bool, SiftError> {
    let mut other = ptr::null_mut();
    // SAFETY: `x_ptr` is valid.
    let Some(col) = (unsafe { mapped_elem(&*x_ptr, mapped_rcol, expr, &mut other, false)? }) else {
        return Ok(false);
    };
    *elem_slot_out = col.slot;
    Ok(true)
}

/// Exported C-ABI replacement for `sift_agg_two_dead_jexpr_elem`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/cells_two.h`.
pub unsafe fn sift_agg_two_dead_jexpr_elem(
    x: *const CSiftAggExt,
    mapped_rcol: c_int,
    expr: *const c_void,
    elem_slot_out: *mut c_int,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { dead_jexpr_elem_inner(x, mapped_rcol, expr, &mut *elem_slot_out) }
    })
}

pub fn coll_det(collid: u32) -> Result<bool, SiftError> {
    if collid == 0 {
        return Ok(true);
    }
    let mut r = requests::Deterministic::default();
    r.u32s[0] = collid;
    Ok(r.execute()?.u64s[0] != 0)
}

fn resid_arg(q_raw: *const c_void) -> Result<*mut c_void, SiftError> {
    let q = strip_relabel_const(q_raw)?;
    let qn = node_inspect(q)?;
    if qn.tag == TAG_NULLTEST
        && qn.i32s[1] == 0
        && (qn.i32s[0] == IS_NOT_NULL || qn.i32s[0] == IS_NULL)
    {
        return Ok(qn.ptrs[0]);
    }
    if qn.tag == TAG_OPEXPR
        && list_len(qn.ptrs[0])? == 2
        && get_opcode(qn.u32s[0])? == F_TEXTEQ
        && qn.u32s[3] != 0
        && coll_det(qn.u32s[3])?
        && node_inspect(list_nth(qn.ptrs[0], 1)?)?.tag == TAG_CONST
    {
        return list_nth(qn.ptrs[0], 0);
    }
    if qn.tag == TAG_SAOP
        && qn.i32s[0] != 0
        && list_len(qn.ptrs[0])? == 2
        && get_opcode(qn.u32s[0])? == F_TEXTEQ
        && qn.u32s[2] != 0
        && coll_det(qn.u32s[2])?
        && node_inspect(list_nth(qn.ptrs[0], 1)?)?.tag == TAG_CONST
    {
        return list_nth(qn.ptrs[0], 0);
    }
    Ok(ptr::null_mut())
}

fn build_dead_lookup(
    x: &CSiftAggExt,
    d: c_int,
    mut mapped_rcol: c_int,
    ext: &mut CSiftTwoExtPlan,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let njexpr = list_len(x.jexpr)?;
        ext.dead_left_dim = d;
        ext.njexpr = njexpr;
        let out = &mut ext.dead_lookup;
        out.jexpr_dead_pay = mcxt_alloc(ptr::null_mut(), njexpr.max(1) as usize, false)?.cast();
        ptr::write_bytes(out.jexpr_dead_pay, 0xff, njexpr as usize);
        out.resid_dead_pay.fill(-1);
        if d < 0 || mapped_rcol < 0 {
            return Ok(());
        }
        for i in 0..list_len(x.on[d as usize])? {
            if !expr_false_when_mapped(list_nth(x.on[d as usize], i)?, x, &mut mapped_rcol, true)? {
                return Ok(());
            }
        }
        let dim = &x.dim[d as usize];
        for k in 0..dim.nkeys as usize {
            if dim.kx[k] == 0 {
                out.key[k] = xdim_key_col(dim, k as i32)?;
                out.key_mask |= 1u32 << (k as u32);
                continue;
            }
            let expr = list_nth(x.kexpr, dim.kx[k] - 1)?;
            let mut mr = mapped_rcol;
            let key = gated_key(expr, x, &mut mr, true)?;
            if let Some(col) = direct_col(x, if !key.is_null() { key } else { expr })? {
                out.key[k] = *col;
                out.key_mask |= 1u32 << (k as u32);
            }
        }
        for s in 0..njexpr {
            let expr = list_nth(x.jexpr, s)?;
            let mut other = ptr::null_mut();
            if mapped_elem(x, mapped_rcol, expr, &mut other, true)?.is_none() {
                continue;
            }
            if let Some(col) = direct_col(x, other)?
                && col.src == SAGG_SRC_DIM
                && col.dim == d
            {
                *out.jexpr_dead_pay.add(s as usize) = col.slot as i8;
            }
        }
        for i in 0..list_len(x.resid)? {
            let q = list_nth(x.resid, i)?;
            let expr = resid_arg(q)?;
            let mut other = ptr::null_mut();
            let raw_opt = mapped_elem(x, mapped_rcol, expr, &mut other, true)?;
            let mapped_opt = if raw_opt.is_some() {
                direct_col(x, other)?
            } else {
                None
            };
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
            } else if let Some(raw) = direct_col(x, expr)? {
                out.raw_elem_cols |= 1u64 << (raw.slot as u32);
            } else {
                out.key_mask = 0;
                return Ok(());
            }
        }
        Ok(())
    }
}

fn dead_resid_ok(
    x: &CSiftAggExt,
    mapped_rcol: c_int,
    ext: &mut CSiftTwoExtPlan,
) -> Result<bool, SiftError> {
    for i in 0..list_len(x.resid)? {
        let q = strip_relabel_const(list_nth(x.resid, i)?)?;
        let arg = resid_arg(q)?;
        if arg.is_null() {
            return Ok(false);
        }
        let mut slot = -1;
        // SAFETY: valid `x`.
        if !unsafe { dead_jexpr_elem_inner(x, mapped_rcol, arg, &mut slot)? } {
            let qn = node_inspect(q)?;
            let Some(col) = direct_col(x, arg)? else {
                return Ok(false);
            };
            if qn.tag != TAG_NULLTEST || col.src != SAGG_SRC_ELEM {
                return Ok(false);
            }
            slot = col.slot;
        }
        let qn = node_inspect(q)?;
        if qn.tag == TAG_NULLTEST {
            if qn.i32s[0] == IS_NOT_NULL {
                ext.mapped_notnull_elem_mask |= 1u64 << (slot as u32);
            } else {
                ext.mapped_null_elem_mask |= 1u64 << (slot as u32);
            }
        } else {
            let is_op = qn.tag == TAG_OPEXPR;
            let copy = pg_copy(q)?;
            let v = make_var(
                INDEX_VAR as u32,
                SIFT_AGG_ELEM_VATT + slot,
                TEXTOID,
                -1,
                expr_collation(arg)?,
                0,
            )?;
            ast_set_lhs(if is_op { 11 } else { 4 }, copy, v)?;
            ext.mapped_elem_quals = lappend(ext.mapped_elem_quals.cast(), copy)?.cast();
            ext.mapped_elem_where_cols |= 1u64 << (slot as u32);
            if !is_op && qn.i32s[0] != 0 {
                let mut ar = requests::PlanOutput::default();
                ar.i32s[0] = 4;
                ar.arg0 = list_nth(qn.ptrs[0], 1)?;
                if ar.execute()?.u64s[0] as i32 > 1 {
                    ext.mapped_elem_multi_in_cols |= 1u64 << (slot as u32);
                }
            }
        }
    }
    Ok(true)
}

pub unsafe fn filter_dims_ok_inner(
    inner_ptr: *const CSiftAggSpec,
    unused_left_dim: c_int,
    ext_ptr: *mut CSiftTwoExtPlan,
    lookup_dims_out: &mut u32,
    dead_left_out: &mut c_int,
    mapped_rcol_out: &mut c_int,
) -> Result<bool, SiftError> {
    // SAFETY: valid pointers.
    unsafe {
        let inner = &*inner_ptr;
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
            let dead_cand = !found_dead
                && (d as c_int == unused_left_dim || dead_left_ok(x, d, mapped_rcol_out)?);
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
                is_routed: !route.is_null() && (*route).joined && (*route).dim == d as c_int,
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
        let dl = res.dead_left;
        let mut lookup_dims = res.lookup_dims;
        *dead_left_out = dl;
        let ext = &mut *ext_ptr;
        if !x.resid.is_null()
            && (dl < 0 || *mapped_rcol_out < 0 || !dead_resid_ok(x, *mapped_rcol_out, ext)?)
        {
            return Ok(false);
        }
        build_dead_lookup(x, dl, *mapped_rcol_out, ext)?;
        if lookup_dims.count_ones() > 1 {
            ext.mapping_entity_dim = sift_rs_two_mapping_entity_dim(
                ext.dead_lookup.key_mask,
                ext.dead_lookup.key.as_ptr(),
                lookup_dims,
            );
            if ext.mapping_entity_dim >= 0 {
                lookup_dims &= !(1u32 << (ext.mapping_entity_dim as u32));
            }
        }
        *lookup_dims_out = lookup_dims;
        Ok(true)
    }
}

/// Exported C-ABI replacement for `sift_agg_two_filter_dims_ok`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/cells_two.h`.
pub unsafe fn sift_agg_two_filter_dims_ok(
    inner: *const CSiftAggSpec,
    unused_left_dim: c_int,
    ext: *mut CSiftTwoExtPlan,
    lookup_dims_out: *mut u32,
    dead_left_out: *mut c_int,
    mapped_rcol_out: *mut c_int,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe {
            filter_dims_ok_inner(
                inner,
                unused_left_dim,
                ext,
                &mut *lookup_dims_out,
                &mut *dead_left_out,
                &mut *mapped_rcol_out,
            )
        }
    })
}

/* ---- Dead lookup plan inspection & binding ---- */
