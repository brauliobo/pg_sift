pub use crate::pg::p2u;
use crate::plan::join::pg::u64_p;
use crate::plan::qual::batch;
use crate::plan::qual::batch_pipe::bq_filter;
use crate::plan::qual::contains::contains_quals;
use crate::plan::qual::jsonb::{doc_of, eval, expr_has_jsonb, rel_leaves_schema};
use crate::plan::s1::host::{s1_pg_call, s1_pg_ptr};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub unsafe extern "C" fn sift_agg_pgqual_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            batch::pgqual_plan_ok(root.cast(), inp.cast(), u64_p(clause))
        })
    }
}
pub unsafe extern "C" fn sift_agg_pgqual_prepare(
    cx: *mut sift_abi::PgNode,
    ps: *mut sift_abi::PgNode,
    quals: *const sift_abi::PgNode,
    ordered: bool,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| batch::pgqual_prepare(cx, ps, quals.cast(), ordered).map(|p| p.cast())) }
}
pub unsafe extern "C" fn sift_agg_bq_plan_stage(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> c_int {
    unsafe {
        s1_pg_call(0, || {
            batch::bq_plan_stage_rs(root.cast(), inp.cast(), clause)
        })
    }
}
pub unsafe extern "C" fn sift_agg_bq_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            batch::bq_plan_ok(root.cast(), inp.cast(), u64_p(clause))
        })
    }
}
pub unsafe extern "C" fn sift_agg_bq_step(clause: *const sift_abi::PgNode) -> i64 {
    unsafe { s1_pg_call(0, || batch::bq_step(u64_p(clause))) }
}
pub unsafe extern "C" fn sift_agg_bq_clause_stage(
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> c_int {
    unsafe { s1_pg_call(0, || batch::bq_clause_stage_impl(inp.cast(), u64_p(clause))) }
}
pub unsafe extern "C" fn sift_agg_bq_vx_stable(
    inp: *const sift_abi::PgNode,
    quals: *const sift_abi::PgNode,
) -> bool {
    unsafe { s1_pg_call(false, || batch::bq_vx_stable(inp.cast(), quals.cast())) }
}
pub unsafe extern "C" fn sift_agg_bq_runs_pg(
    inp: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> bool {
    unsafe { s1_pg_call(false, || batch::bq_runs_pg(inp.cast(), clause)) }
}
pub unsafe extern "C" fn sift_agg_bq_pg_clauses(
    ix: *const sift_abi::PgNode,
    vqual: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| batch::bq_pg_clauses(ix, vqual.cast())) }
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
    unsafe {
        s1_pg_ptr(|| {
            batch::bq_open_rs(
                cx.cast(),
                q.cast(),
                inp.cast(),
                col.cast(),
                arg.cast(),
                ex.cast(),
                ord,
            )
            .map(|p| p.cast())
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_bq_uncast(
    quals: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| batch::bq_uncast(quals.cast())) }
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
    unsafe {
        s1_pg_ptr(|| {
            batch::bq_open_uncast_rs(cx, q.cast(), inp, col, arg, ex.cast(), ord).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_bq_filter(
    bq: *mut sift_abi::handles::SiftAggBq,
    bs: *mut sift_abi::handles::SiftBatchSel,
) {
    unsafe { s1_pg_call((), || bq_filter(bq.cast(), bs.cast())) };
}
pub unsafe extern "C" fn sift_agg_bq_limit_text_pruning(
    bq: *mut sift_abi::PgNode,
    safe_prefix: c_int,
    nquals: c_int,
) {
    unsafe {
        s1_pg_call((), || {
            batch::bq_limit_text_pruning(bq.cast(), safe_prefix, nquals);
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_bq_text(
    bq: *const sift_abi::handles::SiftAggBq,
    next: *mut c_int,
    attno: *mut i16,
) -> *const sift_abi::handles::SiftTextQual {
    unsafe {
        s1_pg_call(ptr::null(), || {
            Ok(batch::bq_text(bq.cast(), next, attno).cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_qual_private_strategy(opno: u32, opfamily: u32) -> c_int {
    unsafe { s1_pg_call(0, || batch::qual_private_strategy_rs(opno, opfamily)) }
}
pub unsafe extern "C" fn sift_agg_qual_like_exact(pattern: *const sift_abi::PgNode) -> bool {
    unsafe { s1_pg_call(false, || batch::qual_like_exact(pattern)) }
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
    unsafe {
        s1_pg_call((), || {
            batch::qual_scankeys(
                ps.cast(),
                jsonqual,
                index.cast(),
                quals,
                extra,
                keys.cast(),
                nkeys,
                rtkeys.cast(),
                nrt,
            )
        });
    }
}
pub unsafe fn sift_agg_qual_eval_null_test(
    guard: *const sift_abi::handles::NullTest,
    params: *mut sift_abi::handles::ParamListInfoData,
    result: *mut bool,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let Some(val) = batch::eval_null_test(guard.cast(), params.cast())? else {
                return Ok(false);
            };
            if !result.is_null() {
                *result = val;
            }
            Ok(true)
        })
    }
}
pub unsafe fn sift_agg_qual_optional_param(
    clause: *const sift_abi::handles::Expr,
    guard_out: *mut *mut sift_abi::handles::NullTest,
) -> *mut sift_abi::handles::Expr {
    unsafe {
        s1_pg_call(ptr::null_mut(), || {
            let (expr, guard) = batch::qual_optional_param(clause.cast())?;
            if !expr.is_null() && !guard_out.is_null() {
                *guard_out = guard.cast();
            }
            Ok(expr.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_qual_plan_optional(
    spec: *const c_void,
    index: *mut sift_abi::HostRel,
    iq_out: *mut *mut c_void,
    vq_out: *mut *mut c_void,
    pn_out: *mut c_int,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let Some((iq, vq, pn)) = batch::qual_plan_optional(spec.cast(), index.cast())? else {
                return Ok(false);
            };
            *iq_out = iq.cast();
            *vq_out = vq.cast();
            *pn_out = pn;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_agg_qual_specialize_optional(
    spec: *mut c_void,
    index: *mut sift_abi::HostRel,
    allow_ext_where: bool,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            batch::qual_specialize_optional(spec.cast(), index.cast(), allow_ext_where)
        })
    }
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
    unsafe {
        s1_pg_call(false, || {
            batch::split_quals(
                cx.cast(),
                root.cast(),
                quals,
                relid,
                params.cast(),
                inp.cast(),
                out,
            )
        })
    }
}
pub unsafe fn sift_agg_split_quals_columns(
    inp: *mut sift_abi::handles::SiftAggInput,
    sq: *const sift_abi::PgNode,
) {
    unsafe { s1_pg_call((), || batch::split_quals_columns(inp.cast(), sq)) };
}
pub unsafe fn sift_agg_source_over_quals(
    cx: *mut sift_abi::HostMemCtx,
    inner: *mut sift_abi::handles::SiftAggSource,
    inp: *const sift_abi::handles::SiftAggInput,
    sq: *const sift_abi::PgNode,
) -> *mut sift_abi::handles::SiftAggSource {
    unsafe {
        s1_pg_ptr(|| batch::source_over_quals(cx.cast(), inner.cast(), inp.cast(), sq)).cast()
    }
}
pub unsafe extern "C" fn sift_agg_contains_quals(
    rel: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe {
        s1_pg_ptr(|| {
            Ok(crate::pg::node_ptr(contains_quals(
                u64_p(rel),
                u64_p(clause),
            )?))
        })
    }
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
        s1_pg_call(false, || {
            let (ok, ptr, n) = eval::json_payload_member(payload, len, keys.cast(), cx)?;
            *out = ptr;
            *outlen = n;
            Ok(ok)
        })
    }
}
pub unsafe extern "C" fn sift_agg_rel_leaves(
    rel: *const sift_abi::PgNode,
) -> *const sift_abi::PgNode {
    unsafe { s1_pg_call(ptr::null(), || Ok(rel_leaves_schema(u64_p(rel))?.cast())) }
}
pub unsafe extern "C" fn sift_agg_json_doc_att(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    att: *mut c_int,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let Some(a) = doc_of(u64_p(rel), u64_p(e))? else {
                *att = 0;
                return Ok(false);
            };
            *att = a as c_int;
            Ok(true)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_expr_has_jsonb(n: *mut sift_abi::PgNode) -> bool {
    unsafe { s1_pg_call(false, || expr_has_jsonb(u64_p(n))) }
}
pub unsafe extern "C" fn sift_agg_json_member(
    e: *const sift_abi::PgNode,
    as_text: bool,
    doc: *mut *const sift_abi::PgNode,
    key: *mut *const c_char,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let Some((d, k)) = eval::json_member(e, as_text)? else {
                return Ok(false);
            };
            *doc = d;
            *key = k;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_agg_doc_chain(
    e: *const sift_abi::handles::Expr,
    path: *mut *mut sift_abi::PgList,
) -> *const sift_abi::handles::Var {
    unsafe {
        s1_pg_call(ptr::null(), || {
            let (doc, p) = eval::doc_chain(e.cast())?;
            *path = p.cast();
            Ok(doc.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_qual(
    rel: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| eval::json_qual(rel, clause)) }
}
pub unsafe extern "C" fn sift_agg_json_presence(
    rel: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> c_int {
    unsafe { s1_pg_call(0, || eval::json_presence(rel, clause)) }
}
pub unsafe extern "C" fn sift_agg_values_exact(rel: *const sift_abi::PgNode) -> bool {
    unsafe { s1_pg_call(false, || eval::values_exact(rel)) }
}
pub unsafe extern "C" fn sift_agg_json_group(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> bool {
    unsafe { s1_pg_call(false, || eval::bind_json_column(5, rel, e, out.cast())) }
}
pub unsafe extern "C" fn sift_agg_json_read(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> bool {
    unsafe { s1_pg_call(false, || eval::bind_json_column(6, rel, e, out.cast())) }
}
pub unsafe extern "C" fn sift_agg_json_map_member(
    rel: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
    path: *mut *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let (ok, p) = eval::json_map_member(rel, e, out.cast())?;
            *path = p;
            Ok(ok)
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_vars(
    rel: *const c_void,
    e: *const c_void,
    values: bool,
    truth: bool,
    member: *const c_void,
    arg: *mut c_void,
) -> *mut c_void {
    unsafe {
        s1_pg_ptr(|| {
            eval::json_vars(
                rel.cast(),
                e.cast(),
                values,
                truth,
                member.cast(),
                arg.cast(),
            )
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_json_type_col(
    rel: *const sift_abi::PgNode,
    v: *const sift_abi::PgNode,
    out: *mut sift_abi::PgNode,
) -> bool {
    unsafe { s1_pg_call(false, || eval::json_type_col(rel, v, out.cast())) }
}
pub unsafe extern "C" fn sift_agg_json_type_clash(s: *const sift_abi::PgNode) -> bool {
    unsafe { s1_pg_call(false, || eval::json_type_clash(s.cast())) }
}
pub unsafe extern "C" fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool {
    eval::json_text_unambiguous(s)
}
pub unsafe extern "C" fn sift_agg_json_text_qual(
    rel: *const sift_abi::PgNode,
    op: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| eval::json_text_qual(rel, op)) }
}
pub unsafe extern "C" fn sift_agg_json_append_scankeys(
    jsonqual: *mut sift_abi::PgNode,
    reloid: u32,
    is_table: bool,
    keys: *mut sift_abi::PgNode,
    nkeys: *mut c_int,
) {
    unsafe {
        s1_pg_call((), || {
            eval::json_append_scankeys(jsonqual.cast(), reloid, is_table, keys, nkeys)
        });
    }
}
