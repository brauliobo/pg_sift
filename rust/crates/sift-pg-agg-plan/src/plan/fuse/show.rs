use crate::hooks::{sift_agg_unnest_group_of, sift_explain_wanted};
use crate::pg::u64_const;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::bridge::support::{
    BinaryOperator, SiftScopeShow, binary_operator, bind_relation_leaves, const_int_value, err_internal, pg_call,
    scope_show_fields,
};
use crate::plan::cost::scope::sift_rs_scope_repair_reason;
use crate::plan::fuse::scope::*;
use crate::plan::qual::normalize::sift_rs_json_len_int4_const;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT2OID, INT4OID, INT8OID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::explain::Explain;
use sift_pg_base::pg::exprs;
use sift_pg_sys::pg as pg_sys;
use sift_pg_sys::pg::Const;
/* ---- 2. Scope Dim-Set & EXPLAIN Show ---- */
pub extern "C" fn sift_agg_scope_repair_reason(distinct: bool, minmax: bool, updated: bool) -> *const c_char {
    sift_rs_scope_repair_reason(distinct, minmax, updated).as_ptr()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_show(
    s: *const c_void,
    ps: *mut c_void,
    ancestors: *const pg_sys::List,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        pg_call(|| {
            let Some(s_ref) = PgRef::<SiftScopeShow>::from_raw(s.cast()) else {
                return Ok(());
            };
            let es = &*es;
            let info = scope_show_fields(s_ref);
            let (summary_oid, rel, ord) = (info.summary_oid, info.rel, info.ord);
            let (key_rel, key, nkeys) = (info.key_rel, info.key, info.nkeys);
            let (once, show_grp, fallback) = (info.once, info.show_grp, info.fallback);
            let summary = if summary_oid != 0 {
                planner::pg_try(|| {
                    sift_pg_base::pg::server::index_open(summary_oid, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK)
                        .cast()
                })?
            } else {
                rel
            };
            let body = (|| -> Result<(), SiftError> {
                let specs = crate::plan::pb::core::scope_specs_rs(&*summary.cast::<HostRel>())?
                    .map_or(core::ptr::null_mut(), |s| s.as_ptr().cast::<CScopeSpecsHead>());
                let name = if let Some(specs) = specs.as_ref()
                    && ord >= 0
                    && ord < specs.n
                {
                    specs
                        .s
                        .get(ord as usize)
                        .and_then(|p| p.as_ref())
                        .map(|spec| spec.key_name)
                        .filter(|name| !name.is_null())
                        .unwrap_or(c"?".as_ptr())
                } else {
                    c"?".as_ptr()
                };
                let mut fa_out = 0;
                planner::call_host(|e| {
                    planner::sift_pg_plan_psprintf(summary.cast(), name.cast_mut(), &mut fa_out, e)
                })?;
                es.text(c"Scope Index", CStr::from_ptr(u64_const(fa_out)))?;
                if key_rel {
                    es.text(c"Scope Keys From", c"Joined relations")?;
                }
                if key.is_null() {
                    if !key_rel {
                        es.text(c"Scope Key", c"All")?;
                    } else if nkeys >= 0 {
                        es.integer(c"Scope Key Count", nkeys)?;
                    }
                } else if let Some(key) = PgRef::<pg_sys::Node>::from_raw(key.cast()).and_then(PgRef::cast::<Const>) {
                    let cnt = exprs::distinct_items(key)?;
                    es.integer(c"Scope Key Count", i64::from(cnt))?;
                } else {
                    let mut da_out = 0;
                    planner::call_host(|e| {
                        planner::sift_pg_plan_deparse_expression(
                            key.cast_mut(),
                            es.as_ptr(),
                            ps.cast(),
                            ancestors.cast(),
                            &mut da_out,
                            e,
                        )
                    })?;
                    es.text(c"Scope Key", CStr::from_ptr(u64_const(da_out)))?;
                    if nkeys >= 0 {
                        es.integer(c"Scope Key Count", nkeys)?;
                    }
                }
                es.text(
                    c"Scope Row Matching",
                    if once { c"Once per member" } else { c"Once per matching key and member" },
                )?;
                if show_grp {
                    es.text(c"Scope Group Key", CStr::from_ptr(name))?;
                }
                Ok(())
            })();
            if summary != rel {
                sift_pg_base::pg::externs::index_close(summary.cast(), 0);
            }
            body?;
            if !fallback.is_null() {
                es.text(c"Scope Fallback", CStr::from_ptr(fallback))?;
            }
            Ok(())
        });
    }
}
pub(crate) fn sift_agg_scope_show_scan(
    stats: &sift_pg_agg_abi::agg::CSiftAggScanStats,
    workers: c_int,
    serial_because: Option<&CStr>,
    unnest: bool,
    es: &sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    if workers > 0 {
        es.integer(c"Workers Launched", i64::from(workers))?;
    }
    explain_uint(c"Rows Checked Against Heap", stats.heap_vet_rows, es)?;
    let wanted = unsafe {
        let wanted = sift_explain_wanted(es.as_ptr());
        if stats.heap_vet_rows > 0 && wanted {
            planner::call_host(|e| {
                planner::sift_pg_plan_agg_explain_heap_checks(
                    es.as_ptr(),
                    stats.heap_vet_why.as_ptr(),
                    stats.heap_vet_blocks,
                    stats.heap_rows_dead,
                    e,
                )
            })?;
        }
        wanted
    };
    if unnest || stats.heap_reread_rows > 0 {
        explain_uint(c"Rows Reread From Heap", stats.heap_reread_rows, es)?;
    }
    if wanted {
        explain_uint(c"Granules Scanned", stats.grans, es)?;
        explain_uint(c"Granules Pruned By Zone Map", stats.grans_pruned_zone, es)?;
        explain_uint(c"Granules Pruned By Skip Index", stats.grans_pruned_skip, es)?;
        if let Some(reason) = serial_because {
            es.text(c"Serial Because", reason)?;
        }
    }
    Ok(())
}
/* ---- 3. JSONB Array-Length Qual Shims ---- */
pub(crate) fn json_length_qual<'pg>(
    rel: &crate::plan::abi::rewrite::CSiftAggRel,
    clause: Option<PgRef<'pg, pg_sys::OpExpr>>,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let mut out = ptr::null_mut();
    let Some(BinaryOperator { mut opno, left: mut l, right: mut r, .. }) = clause.and_then(binary_operator) else {
        return Ok(None);
    };
    if l.cast::<pg_sys::Const>().is_some() {
        core::mem::swap(&mut l, &mut r);
        opno = planner::get_commutator(opno)?;
    }
    let Some(rc) = (opno != 0).then(|| r.cast::<pg_sys::Const>()).flatten().filter(|c| !c.constisnull()) else {
        return Ok(None);
    };
    let ctype = rc.consttype();
    let raw = if matches!(ctype, INT2OID | INT4OID | INT8OID) { const_int_value(rc) as i64 } else { 0 };
    let mut n_i32 = 0i32;
    if !sift_rs_json_len_int4_const(ctype, raw, &mut n_i32) {
        return Ok(None);
    }
    let mut strat = planner::get_op_opfamily_strategy(opno, INTEGER_BTREE_FAM_OID)?;
    if strat == 0 {
        let mut neg_u64 = u64::from(opno);
        planner::call_host(|e| unsafe { planner::sift_pg_plan_get_negator(&mut neg_u64, e) })?;
        let neg = neg_u64 as u32;
        if neg != 0 && planner::get_op_opfamily_strategy(neg, INTEGER_BTREE_FAM_OID)? == BTEQUAL_STRATEGY_NUMBER {
            strat = COL_STRAT_NE;
        }
    }
    let Some(fe) = (strat != 0).then(|| l.cast::<pg_sys::FuncExpr>()).flatten() else { return Ok(None) };
    let mut leaves = CSiftAggLeaves::default();
    if fe.funcid() != F_JSONB_ARRAY_LENGTH || !bind_relation_leaves(rel, &mut leaves) {
        return Ok(None);
    }
    let farg0 = fe.args().get(0).map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    let (mut chain_p, mut att_i, mut found_v) = (ptr::null_mut(), 0, 0);
    unsafe {
        planner::call_host(|e| {
            planner::sift_pg_plan_agg_doc_chain(
                farg0,
                ptr::from_ref(rel).cast(),
                &mut chain_p,
                &mut att_i,
                &mut found_v,
                e,
            )
        })?;
        let att = att_i as c_int;
        let leaf = if found_v != 0 { sift_agg_unnest_group_of(&raw const leaves, att, chain_p.cast()) } else { -1 };
        if leaf < 0 {
            return Ok(None);
        }
        planner::call_host(|e| {
            planner::sift_pg_plan_list_make5(
                &mut out,
                i64::from(att),
                i64::from(leaf),
                i64::from(strat),
                n_i32 as u64,
                e,
            )
        })?;
        Ok(crate::pg::borrow_node(out))
    }
}
macro_rules! with_jsonb_ctx {
    ($payload:expr, $len:expr, $cx:expr, |$slice:ident, $cx_ref:ident| $body:expr) => {
        pg_call(|| {
            // SAFETY: `$payload` holds `$len` bytes and `$cx` is a live PostgreSQL MemoryContext.
            let ($slice, $cx_ref) = unsafe {
                (
                    sift_pg_base::guard::opt_slice($payload.cast::<u8>(), $len as usize),
                    PgRef::from_raw($cx.cast()).ok_or_else(|| err_internal("missing jsonb context"))?,
                )
            };
            $body
        })
    };
}
pub unsafe extern "C" fn sift_agg_json_array_length(
    payload: *const c_char,
    len: u32,
    cx: *mut sift_abi::HostMemCtx,
    n: *mut i64,
) -> bool {
    let mut ok = false;
    with_jsonb_ctx!(payload, len, cx, |slice, cx_ref| {
        let (n_out, ok_out) = crate::plan_path_pg::window::reads::jsonb_array_meta(slice, cx_ref)?;
        // SAFETY: caller provides a valid writable `n` pointer.
        unsafe { *n = n_out };
        ok = ok_out;
        Ok(())
    });
    ok
}
pub unsafe extern "C" fn sift_agg_json_array_length_raise(
    payload: *const c_char,
    len: u32,
    cx: *mut sift_abi::HostMemCtx,
) {
    with_jsonb_ctx!(payload, len, cx, |slice, cx_ref| {
        crate::plan_path_pg::window::reads::jsonb_array_length_raise(slice, cx_ref)?;
        Err(err_internal("jsonb_array_length of a value that is no array raises"))
    });
}
