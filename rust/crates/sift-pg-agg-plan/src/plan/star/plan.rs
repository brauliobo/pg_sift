//! Minimal C-ABI FFI for `agg_plan_join_plan.c` (`op == 10`) plus direct
//! `#[unsafe(no_mangle)] extern "C"` exports and `SiftAggCompileSnap` helpers for
//! `s1_star_plan`.

use crate::hooks::pg_fields;
use crate::plan::cte::tree;
use crate::plan::s1::ast;
use crate::plan::s1::star_plan;
use crate::plan::star::plan_core;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::crt::host_cb as native_ast;

use sift_cost::star::plan::star_hoist_dim_ok;
use sift_cost::star::plan::star_hoist_param_ok;
use sift_cost::star::plan::star_hoist_pick_dim;
use sift_host::SiftError;

use crate::plan::s1::host::{S1Io, handle, s1_enter};
use sift_pg_agg_abi::agg::CSiftAggExt;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
use crate::plan::consts::TAG_SUBLINK;
use crate::plan::consts::{
    PVC_RECURSE_PLACEHOLDERS, SAGG_SRC_DIM, TAG_AGGREF, TAG_PARAM, TAG_PHV, TAG_VAR, TAG_WINDOWFUNC,
};
const STAR_TAG_QUERY: u64 = 17;
const STAR_TAG_SUBPLAN: u64 = 21;
const STAR_TAG_ALT_SUBPLAN: u64 = 22;
const STAR_TAG_GROUPINGFUNC: u64 = 23;
const TAG_CURRENTOF: u64 = 33;
const TAG_NEXTVALUE: u64 = 34;

#[derive(Debug)]
pub struct HoistCtx {
    root: u64,
    subparams: Vec<i32>,
    has_subplan: bool,
    ok: bool,
}

fn hoist_subplan(sp: *mut sift_abi::PgNode, c: &mut HoistCtx) -> Result<u64, SiftError> {
    if ast::ast_initplan_ok(c.root, sp)? == 0 {
        c.ok = false;
        return Ok(0);
    }
    let pl = c.subparams.len();
    c.has_subplan = true;
    let np = ast::subplan_paramids(sp)? as i64;
    for i in 0..np {
        c.subparams.push(ast::ast_list_int(sp, i)? as i32);
    }
    let out = tree::mutate_expr(sp, &mut |x| {
        if x as usize as *mut sift_abi::PgNode == sp {
            Ok(None)
        } else {
            hoist_node(x as usize as *mut PgNode, c)
        }
    })?;
    c.subparams.truncate(pl);
    Ok(out)
}

fn hoist_node(n: *mut PgNode, c: &mut HoistCtx) -> Result<Option<u64>, SiftError> {
    if !c.ok {
        return Ok(Some(0));
    }
    match pg_fields::tag(n.cast_const()) {
        STAR_TAG_ALT_SUBPLAN => {
            let sps = star_plan::alternativesubplan_subplans(n.cast())?.cast::<PgList>();
            for i in 0..(pg_fields::length(sps.cast_const()) as i64) {
                let sp = pg_fields::nth(sps.cast_const(), i).cast::<PgNode>();
                if ast::ast_initplan_ok(c.root, sp.cast())? != 0 {
                    return Ok(Some(hoist_subplan(
                        native_ast::copy(sp.cast_const())? as usize as *mut sift_abi::PgNode,
                        c,
                    )?));
                }
            }
            c.ok = false;
            Ok(Some(0))
        }
        STAR_TAG_SUBPLAN => Ok(Some(hoist_subplan(n.cast(), c)?)),
        TAG_PARAM => {
            let pp = native_ast::param(n.cast_const());
            let kind = pp & 0xff;
            let pid = ((pp >> 8) & 0xffff) as i16 as i32;
            let ok = star_hoist_param_ok(
                kind == 0,
                kind == 1,
                c.subparams.contains(&pid),
                kind == 1
                    && ast::plan_init_is_simple(
                        c.root as usize as *mut sift_abi::PgNode,
                        n.cast(),
                    )? != 0,
            );
            if ok {
                Ok(Some(native_ast::copy(n.cast_const())?))
            } else {
                c.ok = false;
                Ok(Some(0))
            }
        }
        TAG_VAR => {
            let vp = pg_fields::var_info(n.cast_const());
            let att = ((vp >> 16) & 0xffff) as i16;
            let ls = (vp >> 32) & 0xffff;
            if ls == 0 && att > 0 {
                Ok(Some(native_ast::copy(n.cast_const())?))
            } else {
                c.ok = false;
                Ok(Some(0))
            }
        }
        TAG_SUBLINK
        | TAG_AGGREF
        | TAG_WINDOWFUNC
        | STAR_TAG_GROUPINGFUNC
        | TAG_PHV
        | TAG_CURRENTOF
        | TAG_NEXTVALUE
        | STAR_TAG_QUERY => {
            c.ok = false;
            Ok(Some(0))
        }
        _ => Ok(None),
    }
}

