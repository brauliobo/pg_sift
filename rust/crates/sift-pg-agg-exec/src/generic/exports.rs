//! Direct `#[unsafe(no_mangle)] extern "C"` exports for Slice 1 `gen` planner,
//! executor, and sort symbols (eliminating C wrapper boilerplate from `agg_plan_leaf_{ast,exec}.c`).

use core::ffi::{c_char, c_int, c_void};
use sift_pg_base::sys::pg_layout;

use sift_host::SiftError;

use crate::generic::eval::{CAggGen, CAggGenAggHead, CAggGenCol, INTERNALOID, agg_xvec, anon_rec};
use crate::host::{pg_list_op, s1_ast_6, s1_ast_q, s1_bms, s1_exec_6, s1_exec_q, s1_tree_mut};
use crate::shared::plan_consts::TAG_VAR;
use crate::shared::plan_s1_host::{S1Io, s1_pg_call};
use sift_pg_core::sys::crt::host_cb::pg_op;

pub fn gen_mem_bytes_impl(ag_u64: u64) -> Result<u64, SiftError> {
    // SAFETY: valid `CAggGen` and `spec`.
    let (ag, naggs) = unsafe {
        let ag = &mut *(ag_u64 as usize as *mut CAggGen);
        let n = (*ag.spec).naggs;
        (ag, n)
    };
    let res_cx = ag.res as usize as u64;
    let res = s1_exec_q(1, res_cx, 0, 0, 0, 8)?[0];
    let mut bytes = res;
    let mut cxs = Vec::new();
    for j in 0..naggs {
        // SAFETY: `j < naggs`.
        let ga = unsafe { *ag.agg.add(j as usize) };
        if !ga.is_null() {
            // SAFETY: `ga` is valid.
            let pt = s1_exec_q(3, unsafe { (*ga).cx } as usize as u64, 0, 0, 0, 11)?;
            bytes += pt[1];
            cxs.push((pt[0], pt[1]));
        }
    }
    let mc = ag.mem_checks;
    ag.mem_checks = mc.wrapping_add(1);
    if (mc & 7) != 0 && bytes == ag.last_direct && bytes + ag.nested_bytes <= ag.limit / 2 {
        Ok(bytes + ag.nested_bytes)
    } else {
        ag.last_direct = bytes;
        let mut nested = s1_exec_q(1, res_cx, 1, 0, 0, 8)?[0].saturating_sub(res);
        for (pt_cx, dir_b) in cxs {
            nested += s1_exec_q(1, pt_cx, 1, 0, 0, 8)?[0].saturating_sub(dir_b);
        }
        ag.nested_bytes = nested;
        Ok(bytes + nested)
    }
}

