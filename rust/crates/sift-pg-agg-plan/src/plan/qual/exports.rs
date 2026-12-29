pub use crate::pg::p2u;
use crate::plan::qual::batch;
use crate::plan::qual::jsonb::eval;
use crate::plan::s1::host::{S1Io, handle, s1_enter};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
pub unsafe extern "C" fn sift_agg_pgqual_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> bool {
    s1_enter(
        batch::pgqual_plan_ok_entry,
        S1Io::handles([handle(root), handle(inp), handle(clause)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_pgqual_prepare(
    cx: *mut sift_abi::PgNode,
    ps: *mut sift_abi::PgNode,
    quals: *const sift_abi::PgNode,
    ordered: bool,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        batch::pgqual_prepare_entry,
        S1Io::handles([handle(cx), handle(ps), handle(quals)]).ints([i64::from(ordered)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_bq_plan_stage(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> c_int {
    s1_enter(
        batch::bq_plan_stage_entry,
        S1Io::handles([handle(root), handle(inp), handle(clause)]),
    )[0] as c_int
}
pub unsafe extern "C" fn sift_agg_bq_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> bool {
    s1_enter(
        batch::bq_plan_ok_entry,
        S1Io::handles([handle(root), handle(inp), handle(clause)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_bq_step(clause: *const sift_abi::PgNode) -> i64 {
    s1_enter(batch::bq_step_entry, S1Io::handles([handle(clause)]))[0] as i64
}
pub unsafe extern "C" fn sift_agg_bq_clause_stage(
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> c_int {
    s1_enter(
        batch::bq_clause_stage_entry,
        S1Io::handles([handle(inp), handle(clause)]),
    )[0] as c_int
}
pub unsafe extern "C" fn sift_agg_bq_vx_stable(
    inp: *const sift_abi::PgNode,
    quals: *const sift_abi::PgNode,
) -> bool {
    s1_enter(
        batch::bq_vx_stable_entry,
        S1Io::handles([handle(inp), handle(quals)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_bq_runs_pg(
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> bool {
    s1_enter(
        batch::bq_runs_pg_entry,
        S1Io::handles([handle(inp), handle(clause)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_bq_pg_clauses(
    ix: *const sift_abi::PgNode,
    vqual: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        batch::bq_pg_clauses_entry,
        S1Io::handles([handle(ix), handle(vqual)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
fn open_batch(
    entry: fn(&mut S1Io) -> Result<(), SiftError>,
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    inp: *const sift_abi::PgNode,
    col: *const sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    ex: *const sift_abi::PgNode,
    ord: bool,
) -> *mut sift_abi::PgNode {
    let io = S1Io::handles([
        cx.cast_const().cast(),
        q.cast(),
        inp.cast(),
        col.cast(),
        arg.cast_const().cast(),
        ex.cast(),
    ])
    .ints([i64::from(ord)]);
    s1_enter(entry, io)[0] as usize as *mut sift_abi::PgNode
}
pub unsafe extern "C" fn sift_agg_bq_open(
    cx: *mut sift_abi::HostMemCtx,
    q: *const sift_abi::PgList,
    inp: *const sift_abi::handles::SiftAggInput,
    col: *const c_void,
    arg: *mut c_void,
    ex: *const sift_abi::handles::SiftAggExec,
    ord: bool,
) -> *mut sift_abi::handles::SiftAggBq {
    let cx: *mut sift_abi::PgNode = cx.cast();
    let q: *const sift_abi::PgNode = q.cast();
    let inp: *const sift_abi::PgNode = inp.cast();
    let ex: *const sift_abi::PgNode = ex.cast();
    open_batch(
        batch::bq_open_entry,
        cx,
        q,
        inp,
        col.cast(),
        arg.cast(),
        ex,
        ord,
    )
    .cast()
}
pub unsafe extern "C" fn sift_agg_bq_uncast(
    quals: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    (s1_enter(batch::bq_uncast_entry, S1Io::handles([handle(quals)]))[0] as usize
        as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_bq_open_uncast(
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    inp: *const sift_abi::PgNode,
    col: *const sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    ex: *const sift_abi::PgNode,
    ord: bool,
) -> *mut sift_abi::PgNode {
    open_batch(
        batch::bq_open_uncast_entry,
        cx.cast(),
        q.cast(),
        inp.cast(),
        col.cast(),
        arg.cast(),
        ex.cast(),
        ord,
    )
    .cast()
}
pub unsafe extern "C" fn sift_agg_bq_filter(
    bq: *mut sift_abi::handles::SiftAggBq,
    bs: *mut sift_abi::handles::SiftBatchSel,
) {
    let bq: *mut sift_abi::PgNode = bq.cast();
    let bs: *mut sift_abi::PgNode = bs.cast();
    let _ = s1_enter(
        batch::bq_filter_entry,
        S1Io::handles([handle(bq), handle(bs)]),
    );
}
pub unsafe extern "C" fn sift_agg_bq_limit_text_pruning(
    bq: *mut sift_abi::PgNode,
    safe_prefix: c_int,
    nquals: c_int,
) {
    let _ = s1_enter(
        batch::bq_limit_text_pruning_entry,
        S1Io::handles([handle(bq)]).ints([i64::from(safe_prefix), i64::from(nquals)]),
    );
}
pub unsafe fn sift_agg_bq_text(
    bq: *const sift_abi::handles::SiftAggBq,
    next: *mut c_int,
    attno: *mut i16,
) -> *const sift_abi::handles::SiftTextQual {
    let bq: *const sift_abi::PgNode = bq.cast();
    (s1_enter(
        batch::bq_text_entry,
        S1Io::handles([handle(bq), handle(next), handle(attno)]),
    )[0] as usize as *const sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_qual_private_strategy(opno: u32, opfamily: u32) -> c_int {
    s1_enter(
        batch::qual_private_strategy_entry,
        S1Io::handles([])
            .word(0, u64::from(opno))
            .word(1, u64::from(opfamily)),
    )[0] as c_int
}
pub unsafe extern "C" fn sift_agg_qual_like_exact(pattern: *const sift_abi::PgNode) -> bool {
    s1_enter(
        batch::qual_like_exact_entry,
        S1Io::handles([handle(pattern)]),
    )[0] != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_scankeys(
    ps: *mut sift_abi::handles::PlanState,
    jsonqual: *mut sift_abi::PgList,
    index: *mut sift_abi::HostRel,
    quals: *mut sift_abi::PgList,
    extra: c_int,
    keys: *mut *mut sift_abi::handles::ScanKeyData,
    nkeys: *mut c_int,
    rtkeys: *mut *mut sift_abi::handles::IndexRuntimeKeyInfo,
    nrt: *mut c_int,
) {
    let ps: *mut sift_abi::PgNode = ps.cast();
    let jsonqual: *mut sift_abi::PgNode = jsonqual.cast();
    let keys: *mut *mut sift_abi::PgNode = keys.cast();
    let rtkeys: *mut *mut sift_abi::PgNode = rtkeys.cast();
    let outp = [
        keys.cast::<c_void>(),
        nkeys.cast::<c_void>(),
        rtkeys.cast::<c_void>(),
        nrt.cast::<c_void>(),
    ];
    let _ = s1_enter(
        batch::qual_scankeys_entry,
        S1Io::handles([
            handle(ps),
            handle(jsonqual),
            handle(index),
            handle(quals),
            handle(outp.as_ptr()),
        ])
        .ints([i64::from(extra)]),
    );
}
pub unsafe fn sift_agg_qual_eval_null_test(
    guard: *const sift_abi::handles::NullTest,
    params: *mut sift_abi::handles::ParamListInfoData,
    result: *mut bool,
) -> bool {
    let guard: *const sift_abi::PgNode = guard.cast();
    let params: *mut sift_abi::PgNode = params.cast();
    let out = s1_enter(
        batch::qual_eval_null_test_entry,
        S1Io::handles([handle(guard), handle(params)]),
    );
    if out[0] != 0 && !result.is_null() {
        unsafe { *result = out[1] != 0 };
    }
    out[0] != 0
}
pub unsafe fn sift_agg_qual_optional_param(
    clause: *const sift_abi::handles::Expr,
    guard_out: *mut *mut sift_abi::handles::NullTest,
) -> *mut sift_abi::handles::Expr {
    let clause: *const sift_abi::PgNode = clause.cast();
    let guard_out: *mut *mut sift_abi::PgNode = guard_out.cast();
    let out = s1_enter(
        batch::qual_optional_param_entry,
        S1Io::handles([handle(clause)]),
    );
    if out[0] != 0 && !guard_out.is_null() {
        unsafe { *guard_out = out[1] as usize as *mut sift_abi::PgNode };
    }
    (out[0] as usize as *mut sift_abi::PgNode).cast()
}
pub unsafe extern "C" fn sift_agg_qual_plan_optional(
    spec: *const c_void,
    index: *mut sift_abi::HostRel,
    iq_out: *mut *mut c_void,
    vq_out: *mut *mut c_void,
    pn_out: *mut c_int,
) -> bool {
    let out = s1_enter(
        batch::qual_plan_optional_entry,
        S1Io::handles([handle(spec), handle(index)]),
    );
    if out[0] == 0 {
        return false;
    }
    unsafe {
        *iq_out = (out[1] as usize as *mut sift_abi::PgNode).cast();
        *vq_out = (out[2] as usize as *mut sift_abi::PgNode).cast();
        *pn_out = out[3] as c_int;
    }
    true
}
pub unsafe extern "C" fn sift_agg_qual_specialize_optional(
    spec: *mut c_void,
    index: *mut sift_abi::HostRel,
    allow_ext_where: bool,
) -> bool {
    s1_enter(
        batch::qual_specialize_optional_entry,
        S1Io::handles([handle(spec), handle(index)]).ints([i64::from(allow_ext_where)]),
    )[0] != 0
}
pub unsafe fn sift_agg_split_quals(
    cx: *mut sift_abi::HostMemCtx,
    root: *mut sift_abi::HostPlannerInfo,
    quals: *const sift_abi::PgList,
    relid: u32,
    params: *mut sift_abi::handles::ParamListInfoData,
    inp: *mut sift_abi::handles::SiftAggInput,
    out: *mut sift_abi::PgNode,
) -> bool {
    let cx: *mut sift_abi::PgNode = cx.cast();
    let params: *mut sift_abi::PgNode = params.cast();
    let inp: *mut sift_abi::PgNode = inp.cast();
    {
        let io = S1Io::handles([
            handle(cx),
            handle(root),
            handle(quals),
            handle(params),
            handle(inp),
            handle(out),
        ]);
        s1_enter(batch::split_quals_entry, io.ints([i64::from(relid)]))[0] != 0
    }
}
pub unsafe fn sift_agg_split_quals_columns(
    inp: *mut sift_abi::handles::SiftAggInput,
    sq: *const sift_abi::PgNode,
) {
    let inp: *mut sift_abi::PgNode = inp.cast();
    let _ = s1_enter(
        batch::split_quals_columns_entry,
        S1Io::handles([handle(inp), handle(sq)]),
    );
}
pub unsafe fn sift_agg_source_over_quals(
    cx: *mut sift_abi::HostMemCtx,
    inner: *mut sift_abi::handles::SiftAggSource,
    inp: *const sift_abi::handles::SiftAggInput,
    sq: *const sift_abi::PgNode,
) -> *mut sift_abi::handles::SiftAggSource {
    let cx: *mut sift_abi::PgNode = cx.cast();
    let inner: *mut sift_abi::PgNode = inner.cast();
    let inp: *const sift_abi::PgNode = inp.cast();
    (s1_enter(
        batch::source_over_quals_entry,
        S1Io::handles([handle(cx), handle(inner), handle(inp), handle(sq)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_contains_quals(
    rel: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        eval::contains_quals_entry,
        S1Io::handles([handle(rel), handle(clause)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_json_payload_member(
    payload: *const c_char,
    len: u32,
    keys: *const sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
    out: *mut *const c_char,
    outlen: *mut u32,
) -> bool {
    unsafe {
        let r = s1_enter(
            eval::json_payload_member_entry,
            S1Io::handles([handle(payload), ptr::null(), handle(keys), handle(cx)])
                .word(1, u64::from(len)),
        );
        {
            *out = r[1] as usize as *const c_char;
            *outlen = r[2] as u32;
        }
        r[0] != 0
    }
}
pub unsafe extern "C" fn sift_agg_rel_leaves(
    rel: *const sift_abi::PgNode,
) -> *const sift_abi::PgNode {
    (s1_enter(eval::rel_leaves_entry, S1Io::handles([handle(rel)]))[0] as usize
        as *const sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_json_doc_att(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    att: *mut c_int,
) -> bool {
    let r = s1_enter(
        eval::json_doc_att_entry,
        S1Io::handles([handle(rel), handle(e)]),
    );
    unsafe { *att = r[1] as c_int };
    r[0] != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_expr_has_jsonb(n: *mut sift_abi::PgNode) -> bool {
    s1_enter(eval::expr_has_jsonb_entry, S1Io::handles([handle(n)]))[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_member(
    e: *const sift_abi::PgNode,
    as_text: bool,
    doc: *mut *const sift_abi::PgNode,
    key: *mut *const c_char,
) -> bool {
    let r = s1_enter(
        eval::json_member_entry,
        S1Io::handles([handle(e)]).ints([i64::from(as_text)]),
    );
    if r[0] == 0 {
        return false;
    }
    unsafe {
        *doc = (r[1] as usize as *const sift_abi::PgNode).cast();
        *key = r[2] as usize as *const c_char;
    }
    true
}
pub unsafe extern "C" fn sift_agg_doc_chain(
    e: *const sift_abi::handles::Expr,
    path: *mut *mut sift_abi::PgList,
) -> *const sift_abi::handles::Var {
    let e: *const sift_abi::PgNode = e.cast();
    let path: *mut *mut sift_abi::PgNode = path.cast();
    let r = s1_enter(eval::doc_chain_entry, S1Io::handles([handle(e)]));
    unsafe { *path = r[1] as usize as *mut sift_abi::PgNode };
    (r[0] as usize as *const sift_abi::PgNode).cast()
}
pub unsafe extern "C" fn sift_agg_json_qual(
    rel: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        eval::json_qual_entry,
        S1Io::handles([handle(rel), handle(clause)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_json_presence(
    rel: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> c_int {
    s1_enter(
        eval::json_presence_entry,
        S1Io::handles([handle(rel), handle(clause)]),
    )[0] as c_int
}
pub unsafe extern "C" fn sift_agg_values_exact(rel: *const sift_abi::PgNode) -> bool {
    s1_enter(eval::values_exact_entry, S1Io::handles([handle(rel)]))[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_group(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> bool {
    s1_enter(
        eval::json_group_entry,
        S1Io::handles([handle(rel), handle(e), handle(out)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_read(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> bool {
    s1_enter(
        eval::json_read_entry,
        S1Io::handles([handle(rel), handle(e), handle(out)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_map_member(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    path: *mut *mut sift_abi::PgNode,
) -> bool {
    let r = s1_enter(
        eval::json_map_member_entry,
        S1Io::handles([handle(rel), handle(e), handle(out)]),
    );
    unsafe { *path = (r[1] as usize as *mut sift_abi::PgNode).cast() };
    r[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_vars(
    rel: *const c_void,
    e: *const c_void,
    values: bool,
    truth: bool,
    member: *const c_void,
    arg: *mut c_void,
) -> *mut c_void {
    (s1_enter(
        eval::json_vars_entry,
        S1Io::handles([handle(rel), handle(e), handle(member), handle(arg)]).ints([i64::from(
            values,
        ) | (i64::from(
            truth,
        )
            << 1)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_json_type_col(
    rel: *const sift_abi::PgNode,
    v: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> bool {
    s1_enter(
        eval::json_type_col_entry,
        S1Io::handles([handle(rel), handle(v), handle(out)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_type_clash(s: *const sift_abi::PgNode) -> bool {
    s1_enter(eval::json_type_clash_entry, S1Io::handles([handle(s)]))[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool {
    s1_enter(
        eval::json_text_unambiguous_entry,
        S1Io::handles([handle(s)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_text_qual(
    rel: *const sift_abi::PgNode,
    op: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    (s1_enter(
        eval::json_text_qual_entry,
        S1Io::handles([handle(rel), handle(op)]),
    )[0] as usize as *mut sift_abi::PgNode)
        .cast()
}
pub unsafe extern "C" fn sift_agg_json_append_scankeys(
    jsonqual: *mut sift_abi::PgNode,
    reloid: u32,
    is_table: bool,
    keys: *mut sift_abi::PgNode,
    nkeys: *mut c_int,
) {
    let _ = s1_enter(
        eval::json_append_scankeys_entry,
        S1Io::handles([handle(jsonqual), ptr::null(), handle(keys), handle(nkeys)])
            .word(1, u64::from(reloid))
            .ints([i64::from(is_table)]),
    );
}
