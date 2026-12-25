//! Minimal C-ABI FFI for `agg_plan_join_plan.c` (`op == 10`) plus direct
//! `#[unsafe(no_mangle)] extern "C"` exports and `SiftAggCompileSnap` helpers for
//! `s1_star_plan`.

use core::ffi::{c_int, c_void};

use sift_cost::star_plan::{
    star_allow_row_tests, star_hoist_dim_ok, star_hoist_param_ok, star_hoist_pick_dim,
};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::planner_ir_ffi::guard_or;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggXElem, SIFT_AGG_XSTREAMS, SIFT_STAR_MAX_DIMS};
use crate::r3_apv_ffi::s1_host::{S1Io, pg_list_op, s1_ast_6, s1_ast_q, s1_bms, s1_pg_call, s1_tree_mut};
use crate::r3_core_ffi::host_cb::pg_op;

const SAGG_SRC_DIM: u32 = 1;
const SIFT_AGG_SCALE_DATUM: c_int = -1;
const PVC_RECURSE_PLACEHOLDERS: i64 = 1 << 4;
const TAG_VAR: u64 = 1;
const TAG_PARAM: u64 = 3;
const TAG_AGGREF: u64 = 12;
const TAG_WINDOWFUNC: u64 = 13;
const TAG_SUBLINK: u64 = 14;
const TAG_QUERY: u64 = 17;
const TAG_SUBPLAN: u64 = 21;
const TAG_ALT_SUBPLAN: u64 = 22;
const TAG_GROUPINGFUNC: u64 = 23;
const TAG_PHV: u64 = 24;
const TAG_CURRENTOF: u64 = 33;
const TAG_NEXTVALUE: u64 = 34;

pub(super) struct HoistCtx {
    root: u64,
    subparams: Vec<i32>,
    has_subplan: bool,
    ok: bool,
}

fn hoist_subplan(sp: u64, c: &mut HoistCtx) -> Result<u64, SiftError> {
    if s1_ast_6(16, [c.root, sp, 0, 0, 0, 0], 4, 1)?[0] == 0 {
        c.ok = false;
        return Ok(0);
    }
    let pl = c.subparams.len();
    c.has_subplan = true;
    let np = s1_ast_6(16, [sp, 0, 0, 0, 0, 0], 5, -1)?[0] as i64;
    for i in 0..np {
        c.subparams.push(s1_ast_6(16, [sp, 0, 0, 0, 0, 0], 5, i)?[0] as i32);
    }
    let out = s1_tree_mut(sp, 178, (c as *mut HoistCtx) as usize as u64, 5)?;
    c.subparams.truncate(pl);
    Ok(out)
}

pub(super) fn hoist_step(n: u64, c: &mut HoistCtx) -> Result<u64, SiftError> {
    if n == 0 || !c.ok {
        return Ok(0);
    }
    match pg_op(9, n, 0, 0)? {
        TAG_ALT_SUBPLAN => {
            let sps = s1_ast_q(40, n, 0, 0, 0, 13)?[0];
            for i in 0..(pg_op(1, sps, 0, 0)? as i64) {
                let sp = pg_op(2, sps, 0, i)?;
                if s1_ast_6(16, [c.root, sp, 0, 0, 0, 0], 4, 1)?[0] != 0 {
                    return hoist_subplan(pg_op(4, sp, 0, 0)?, c);
                }
            }
            c.ok = false;
            Ok(0)
        }
        TAG_SUBPLAN => hoist_subplan(n, c),
        TAG_PARAM => {
            let pp = pg_op(19, n, 0, 0)?;
            let kind = pp & 0xff;
            let pid = ((pp >> 8) & 0xffff) as i16 as i32;
            let ok = star_hoist_param_ok(
                kind == 0,
                kind == 1,
                c.subparams.contains(&pid),
                kind == 1 && s1_ast_6(16, [c.root, n, 0, 0, 0, 0], 4, 0)?[0] != 0,
            );
            if ok {
                pg_op(4, n, 0, 0)
            } else {
                c.ok = false;
                Ok(0)
            }
        }
        TAG_VAR => {
            let vp = pg_op(10, n, 0, 0)?;
            let att = ((vp >> 16) & 0xffff) as i16;
            let ls = (vp >> 32) & 0xffff;
            if ls == 0 && att > 0 {
                pg_op(4, n, 0, 0)
            } else {
                c.ok = false;
                Ok(0)
            }
        }
        TAG_SUBLINK | TAG_AGGREF | TAG_WINDOWFUNC | TAG_GROUPINGFUNC | TAG_PHV | TAG_CURRENTOF
        | TAG_NEXTVALUE | TAG_QUERY => {
            c.ok = false;
            Ok(0)
        }
        _ => s1_tree_mut(n, 178, (c as *mut HoistCtx) as usize as u64, 5),
    }
}