pub fn hoist_step(n: *mut sift_abi::PgNode, c: &mut HoistCtx) -> Result<u64, SiftError> {
    if n.is_null() || !c.ok {
        return Ok(0);
    }
    tree::mutate_expr(n, &mut |x| hoist_node(x as usize as *mut PgNode, c))
}

pub fn dim_nulling_step(
    n: *mut sift_abi::PgNode,
    dim_rel: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    tree::mutate_expr(n, &mut |x| {
        if pg_fields::tag(x as *const _) == TAG_VAR {
            return Ok(Some(
                (star_plan::copy(x as usize as *mut sift_abi::PgNode, dim_rel)?) as usize as u64,
            ));
        }
        Ok(None)
    })
}

fn dim_expr_strict_on_nulls(n: *mut PgNode) -> Result<bool, SiftError> {
    let cur = pg_fields::strip(n.cast_const()).cast::<PgNode>();
    if cur.is_null() {
        return Ok(false);
    }
    let tag = pg_fields::tag(cur.cast_const());
    if tag == 1 {
        return Ok(true);
    }
    let args = if tag == 5 {
        let fid = pg_fields::function(cur.cast_const()) as u32;
        if star_plan::function_info(u64::from(fid))? != 0 {
            pg_fields::func_args(cur.cast_const()).cast::<PgList>()
        } else {
            ptr::null_mut::<PgList>()
        }
    } else if tag == 4 {
        let opno = pg_fields::operator(cur.cast_const()) as u32;
        if native_ast::strict(u32::from(opno))? != 0 {
            pg_fields::op_args(cur.cast_const())
        } else {
            ptr::null_mut::<PgList>()
        }
    } else {
        ptr::null_mut::<PgList>()
    };
    if args.is_null() {
        return Ok(false);
    }
    for i in 0..(pg_fields::length(args.cast_const()) as i64) {
        if dim_expr_strict_on_nulls(pg_fields::nth(args.cast_const(), i).cast())? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn hoist_dim_expr(
    p: *mut sift_abi::PgNode,
    e: *mut PgNode,
    key: bool,
    out: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let pi = star_plan::aggplan_spec_ext_fields(p)?;
    let (root, x_u64, dim_rels) = (pi.0, pi.1, pi.2.cast::<PgList>());
    if x_u64.is_null() || root.is_null() {
        return Ok(false);
    }
    // SAFETY: `x_u64` is a valid `CSiftAggExt`.
    let x = unsafe { &mut *x_u64.cast::<CSiftAggExt>() };
    let rt = native_ast::base_type((native_ast::expr_type(e.cast_const())?) as u32)? as u32;
    if x.ndims == 0
        || (native_ast::typlen(u32::from(rt))? as i64) == -2
        || native_ast::subplans(e.cast_const())? == 0
        || (star_plan::type_native(p, u64::from(rt), u64::from(key), ptr::null_mut())? & 1) == 0
        || ast::volatile(e.cast())? != 0
    {
        return Ok(false);
    }
    let mut hc = HoistCtx {
        root: (root) as usize as u64,
        subparams: Vec::new(),
        has_subplan: false,
        ok: true,
    };
    let resolved = hoist_step(star_plan::placeholder_above_join(e.cast())?, &mut hc)? as usize
        as *mut sift_abi::PgNode;
    if !hc.ok
        || !hc.has_subplan
        || resolved.is_null()
        || (star_plan::type_native(p, u64::from(rt), 0, resolved)? & 2) != 0
    {
        return Ok(false);
    }
    let vars = ast::var_clause(resolved, PVC_RECURSE_PLACEHOLDERS)?.cast::<PgList>();
    let nv = pg_fields::length(vars.cast_const()) as usize;
    if vars.is_null() || nv == 0 || nv > 64 {
        let _ = ast::free_list(vars.cast())?;
        return Ok(false);
    }
    let ndl = (pg_fields::length(dim_rels.cast_const()) as i32).min(x.ndims);
    let mut vdims = [-1i32; 64];
    for vi in 0..nv {
        let v = pg_fields::nth(vars.cast_const(), vi as i64).cast::<PgNode>();
        let vno = (pg_fields::var_info(v.cast_const()) & 0xffff) as i64;
        for i in 0..ndl {
            let dr = pg_fields::nth(dim_rels.cast_const(), i64::from(i));
            let rids = star_plan::relation_estimates(dr)?.2;
            if ast::member(rids, vno)? != 0 {
                if star_plan::in_target(dr, v.cast())? != 0 {
                    vdims[vi] = i;
                }
                break;
            }
        }
    }
    let _ = ast::free_list(vars.cast())?;
    let d = star_hoist_pick_dim(&vdims[..nv], x.ndims, x.nmain);
    if d < 0 {
        return Ok(false);
    }
    let strict = dim_expr_strict_on_nulls(resolved.cast())?;
    let dr = pg_fields::nth(dim_rels.cast_const(), i64::from(d));
    let resolved2 = dim_nulling_step(resolved, dr)? as usize as *mut PgNode;
    let xd = &mut x.dim[d as usize];
    let mut existing = -1i32;
    for c in 0..xd.npay {
        let pe = star_plan::dim_payload_expr(p, d as u64, c as u64)?.cast::<PgNode>();
        if !pe.is_null() && native_ast::equal(pe.cast_const(), resolved2.cast_const())? != 0 {
            existing = c;
            break;
        }
    }
    if !star_hoist_dim_ok(
        xd.first_row,
        xd.probed,
        xd.mode as u8,
        strict,
        xd.npay,
        existing,
    ) {
        return Ok(false);
    }
    let slot = if existing < 0 {
        let c = xd.npay;
        xd.npay += 1;
        let _ = star_plan::set_dim_payload_expr(p, d as u64, c as u64, resolved2.cast())?;
        xd.pcol[c as usize] = 0;
        xd.ptype[c as usize] = rt;
        xd.pvarno[c as usize] = 0;
        xd.pres[c as usize] = 0;
        c
    } else {
        existing
    };
    let native = ast::type_native(u64::from(rt))?.0 != 0;
    let coll = native_ast::collation(resolved2.cast_const())? as u32;
    // SAFETY: zero-init `CSiftAggCol`.
    *out = FromZeros::new_zeroed();
    out.typid = rt;
    out.scale = if native { 0 } else { SIFT_AGG_SCALE_DATUM };
    out.src = SAGG_SRC_DIM;
    out.dim = d;
    out.slot = slot;
    out.collid = coll;
    Ok(true)
}

pub use crate::plan::abi::rewrite::CSiftAggCompileSnap;

pub fn star_compile_snap(
    p: *mut sift_abi::PgNode,
    snap_u64: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let x_u64 = star_plan::tail::freg_count(p, snap_u64)?;
    if x_u64.is_null() {
        return Ok(());
    }
    // SAFETY: `x_u64` and `snap_u64` are valid C pointers.
    let (x, s) = unsafe {
        (
            &*x_u64.cast::<CSiftAggExt>(),
            &mut *snap_u64.cast::<CSiftAggCompileSnap>(),
        )
    };
    s.njexpr = pg_fields::length(x.jexpr as *const _) as i32;
    s.jexpr_row = x.jexpr_row;
    s.nrcol = x.nrcol;
    s.elem = x.elem;
    s.elem_nnames = pg_fields::length(x.elem_names as *const _) as i32;
    s.nstreams = x.nstreams;
    let sn_len = pg_fields::length(x.stream_names as *const _) as i32;
    for i in 0..x.nstreams.max(0) {
        s.streams[i as usize] = x.streams[i as usize];
        s.stream_nnames[i as usize] = if i < sn_len {
            pg_fields::length((pg_fields::nth(x.stream_names as *const _, i64::from(i))).cast())
                as i32
        } else {
            0
        };
    }
    for d in 0..x.ndims.max(0) {
        s.npay[d as usize] = x.dim[d as usize].npay;
    }
    Ok(())
}

pub fn star_compile_restore(
    p: *mut sift_abi::PgNode,
    snap_u64: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let x_u64 = star_plan::tail::truncate(p, snap_u64)?;
    if x_u64.is_null() {
        return Ok(());
    }
    // SAFETY: `x_u64` and `snap_u64` are valid C pointers.
    let (x, s) = unsafe {
        (
            &mut *x_u64.cast::<CSiftAggExt>(),
            &*snap_u64.cast::<CSiftAggCompileSnap>(),
        )
    };
    x.jexpr = ast::truncate(x.jexpr.cast(), i64::from(s.njexpr))?.cast();
    x.jexpr_row = s.jexpr_row;
    x.nrcol = s.nrcol;
    x.elem = s.elem;
    x.elem_names = ast::truncate(x.elem_names.cast(), i64::from(s.elem_nnames))?.cast();
    x.nstreams = s.nstreams;
    x.stream_names = ast::truncate(x.stream_names.cast(), i64::from(s.nstreams))?.cast();
    let sn_len = pg_fields::length(x.stream_names as *const _) as i32;
    for i in 0..s.nstreams.max(0) {
        x.streams[i as usize] = s.streams[i as usize];
        if i < sn_len {
            let cur = pg_fields::nth(x.stream_names as *const _, i64::from(i));
            let tr = ast::truncate(cur, i64::from(s.stream_nnames[i as usize]))?;
            let _ = star_plan::tail::list_replace(x.stream_names.cast(), tr, i64::from(i))?;
        }
    }
    for d in 0..x.ndims.max(0) {
        for c in s.npay[d as usize].max(0)..x.dim[d as usize].npay {
            let _ = star_plan::set_dim_payload_expr(p, d as u64, c as u64, ptr::null_mut())?;
        }
        x.dim[d as usize].npay = s.npay[d as usize];
    }
    Ok(())
}

pub unsafe extern "C" fn sift_agg_star_upper_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut c_void,
    group_exprs: *mut PgList,
    charge: *mut f64,
    cut: *mut c_void,
) {
    let _ = s1_enter(
        plan_core::star_upper_paths_entry,
        S1Io::handles([
            handle(root),
            handle(input_rel),
            handle(output_rel),
            handle(extra),
            handle(group_exprs),
            handle(charge),
        ])
        .ints([(cut as usize as u64) as i64]),
    )[0];
}

pub unsafe extern "C" fn sift_agg_star_rows_paths(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    k: u32,
    cut: *mut c_void,
) {
    let _ = s1_enter(
        plan_core::star_rows_paths_entry,
        S1Io::handles([
            handle(root),
            handle(input_rel),
            handle(output_rel),
            handle(cut),
        ])
        .ints([i64::from(k)]),
    )[0];
}

pub unsafe extern "C" fn sift_agg_dim_project_pexprs(
    p: *mut c_void,
    d: c_int,
    dim_rel: *mut c_void,
    child: *mut c_void,
) -> *mut c_void {
    (s1_enter(
        plan_core::dim_project_pexprs_entry,
        S1Io::handles([handle(p), handle(dim_rel), handle(child)]).ints([i64::from(d)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}

pub unsafe extern "C" fn sift_agg_star_joined_col(
    p: *mut c_void,
    e: *mut c_void,
    key: bool,
    out: *mut c_void,
) -> bool {
    s1_enter(
        plan_core::star_joined_col_entry,
        S1Io::handles([handle(p), handle(e), handle(out)]).ints([i64::from(key)]),
    )[0] != 0
}

pub unsafe extern "C" fn sift_agg_compile_snap(p: *const c_void) -> CSiftAggCompileSnap {
    // SAFETY: zero-init `CSiftAggCompileSnap` and fill via guarded Rust dispatcher.
    let mut s: CSiftAggCompileSnap = FromZeros::new_zeroed();
    let _ = s1_enter(
        plan_core::compile_snap_entry,
        S1Io::handles([handle(p), handle((&raw mut s))]),
    )[0];
    s
}

pub unsafe extern "C" fn sift_agg_group_key_resno(
    root: *const sift_abi::HostPlannerInfo,
    idx: c_int,
) -> c_int {
    s1_enter(
        plan_core::group_key_resno_entry,
        S1Io::handles([handle(root)]).ints([i64::from(idx)]),
    )[0] as i32
}

pub unsafe extern "C" fn sift_agg_star_column(
    p: *mut c_void,
    e: *const c_void,
    out: *mut c_void,
) -> bool {
    s1_enter(
        plan_core::star_column_entry,
        S1Io::handles([handle(p), handle(e), handle(out)]),
    )[0] != 0
}
