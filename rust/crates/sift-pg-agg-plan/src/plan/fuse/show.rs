use crate::hooks::{sift_agg_unnest_group_of, sift_explain_wanted};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::bridge::support::pg_call;
use crate::plan::bridge::support::{BinaryOperator, binary_operator};
use crate::plan::bridge::support::{
    SiftHeapVetStats, SiftScopeShow, bind_relation_leaves, const_int_value, err_internal, heap_vet_stats,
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
use sift_pg_base::pg::executor::Explain;
use sift_pg_base::pg::exprs;
use sift_pg_sys::pg as pg_sys;
use sift_pg_sys::pg::Const;
/* ---- 2. Scope Dim-Set & EXPLAIN Show ---- */
pub extern "C" fn sift_agg_scope_repair_reason(distinct: bool, minmax: bool, updated: bool) -> *const c_char {
    sift_rs_scope_repair_reason(distinct, minmax, updated)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_show(
    s: *const c_void,
    ps: *mut c_void,
    ancestors: *mut c_void,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        pg_call(|| {
            let Some(s_ref) = PgRef::<SiftScopeShow>::from_raw(s.cast()) else {
                return Ok(());
            };
            let es = &*es;
            let [summary_w, rel_w, ord_w, key_rel_w, key_w, nkeys_w, once_w, show_grp_w, fallback_w] =
                scope_show_fields(s_ref);
            let summary_oid = summary_w as u32;
            let rel = crate::pg::node_ptr(rel_w);
            let ord = ord_w as c_int;
            let key_rel = key_rel_w != 0;
            let key = crate::pg::u64_const::<sift_abi::PgNode>(key_w);
            let nkeys = nkeys_w as i64;
            let once = once_w != 0;
            let show_grp = show_grp_w != 0;
            let fallback = crate::pg::u64_const::<c_char>(fallback_w);
            let summary = if summary_oid != 0 {
                planner::pg_try(|| {
                    sift_pg_base::pg::server::index_open(summary_oid, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK)
                        .cast()
                })?
            } else {
                rel
            };
            let body = (|| -> Result<(), SiftError> {
                let specs = planner::scope_specs(&*summary.cast::<HostRel>())?.cast::<CScopeSpecsHead>();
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
                    planner::sift_pg_plan_psprintf(summary.cast(), name.cast_mut(), &raw mut fa_out, e)
                })?;
                es.text(c"Scope Index", CStr::from_ptr(crate::pg::u64_const(fa_out)))?;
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
                            &raw mut da_out,
                            e,
                        )
                    })?;
                    es.text(c"Scope Key", CStr::from_ptr(crate::pg::u64_const(da_out)))?;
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
pub unsafe extern "C" fn sift_agg_scope_show_scan(
    stats: *const c_void,
    workers: c_int,
    serial_because: *const c_char,
    unnest: bool,
    es: *mut sift_abi::PgExplainState,
) {
    pg_call(|| {
        let Some(stats_ref) = (unsafe { PgRef::<SiftHeapVetStats>::from_raw(stats.cast()) }) else {
            return Ok(());
        };
        let es = unsafe { &*es };
        let si = heap_vet_stats(stats_ref);
        let (vet_rows, vet_blocks, dead, vet_why, reread, grans, pz, ps) =
            (si[0], si[1], si[2], crate::pg::node_ptr(si[3]), si[4], si[5], si[6], si[7]);
        if workers > 0 {
            es.integer(c"Workers Launched", i64::from(workers))?;
        }
        explain_uint(c"Rows Checked Against Heap", vet_rows, es)?;
        let wanted = unsafe { sift_explain_wanted(es.as_ptr()) };
        if vet_rows > 0 && wanted {
            planner::call_host(|e| unsafe {
                planner::sift_pg_plan_agg_explain_heap_checks(es.as_ptr(), vet_why, vet_blocks, dead, e)
            })?;
        }
        if unnest || reread > 0 {
            explain_uint(c"Rows Reread From Heap", reread, es)?;
        }
        if !wanted {
            return Ok(());
        }
        explain_uint(c"Granules Scanned", grans, es)?;
        explain_uint(c"Granules Pruned By Zone Map", pz, es)?;
        explain_uint(c"Granules Pruned By Skip Index", ps, es)?;
        if !serial_because.is_null() {
            es.text(c"Serial Because", unsafe { CStr::from_ptr(serial_because) })?;
        }
        Ok(())
    });
}
/* ---- 3. JSONB Array-Length Qual Shims ---- */
pub(crate) fn json_length_qual(
    rel: &crate::plan::abi::rewrite::CSiftAggRel,
    clause: Option<PgRef<'_, pg_sys::OpExpr>>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = ptr::null_mut();
    let Some(op) = clause else {
        return Ok(ptr::null_mut());
    };
    let Some(BinaryOperator { mut opno, left: mut l, right: mut r, .. }) = binary_operator(op) else {
        return Ok(ptr::null_mut());
    };
    if l.cast::<pg_sys::Const>().is_some() {
        core::mem::swap(&mut l, &mut r);
        opno = planner::get_commutator(opno)?;
    }
    let Some(rc) = (opno != 0).then(|| r.cast::<pg_sys::Const>()).flatten() else {
        return Ok(ptr::null_mut());
    };
    if rc.constisnull() {
        return Ok(ptr::null_mut());
    }
    let ctype = rc.consttype();
    let raw = match ctype {
        INT2OID | INT4OID | INT8OID => const_int_value(rc) as i64,
        _ => 0,
    };
    let mut n_i32 = 0i32;
    if !sift_rs_json_len_int4_const(ctype, raw, &mut n_i32) {
        return Ok(ptr::null_mut());
    }
    let mut strat = planner::get_op_opfamily_strategy(opno, INTEGER_BTREE_FAM_OID)?;
    if strat == 0 {
        let mut neg_u64 = u64::from(opno);
        planner::call_host(|e| unsafe { planner::sift_pg_plan_get_negator(&raw mut neg_u64, e) })?;
        let neg = neg_u64 as u32;
        if neg != 0 && planner::get_op_opfamily_strategy(neg, INTEGER_BTREE_FAM_OID)? == BTEQUAL_STRATEGY_NUMBER {
            strat = COL_STRAT_NE;
        }
    }
    let Some(fe) = (strat != 0).then(|| l.cast::<pg_sys::FuncExpr>()).flatten() else {
        return Ok(ptr::null_mut());
    };
    let mut leaves = CSiftAggLeaves::default();
    if !bind_relation_leaves(rel, &mut leaves) {
        return Ok(ptr::null_mut());
    }
    if fe.funcid() != F_JSONB_ARRAY_LENGTH {
        return Ok(ptr::null_mut());
    }
    let farg0 = fe.args().get(0).map_or(ptr::null_mut(), |n| n.as_ptr().cast());
    let (mut chain_p, mut att_i, mut found_v) = (ptr::null_mut(), 0, 0);
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_agg_doc_chain(
            farg0,
            ptr::from_ref(rel).cast_mut().cast(),
            &raw mut chain_p,
            &raw mut att_i,
            &raw mut found_v,
            e,
        )
    })?;
    if found_v == 0 {
        return Ok(ptr::null_mut());
    }
    let att = att_i as c_int;
    let leaf = unsafe { sift_agg_unnest_group_of((&raw const leaves), att, chain_p.cast()) };
    if leaf < 0 {
        return Ok(ptr::null_mut());
    }
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_list_make5(
            &raw mut out,
            i64::from(att),
            i64::from(leaf),
            i64::from(strat),
            n_i32 as u64,
            e,
        )
    })?;
    Ok(out.cast())
}
pub unsafe extern "C" fn sift_agg_json_array_length(
    payload: *const c_char,
    len: u32,
    cx: *mut c_void,
    n: *mut i64,
) -> bool {
    let mut ok = false;
    pg_call(|| {
        let (mut n_out, mut ok_out) = (0, 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_memory_context_alloc(
                payload as *mut sift_abi::PgNode,
                cx.cast(),
                &raw mut n_out,
                u64::from(len),
                &raw mut ok_out,
                e,
            )
        })?;
        unsafe { *n = n_out };
        ok = ok_out != 0;
        Ok(())
    });
    ok
}
pub unsafe extern "C" fn sift_agg_json_array_length_raise(payload: *const c_char, len: u32, cx: *mut c_void) {
    pg_call(|| {
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_direct_function_call1(payload as *mut sift_abi::PgNode, cx.cast(), u64::from(len), e)
        })?;
        Err(err_internal("jsonb_array_length of a value that is no array raises"))
    });
}
