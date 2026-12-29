use crate::plan::expr::compile as s1_expr;
use crate::plan::qual::clause as s1_filter;
use crate::plan::s1::host::{S1Io, handle, s1_enter, s1_pg_ptr};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_pg_agg_abi::core_expr_str::CSiftAggDerive;
pub unsafe extern "C" fn sift_agg_clause_make(
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
) -> bool {
    s1_enter(
        |io| s1_filter::bind_clause(s1_filter::ParamSource::None, io),
        S1Io::handles([handle(cx), handle(q), handle(s), handle(o), handle(c)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_clause_make_params(
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
) -> bool {
    s1_enter(
        |io| s1_filter::bind_clause(s1_filter::ParamSource::Planner, io),
        S1Io::handles([handle(cx), handle(q), handle(s), handle(o), handle(c)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_clause_make_exec(
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    au: bool,
    o: *mut sift_abi::PgNode,
) -> bool {
    s1_enter(
        |io| s1_filter::bind_clause(s1_filter::ParamSource::Executor, io),
        S1Io::handles([
            handle(cx),
            handle(q),
            handle(s),
            handle(o),
            handle(p),
            handle(e),
        ])
        .ints([i64::from(au)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_clause_bind(
    cx: *mut c_void,
    q: *const c_void,
    s: *const c_void,
    o: *mut c_void,
) -> bool {
    s1_enter(
        |io| s1_filter::bind_clause(s1_filter::ParamSource::Detached, io),
        S1Io::handles([handle(cx), handle(q), handle(s), handle(o)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_filter_fold(a: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    (s1_enter(s1_filter::filter_as_case_entry, S1Io::handles([handle(a)]))[0] as usize
        as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_pgexpr_exec(e: *const c_void) -> bool {
    s1_enter(
        crate::plan::expr::compile::pgexpr_exec_entry,
        S1Io::handles([handle(e)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_case_count_pred(
    e: *const sift_abi::PgNode,
    sum: bool,
    res: *mut *const sift_abi::PgNode,
) -> *const sift_abi::PgNode {
    let out = s1_enter(
        crate::plan::expr::compile::case_count_pred_entry,
        S1Io::handles([handle(e)]).ints([i64::from(sum)]),
    );
    if out[0] != 0 && !res.is_null() {
        unsafe { *res = (out[1] as usize as *const sift_abi::PgNode).cast() };
    }
    (out[0] as usize as *const sift_abi::PgNode).cast()
}
pub unsafe extern "C" fn sift_agg_strip_zero_interval(
    e: *const sift_abi::PgNode,
) -> *const sift_abi::PgNode {
    (s1_enter(
        crate::plan::expr::compile::strip_zero_interval_entry,
        S1Io::handles([handle(e)]),
    )[0] as usize as *const sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_pgexpr_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    e: *const sift_abi::PgNode,
) -> bool {
    s1_enter(
        crate::plan::expr::compile::pgexpr_plan_ok_entry,
        S1Io::handles([handle(root), handle(e)]),
    )[0] != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_vars(
    e: *const c_void,
    relid: u32,
    elem_relid: u32,
    vars: *mut *mut PgList,
) -> bool {
    unsafe {
        let out = s1_enter(
            crate::plan::expr::compile::pgexpr_vars_entry,
            S1Io::handles([handle(e)])
                .word(1, u64::from(relid))
                .word(2, u64::from(elem_relid)),
        );
        if !vars.is_null() {
            *vars = out.get(1).copied().unwrap_or(0) as usize as *mut PgList;
        }
        out.first().copied().unwrap_or(0) != 0
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_renumber(
    e: *const c_void,
    relid: u32,
    elem_relid: u32,
    vars: *const PgList,
) -> *mut c_void {
    unsafe {
        (s1_pg_ptr(|| {
            s1_expr::pgexpr_renumber(
                e.cast_mut().cast(),
                u64::from(relid),
                u64::from(elem_relid),
                vars.cast_mut().cast(),
            )
            .map(|node| node as usize as *mut sift_abi::PgNode)
        }))
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_derive_of(
    root: *mut sift_abi::HostPlannerInfo,
    rs: *const sift_abi::PgNode,
    relid: u32,
    e: *mut sift_abi::PgNode,
    needs_column: bool,
    d: *mut sift_abi::PgNode,
    restype: *mut u32,
    items: *mut *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        let out = s1_enter(
            crate::plan::expr::compile::pgexpr_derive_of_entry,
            S1Io::handles([
                handle(root),
                handle(rs),
                ptr::null(),
                handle(e),
                handle(d),
                handle(items),
            ])
            .word(2, u64::from(relid))
            .ints([i64::from(needs_column)]),
        );
        if out[0] != 0 && !restype.is_null() {
            *restype = out[1] as u32;
        }
        out[0] != 0
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_item_at(
    s: *const sift_abi::PgNode,
    at: c_int,
    out: *mut sift_abi::PgNode,
) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_item_entry,
        S1Io::handles([handle(s), handle(out)]).ints([i64::from(at)]),
    );
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_item(
    s: *const c_void,
    d: *const CSiftAggDerive,
    out: *mut c_void,
) {
    let at = unsafe { (*d).aux };
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_item_entry,
        S1Io::handles([handle(s), handle(out)]).ints([i64::from(at)]),
    );
}
pub unsafe extern "C" fn sift_agg_pgexpr_vec_type(s: *const c_void, d: *const c_void) -> u32 {
    s1_enter(
        crate::plan::expr::compile::pgexpr_vec_type_entry,
        S1Io::handles([handle(s), handle(d)]),
    )[0] as u32
}
pub unsafe extern "C" fn sift_agg_pgexpr_sourceless(s: *const c_void, d: *const c_void) -> bool {
    s1_enter(
        crate::plan::expr::compile::pgexpr_sourceless_entry,
        S1Io::handles([handle(s), handle(d)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_derive_vec_type(s: *const c_void, d: *const c_void) -> u32 {
    s1_enter(
        crate::plan::expr::compile::derive_vec_type_entry,
        S1Io::handles([handle(s), handle(d)]),
    )[0] as u32
}
pub fn sift_agg_spec_pg_inputs(s: *const sift_abi::PgNode) -> c_int {
    s1_enter(
        crate::plan::expr::compile::spec_pg_inputs_entry,
        S1Io::handles([handle(s)]),
    )[0] as i32
}
pub unsafe extern "C" fn sift_agg_spec_serial_why(
    root: *mut sift_abi::HostPlannerInfo,
    s: *const c_void,
) -> *const c_char {
    s1_enter(
        crate::plan::expr::compile::spec_serial_why_entry,
        S1Io::handles([handle(root), handle(s)]),
    )[0] as usize as *const c_char
}
pub unsafe fn sift_agg_spec_expr_serial_why(
    root: *mut sift_abi::HostPlannerInfo,
    s: *const sift_abi::PgNode,
) -> *const c_char {
    s1_enter(
        crate::plan::expr::compile::spec_expr_serial_why_entry,
        S1Io::handles([handle(root), handle(s)]),
    )[0] as usize as *const c_char
}
pub unsafe extern "C" fn sift_agg_pgexpr_reset_cache(x: *mut c_void) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_reset_cache_entry,
        S1Io::handles([handle(x)]),
    );
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_open(
    cx: *mut c_void,
    ps: *mut c_void,
    e: *mut c_void,
    nin: c_int,
    inp: *const c_void,
) -> *mut c_void {
    (s1_enter(
        crate::plan::expr::compile::pgexpr_open_entry,
        S1Io::handles([handle(cx), handle(ps), handle(e), handle(inp)]).ints([i64::from(nin)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_eval_one(
    x: *mut sift_abi::PgNode,
    inp: *const *const sift_abi::PgNode,
    r: u16,
) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_eval_one_entry,
        S1Io::handles([handle(x), handle(inp)]).ints([i64::from(r)]),
    );
}
pub unsafe extern "C" fn sift_agg_pgexpr_eval(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_evaluate_entry,
        S1Io::handles([handle(x), handle(inp), handle(bs)]),
    );
}
pub unsafe fn sift_agg_pgexpr_derive_row(
    x: *mut sift_abi::PgNode,
    inp: *const *const sift_abi::PgNode,
    r: u16,
    out: *mut sift_abi::PgNode,
    all_valid: *mut bool,
) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_derive_row_entry,
        S1Io::handles([handle(x), handle(inp), handle(out), handle(all_valid)])
            .ints([i64::from(r)]),
    );
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
    out: *mut c_void,
) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_derive_entry,
        S1Io::handles([handle(x), handle(inp), handle(bs), handle(out)]),
    );
}
pub unsafe fn sift_agg_pgexpr_derive_end(
    x: *mut sift_abi::PgNode,
    bs: *const sift_abi::PgNode,
    all_valid: bool,
    out: *mut sift_abi::PgNode,
) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_derive_end_entry,
        S1Io::handles([handle(x), handle(bs), handle(out)]).ints([i64::from(all_valid)]),
    );
}
pub unsafe fn sift_agg_pgexpr_derive_begin(x: *mut sift_abi::PgNode, out: *mut sift_abi::PgNode) {
    let _ = s1_enter(
        crate::plan::expr::compile::pgexpr_derive_begin_entry,
        S1Io::handles([handle(x), handle(out)]),
    );
}
pub unsafe extern "C" fn sift_agg_pgexpr_bind(
    cx: *mut sift_abi::PgNode,
    s: *const sift_abi::PgNode,
    d: *const sift_abi::PgNode,
    col: *const sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    inp: *mut *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        crate::plan::expr::compile::pgexpr_bind_entry,
        S1Io::handles([
            handle(cx),
            handle(s),
            handle(d),
            handle(col),
            handle(arg),
            handle(inp),
        ]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_pgexpr_of(
    cx: *mut sift_abi::PgNode,
    s: *const sift_abi::PgNode,
    d: *const sift_abi::PgNode,
    it: *const sift_abi::PgNode,
    pin: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        crate::plan::expr::compile::pgexpr_of_entry,
        S1Io::handles([handle(cx), handle(s), handle(d), handle(it), handle(pin)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_has_float_sum_avg(spec: *const c_void) -> bool {
    s1_enter(
        crate::plan::expr::compile::has_float_sum_avg_entry,
        S1Io::handles([handle(spec)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_vn_derive_of(
    rs: *const c_void,
    e: *const c_void,
    d: *mut c_void,
) -> bool {
    s1_enter(
        crate::plan::expr::compile::sift_vn_derive_of_entry,
        S1Io::handles([handle(rs), handle(e), handle(d)]),
    )[0] != 0
}
pub unsafe fn sift_vn_derive(
    d: *const sift_abi::PgNode,
    cond: *const *mut sift_abi::PgNode,
    prefix: *const sift_abi::PgNode,
    nprefix: c_int,
    bs: *const sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) {
    let _ = s1_enter(
        crate::plan::expr::compile::sift_vn_derive_entry,
        S1Io::handles([
            handle(d),
            handle(cond),
            handle(prefix),
            handle(bs),
            handle(o),
        ])
        .ints([i64::from(nprefix)]),
    );
}
pub unsafe extern "C" fn sift_vn_filter_to_case(a: *const c_void) -> *mut c_void {
    (s1_enter(
        crate::plan::expr::compile::sift_vn_filter_to_case_entry,
        S1Io::handles([handle(a)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_vn_bind_agg(a: *const c_void, nonempty_groups: bool) -> *mut c_void {
    (s1_enter(
        crate::plan::expr::compile::sift_vn_bind_agg_entry,
        S1Io::handles([handle(a)]).ints([i64::from(nonempty_groups)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_vn_rewrite_aggs_opts(
    expr: *mut sift_abi::PgNode,
    rewrite: bool,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        crate::plan::expr::compile::sift_vn_rewrite_aggs_opts_entry,
        S1Io::handles([handle(expr)]).ints([i64::from(rewrite)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_vn_rewrite_tlist_opts(
    tlist: *mut PgList,
    rewrite: bool,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        crate::plan::expr::compile::sift_vn_rewrite_tlist_opts_entry,
        S1Io::handles([handle(tlist)]).ints([i64::from(rewrite)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_vn_rewrite_target_opts(
    target: *const sift_abi::PgNode,
    rewrite: bool,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        crate::plan::expr::compile::sift_vn_rewrite_target_opts_entry,
        S1Io::handles([handle(target)]).ints([i64::from(rewrite)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
