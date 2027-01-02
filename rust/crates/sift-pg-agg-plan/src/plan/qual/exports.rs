pub use crate::pg::p2u;

use crate::plan::abi::rewrite::CSiftAggRel;
use crate::plan::common::pg_call_ret;
use crate::plan::expr::lower::CSiftAggInput;
use crate::plan::join::pg::u64_p;
use crate::plan::qual::batch;
use crate::plan::qual::batch_pipe::{RustBq, bq_filter};
use crate::plan::qual::jsonb::{doc_of, eval, expr_has_jsonb, rel_leaves_schema};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::Node;

pub extern "C" fn sift_agg_pgqual_plan_ok(
    root: Option<PgRef<'_, PgNode>>,
    inp: Option<&CSiftAggInput>,
    clause: Option<PgRef<'_, PgNode>>,
) -> bool {
    let Some(inp) = inp else { return false };
    pg_call_ret(false, || batch::pgqual_plan_ok(root, inp, u64_p(clause.as_ptr())))
}
pub extern "C" fn sift_agg_pgqual_prepare(
    cx: Option<PgRef<'_, PgNode>>,
    ps: Option<PgRef<'_, PgNode>>,
    quals: PgListRef<'_, Node>,
    ordered: bool,
) -> *mut PgNode {
    pg_call_ret(ptr::null_mut(), || {
        let cx_r = cx.ok_or_else(|| SiftError::invalid("sift: null pgqual context"))?;
        batch::pgqual_prepare(cx_r, ps, quals, ordered).map(|p| p.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))
    })
}
pub extern "C" fn sift_agg_bq_plan_stage(
    root: Option<PgRef<'_, PgNode>>,
    inp: Option<&CSiftAggInput>,
    clause: Option<PgRef<'_, PgNode>>,
) -> c_int {
    let Some(inp) = inp else { return 0 };
    pg_call_ret(0, || batch::bq_plan_stage_rs(root, inp, u64_p(clause.as_ptr())))
}
pub extern "C" fn sift_agg_bq_plan_ok(
    root: Option<PgRef<'_, PgNode>>,
    inp: Option<&CSiftAggInput>,
    clause: Option<PgRef<'_, PgNode>>,
) -> bool {
    let Some(inp) = inp else { return false };
    pg_call_ret(false, || batch::bq_plan_ok(root, inp, u64_p(clause.as_ptr())))
}
pub extern "C" fn sift_agg_bq_step(clause: Option<PgRef<'_, PgNode>>) -> i64 {
    pg_call_ret(0, || batch::bq_step(u64_p(clause.as_ptr())))
}
pub extern "C" fn sift_agg_bq_clause_stage(inp: Option<&CSiftAggInput>, clause: Option<PgRef<'_, PgNode>>) -> c_int {
    let Some(inp) = inp else { return 0 };
    pg_call_ret(0, || batch::bq_clause_stage_impl(inp, u64_p(clause.as_ptr())))
}
pub extern "C" fn sift_agg_bq_vx_stable(inp: Option<&CSiftAggInput>, quals: PgListRef<'_, Node>) -> bool {
    let Some(inp) = inp else { return false };
    pg_call_ret(false, || batch::bq_vx_stable(inp, quals))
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
        pg_call_ret(core::ptr::null_mut::<PgNode>(), || {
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
pub extern "C" fn sift_agg_bq_uncast(quals: PgListRef<'_, Node>) -> *mut PgNode {
    pg_call_ret(ptr::null_mut(), || Ok(batch::bq_uncast(quals)?.as_ptr()))
}
pub extern "C" fn sift_agg_bq_open_uncast(
    cx: Option<PgRef<'_, PgNode>>,
    ql: PgListRef<'_, Node>,
    inp: Option<&CSiftAggInput>,
    col: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: Option<PgRef<'_, PgNode>>,
    ex: Option<&sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>,
    ord: bool,
) -> *mut PgNode {
    let Some(inp) = inp else { return ptr::null_mut() };
    pg_call_ret(ptr::null_mut(), || {
        let cx_r = cx.ok_or_else(|| SiftError::invalid("sift: null bq context"))?;
        batch::bq_open_uncast_rs(cx_r, ql, inp, col, arg, ex, ord)
            .map(|p| p.map_or(ptr::null_mut(), |p| p.as_ptr().cast()))
    })
}
pub unsafe extern "C" fn sift_agg_bq_filter(
    bq: *mut sift_abi::handles::SiftAggBq,
    bs: *mut sift_abi::handles::SiftBatchSel,
) {
    // SAFETY: caller passes live `RustBq` and `CSiftBatchSel` pointers.
    unsafe { pg_call_ret((), || bq_filter(&mut *bq.cast(), &mut *bs.cast())) };
}
pub extern "C" fn sift_agg_bq_limit_text_pruning(bq: Option<&mut RustBq<'_>>, safe_prefix: c_int, nquals: c_int) {
    let Some(bq) = bq else { return };
    pg_call_ret((), || {
        batch::bq_limit_text_pruning(bq, safe_prefix, nquals);
        Ok(())
    });
}
pub extern "C" fn sift_agg_qual_private_strategy(opno: u32, opfamily: u32) -> c_int {
    // SAFETY: pure catalog lookup wrapped in PG error boundary.
    pg_call_ret(0, || batch::qual_private_strategy_rs(opno, opfamily))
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
        pg_call_ret((), || {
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
pub extern "C" fn sift_agg_qual_plan_optional(
    spec: Option<&CSiftAggSpec>,
    index: Option<PgRef<'_, PgNode>>,
    iq_out: Option<&mut *mut c_void>,
    vq_out: Option<&mut *mut c_void>,
    pn_out: Option<&mut c_int>,
) -> bool {
    let (Some(spec), Some(iq_out), Some(vq_out), Some(pn_out)) = (spec, iq_out, vq_out, pn_out) else {
        return false;
    };
    pg_call_ret(false, || {
        let Some((iq, vq, pn)) = batch::qual_plan_optional(spec, index)? else {
            return Ok(false);
        };
        *iq_out = iq.as_ptr().cast();
        *vq_out = vq.as_ptr().cast();
        *pn_out = pn;
        Ok(true)
    })
}
pub extern "C" fn sift_agg_qual_specialize_optional(
    spec: Option<&mut CSiftAggSpec>,
    index: Option<PgRef<'_, PgNode>>,
    allow_ext_where: bool,
) -> bool {
    let Some(spec) = spec else { return false };
    pg_call_ret(false, || batch::qual_specialize_optional(spec, index, allow_ext_where))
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
        pg_call_ret(false, || {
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
        pg_call_ret(ptr::null(), || {
            Ok(rel_leaves_schema(rel.cast::<crate::plan::abi::rewrite::CSiftAggRel>().as_ref())?
                .map_or(ptr::null(), |s| ptr::from_ref(s).cast()))
        })
    }
}
pub extern "C" fn sift_agg_json_doc_att(
    rel: Option<&CSiftAggRel>,
    e: Option<PgRef<'_, PgNode>>,
    att: Option<&mut c_int>,
) -> bool {
    let Some(att) = att else { return false };
    pg_call_ret(false, || {
        let Some(a) = doc_of(rel, e)? else {
            *att = 0;
            return Ok(false);
        };
        *att = a as c_int;
        Ok(true)
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_expr_has_jsonb(n: Option<PgRef<'_, PgNode>>) -> bool {
    pg_call_ret(false, || expr_has_jsonb(u64_p(n.as_ptr())))
}
pub extern "C" fn sift_agg_json_member(
    e: Option<PgRef<'_, PgNode>>,
    as_text: bool,
    doc: Option<&mut *const PgNode>,
    key: Option<&mut *const c_char>,
) -> bool {
    let (Some(doc), Some(key)) = (doc, key) else { return false };
    pg_call_ret(false, || {
        let Some((d, k)) = eval::json_member(e, as_text)? else {
            return Ok(false);
        };
        *doc = d.as_ptr();
        *key = k.as_ptr();
        Ok(true)
    })
}
pub unsafe extern "C" fn sift_agg_doc_chain(
    e: *const sift_pg_sys::pg::Expr,
    path: *mut *mut PgList,
) -> *const sift_pg_sys::pg::Var {
    // SAFETY: caller passes live expression and path out pointer.
    unsafe {
        pg_call_ret(ptr::null(), || {
            let (doc, p) = eval::doc_chain(PgRef::from_raw(e.cast()))?;
            *path = p.as_ptr().cast();
            Ok(doc.as_ptr().cast_const().cast())
        })
    }
}
pub extern "C" fn sift_agg_json_presence(rel: Option<&CSiftAggRel>, clause: Option<PgRef<'_, PgNode>>) -> c_int {
    pg_call_ret(0, || eval::json_presence(rel, clause))
}
pub extern "C" fn sift_agg_json_read(
    rel: Option<&CSiftAggRel>,
    e: Option<PgRef<'_, PgNode>>,
    out: Option<&mut CSiftAggCol>,
) -> bool {
    let Some(out) = out else { return false };
    pg_call_ret(false, || {
        if let Some(col) = eval::bind_json_column(6, rel, e)? {
            *out = col;
            return Ok(true);
        }
        Ok(false)
    })
}
pub extern "C" fn sift_agg_json_map_member(
    rel: Option<&CSiftAggRel>,
    e: Option<PgRef<'_, PgNode>>,
    out: Option<&mut CSiftAggCol>,
    path: Option<&mut *mut PgNode>,
) -> bool {
    let (Some(out), Some(path)) = (out, path) else { return false };
    pg_call_ret(false, || {
        if let Some((col, p)) = eval::json_map_member(rel, e)? {
            *out = col;
            *path = p.as_ptr();
            return Ok(true);
        }
        *path = ptr::null_mut();
        Ok(false)
    })
}
pub extern "C" fn sift_agg_json_type_col(
    rel: Option<PgRef<'_, PgNode>>,
    v: Option<PgRef<'_, PgNode>>,
    out: Option<&mut CSiftAggCol>,
) -> bool {
    let Some(out) = out else { return false };
    pg_call_ret(false, || {
        if let Some(col) = eval::json_type_col(rel, v)? {
            *out = col;
            return Ok(true);
        }
        Ok(false)
    })
}
pub unsafe extern "C" fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: caller passes a NUL-terminated C string.
    eval::json_text_unambiguous(unsafe { CStr::from_ptr(s) })
}
pub extern "C" fn sift_agg_json_append_scankeys(
    jsonqual: PgListRef<'_, Node>,
    reloid: u32,
    is_table: bool,
    keys: Option<PgRef<'_, PgNode>>,
    nkeys: Option<&mut c_int>,
) {
    let Some(nkeys) = nkeys else { return };
    pg_call_ret((), || eval::json_append_scankeys(jsonqual, reloid, is_table, keys, nkeys));
}
