//! Direct `#[unsafe(no_mangle)] extern "C"` exports for `filter`, `expr`, and `gen`
//! planner symbols (eliminating C wrapper boilerplate from `agg_plan_leaf_ast.c`).

use crate::agg::plan::qual::exports::p2u;
use core::ffi::{c_char, c_int, c_void};

use crate::agg::plan::expr::compile as s1_expr;
use crate::agg::plan::qual::clause as s1_filter;
use crate::agg::plan::s1::host::{S1Io, s1_pg_call, s1_pg_ptr};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggDerive;

#[inline]
unsafe fn call_filter(entry: u32, a: [u64; 6], i0: i64) -> u64 {
    // SAFETY: caller is a PG C entrypoint.
    unsafe {
        s1_pg_call(0u64, || {
            let mut io = S1Io {
                a,
                i: [i0, 0, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            s1_filter::dispatch(entry, &mut io)?;
            Ok(io.out[0])
        })
    }
}

#[inline]
unsafe fn call_expr(entry: u32, a: [u64; 6], i0: i64, i1: i64) -> [u64; 4] {
    // SAFETY: caller is a PG C entrypoint.
    unsafe {
        s1_pg_call([0u64; 4], || {
            let mut io = S1Io {
                a,
                i: [i0, i1, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            s1_expr::dispatch(entry, &mut io)?;
            Ok(io.out)
        })
    }
}

// ---- filter (entries 1..5) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_clause_make(
    cx: *mut c_void,
    q: *const c_void,
    s: *mut c_void,
    o: *mut c_void,
    c: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_filter(1, [p2u(cx), p2u(q), p2u(s), p2u(o), p2u(c), 0], 0) != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_clause_make_params(
    cx: *mut c_void,
    q: *const c_void,
    s: *mut c_void,
    o: *mut c_void,
    c: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_filter(2, [p2u(cx), p2u(q), p2u(s), p2u(o), p2u(c), 0], 0) != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_clause_make_exec(
    cx: *mut c_void,
    q: *const c_void,
    s: *mut c_void,
    p: *mut c_void,
    e: *mut c_void,
    au: bool,
    o: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_filter(
            3,
            [p2u(cx), p2u(q), p2u(s), p2u(o), p2u(p), p2u(e)],
            i64::from(au),
        ) != 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_clause_bind(
    cx: *mut c_void,
    q: *const c_void,
    s: *const c_void,
    o: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_filter(4, [p2u(cx), p2u(q), p2u(s), p2u(o), 0, 0], 0) != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_filter_fold(a: *mut c_void) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_filter(5, [p2u(a), 0, 0, 0, 0, 0], 0) as usize as *mut c_void }
}

// ---- expr (entries 20..52) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_exec(e: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(20, [p2u(e), 0, 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_case_count_pred(
    e: *const c_void,
    sum: bool,
    res: *mut *const c_void,
) -> *const c_void {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*res` when non-null.
    let out = unsafe { call_expr(21, [p2u(e), 0, 0, 0, 0, 0], i64::from(sum), 0) };
    if out[0] != 0 && !res.is_null() {
        // SAFETY: caller provides writable `res`.
        unsafe { *res = out[1] as usize as *const c_void };
    }
    out[0] as usize as *const c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_strip_zero_interval(e: *const c_void) -> *const c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(22, [p2u(e), 0, 0, 0, 0, 0], 0, 0)[0] as usize as *const c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_plan_ok(root: *mut c_void, e: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(23, [p2u(root), p2u(e), 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_plan_ok_bound(
    root: *mut c_void,
    e: *const c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(23, [p2u(root), p2u(e), 0, 0, 0, 0], 1, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_vars(
    e: *const c_void,
    relid: u32,
    elem_relid: u32,
    vars: *mut *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*vars`.
    let out = unsafe {
        call_expr(
            24,
            [p2u(e), u64::from(relid), u64::from(elem_relid), 0, 0, 0],
            0,
            0,
        )
    };
    if !vars.is_null() {
        // SAFETY: caller provides writable `vars`.
        unsafe { *vars = out[1] as usize as *mut c_void };
    }
    out[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_renumber(
    e: *const c_void,
    relid: u32,
    elem_relid: u32,
    vars: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        s1_pg_ptr(|| {
            s1_expr::pgexpr_renumber(p2u(e), u64::from(relid), u64::from(elem_relid), p2u(vars))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive_of(
    root: *mut c_void,
    rs: *const c_void,
    relid: u32,
    e: *mut c_void,
    needs_column: bool,
    d: *mut c_void,
    restype: *mut u32,
    items: *mut *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*restype` when non-null.
    let out = unsafe {
        call_expr(
            26,
            [
                p2u(root),
                p2u(rs),
                u64::from(relid),
                p2u(e),
                p2u(d),
                p2u(items.cast()),
            ],
            i64::from(needs_column),
            0,
        )
    };
    if out[0] != 0 && !restype.is_null() {
        // SAFETY: caller provides writable `restype`.
        unsafe { *restype = out[1] as u32 };
    }
    out[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_item_at(s: *const c_void, at: c_int, out: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(27, [p2u(s), p2u(out), 0, 0, 0, 0], i64::from(at), 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_item(
    s: *const c_void,
    d: *const CSiftAggDerive,
    out: *mut c_void,
) {
    // SAFETY: `d` is a valid `CSiftAggDerive` pointer.
    let at = unsafe { (*d).aux };
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(27, [p2u(s), p2u(out), 0, 0, 0, 0], i64::from(at), 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_vec_type(s: *const c_void, d: *const c_void) -> u32 {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(28, [p2u(s), p2u(d), 0, 0, 0, 0], 0, 0)[0] as u32 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_sourceless(s: *const c_void, d: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(29, [p2u(s), p2u(d), 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derive_vec_type(s: *const c_void, d: *const c_void) -> u32 {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(30, [p2u(s), p2u(d), 0, 0, 0, 0], 0, 0)[0] as u32 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_pg_inputs(s: *const c_void) -> c_int {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(31, [p2u(s), 0, 0, 0, 0, 0], 0, 0)[0] as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_serial_why(
    root: *mut c_void,
    s: *const c_void,
) -> *const c_char {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(32, [p2u(root), p2u(s), 0, 0, 0, 0], 0, 0)[0] as usize as *const c_char }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_spec_expr_serial_why(
    root: *mut c_void,
    s: *const c_void,
) -> *const c_char {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(33, [p2u(root), p2u(s), 0, 0, 0, 0], 0, 0)[0] as usize as *const c_char }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_reset_cache(x: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(34, [p2u(x), 0, 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_open(
    cx: *mut c_void,
    ps: *mut c_void,
    e: *mut c_void,
    nin: c_int,
    inp: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_expr(
            35,
            [p2u(cx), p2u(ps), p2u(e), p2u(inp), 0, 0],
            i64::from(nin),
            0,
        )[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_eval_one(
    x: *mut c_void,
    inp: *const *const c_void,
    r: u16,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(36, [p2u(x), p2u(inp.cast()), 0, 0, 0, 0], i64::from(r), 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_eval(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(37, [p2u(x), p2u(inp.cast()), p2u(bs), 0, 0, 0], 3, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_coal_derive(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
    out: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(37, [p2u(x), p2u(inp.cast()), p2u(bs), p2u(out), 0, 0], 4, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive_row(
    x: *mut c_void,
    inp: *const *const c_void,
    r: u16,
    out: *mut c_void,
    all_valid: *mut bool,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_expr(
            37,
            [
                p2u(x),
                p2u(inp.cast()),
                0,
                p2u(out),
                p2u(all_valid.cast()),
                0,
            ],
            5,
            i64::from(r),
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
    out: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(37, [p2u(x), p2u(inp.cast()), p2u(bs), p2u(out), 0, 0], 6, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_resolve(x: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(38, [p2u(x), 0, 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive_end(
    x: *mut c_void,
    bs: *const c_void,
    all_valid: bool,
    out: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_expr(
            39,
            [p2u(x), p2u(bs), p2u(out), 0, 0, 0],
            i64::from(all_valid),
            0,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive_begin(x: *mut c_void, out: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_expr(40, [p2u(x), p2u(out), 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_bind(
    cx: *mut c_void,
    s: *const c_void,
    d: *const c_void,
    col: *const c_void,
    arg: *mut c_void,
    inp: *mut *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_expr(
            41,
            [p2u(cx), p2u(s), p2u(d), p2u(col), p2u(arg), p2u(inp.cast())],
            0,
            0,
        )[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_of(
    cx: *mut c_void,
    s: *const c_void,
    d: *const c_void,
    it: *const c_void,
    pin: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_expr(42, [p2u(cx), p2u(s), p2u(d), p2u(it), p2u(pin), 0], 0, 0)[0] as usize
            as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_has_float_sum_avg(spec: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(43, [p2u(spec), 0, 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_ext_exprs(x: *const c_void) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(44, [p2u(x), 0, 0, 0, 0, 0], 0, 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_derive_of(
    rs: *const c_void,
    e: *const c_void,
    d: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(45, [p2u(rs), p2u(e), p2u(d), 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_derive(
    d: *const c_void,
    cond: *const *mut c_void,
    prefix: *const c_void,
    nprefix: c_int,
    bs: *const c_void,
    o: *mut c_void,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_expr(
            46,
            [p2u(d), p2u(cond.cast()), p2u(prefix), p2u(bs), p2u(o), 0],
            i64::from(nprefix),
            0,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_filter_to_case(a: *const c_void) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_expr(47, [p2u(a), 0, 0, 0, 0, 0], 0, 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_bind_agg(a: *const c_void, nonempty_groups: bool) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_expr(48, [p2u(a), 0, 0, 0, 0, 0], i64::from(nonempty_groups), 0)[0] as usize
            as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_rewrite_aggs_opts(
    expr: *mut c_void,
    rewrite: bool,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_expr(50, [p2u(expr), 0, 0, 0, 0, 0], i64::from(rewrite), 0)[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_rewrite_tlist_opts(
    tlist: *mut c_void,
    rewrite: bool,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_expr(51, [p2u(tlist), 0, 0, 0, 0, 0], i64::from(rewrite), 0)[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_rewrite_target_opts(
    target: *const c_void,
    rewrite: bool,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_expr(52, [p2u(target), 0, 0, 0, 0, 0], i64::from(rewrite), 0)[0] as usize
            as *mut c_void
    }
}
