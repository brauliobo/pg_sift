pub use crate::pg::p2u;

use crate::plan::join::pg::u64_p;
use crate::plan::qual::batch;
use crate::plan::qual::batch_pipe::bq_filter;
use crate::plan::qual::jsonb::{doc_of, eval, expr_has_jsonb, rel_leaves_schema};
use crate::plan::s1::host::s1_pg_call;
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
        s1_pg_call(core::ptr::null_mut::<PgNode>(), || {
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null pgqual context"))?;
            let ql = PgListRef::<Node>::from_raw(quals.cast());
            batch::pgqual_prepare(cx_r, PgRef::from_raw(ps), ql, ordered)
                .map(|p| p.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))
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
    col: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: *mut c_void,
    ex: *const sift_abi::handles::SiftAggExec,
    ord: bool,
) -> *mut sift_abi::handles::SiftAggBq {
    // SAFETY: caller passes live context, qual list, input, and optional exec pointers.
    unsafe {
        s1_pg_call(core::ptr::null_mut::<PgNode>(), || {
            let cx_r = PgRef::from_raw(cx.cast()).ok_or_else(|| SiftError::invalid("sift: null bq context"))?;
            batch::bq_open_rs(
                cx_r,
                u64_p(q),
                &*inp.cast(),
                col,
                PgRef::from_raw(arg.cast()),
                ex.cast::<sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>().as_ref(),
                ord,
            )
            .map(|p| p.as_ptr().cast())
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_bq_uncast(quals: *const PgNode) -> *mut PgNode {
    // SAFETY: caller passes a live qual list pointer.
    unsafe {
        s1_pg_call(core::ptr::null_mut::<PgNode>(), || {
            Ok(batch::bq_uncast(PgListRef::<Node>::from_raw(quals.cast()))?.as_ptr())
        })
    }
}
pub unsafe extern "C" fn sift_agg_bq_open_uncast(
    cx: *mut PgNode,
    q: *const PgNode,
    inp: *const PgNode,
    col: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: *mut PgNode,
    ex: *const PgNode,
    ord: bool,
) -> *mut PgNode {
    // SAFETY: caller passes live context, qual list, input, and optional exec pointers.
    unsafe {
        s1_pg_call(core::ptr::null_mut::<PgNode>(), || {
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null bq context"))?;
            let ql = PgListRef::<Node>::from_raw(q.cast());
            batch::bq_open_uncast_rs(
                cx_r,
                ql,
                &*inp.cast(),
                col,
                PgRef::from_raw(arg),
                ex.cast::<sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>().as_ref(),
                ord,
            )
            .map(|p| p.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))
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
                PgListRef::from_raw(jsonqual.cast()),
                PgRef::from_raw(index.cast()),
                PgListRef::from_raw(quals.cast()),
                extra,
            )?;
            *keys = k.as_ptr().cast();
            *nkeys = nk;
            *rtkeys = rt.as_ptr().cast();
            *nrt = nr;
            Ok(())
        });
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
                Some(bytes) => {
                    *out = bytes.as_ptr().cast();
                    *outlen = bytes.len() as u32;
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
    unsafe {
        s1_pg_call(ptr::null(), || {
            Ok(rel_leaves_schema(rel.cast::<crate::plan::abi::rewrite::CSiftAggRel>().as_ref())?
                .map_or(ptr::null(), |s| ptr::from_ref(s).cast()))
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_doc_att(rel: *const PgNode, e: *const PgNode, att: *mut c_int) -> bool {
    // SAFETY: caller passes live relation, expression, and out pointers.
    unsafe {
        s1_pg_call(false, || {
            let Some(a) = doc_of(rel.cast::<crate::plan::abi::rewrite::CSiftAggRel>().as_ref(), PgRef::from_raw(e))?
            else {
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
            *doc = d.as_ptr();
            *key = k.as_ptr();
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
            let (doc, p) = eval::doc_chain(PgRef::from_raw(e.cast()))?;
            *path = p.as_ptr().cast();
            Ok(doc.as_ptr().cast_const().cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_presence(rel: *const PgNode, clause: *const PgNode) -> c_int {
    // SAFETY: caller passes live relation and clause pointers.
    unsafe {
        s1_pg_call(0, || {
            eval::json_presence(rel.cast::<crate::plan::abi::rewrite::CSiftAggRel>().as_ref(), PgRef::from_raw(clause))
        })
    }
}
pub unsafe extern "C" fn sift_agg_json_read(rel: *const PgNode, e: *const PgNode, out: *mut PgNode) -> bool {
    // SAFETY: caller passes live relation, expression, and `CSiftAggCol` out pointer.
    unsafe {
        s1_pg_call(false, || {
            if let Some(col) = eval::bind_json_column(
                6,
                rel.cast::<crate::plan::abi::rewrite::CSiftAggRel>().as_ref(),
                PgRef::from_raw(e),
            )? {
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
            if let Some((col, p)) = eval::json_map_member(
                rel.cast::<crate::plan::abi::rewrite::CSiftAggRel>().as_ref(),
                PgRef::from_raw(e),
            )? {
                *out.cast() = col;
                *path = p.as_ptr();
                return Ok(true);
            }
            *path = ptr::null_mut();
            Ok(false)
        })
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
            eval::json_append_scankeys(
                PgListRef::from_raw(jsonqual.cast()),
                reloid,
                is_table,
                PgRef::from_raw(keys),
                &mut *nkeys,
            )
        });
    }
}