pub(super) fn dim_nulling_step(n: u64, dim_rel: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if pg_op(9, n, 0, 0)? == TAG_VAR {
        return Ok(s1_ast_6(40, [0, n, dim_rel, 0, 0, 0], 10, 2)?[0]);
    }
    s1_tree_mut(n, 178, dim_rel, 6)
}

fn dim_expr_strict_on_nulls(n: u64) -> Result<bool, SiftError> {
    let cur = pg_op(5, n, 0, 0)?;
    if cur == 0 {
        return Ok(false);
    }
    let tag = pg_op(9, cur, 0, 0)?;
    if tag == 1 {
        return Ok(true);
    }
    let args = if tag == 5 {
        let fid = pg_op(13, cur, 0, 0)? as u32;
        if s1_ast_q(40, u64::from(fid), 0, 0, 0, 12)?[0] != 0 {
            pg_op(13, cur, 0, 1)?
        } else {
            0
        }
    } else if tag == 4 {
        let opno = pg_op(12, cur, 0, 0)? as u32;
        if pg_op(25, u64::from(opno), 0, 3)? != 0 {
            pg_op(12, cur, 0, 1)?
        } else {
            0
        }
    } else {
        0
    };
    if args == 0 {
        return Ok(false);
    }
    for i in 0..(pg_op(1, args, 0, 0)? as i64) {
        if dim_expr_strict_on_nulls(pg_op(2, args, 0, i)?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn hoist_dim_expr(p: u64, e: u64, key: bool, out: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let pi = s1_ast_6(40, [p, 0, 0, 0, 0, 0], 10, 0)?;
    let (root, x_u64, dim_rels) = (pi[0], pi[1], pi[2]);
    if x_u64 == 0 || root == 0 {
        return Ok(false);
    }
    // SAFETY: `x_u64` is a valid `CSiftAggExt`.
    let x = unsafe { &mut *(x_u64 as usize as *mut CSiftAggExt) };
    let rt = pg_op(6, pg_op(6, e, 0, 0)?, 0, 3)? as u32;
    if x.ndims == 0
        || (pg_op(25, u64::from(rt), 0, 5)? as i64) == -2
        || pg_op(8, e, 0, 2)? == 0
        || (s1_ast_6(40, [p, u64::from(rt), u64::from(key), 0, 0, 0], 10, 1)?[0] & 1) == 0
        || s1_ast_6(16, [e, 0, 0, 0, 0, 0], 3, 0)?[0] != 0
    {
        return Ok(false);
    }
    let mut hc = HoistCtx { root, subparams: Vec::new(), has_subplan: false, ok: true };
    let resolved = hoist_step(s1_ast_q(40, e, 0, 0, 0, 11)?[0], &mut hc)?;
    if !hc.ok
        || !hc.has_subplan
        || resolved == 0
        || (s1_ast_6(40, [p, u64::from(rt), 0, resolved, 0, 0], 10, 1)?[0] & 2) != 0
    {
        return Ok(false);
    }
    let vars = s1_bms(12, resolved, 0, PVC_RECURSE_PLACEHOLDERS)?;
    let nv = pg_op(1, vars, 0, 0)? as usize;
    if vars == 0 || nv == 0 || nv > 64 {
        let _ = pg_list_op(9, [vars, 0, 0, 0, 0, 0])?;
        return Ok(false);
    }
    let ndl = (pg_op(1, dim_rels, 0, 0)? as i32).min(x.ndims);
    let mut vdims = [-1i32; 64];
    for vi in 0..nv {
        let v = pg_op(2, vars, 0, vi as i64)?;
        let vno = (pg_op(10, v, 0, 0)? & 0xffff) as i64;
        for i in 0..ndl {
            let dr = pg_op(2, dim_rels, 0, i64::from(i))?;
            let rids = s1_ast_q(40, dr, 0, 0, 0, 8)?[2];
            if s1_bms(0, rids, 0, vno)? != 0 {
                if s1_ast_q(40, dr, v, 0, 0, 17)?[0] != 0 {
                    vdims[vi] = i;
                }
                break;
            }
        }
    }
    let _ = pg_list_op(9, [vars, 0, 0, 0, 0, 0])?;
    let d = star_hoist_pick_dim(&vdims[..nv], x.ndims, x.nmain);
    if d < 0 {
        return Ok(false);
    }
    let strict = dim_expr_strict_on_nulls(resolved)?;
    let dr = pg_op(2, dim_rels, 0, i64::from(d))?;
    let resolved2 = dim_nulling_step(resolved, dr)?;
    let xd = &mut x.dim[d as usize];
    let mut existing = -1i32;
    for c in 0..xd.npay {
        let pe = s1_ast_6(40, [p, d as u64, c as u64, 0, 0, 0], 10, 3)?[0];
        if pe != 0 && pg_op(3, pe, resolved2, 0)? != 0 {
            existing = c;
            break;
        }
    }
    if !star_hoist_dim_ok(xd.first_row, xd.probed, xd.mode as u8, strict, xd.npay, existing) {
        return Ok(false);
    }
    let slot = if existing < 0 {
        let c = xd.npay;
        xd.npay += 1;
        let _ = s1_ast_6(40, [p, d as u64, c as u64, resolved2, 0, 0], 10, 4)?;
        xd.pcol[c as usize] = 0;
        xd.ptype[c as usize] = rt;
        xd.pvarno[c as usize] = 0;
        xd.pres[c as usize] = 0;
        c
    } else {
        existing
    };
    let native = s1_ast_q(21, u64::from(rt), 0, 0, 0, 0)?[0] != 0;
    let coll = pg_op(6, resolved2, 0, 2)? as u32;
    // SAFETY: zero-init `CSiftAggCol`.
    *out = unsafe { core::mem::zeroed() };
    out.typid = rt;
    out.scale = if native { 0 } else { SIFT_AGG_SCALE_DATUM };
    out.src = SAGG_SRC_DIM;
    out.dim = d;
    out.slot = slot;
    out.collid = coll;
    Ok(true)
}

use super::{SiftRsF6OpReq, s1_star_plan};

/// C-ABI mirror of `SiftAggCompileSnap` (`src/agg/plan/join.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCompileSnap {
    pub nderive: c_int,
    pub derive_raises: bool,
    pub nfcols: c_int,
    pub nfilters: c_int,
    pub nfreg: c_int,
    pub npgexpr: c_int,
    pub njmembers: c_int,
    pub njexpr: c_int,
    pub jexpr_row: bool,
    pub nrcol: c_int,
    pub elem: CSiftAggXElem,
    pub elem_nnames: c_int,
    pub nstreams: c_int,
    pub streams: [CSiftAggXElem; SIFT_AGG_XSTREAMS - 1],
    pub stream_nnames: [c_int; SIFT_AGG_XSTREAMS - 1],
    pub npay: [c_int; SIFT_STAR_MAX_DIMS],
    pub jexpr_last_order: c_int,
    pub jexpr_unordered: bool,
    pub heap_rows: bool,
}

pub(super) fn star_compile_snap(p: u64, snap_u64: u64) -> Result<(), SiftError> {
    let x_u64 = s1_ast_q(40, p, snap_u64, 0, 0, 45)?[0];
    if x_u64 == 0 {
        return Ok(());
    }
    // SAFETY: `x_u64` and `snap_u64` are valid C pointers.
    let (x, s) = unsafe {
        (
            &*(x_u64 as usize as *const CSiftAggExt),
            &mut *(snap_u64 as usize as *mut CSiftAggCompileSnap),
        )
    };
    s.njexpr = pg_op(1, x.jexpr as usize as u64, 0, 0)? as c_int;
    s.jexpr_row = x.jexpr_row;
    s.nrcol = x.nrcol;
    s.elem = x.elem;
    s.elem_nnames = pg_op(1, x.elem_names as usize as u64, 0, 0)? as c_int;
    s.nstreams = x.nstreams;
    let sn_len = pg_op(1, x.stream_names as usize as u64, 0, 0)? as i32;
    for i in 0..x.nstreams.max(0) {
        s.streams[i as usize] = x.streams[i as usize];
        s.stream_nnames[i as usize] = if i < sn_len {
            pg_op(1, pg_op(2, x.stream_names as usize as u64, 0, i64::from(i))?, 0, 0)? as c_int
        } else {
            0
        };
    }
    for d in 0..x.ndims.max(0) {
        s.npay[d as usize] = x.dim[d as usize].npay;
    }
    Ok(())
}

pub(super) fn star_compile_restore(p: u64, snap_u64: u64) -> Result<(), SiftError> {
    let x_u64 = s1_ast_q(40, p, snap_u64, 0, 0, 46)?[0];
    if x_u64 == 0 {
        return Ok(());
    }
    // SAFETY: `x_u64` and `snap_u64` are valid C pointers.
    let (x, s) = unsafe {
        (
            &mut *(x_u64 as usize as *mut CSiftAggExt),
            &*(snap_u64 as usize as *const CSiftAggCompileSnap),
        )
    };
    x.jexpr = s1_bms(10, x.jexpr as usize as u64, 0, i64::from(s.njexpr))? as usize as *mut c_void;
    x.jexpr_row = s.jexpr_row;
    x.nrcol = s.nrcol;
    x.elem = s.elem;
    x.elem_names = s1_bms(10, x.elem_names as usize as u64, 0, i64::from(s.elem_nnames))? as usize as *mut c_void;
    x.nstreams = s.nstreams;
    x.stream_names = s1_bms(10, x.stream_names as usize as u64, 0, i64::from(s.nstreams))? as usize as *mut c_void;
    let sn_len = pg_op(1, x.stream_names as usize as u64, 0, 0)? as i32;
    for i in 0..s.nstreams.max(0) {
        x.streams[i as usize] = s.streams[i as usize];
        if i < sn_len {
            let cur = pg_op(2, x.stream_names as usize as u64, 0, i64::from(i))?;
            let tr = s1_bms(10, cur, 0, i64::from(s.stream_nnames[i as usize]))?;
            let _ = s1_ast_6(40, [x.stream_names as usize as u64, tr, 0, 0, 0, 0], 50, i64::from(i))?;
        }
    }
    for d in 0..x.ndims.max(0) {
        for c in s.npay[d as usize].max(0)..x.dim[d as usize].npay {
            let _ = s1_ast_6(40, [p, d as u64, c as u64, 0, 0, 0], 10, 4)?;
        }
        x.dim[d as usize].npay = s.npay[d as usize];
    }
    Ok(())
}

#[inline]
fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
unsafe fn call_sp(entry: u32, a: [u64; 6], i0: i64) -> u64 {
    // SAFETY: caller is a PG C entrypoint.
    unsafe {
        s1_pg_call(0u64, || {
            let mut io = S1Io { a, i: [i0, 0, 0, 0], f: [0.0; 4], out: [0; 4] };
            s1_star_plan::dispatch(entry, &mut io)?;
            Ok(io.out[0])
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_upper_paths(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    extra: *mut c_void,
    group_exprs: *mut c_void,
    charge: *mut f64,
    cut: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_sp(
            170,
            [p2u(root), p2u(input_rel), p2u(output_rel), p2u(extra), p2u(group_exprs), p2u(charge.cast())],
            p2u(cut) as i64,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_rows_paths(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    k: u32,
    cut: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_sp(171, [p2u(root), p2u(input_rel), p2u(output_rel), p2u(cut), 0, 0], i64::from(k)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dim_project_pexprs(p: *mut c_void, d: c_int, dim_rel: *mut c_void, child: *mut c_void) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_sp(172, [p2u(p), p2u(dim_rel), p2u(child), 0, 0, 0], i64::from(d)) as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_joined_col(p: *mut c_void, e: *mut c_void, key: bool, out: *mut c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_sp(173, [p2u(p), p2u(e), p2u(out), 0, 0, 0], i64::from(key)) != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_snap(p: *const c_void) -> CSiftAggCompileSnap {
    // SAFETY: zero-init `CSiftAggCompileSnap` and fill via guarded Rust dispatcher.
    let mut s: CSiftAggCompileSnap = unsafe { core::mem::zeroed() };
    let _ = unsafe { call_sp(174, [p2u(p), (&raw mut s) as usize as u64, 0, 0, 0, 0], 0) };
    s
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_compile_restore(p: *mut c_void, s: *const CSiftAggCompileSnap) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_sp(175, [p2u(p), p2u(s.cast()), 0, 0, 0, 0], 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_key_resno(root: *const c_void, idx: c_int) -> c_int {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_sp(176, [p2u(root), 0, 0, 0, 0, 0], i64::from(idx)) as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_star_column(p: *mut c_void, e: *const c_void, out: *mut c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_sp(177, [p2u(p), p2u(e), p2u(out), 0, 0, 0], 0) != 0 }
}

/// Entrypoint retained for `agg_plan_join_plan.c` (`op == 10`: `star_allow_row_tests`).
///
/// # Safety
/// `req` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f6_star_plan_op(op: u32, req: *mut SiftRsF6OpReq) -> u64 {
    guard_or(0u64, || {
        // SAFETY: caller passes a valid writable `SiftRsF6OpReq`.
        let Some(r) = (unsafe { req.as_mut() }) else {
            return 0;
        };
        if op == 10 {
            let fl = r.u32[1];
            u64::from(star_allow_row_tests(
                r.u32[0],
                (fl & 1) != 0,
                (fl & 2) != 0,
                (fl & 4) != 0,
            ))
        } else {
            0
        }
    })
}
