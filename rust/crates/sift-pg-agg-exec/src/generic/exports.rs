use crate::generic::eval::entries;
use crate::generic::eval::{CAggGen, CAggGenAggHead, CAggGenCol, INTERNALOID, agg_xvec, anon_rec};
use core::ptr;
use sift_pg_base::guard;

use crate::shared::plan::consts::TAG_VAR;
use crate::shared::plan::s1::{S1Io, handle, s1_enter, s1_pg_call};
use core::ffi::{c_char, c_int, c_void};
use sift_host::SiftError;
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub fn gen_mem_bytes_impl(ag_u64: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let (ag, naggs) = {
            let ag = &mut *ag_u64.cast::<CAggGen>();
            let n = (*ag.spec).naggs;
            (ag, n)
        };
        let res_cx = ag.res;
        let res = crate::host::s1_allocated(res_cx, 0)?;
        let (mut bytes, mut cxs) = (res, Vec::new());
        for &ga in guard::opt_slice(ag.agg, naggs.max(0) as usize) {
            if !ga.is_null() {
                let pt = (
                    crate::host::s1_tuple_memory(((*ga).cx).cast()),
                    crate::host::s1_allocated(crate::host::s1_tuple_memory(((*ga).cx).cast()), 0)?,
                );
                bytes += pt.1;
                cxs.push((pt.0, pt.1 as usize as *mut c_void));
            }
        }
        let mc = ag.mem_checks;
        ag.mem_checks = mc.wrapping_add(1);
        if (mc & 7) != 0 && bytes == ag.last_direct && bytes + ag.nested_bytes <= ag.limit / 2 {
            Ok(bytes + ag.nested_bytes)
        } else {
            ag.last_direct = bytes;
            let mut nested = crate::host::s1_allocated(res_cx, 1)?.saturating_sub(res);
            for (pt_cx, dir_b) in cxs {
                nested +=
                    crate::host::s1_allocated(pt_cx, 1)?.saturating_sub(dir_b as usize as u64);
            }
            ag.nested_bytes = nested;
            Ok(bytes + nested)
        }
    }
}
pub fn gen_can_spill_impl(ag_u64: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        let (ag, naggs) = {
            let ag = &*ag_u64.cast::<CAggGen>();
            (ag, (*ag.spec).naggs)
        };
        for &ga in guard::opt_slice(ag.agg, naggs.max(0) as usize) {
            if ga.is_null() {
                continue;
            }
            let f4 = crate::host::s1_aggregate_properties(ga.cast())?;
            let (transtype, fl) = (f4.2 as u32, f4.3);
            let gah = &*ga;
            let aggtype = (native_ast::agg_info((gah.r#ref) as *const _) >> 32) as u32;
            if gah.sorted
                || (fl & 4) == 0
                || (transtype == INTERNALOID && (fl & 8) == 0)
                || anon_rec(transtype)?
                || anon_rec(aggtype)?
            {
                return Ok(false);
            }
            for k in 0..(gah.nargs as usize) {
                if anon_rec((*gah.arg.add(k)).typid)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
pub fn gen_attr_step(n: *mut sift_abi::PgNode, vars_ptr: *mut u64) -> Result<u64, SiftError> {
    unsafe {
        if !n.is_null() && native_ast::tag(n.cast_const()) == TAG_VAR {
            let vp = native_ast::var_info(n.cast_const());
            let (vno, vatt) = (vp & 0xffff, (vp >> 16) & 0xffff);
            let mut vl = (*vars_ptr) as usize as *mut sift_abi::PgList;
            let nv = native_ast::length(vl.cast_const()) as i64;
            let mut at = -1i64;
            for i in 0..nv {
                let wp = native_ast::var_info((native_ast::nth(vl.cast_const(), i)) as *const _);
                if (wp & 0xffff) == vno && ((wp >> 16) & 0xffff) == vatt {
                    at = i;
                }
            }
            if at < 0 {
                vl = (crate::host::s1_append(
                    vl.cast(),
                    native_ast::copy(n.cast_const())? as usize as *mut c_void,
                )?)
                .cast();
                *vars_ptr = vl as usize as u64;
                at = native_ast::length(vl.cast_const()) as i64 - 1;
            }
            let vt = native_ast::var_type(n.cast_const());
            let vm = native_ast::typmod(n.cast_const())? as i64;
            let vc = native_ast::var_collation(n.cast_const());
            return Ok(crate::host::s1_make_variable(vt, vc, at + 1, vm)?);
        }
        crate::host::s1_mutate_tree(n.cast(), 86, vars_ptr.cast())
            .map(|node| (node) as usize as u64)
    }
}
fn eval_const_arg(
    expr: *mut c_void,
    cx: *mut c_void,
    typid: u32,
) -> Result<(u64, bool), SiftError> {
    let ec = crate::host::s1_expression_context(ptr::null_mut())?;
    let st = crate::host::s1_init_expr(expr, ptr::null_mut())?;
    let ev = crate::host::s1_evaluate(st, ec)?;
    let (mut d, nl) = (ev.0, ev.1 != 0);
    let tb = crate::host::s1_ast_type_layout(u64::from(typid))?;
    let (len, bv) = ((tb & 0xffff) as u16, ((tb >> 16) & 1) != 0);
    if !nl {
        let old = crate::host::s1_switch(cx);
        d = crate::host::s1_copy_datum(
            d,
            i64::from(u64::from(bv) != 0),
            i64::from(u64::from(len) as i16),
        )?;
        let _ = crate::host::s1_switch(old);
    }
    let _ = crate::host::s1_free_expression_context(ec)?;
    Ok((d, nl))
}
fn var_attno(var: *mut sift_abi::PgNode) -> c_int {
    c_int::from(((native_ast::var_info(var.cast_const()) >> 16) & 0xffff) as i16)
}
pub fn gen_agg_new(gen_u64: *mut c_void, aref: u64, j: usize) -> Result<*mut c_void, SiftError> {
    unsafe {
        let ag = &mut *gen_u64.cast::<CAggGen>();
        let rargs = native_ast::agg_args(aref as *const _) as usize as *mut sift_abi::PgList;
        let nargs = native_ast::length(rargs.cast_const()) as i64;
        let mut ntrans = 0i64;
        for i in 0..nargs {
            if (native_ast::target_info((native_ast::nth(rargs.cast_const(), i)) as *const _) & 1)
                == 0
            {
                ntrans += 1;
            }
        }
        let ga_u64 = crate::host::s1_open_generic_aggregate(
            gen_u64,
            aref as usize as *mut c_void,
            j as u64,
            ntrans as u64,
        )? as usize as *mut c_void;
        let ga = &mut *ga_u64.cast::<CAggGenAggHead>();
        let cx = ag.cx;
        let old = crate::host::s1_switch(cx);
        let dir_list = crate::host::s1_aggregate_checks(aref)?.1 as usize as *mut sift_abi::PgList;
        let ndir = native_ast::length(dir_list.cast_const()) as i64;
        for i in 0..ndir {
            let d_expr =
                native_ast::nth(dir_list.cast_const(), i) as usize as *mut sift_abi::PgNode;
            let (dv, dn) = eval_const_arg(
                d_expr.cast(),
                cx,
                native_ast::expr_type(d_expr.cast_const())? as u32,
            )?;
            let _ = crate::host::s1_set_direct_argument(
                ga_u64,
                i as u64 as usize as *mut c_void,
                dv,
                u64::from(dn),
            )?;
        }
        let mut atts: Vec<c_int> = Vec::new();
        for i in 0..nargs {
            let te_expr =
                native_ast::target_expr((native_ast::nth(rargs.cast_const(), i)) as *const _)
                    as usize as *mut c_void;
            let vl = (crate::host::s1_var_clause(
                te_expr,
                i64::from(pg_layout().pvc_recurse_placeholders),
            )?)
            .cast::<sift_abi::PgList>();
            for vi in 0..(native_ast::length(vl.cast_const()) as i64) {
                let att = var_attno(
                    native_ast::nth(vl.cast_const(), vi) as usize as *mut sift_abi::PgNode
                );
                if !atts.contains(&att) {
                    atts.push(att);
                }
            }
        }
        ga.ncols = atts.len() as c_int;
        let (spec, call) = (&*ag.spec, &*ga.spec);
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
            let te_expr =
                native_ast::target_expr((native_ast::nth(rargs.cast_const(), i)) as *const _)
                    as usize as *mut sift_abi::PgNode;
            let pe = native_ast::strip(te_expr.cast_const()) as usize as *mut sift_abi::PgNode;
            let vars = (crate::host::s1_var_clause(
                pe.cast(),
                i64::from(pg_layout().pvc_recurse_placeholders),
            )?)
            .cast::<sift_abi::PgList>();
            let nvars = native_ast::length(vars.cast_const()) as usize;
            let arg = &mut *ga.arg.add(i as usize);
            arg.typid = native_ast::expr_type(te_expr.cast_const())? as u32;
            arg.varies = nvars > 0;
            if nvars == 0 {
                let (kv, kn) = eval_const_arg(te_expr.cast(), cx, arg.typid)?;
                arg.k = kv;
                arg.knull = kn;
            } else if native_ast::tag(pe.cast_const()) == TAG_VAR {
                let att = var_attno(pe);
                if let Some(pos) = atts.iter().position(|&a| a == att) {
                    arg.col = pos as c_int;
                }
            } else {
                arg.expr = crate::host::s1_init_expr(te_expr.cast(), ptr::null_mut())?;
                let buf = (crate::host::s1_context_alloc(cx, (nvars * size_of::<c_int>()) as u64)?)
                    .cast::<c_int>();
                arg.var = buf;
                arg.nvars = 0;
                for vi in 0..nvars {
                    let att = var_attno(native_ast::nth(vars.cast_const(), vi as i64) as usize
                        as *mut sift_abi::PgNode);
                    if let Some(pos) = atts.iter().position(|&a| a == att) {
                        *buf.add(arg.nvars as usize) = pos as c_int;
                        arg.nvars += 1;
                    }
                }
            }
        }
        let _ = crate::host::s1_approx_vec_ok(ga_u64)?;
        let _ = crate::host::s1_switch(old);
        Ok(ga_u64)
    }
}
pub fn sift_agg_spec_has_gen(spec: *const c_void) -> bool {
    s1_enter(entries::spec_has_gen_entry, S1Io::handles([handle(spec)]))[0] != 0
}
pub unsafe extern "C" fn sift_agg_vec_of_gen(spec: *const c_void, v: c_int) -> bool {
    s1_enter(
        entries::vec_of_gen_entry,
        S1Io::handles([handle(spec)]).ints([i64::from(v)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_gen_fits(spec: *const c_void, groups: f64) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let mut io = S1Io::handles([handle(spec)]).floats([groups]);
            entries::gen_fits_entry(&mut io)?;
            Ok(io.out[0] != 0)
        })
    }
}
pub unsafe extern "C" fn sift_agg_gen_compile(
    p: *mut c_void,
    a: *mut c_void,
    out: *mut c_void,
) -> *mut c_void {
    s1_enter(
        entries::gen_compile_entry,
        S1Io::handles([handle(p), handle(a), handle(out)]),
    )[0] as usize as *mut c_void
}
pub unsafe fn sift_agg_gen_serial_why(
    root: *mut sift_abi::HostPlannerInfo,
    a: *const c_void,
) -> *const c_char {
    s1_enter(
        entries::gen_serial_why_entry,
        S1Io::handles([handle(root), handle(a)]),
    )[0] as usize as *const c_char
}
pub fn agg_gen_new(spec: *const c_void, cx: *mut c_void, limit: u64) -> *mut c_void {
    s1_enter(
        entries::agg_gen_new_entry,
        S1Io::handles([handle(spec), handle(cx)]).word(2, limit),
    )[0] as usize as *mut c_void
}
pub fn agg_gen_free(ag: *mut c_void) {
    let _ = s1_enter(entries::agg_gen_free_entry, S1Io::handles([handle(ag)]));
}
pub unsafe extern "C" fn agg_gen_fold(
    ag: *mut c_void,
    j: c_int,
    acc: *mut c_void,
    argvec: *const *mut c_void,
    r: u16,
) {
    let _ = s1_enter(
        entries::agg_gen_fold_entry,
        S1Io::handles([handle(ag), handle(acc), handle(argvec)]).ints([i64::from(j), i64::from(r)]),
    );
}
pub fn agg_gen_combine(ag: *mut c_void, j: c_int, d: *mut c_void, s: *const c_void) {
    let _ = s1_enter(
        entries::agg_gen_combine_entry,
        S1Io::handles([handle(ag), handle(d), handle(s)]).ints([i64::from(j)]),
    );
}
pub unsafe extern "C" fn agg_gen_datum(
    ag: *mut c_void,
    j: c_int,
    acc: *mut c_void,
    isnull: *mut bool,
) -> usize {
    let out = s1_enter(
        entries::agg_gen_datum_entry,
        S1Io::handles([handle(ag), handle(acc)]).ints([i64::from(j)]),
    );
    unsafe { *isnull = out[1] != 0 };
    out[0] as usize
}
pub fn agg_gen_finish(ag: *mut c_void, g: *mut c_void) {
    let _ = s1_enter(
        entries::agg_gen_finish_entry,
        S1Io::handles([handle(ag), handle(g)]),
    );
}
pub fn agg_gen_state_stream(
    ag: *mut c_void,
    j: c_int,
    acc: *const c_void,
    out: *mut c_void,
    buf: *mut c_void,
    first: bool,
) -> bool {
    s1_enter(
        entries::agg_gen_state_stream_entry,
        S1Io::handles([handle(ag), handle(acc), handle(out), handle(buf)])
            .ints([i64::from(j), i64::from(first)]),
    )[0] != 0
}
pub fn agg_gen_state_put(ag: *mut c_void, j: c_int, acc: *const c_void, buf: *mut c_void) {
    let _ = s1_enter(
        entries::agg_gen_state_put_entry,
        S1Io::handles([handle(ag), handle(acc), handle(buf)]).ints([i64::from(j)]),
    );
}
pub unsafe fn agg_gen_state_take(
    ag: *mut c_void,
    j: c_int,
    dst: *mut c_void,
    src: *const c_void,
    tail: *const c_char,
) -> *const c_char {
    {
        s1_enter(
            entries::agg_gen_state_take_entry,
            S1Io::handles([handle(ag), handle(dst), handle(src), handle(tail)])
                .ints([i64::from(j)]),
        )[0] as usize as *const c_char
    }
}
pub fn agg_gen_hold(ag: *mut c_void) {
    let _ = s1_enter(entries::agg_gen_hold_entry, S1Io::handles([handle(ag)]));
}
pub fn agg_gen_release(ag: *mut c_void) {
    let _ = s1_enter(entries::agg_gen_release_entry, S1Io::handles([handle(ag)]));
}
pub fn agg_gen_restart(ag: *mut c_void) {
    let _ = s1_enter(entries::agg_gen_restart_entry, S1Io::handles([handle(ag)]));
}
pub unsafe fn agg_gen_unbound(ag: *mut c_void) {
    let _ = s1_enter(entries::agg_gen_unbound_entry, S1Io::handles([handle(ag)]));
}
pub unsafe fn agg_gen_bytes(ag: *const c_void) -> u64 {
    s1_enter(entries::agg_gen_bytes_entry, S1Io::handles([handle(ag)]))[0]
}
pub unsafe fn agg_gen_can_spill(ag: *const c_void) -> bool {
    s1_enter(
        entries::agg_gen_can_spill_entry,
        S1Io::handles([handle(ag)]),
    )[0] != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_keep_result(
    ag: *mut c_void,
    ga: *mut c_void,
    acc: *mut c_void,
    value: usize,
    isnull: bool,
) {
    let _ = s1_enter(
        entries::agg_gen_keep_result_entry,
        S1Io::handles([handle(ag), handle(ga), handle(acc)])
            .word(3, value as u64)
            .ints([i64::from(isnull)]),
    );
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_sort_put_weighted(
    s: *mut c_void,
    sid: u32,
    args: *const usize,
    nulls: *const bool,
    count: i64,
) {
    let _ = s1_enter(
        entries::agg_gen_sort_put_weighted_entry,
        S1Io::handles([handle(s), ptr::null(), handle(args), handle(nulls)])
            .word(1, u64::from(sid))
            .ints([count]),
    );
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn agg_gen_sort_each(
    s: *mut c_void,
    fn_ptr: *const c_void,
    arg: *mut c_void,
) {
    let _ = s1_enter(
        entries::agg_gen_sort_each_entry,
        S1Io::handles([handle(s), handle(fn_ptr), handle(arg)]),
    );
}