pub fn gen_can_spill_impl(ag_u64: u64) -> Result<bool, SiftError> {
    // SAFETY: valid `CAggGen` and `spec`.
    let (ag, naggs) = unsafe {
        let ag = &*(ag_u64 as usize as *const CAggGen);
        (ag, (*ag.spec).naggs)
    };
    for j in 0..naggs {
        // SAFETY: `j < naggs`.
        let ga = unsafe { *ag.agg.add(j as usize) };
        if ga.is_null() {
            continue;
        }
        let f4 = s1_exec_6(7, [ga as usize as u64, 0, 0, 0, 0, 0], 4, 0)?;
        let (transtype, fl) = (f4[2] as u32, f4[3]);
        // SAFETY: `ga` is valid.
        let gah = unsafe { &*ga };
        let aggtype = (pg_op(16, gah.r#ref as usize as u64, 0, 0)? >> 32) as u32;
        if gah.sorted
            || (fl & 4) == 0
            || (transtype == INTERNALOID && (fl & 8) == 0)
            || anon_rec(transtype)?
            || anon_rec(aggtype)?
        {
            return Ok(false);
        }
        for k in 0..(gah.nargs as usize) {
            // SAFETY: `k < gah.nargs`.
            if anon_rec(unsafe { (*gah.arg.add(k)).typid })? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub fn gen_attr_step(n: u64, vars_ptr: *mut u64) -> Result<u64, SiftError> {
    if n != 0 && pg_op(9, n, 0, 0)? == TAG_VAR {
        let vp = pg_op(10, n, 0, 0)?;
        let (vno, vatt) = (vp & 0xffff, (vp >> 16) & 0xffff);
        // SAFETY: `vars_ptr` is on our Rust stack.
        let mut vl = unsafe { *vars_ptr };
        let nv = pg_op(1, vl, 0, 0)? as i64;
        let mut at = -1i64;
        for i in 0..nv {
            let wp = pg_op(10, pg_op(2, vl, 0, i)?, 0, 0)?;
            if (wp & 0xffff) == vno && ((wp >> 16) & 0xffff) == vatt {
                at = i;
            }
        }
        if at < 0 {
            vl = pg_list_op(3, [vl, pg_op(4, n, 0, 0)?, 0, 0, 0, 0])?;
            // SAFETY: `vars_ptr` is on our Rust stack.
            unsafe { *vars_ptr = vl };
            at = pg_op(1, vl, 0, 0)? as i64 - 1;
        }
        let vt = pg_op(10, n, 0, 1)?;
        let vm = pg_op(6, n, 0, 1)? as i64;
        let vc = pg_op(10, n, 0, 2)?;
        return Ok(s1_ast_6(101, [1, vt, vc, 0, 0, 0], at + 1, vm)?[0]);
    }
    s1_tree_mut(n, 86, vars_ptr as usize as u64, 0)
}

fn eval_const_arg(expr: u64, cx: u64, typid: u32) -> Result<(u64, bool), SiftError> {
    let ec = s1_exec_q(3, 0, 0, 0, 0, 0)?[0];
    let st = s1_exec_q(3, expr, 0, 0, 0, 4)?[0];
    let ev = s1_exec_q(3, st, ec, 0, 0, 6)?;
    let (mut d, nl) = (ev[0], ev[1] != 0);
    let tb = s1_ast_q(21, u64::from(typid), 0, 0, 0, 1)?[0];
    let (len, bv) = ((tb & 0xffff) as u16, ((tb >> 16) & 1) != 0);
    if !nl {
        let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
        d = s1_exec_q(3, d, u64::from(bv), u64::from(len), 0, 8)?[0];
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    }
    let _ = s1_exec_q(3, ec, 0, 0, 0, 3)?;
    Ok((d, nl))
}

pub fn gen_agg_new(gen_u64: u64, aref: u64, j: usize) -> Result<u64, SiftError> {
    // SAFETY: `gen_u64` is a valid `CAggGen`.
    let ag = unsafe { &mut *(gen_u64 as usize as *mut CAggGen) };
    let rargs = pg_op(16, aref, 0, 1)?;
    let nargs = pg_op(1, rargs, 0, 0)? as i64;
    let mut ntrans = 0i64;
    for i in 0..nargs {
        if (pg_op(18, pg_op(2, rargs, 0, i)?, 0, 1)? & 1) == 0 {
            ntrans += 1;
        }
    }
    let ga_u64 = s1_exec_6(7, [gen_u64, aref, j as u64, ntrans as u64, 0, 0], 2, 0)?[0];
    // SAFETY: `ga_u64` is a valid `CAggGenAggHead`.
    let ga = unsafe { &mut *(ga_u64 as usize as *mut CAggGenAggHead) };
    let cx = ag.cx as usize as u64;
    let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
    let dir_list = s1_ast_q(26, 0, aref, 0, 0, 0)?[1];
    let ndir = pg_op(1, dir_list, 0, 0)? as i64;
    for i in 0..ndir {
        let d_expr = pg_op(2, dir_list, 0, i)?;
        let (dv, dn) = eval_const_arg(d_expr, cx, pg_op(6, d_expr, 0, 0)? as u32)?;
        let _ = s1_exec_6(7, [ga_u64, i as u64, dv, u64::from(dn), 0, 0], 4, 2)?;
    }
    let mut atts: Vec<c_int> = Vec::new();
    for i in 0..nargs {
        let te_expr = pg_op(18, pg_op(2, rargs, 0, i)?, 0, 0)?;
        let vl = s1_bms(
            12,
            te_expr,
            0,
            i64::from(pg_layout().pvc_recurse_placeholders),
        )?;
        for vi in 0..(pg_op(1, vl, 0, 0)? as i64) {
            let att = ((pg_op(10, pg_op(2, vl, 0, vi)?, 0, 0)? >> 16) & 0xffff) as i16 as c_int;
            if !atts.contains(&att) {
                atts.push(att);
            }
        }
    }
    ga.ncols = atts.len() as c_int;
    // SAFETY: `ag.spec` and `ga.spec` are valid.
    let (spec, call) = unsafe { (&*ag.spec, &*ga.spec) };
    for (c, &att) in atts.iter().enumerate() {
        let col = if c == 0 {
            &call.arg
        } else if c == 1 {
            &call.arg2
        } else {
            &call.xcol[c - 2]
        };
        let vec_idx = if c == 0 {
            j as c_int
        } else if c == 1 {
            spec.naggs + j as c_int
        } else {
            agg_xvec(spec, j) + (c as c_int) - 2
        };
        ga.col[c] = CAggGenCol {
            att,
            vec: vec_idx,
            typid: col.typid,
            scale: col.scale,
        };
        if att > ag.natts {
            ag.natts = att;
        }
    }
    for i in 0..nargs {
        let te_expr = pg_op(18, pg_op(2, rargs, 0, i)?, 0, 0)?;
        let pe = pg_op(5, te_expr, 0, 0)?;
        let vars = s1_bms(12, pe, 0, i64::from(pg_layout().pvc_recurse_placeholders))?;
        let nvars = pg_op(1, vars, 0, 0)? as usize;
        // SAFETY: `i < ga.nargs`.
        let arg = unsafe { &mut *ga.arg.add(i as usize) };
        arg.typid = pg_op(6, te_expr, 0, 0)? as u32;
        arg.varies = nvars > 0;
        if nvars == 0 {
            let (kv, kn) = eval_const_arg(te_expr, cx, arg.typid)?;
            arg.k = kv;
            arg.knull = kn;
        } else if pg_op(9, pe, 0, 0)? == TAG_VAR {
            let att = ((pg_op(10, pe, 0, 0)? >> 16) & 0xffff) as i16 as c_int;
            if let Some(pos) = atts.iter().position(|&a| a == att) {
                arg.col = pos as c_int;
            }
        } else {
            arg.expr = s1_exec_q(3, te_expr, 0, 0, 0, 4)?[0] as usize as *mut c_void;
            let buf = s1_exec_q(1, cx, (nvars * size_of::<c_int>()) as u64, 0, 0, 0)?[0] as usize
                as *mut c_int;
            arg.var = buf;
            arg.nvars = 0;
            for vi in 0..nvars {
                let att = ((pg_op(10, pg_op(2, vars, 0, vi as i64)?, 0, 0)? >> 16) & 0xffff) as i16
                    as c_int;
                if let Some(pos) = atts.iter().position(|&a| a == att) {
                    // SAFETY: `arg.nvars < nvars`.
                    unsafe { *buf.add(arg.nvars as usize) = pos as c_int };
                    arg.nvars += 1;
                }
            }
        }
    }
    let _ = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 3)?;
    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    Ok(ga_u64)
}

#[inline]
fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
unsafe fn call_gen(entry: u32, a: [u64; 6], i0: i64, i1: i64) -> [u64; 4] {
    // SAFETY: caller is a PG C entrypoint.
    unsafe {
        s1_pg_call([0u64; 4], || {
            let mut io = S1Io {
                a,
                i: [i0, i1, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            crate::generic::eval::dispatch(entry, &mut io)?;
            Ok(io.out)
        })
    }
}

// ---- ag planner (entries 60..64) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_has_gen(spec: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_gen(60, [p2u(spec), 0, 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vec_of_gen(spec: *const c_void, v: c_int) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_gen(61, [p2u(spec), 0, 0, 0, 0, 0], i64::from(v), 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gen_fits(spec: *const c_void, groups: f64) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        s1_pg_call(false, || {
            let mut io = S1Io {
                a: [p2u(spec), 0, 0, 0, 0, 0],
                i: [0; 4],
                f: [groups, 0.0, 0.0, 0.0],
                out: [0; 4],
            };
            crate::generic::eval::dispatch(62, &mut io)?;
            Ok(io.out[0] != 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gen_compile(
    p: *mut c_void,
    a: *mut c_void,
    out: *mut c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_gen(63, [p2u(p), p2u(a), p2u(out), 0, 0, 0], 0, 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gen_serial_why(
    root: *mut c_void,
    a: *const c_void,
) -> *const c_char {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_gen(64, [p2u(root), p2u(a), 0, 0, 0, 0], 0, 0)[0] as usize as *const c_char }
}

// ---- ag executor & sort (entries 65..85) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_new(
    spec: *const c_void,
    cx: *mut c_void,
    limit: u64,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_gen(65, [p2u(spec), p2u(cx), limit, 0, 0, 0], 0, 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_free(ag: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(66, [p2u(ag), 0, 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_fold(
    ag: *mut c_void,
    j: c_int,
    acc: *mut c_void,
    argvec: *const *mut c_void,
    r: u16,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_gen(
            67,
            [p2u(ag), p2u(acc), p2u(argvec.cast()), 0, 0, 0],
            i64::from(j),
            i64::from(r),
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_combine(
    ag: *mut c_void,
    j: c_int,
    d: *mut c_void,
    s: *const c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(68, [p2u(ag), p2u(d), p2u(s), 0, 0, 0], i64::from(j), 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_datum(
    ag: *mut c_void,
    j: c_int,
    acc: *mut c_void,
    isnull: *mut bool,
) -> usize {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*isnull`.
    let out = unsafe { call_gen(69, [p2u(ag), p2u(acc), 0, 0, 0, 0], i64::from(j), 0) };
    // SAFETY: caller provides writable `isnull`.
    unsafe { *isnull = out[1] != 0 };
    out[0] as usize
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_finish(ag: *mut c_void, g: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(70, [p2u(ag), p2u(g), 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_state_stream(
    ag: *mut c_void,
    j: c_int,
    acc: *const c_void,
    out: *mut c_void,
    buf: *mut c_void,
    first: bool,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_gen(
            71,
            [p2u(ag), p2u(acc), p2u(out), p2u(buf), 0, 0],
            i64::from(j),
            i64::from(first),
        )[0] != 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_state_put(
    ag: *mut c_void,
    j: c_int,
    acc: *const c_void,
    buf: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(72, [p2u(ag), p2u(acc), p2u(buf), 0, 0, 0], i64::from(j), 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_state_take(
    ag: *mut c_void,
    j: c_int,
    dst: *mut c_void,
    src: *const c_void,
    tail: *const c_char,
) -> *const c_char {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_gen(
            73,
            [p2u(ag), p2u(dst), p2u(src), p2u(tail.cast()), 0, 0],
            i64::from(j),
            0,
        )[0] as usize as *const c_char
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_hold(ag: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(74, [p2u(ag), 0, 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_release(ag: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(75, [p2u(ag), 0, 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_restart(ag: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(76, [p2u(ag), 0, 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_unbound(ag: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(77, [p2u(ag), 0, 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_bytes(ag: *const c_void) -> u64 {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_gen(78, [p2u(ag), 0, 0, 0, 0, 0], 0, 0)[0] }
}

pub unsafe fn agg_gen_can_spill(ag: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_gen(79, [p2u(ag), 0, 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_keep_result(
    ag: *mut c_void,
    ga: *mut c_void,
    acc: *mut c_void,
    value: usize,
    isnull: bool,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_gen(
            81,
            [p2u(ag), p2u(ga), p2u(acc), value as u64, 0, 0],
            i64::from(isnull),
            0,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_sort_put_weighted(
    s: *mut c_void,
    sid: u32,
    args: *const usize,
    nulls: *const bool,
    count: i64,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_gen(
            83,
            [
                p2u(s),
                u64::from(sid),
                p2u(args.cast()),
                p2u(nulls.cast()),
                0,
                0,
            ],
            count,
            0,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_sort_each(
    s: *mut c_void,
    fn_ptr: *const c_void,
    arg: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_gen(85, [p2u(s), p2u(fn_ptr), p2u(arg), 0, 0, 0], 0, 0) };
}
