pub use crate::pg::p2u;
use crate::plan::qual::batch;
use crate::plan::qual::jsonb::eval;
use crate::plan::s1::host::{S1Io, handle, s1_enter};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
pub unsafe extern "C" fn sift_agg_pgqual_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const c_void,
    clause: *const c_void,
) -> bool {
    s1_enter(
        batch::pgqual_plan_ok_entry,
        S1Io::handles([handle(root), handle(inp), handle(clause)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_pgqual_prepare(
    cx: *mut c_void,
    ps: *mut c_void,
    quals: *const c_void,
    ordered: bool,
) -> *mut c_void {
    s1_enter(
        batch::pgqual_prepare_entry,
        S1Io::handles([handle(cx), handle(ps), handle(quals)]).ints([i64::from(ordered)]),
    )[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_bq_plan_stage(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const c_void,
    clause: *const c_void,
) -> c_int {
    s1_enter(
        batch::bq_plan_stage_entry,
        S1Io::handles([handle(root), handle(inp), handle(clause)]),
    )[0] as i32
}
pub unsafe extern "C" fn sift_agg_bq_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const c_void,
    clause: *const c_void,
) -> bool {
    s1_enter(
        batch::bq_plan_ok_entry,
        S1Io::handles([handle(root), handle(inp), handle(clause)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_bq_step(clause: *const c_void) -> i64 {
    s1_enter(batch::bq_step_entry, S1Io::handles([handle(clause)]))[0] as i64
}
pub unsafe extern "C" fn sift_agg_bq_clause_stage(
    inp: *const c_void,
    clause: *const c_void,
) -> c_int {
    s1_enter(
        batch::bq_clause_stage_entry,
        S1Io::handles([handle(inp), handle(clause)]),
    )[0] as i32
}
pub unsafe extern "C" fn sift_agg_bq_vx_stable(inp: *const c_void, quals: *const c_void) -> bool {
    s1_enter(
        batch::bq_vx_stable_entry,
        S1Io::handles([handle(inp), handle(quals)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_bq_runs_pg(inp: *const c_void, clause: *const c_void) -> bool {
    s1_enter(
        batch::bq_runs_pg_entry,
        S1Io::handles([handle(inp), handle(clause)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_bq_pg_clauses(
    ix: *const c_void,
    vqual: *const c_void,
) -> *mut c_void {
    s1_enter(
        batch::bq_pg_clauses_entry,
        S1Io::handles([handle(ix), handle(vqual)]),
    )[0] as usize as *mut c_void
}
struct OpenBatchArgs {
    entry: fn(&mut S1Io) -> Result<(), SiftError>,
    cx: *mut c_void,
    q: *const c_void,
    inp: *const c_void,
    col: *const c_void,
    arg: *mut c_void,
    ex: *const c_void,
    ord: bool,
}
fn open_batch(
    OpenBatchArgs {
        entry,
        cx,
        q,
        inp,
        col,
        arg,
        ex,
        ord,
    }: OpenBatchArgs,
) -> *mut c_void {
    let io =
        S1Io::handles([cx.cast_const(), q, inp, col, arg.cast_const(), ex]).ints([i64::from(ord)]);
    s1_enter(entry, io)[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_bq_open(
    cx: *mut c_void,
    q: *const c_void,
    inp: *const c_void,
    col: *const c_void,
    arg: *mut c_void,
    ex: *const c_void,
    ord: bool,
) -> *mut c_void {
    open_batch(OpenBatchArgs {
        entry: batch::bq_open_entry,
        cx,
        q,
        inp,
        col,
        arg,
        ex,
        ord,
    })
}
pub unsafe extern "C" fn sift_agg_bq_uncast(quals: *const c_void) -> *mut c_void {
    s1_enter(batch::bq_uncast_entry, S1Io::handles([handle(quals)]))[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_bq_open_uncast(
    cx: *mut c_void,
    q: *const c_void,
    inp: *const c_void,
    col: *const c_void,
    arg: *mut c_void,
    ex: *const c_void,
    ord: bool,
) -> *mut c_void {
    open_batch(OpenBatchArgs {
        entry: batch::bq_open_uncast_entry,
        cx,
        q,
        inp,
        col,
        arg,
        ex,
        ord,
    })
}
pub unsafe extern "C" fn sift_agg_bq_filter(bq: *mut c_void, bs: *mut c_void) {
    let _ = s1_enter(
        batch::bq_filter_entry,
        S1Io::handles([handle(bq), handle(bs)]),
    );
}
pub unsafe extern "C" fn sift_agg_bq_limit_text_pruning(
    bq: *mut c_void,
    safe_prefix: c_int,
    nquals: c_int,
) {
    let _ = s1_enter(
        batch::bq_limit_text_pruning_entry,
        S1Io::handles([handle(bq)]).ints([i64::from(safe_prefix), i64::from(nquals)]),
    );
}
pub fn sift_agg_bq_text(bq: *const c_void, next: *mut c_int, attno: *mut i16) -> *const c_void {
    s1_enter(
        batch::bq_text_entry,
        S1Io::handles([handle(bq), handle(next), handle(attno)]),
    )[0] as usize as *const c_void
}
pub unsafe extern "C" fn sift_agg_qual_private_strategy(opno: u32, opfamily: u32) -> c_int {
    s1_enter(
        batch::qual_private_strategy_entry,
        S1Io::handles([])
            .word(0, u64::from(opno))
            .word(1, u64::from(opfamily)),
    )[0] as i32
}
pub unsafe extern "C" fn sift_agg_qual_like_exact(pattern: *const c_void) -> bool {
    s1_enter(
        batch::qual_like_exact_entry,
        S1Io::handles([handle(pattern)]),
    )[0] != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_scankeys(
    ps: *mut c_void,
    jsonqual: *mut c_void,
    index: *mut sift_abi::HostRel,
    quals: *mut PgList,
    extra: c_int,
    keys: *mut *mut c_void,
    nkeys: *mut c_int,
    rtkeys: *mut *mut c_void,
    nrt: *mut c_int,
) {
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
    guard: *const c_void,
    params: *mut c_void,
    result: *mut bool,
) -> bool {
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
    clause: *const c_void,
    guard_out: *mut *mut c_void,
) -> *mut c_void {
    let out = s1_enter(
        batch::qual_optional_param_entry,
        S1Io::handles([handle(clause)]),
    );
    if out[0] != 0 && !guard_out.is_null() {
        unsafe { *guard_out = out[1] as usize as *mut c_void };
    }
    out[0] as usize as *mut c_void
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
        *iq_out = out[1] as usize as *mut c_void;
        *vq_out = out[2] as usize as *mut c_void;
        *pn_out = out[3] as i32;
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
    cx: *mut c_void,
    root: *mut sift_abi::HostPlannerInfo,
    quals: *const PgList,
    relid: u32,
    params: *mut c_void,
    inp: *mut c_void,
    out: *mut c_void,
) -> bool {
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
pub unsafe fn sift_agg_split_quals_columns(inp: *mut c_void, sq: *const c_void) {
    let _ = s1_enter(
        batch::split_quals_columns_entry,
        S1Io::handles([handle(inp), handle(sq)]),
    );
}
pub unsafe fn sift_agg_source_over_quals(
    cx: *mut c_void,
    inner: *mut c_void,
    inp: *const c_void,
    sq: *const c_void,
) -> *mut c_void {
    s1_enter(
        batch::source_over_quals_entry,
        S1Io::handles([handle(cx), handle(inner), handle(inp), handle(sq)]),
    )[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_contains_quals(
    rel: *const c_void,
    clause: *const c_void,
) -> *mut c_void {
    s1_enter(
        eval::contains_quals_entry,
        S1Io::handles([handle(rel), handle(clause)]),
    )[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_json_payload_member(
    payload: *const c_char,
    len: u32,
    keys: *const c_void,
    cx: *mut c_void,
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
pub unsafe extern "C" fn sift_agg_rel_leaves(rel: *const c_void) -> *const c_void {
    s1_enter(eval::rel_leaves_entry, S1Io::handles([handle(rel)]))[0] as usize as *const c_void
}
pub unsafe extern "C" fn sift_agg_json_doc_att(
    rel: *const c_void,
    e: *const c_void,
    att: *mut c_int,
) -> bool {
    let r = s1_enter(
        eval::json_doc_att_entry,
        S1Io::handles([handle(rel), handle(e)]),
    );
    unsafe { *att = r[1] as i32 };
    r[0] != 0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_expr_has_jsonb(n: *mut c_void) -> bool {
    s1_enter(eval::expr_has_jsonb_entry, S1Io::handles([handle(n)]))[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_member(
    e: *const c_void,
    as_text: bool,
    doc: *mut *const c_void,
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
        *doc = r[1] as usize as *const c_void;
        *key = r[2] as usize as *const c_char;
    }
    true
}
pub unsafe extern "C" fn sift_agg_doc_chain(
    e: *const c_void,
    path: *mut *mut c_void,
) -> *const c_void {
    let r = s1_enter(eval::doc_chain_entry, S1Io::handles([handle(e)]));
    unsafe { *path = r[1] as usize as *mut c_void };
    r[0] as usize as *const c_void
}
pub unsafe extern "C" fn sift_agg_json_qual(
    rel: *const c_void,
    clause: *const c_void,
) -> *mut c_void {
    s1_enter(
        eval::json_qual_entry,
        S1Io::handles([handle(rel), handle(clause)]),
    )[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_json_presence(
    rel: *const c_void,
    clause: *const c_void,
) -> c_int {
    s1_enter(
        eval::json_presence_entry,
        S1Io::handles([handle(rel), handle(clause)]),
    )[0] as i32
}
pub unsafe extern "C" fn sift_agg_values_exact(rel: *const c_void) -> bool {
    s1_enter(eval::values_exact_entry, S1Io::handles([handle(rel)]))[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_group(
    rel: *const c_void,
    e: *const c_void,
    out: *mut c_void,
) -> bool {
    s1_enter(
        eval::json_group_entry,
        S1Io::handles([handle(rel), handle(e), handle(out)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_read(
    rel: *const c_void,
    e: *const c_void,
    out: *mut c_void,
) -> bool {
    s1_enter(
        eval::json_read_entry,
        S1Io::handles([handle(rel), handle(e), handle(out)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_map_member(
    rel: *const c_void,
    e: *const c_void,
    out: *mut c_void,
    path: *mut *mut c_void,
) -> bool {
    let r = s1_enter(
        eval::json_map_member_entry,
        S1Io::handles([handle(rel), handle(e), handle(out)]),
    );
    unsafe { *path = r[1] as usize as *mut c_void };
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
    s1_enter(
        eval::json_vars_entry,
        S1Io::handles([handle(rel), handle(e), handle(member), handle(arg)]).ints([i64::from(
            values,
        ) | (i64::from(
            truth,
        )
            << 1)]),
    )[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_json_type_col(
    rel: *const c_void,
    v: *const c_void,
    out: *mut c_void,
) -> bool {
    s1_enter(
        eval::json_type_col_entry,
        S1Io::handles([handle(rel), handle(v), handle(out)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_type_clash(s: *const c_void) -> bool {
    s1_enter(eval::json_type_clash_entry, S1Io::handles([handle(s)]))[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool {
    s1_enter(
        eval::json_text_unambiguous_entry,
        S1Io::handles([handle(s)]),
    )[0] != 0
}
pub unsafe extern "C" fn sift_agg_json_text_qual(
    rel: *const c_void,
    op: *const c_void,
) -> *mut c_void {
    s1_enter(
        eval::json_text_qual_entry,
        S1Io::handles([handle(rel), handle(op)]),
    )[0] as usize as *mut c_void
}
pub unsafe extern "C" fn sift_agg_json_append_scankeys(
    jsonqual: *mut c_void,
    reloid: u32,
    is_table: bool,
    keys: *mut c_void,
    nkeys: *mut c_int,
) {
    let _ = s1_enter(
        eval::json_append_scankeys_entry,
        S1Io::handles([handle(jsonqual), ptr::null(), handle(keys), handle(nkeys)])
            .word(1, u64::from(reloid))
            .ints([i64::from(is_table)]),
    );
}
