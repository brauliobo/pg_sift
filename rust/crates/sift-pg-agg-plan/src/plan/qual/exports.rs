pub use crate::pg::p2u;
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::join::pg::u64_p;
use crate::plan::qual::batch;
use crate::plan::qual::batch_pipe::bq_filter;
use crate::plan::qual::jsonb::{doc_of, eval, expr_has_jsonb, rel_leaves_schema};
use crate::plan::s1::host::{s1_pg_call, s1_pg_ptr};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::Node;

pub unsafe extern "C" fn sift_agg_pgqual_plan_ok(
    root: *mut HostPlannerInfo,
    inp: *const PgNode,
    clause: *const PgNode,
) -> bool {
    // SAFETY: caller passes live planner/input/clause pointers.
    unsafe { s1_pg_call(false, || batch::pgqual_plan_ok(PgRef::from_raw(root.cast()), &*inp.cast(), u64_p(clause))) }
}
pub unsafe extern "C" fn sift_agg_pgqual_prepare(
    cx: *mut PgNode,
    ps: *mut PgNode,
    quals: *const PgNode,
    ordered: bool,
) -> *mut PgNode {
    // SAFETY: caller passes live context, PlanState, and qual list pointers.
    unsafe {
        s1_pg_ptr(|| {
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null pgqual context"))?;
            let ql = PgListRef::<Node>::from_raw(quals.cast());
            batch::pgqual_prepare(cx_r, PgRef::from_raw(ps), ql, ordered).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_bq_plan_stage(
    root: *mut HostPlannerInfo,
    inp: *const PgNode,
    clause: *const PgNode,
) -> c_int {
    // SAFETY: caller passes live planner/input/clause pointers.
    unsafe { s1_pg_call(0, || batch::bq_plan_stage_rs(PgRef::from_raw(root.cast()), &*inp.cast(), u64_p(clause))) }
}
pub unsafe extern "C" fn sift_agg_bq_plan_ok(
    root: *mut HostPlannerInfo,
    inp: *const PgNode,
    clause: *const PgNode,
) -> bool {
    // SAFETY: caller passes live planner/input/clause pointers.
    unsafe { s1_pg_call(false, || batch::bq_plan_ok(PgRef::from_raw(root.cast()), &*inp.cast(), u64_p(clause))) }
}
pub unsafe extern "C" fn sift_agg_bq_step(clause: *const PgNode) -> i64 {
    // SAFETY: caller passes a live clause pointer.
    unsafe { s1_pg_call(0, || batch::bq_step(u64_p(clause))) }
}
pub unsafe extern "C" fn sift_agg_bq_clause_stage(inp: *const PgNode, clause: *const PgNode) -> c_int {
    // SAFETY: caller passes live input and clause pointers.
    unsafe { s1_pg_call(0, || batch::bq_clause_stage_impl(&*inp.cast(), u64_p(clause))) }
}
pub unsafe extern "C" fn sift_agg_bq_vx_stable(inp: *const PgNode, quals: *const PgNode) -> bool {
    // SAFETY: caller passes live input and qual list pointers.
    unsafe { s1_pg_call(false, || batch::bq_vx_stable(&*inp.cast(), PgListRef::<Node>::from_raw(quals.cast()))) }
}
pub unsafe extern "C" fn sift_agg_bq_open(
    cx: *mut sift_abi::HostMemCtx,
    q: *const PgList,
    inp: *const sift_abi::handles::SiftAggInput,
    col: *const c_void,
    arg: *mut c_void,
    ex: *const sift_abi::handles::SiftAggExec,
    ord: bool,
) -> *mut sift_abi::handles::SiftAggBq {
    // SAFETY: caller passes live context, qual list, input, and optional exec pointers.
    unsafe {
        s1_pg_ptr(|| {
            let cx_r = PgRef::from_raw(cx.cast()).ok_or_else(|| SiftError::invalid("sift: null bq context"))?;
            batch::bq_open_rs(
                cx_r,
                u64_p(q),
                &*inp.cast(),
                PgRef::from_raw(col.cast()),
                PgRef::from_raw(arg.cast()),
                ex.cast::<sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>().as_ref(),
                ord,
            )
            .map(|p| p.cast())
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_bq_uncast(quals: *const PgNode) -> *mut PgNode {
    // SAFETY: caller passes a live qual list pointer.
    unsafe { s1_pg_ptr(|| Ok(batch::bq_uncast(PgListRef::<Node>::from_raw(quals.cast()))?.as_ptr())) }
}
pub unsafe extern "C" fn sift_agg_bq_open_uncast(
    cx: *mut PgNode,
    q: *const PgNode,
    inp: *const PgNode,
    col: *const PgNode,
    arg: *mut PgNode,
    ex: *const PgNode,
    ord: bool,
) -> *mut PgNode {
    // SAFETY: caller passes live context, qual list, input, and optional exec pointers.
    unsafe {
        s1_pg_ptr(|| {
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null bq context"))?;
            let ql = PgListRef::<Node>::from_raw(q.cast());
            batch::bq_open_uncast_rs(
                cx_r,
                ql,
                &*inp.cast(),
                PgRef::from_raw(col),
                PgRef::from_raw(arg),
                ex.cast::<sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>().as_ref(),
                ord,
            )
            .map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_bq_filter(
    bq: *mut sift_abi::handles::SiftAggBq,
    bs: *mut sift_abi::handles::SiftBatchSel,
) {
    // SAFETY: caller passes live `RustBq` and `CSiftBatchSel` pointers.
    unsafe { s1_pg_call((), || bq_filter(&mut *bq.cast(), &mut *bs.cast())) };
}
pub unsafe extern "C" fn sift_agg_bq_limit_text_pruning(bq: *mut PgNode, safe_prefix: c_int, nquals: c_int) {
    // SAFETY: caller passes a live `RustBq` pointer.
    unsafe {
        s1_pg_call((), || {
            batch::bq_limit_text_pruning(&mut *bq.cast(), safe_prefix, nquals);
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_bq_text(
    bq: *const sift_abi::handles::SiftAggBq,
    next: *mut c_int,
    attno: *mut i16,
) -> *const sift_abi::handles::SiftTextQual {
    // SAFETY: caller passes live `bq` (or null), `next`, and `attno` pointers.
    unsafe {
        s1_pg_call(ptr::null(), || {
            let Some(bq_ref) = bq.cast::<crate::plan::qual::batch_pipe::RustBq<'_>>().as_ref() else {
                return Ok(ptr::null());
            };
            let Some((qual, att)) = batch::bq_text(bq_ref, &mut *next) else {
                return Ok(ptr::null());
            };
            core::ptr::write_unaligned(attno, att);
            Ok(qual.as_ptr().cast_const().cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_qual_private_strategy(opno: u32, opfamily: u32) -> c_int {
    // SAFETY: pure catalog lookup wrapped in PG error boundary.
    unsafe { s1_pg_call(0, || batch::qual_private_strategy_rs(opno, opfamily)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_scankeys(
    ps: *mut sift_pg_sys::pg::PlanState,
    jsonqual: *mut PgList,
    index: *mut sift_abi::HostRel,
    quals: *mut PgList,
    extra: c_int,
    keys: *mut *mut sift_pg_sys::pg::ScanKeyData,
    nkeys: *mut c_int,
    rtkeys: *mut *mut sift_pg_sys::pg::IndexRuntimeKeyInfo,
    nrt: *mut c_int,
) {
    // SAFETY: caller passes live PG scan state/list/out pointers.
    unsafe {
        s1_pg_call((), || {
            let (k, nk, rt, nr) = batch::qual_scankeys(
                PgRef::from_raw(ps.cast()),
                jsonqual,
                PgRef::from_raw(index.cast()),
                quals,
                extra,
            )?;
            *keys = k.cast();
            *nkeys = nk;
            *rtkeys = rt.cast();
            *nrt = nr;
            Ok(())
        });
    }
}
pub unsafe fn sift_agg_qual_eval_null_test(
    guard: *const sift_pg_sys::pg::NullTest,
    params: *mut sift_pg_sys::pg::ParamListInfoData,
    result: *mut bool,
) -> bool {
    // SAFETY: caller passes live NullTest, ParamListInfo, and optional out pointer.
    unsafe {
        s1_pg_call(false, || {
            let Some(val) = batch::eval_null_test(PgRef::from_raw(guard.cast()), PgRef::from_raw(params.cast()))?
            else {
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
    clause: *const sift_pg_sys::pg::Expr,
    guard_out: *mut *mut sift_pg_sys::pg::NullTest,
) -> *mut sift_pg_sys::pg::Expr {
    // SAFETY: caller passes live Expr and optional out pointer.
    unsafe {
        s1_pg_call(ptr::null_mut(), || {
            let (expr, guard) = batch::qual_optional_param(PgRef::from_raw(clause.cast()))?;
            if expr.is_some() && !guard_out.is_null() {
                *guard_out = guard.as_ptr().cast();
            }
            Ok(expr.as_ptr().cast())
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
    // SAFETY: caller passes live `CSiftAggSpec`, `index`, and out pointers.
    unsafe {
        s1_pg_call(false, || {
            let Some((iq, vq, pn)) = batch::qual_plan_optional(&*spec.cast(), PgRef::from_raw(index.cast()))? else {
                return Ok(false);
            };
            *iq_out = iq.as_ptr().cast();
            *vq_out = vq.as_ptr().cast();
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
    // SAFETY: caller passes live `CSiftAggSpec` and `index`.
    unsafe {
        s1_pg_call(false, || {
            batch::qual_specialize_optional(&mut *spec.cast(), PgRef::from_raw(index.cast()), allow_ext_where)
        })
    }
}
pub unsafe fn sift_agg_split_quals(
    cx: *mut sift_abi::HostMemCtx,
    root: PlanRootOpt<'_>,
    quals: *const PgList,
    relid: u32,
    params: *mut sift_pg_sys::pg::ParamListInfoData,
    inp: *mut sift_abi::handles::SiftAggInput,
    out: NodeOpt<'_>,
) -> bool {
    // SAFETY: caller passes live planner/executor pointers.
    unsafe {
        s1_pg_call(false, || {
            batch::split_quals(
                PgRef::from_raw(cx.cast()),
                PgRef::from_raw(root.as_ptr().cast()),
                quals,
                relid,
                PgRef::from_raw(params.cast()),
                PgRef::from_raw(inp.cast()),
                out,
            )
        })
    }
}
pub unsafe fn sift_agg_split_quals_columns(inp: *mut sift_abi::handles::SiftAggInput, sq: NodeOpt<'_>) {
    // SAFETY: caller passes live `SiftAggInput` and split quals pointers.
    unsafe { s1_pg_call((), || batch::split_quals_columns(PgRef::from_raw(inp.cast()), sq)) };
}
pub unsafe fn sift_agg_source_over_quals(
    cx: *mut sift_abi::HostMemCtx,
    inner: *mut sift_abi::handles::SiftAggSource,
    inp: *const sift_abi::handles::SiftAggInput,
    sq: NodeOpt<'_>,
) -> *mut sift_abi::handles::SiftAggSource {
    // SAFETY: caller passes live context, source, input, and split quals pointers.
    unsafe {
        s1_pg_ptr(|| {
            let cx_r = PgRef::from_raw(cx.cast()).ok_or_else(|| SiftError::invalid("sift: null source context"))?;
            batch::source_over_quals(cx_r, PgRef::from_raw(inner.cast()), &*inp.cast(), sq)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_json_payload_member(
    payload: *const c_char,
    len: u32,
    keys: *const PgNode,
    cx: *mut PgNode,
    out: *mut *const c_char,
    outlen: *mut u32,
) -> bool {
    // SAFETY: caller passes `len` payload bytes, live key list, context, and out pointers.
    unsafe {
        s1_pg_call(false, || {
            let bytes = sift_pg_base::guard::opt_slice(payload.cast::<u8>(), len as usize);
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null json payload context"))?;
            let kl = PgListRef::<Node>::from_raw(keys.cast());
            match eval::json_payload_member(bytes, kl, cx_r)? {
                Some((ptr, n)) => {
                    *out = ptr;
                    *outlen = n;
                    Ok(true)
                }
                None => {
                    *out = ptr::null();
                    *outlen = 0;
                    Ok(false)
                }
            }
        })
    }
}
pub unsafe extern "C" fn sift_agg_rel_leaves(rel: *const PgNode) -> *const PgNode {
    // SAFETY: caller passes a live relation descriptor pointer.
    unsafe { s1_pg_call(ptr::null(), || Ok(rel_leaves_schema(rel)?.cast())) }
}
pub unsafe extern "C" fn sift_agg_json_doc_att(rel: *const PgNode, e: *const PgNode, att: *mut c_int) -> bool {
    // SAFETY: caller passes live relation, expression, and out pointers.
    unsafe {
        s1_pg_call(false, || {
            let Some(a) = doc_of(rel, e)? else {
                *att = 0;
                return Ok(false);
            };
            *att = a as c_int;
            Ok(true)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_expr_has_jsonb(n: *mut PgNode) -> bool {
    // SAFETY: caller passes a live expression pointer.
    unsafe { s1_pg_call(false, || expr_has_jsonb(u64_p(n))) }
}
pub unsafe extern "C" fn sift_agg_json_member(
    e: *const PgNode,
    as_text: bool,
    doc: *mut *const PgNode,
    key: *mut *const c_char,
) -> bool {
    // SAFETY: caller passes live expression and out pointers.
    unsafe {
        s1_pg_call(false, || {
            let Some((d, k)) = eval::json_member(PgRef::from_raw(e), as_text)? else {
                return Ok(false);
            };
            *doc = d;
            *key = k;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_agg_doc_chain(
    e: *const sift_pg_sys::pg::Expr,
    path: *mut *mut PgList,
) -> *const sift_pg_sys::pg::Var {
    // SAFETY: caller passes live expression and path out pointer.
    unsafe {
        s1_pg_call(ptr::null(), || {
            let (doc, p) = eval::doc_chain(e.cast())?;
            *path = p.cast();
            Ok(doc.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_presence(rel: *const PgNode, clause: *const PgNode) -> c_int {
    // SAFETY: caller passes live relation and clause pointers.
    unsafe { s1_pg_call(0, || eval::json_presence(rel, clause)) }
}
pub unsafe extern "C" fn sift_agg_json_read(rel: *const PgNode, e: *const PgNode, out: *mut PgNode) -> bool {
    // SAFETY: caller passes live relation, expression, and `CSiftAggCol` out pointer.
    unsafe {
        s1_pg_call(false, || {
            if let Some(col) = eval::bind_json_column(6, rel, e)? {
                *out.cast() = col;
                return Ok(true);
            }
            Ok(false)
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_map_member(
    rel: *const PgNode,
    e: *const PgNode,
    out: *mut PgNode,
    path: *mut *mut PgNode,
) -> bool {
    // SAFETY: caller passes live relation, expression, and out pointers.
    unsafe {
        s1_pg_call(false, || {
            if let Some((col, p)) = eval::json_map_member(rel, e)? {
                *out.cast() = col;
                *path = p;
                return Ok(true);
            }
            *path = ptr::null_mut();
            Ok(false)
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
    // SAFETY: caller passes live relation, expression, and callback pointers.
    unsafe {
        s1_pg_ptr(|| {
            eval::json_vars(
                PgRef::from_raw(rel.cast()),
                PgRef::from_raw(e.cast()),
                values,
                truth,
                PgRef::from_raw(member.cast()),
                PgRef::from_raw(arg.cast()),
            )
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_json_type_col(rel: *const PgNode, v: *const PgNode, out: *mut PgNode) -> bool {
    // SAFETY: caller passes live relation, var, and `CSiftAggCol` out pointer.
    unsafe {
        s1_pg_call(false, || {
            if let Some(col) = eval::json_type_col(PgRef::from_raw(rel), PgRef::from_raw(v))? {
                *out.cast() = col;
                return Ok(true);
            }
            Ok(false)
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: caller passes a NUL-terminated C string.
    eval::json_text_unambiguous(unsafe { CStr::from_ptr(s) })
}
pub unsafe extern "C" fn sift_agg_json_append_scankeys(
    jsonqual: *mut PgNode,
    reloid: u32,
    is_table: bool,
    keys: *mut PgNode,
    nkeys: *mut c_int,
) {
    // SAFETY: caller passes live jsonqual list, keys array, and `nkeys` out pointer.
    unsafe {
        s1_pg_call((), || {
            eval::json_append_scankeys(jsonqual.cast(), reloid, is_table, PgRef::from_raw(keys), &mut *nkeys)
        });
    }
}
