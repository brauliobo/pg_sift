use crate::hooks::{sift_agg_unnest_group_of, sift_explain_wanted};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::bridge::support::pg_call;
use crate::plan::bridge::support::{BinaryOperator, binary_operator};
use crate::plan::bridge::support::{
    SiftHeapVetStats, SiftScopeShow, bind_relation_leaves, const_int_value, err_internal, heap_vet_stats,
    scope_show_fields, strip_relabel_node,
};
use crate::plan::cost::scope::{sift_rs_scope_dim_set_elem_ok, sift_rs_scope_repair_reason};
use crate::plan::fuse::scope::*;
use crate::plan::qual::normalize::sift_rs_json_len_int4_const;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as pg_sys;
/* ---- 2. Scope Dim-Set & EXPLAIN Show ---- */
pub unsafe fn sift_agg_scope_compile_dim_set(p: *mut sift_abi::PgNode, sa: *const sift_abi::PgNode) -> bool {
    let mut ok = false;
    pg_call(|| {
        let Some(sa) = (unsafe { PgRef::<pg_sys::ScalarArrayOpExpr>::from_raw(sa.cast()) }) else {
            return Ok(());
        };
        let args = sa.args();
        if args.len() != 2 {
            return Ok(());
        }
        let (Some(l0), Some(r0)) = (args.get(0), args.get(1)) else {
            return Ok(());
        };
        let (l, r) = (strip_relabel_node(l0), strip_relabel_node(r0));
        let (opno, use_or, icoll) = (sa.opno(), sa.use_or(), sa.inputcollid());
        let (mut strat_n, mut stable) = (0, 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_scope_runtime_stable_expr(
                l.as_ptr().cast(),
                r.as_ptr().cast(),
                &raw mut strat_n,
                u64::from(opno),
                &raw mut stable,
                e,
            )
        })?;
        let want = if use_or { i64::from(BTEQUAL_STRATEGY_NUMBER) } else { AGG_CMP_NE };
        if strat_n != want || stable == 0 {
            return Ok(());
        }
        let ap = unsafe { &*p.cast::<CAggPlan>() };
        let (d0, kind0) = planner::agg_scope_scalar_dim(ap, l)?;
        let (mut d, mut kind) = (d0 as c_int, kind0 as u32);
        let (mut funcid, mut collid) = (0u32, 0u32);
        if d < 0 {
            let Some(fe) = l.cast::<pg_sys::FuncExpr>() else {
                return Ok(());
            };
            let fargs = fe.args();
            if fargs.len() != 1 || fe.funcretset() || fe.funcresulttype() != TEXTOID {
                return Ok(());
            }
            let fid = fe.funcid();
            if !planner::pg_try(|| unsafe {
                sift_pg_sys::pg::func_volatile(fid) == b'i' as c_char && sift_pg_base::pg::externs::func_strict(fid)
            })? {
                return Ok(());
            }
            let Some(farg0) = fargs.get(0) else {
                return Ok(());
            };
            let (d1, kind1) = planner::agg_scope_scalar_dim(ap, strip_relabel_node(farg0))?;
            d = d1 as c_int;
            kind = kind1 as u32;
            if d < 0 || kind != SIFT_SLDIM_DICT {
                return Ok(());
            }
            funcid = fid;
            collid = fe.inputcollid();
        }
        let elem = planner::pg_try(|| unsafe {
            sift_pg_base::pg::externs::get_element_type(sift_pg_base::pg::server::exprType(r.as_ptr().cast()))
        })?;
        let coll_det = planner::pg_try(|| unsafe {
            icoll != 0 && sift_pg_agg_exec::two::ops::get_collation_isdeterministic(icoll)
        })?;
        let dk = match kind {
            SIFT_SLDIM_INT => 0u8,
            SIFT_SLDIM_DICT => 1u8,
            _ => 255u8,
        };
        if !sift_rs_scope_dim_set_elem_ok(dk, elem, icoll != 0, coll_det) {
            return Ok(());
        }
        let mut added = 0;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_scope_add_dim_filter(
                p,
                r.as_ptr().cast(),
                i64::from(d),
                &raw mut added,
                u64::from(!use_or),
                u64::from(funcid),
                u64::from(collid),
                e,
            )
        })?;
        ok = added != 0;
        Ok(())
    });
    ok
}
pub extern "C" fn sift_agg_scope_repair_reason(distinct: bool, minmax: bool, updated: bool) -> *const c_char {
    sift_rs_scope_repair_reason(distinct, minmax, updated)
}
pub(crate) unsafe fn scope_const_keys(c: *const c_void) -> Result<i32, SiftError> {
    unsafe {
        let mut u = 0;
        let Some(cn) = PgRef::<pg_sys::Const>::from_raw(c.cast()) else {
            return Ok(0);
        };
        if cn.constisnull() {
            return Ok(0);
        }
        let (mut vals_p, mut nulls_p, mut n_i, mut typlen, mut ok_v, mut typbyval) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0);
        planner::call_host(|e| {
            planner::sift_pg_plan_get_element_type_25_3(
                c as *mut sift_abi::PgNode,
                &raw mut vals_p,
                &raw mut nulls_p,
                &raw mut n_i,
                &raw mut typlen,
                &raw mut ok_v,
                &raw mut typbyval,
                e,
            )
        })?;
        if ok_v == 0 {
            return Ok(1);
        }
        let n = n_i as usize;
        let values: *const usize = vals_p.cast();
        let vals = sift_pg_base::guard::opt_slice(values, n);
        let nulls = sift_pg_base::guard::opt_slice(nulls_p.cast::<bool>(), n);
        for i in 0..n {
            let mut seen = nulls[i];
            for j in 0..i {
                if seen {
                    break;
                }
                if !nulls[j] {
                    seen = planner::pg_try(|| {
                        sift_pg_base::pg::externs::datumIsEqual(
                            vals[i],
                            vals[j],
                            typbyval != 0,
                            c_int::from(typlen as i16),
                        )
                    })?;
                }
            }
            if !seen {
                u += 1;
            }
        }
        Ok(u)
    }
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
                    specs.s.get(ord as usize).and_then(|p| p.as_ref()).map_or(c"?".as_ptr(), |spec| spec.key_name)
                } else {
                    c"?".as_ptr()
                };
                let mut fa_out = 0;
                planner::call_host(|e| {
                    planner::sift_pg_plan_psprintf(summary.cast(), name.cast_mut(), &raw mut fa_out, e)
                })?;
                explain_text(c"Scope Index", crate::pg::u64_const::<c_char>(fa_out), es)?;
                if key_rel {
                    explain_text(c"Scope Keys From", c"Joined relations".as_ptr(), es)?;
                }
                if key.is_null() {
                    if !key_rel {
                        explain_text(c"Scope Key", c"All".as_ptr(), es)?;
                    } else if nkeys >= 0 {
                        explain_int(c"Scope Key Count", nkeys, es)?;
                    }
                } else if PgRef::<pg_sys::Node>::from_raw(key.cast()).and_then(PgRef::cast::<pg_sys::Const>).is_some() {
                    let cnt = scope_const_keys(key.cast())?;
                    explain_int(c"Scope Key Count", i64::from(cnt), es)?;
                } else {
                    let mut da_out = 0;
                    planner::call_host(|e| {
                        planner::sift_pg_plan_deparse_expression(
                            key.cast_mut(),
                            es,
                            ps.cast(),
                            ancestors.cast(),
                            &raw mut da_out,
                            e,
                        )
                    })?;
                    explain_text(c"Scope Key", crate::pg::u64_const::<c_char>(da_out), es)?;
                    if nkeys >= 0 {
                        explain_int(c"Scope Key Count", nkeys, es)?;
                    }
                }
                explain_text(
                    c"Scope Row Matching",
                    if once { c"Once per member" } else { c"Once per matching key and member" }.as_ptr(),
                    es,
                )?;
                if show_grp {
                    explain_text(c"Scope Group Key", name, es)?;
                }
                Ok(())
            })();
            if summary != rel {
                sift_pg_base::pg::externs::index_close(summary.cast(), 0);
            }
            body?;
            if !fallback.is_null() {
                explain_text(c"Scope Fallback", fallback, es)?;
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
        let si = heap_vet_stats(stats_ref);
        let (vet_rows, vet_blocks, dead, vet_why, reread, grans, pz, ps) =
            (si[0], si[1], si[2], crate::pg::node_ptr(si[3]), si[4], si[5], si[6], si[7]);
        if workers > 0 {
            explain_int(c"Workers Launched", i64::from(workers), es)?;
        }
        explain_uint(c"Rows Checked Against Heap", vet_rows, es)?;
        let wanted = unsafe { sift_explain_wanted(es) };
        if vet_rows > 0 && wanted {
            planner::call_host(|e| unsafe {
                planner::sift_pg_plan_agg_explain_heap_checks(es, vet_why, vet_blocks, dead, e)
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
            explain_text(c"Serial Because", serial_because, es)?;
        }
        Ok(())
    });
}
/* ---- 3. JSONB Array-Length Qual Shims ---- */
pub(crate) fn json_length_qual(rel: *const c_void, clause: *const c_void) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = ptr::null_mut();
    let Some(op) = (unsafe { PgRef::<pg_sys::Node>::from_raw(clause.cast()) }).and_then(PgRef::cast::<pg_sys::OpExpr>)
    else {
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
    let Some(host_rel) = (unsafe { rel.cast::<HostRel>().as_ref() }) else {
        return Ok(ptr::null_mut());
    };
    if !bind_relation_leaves(host_rel, &mut leaves) {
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
            rel as *mut sift_abi::PgNode,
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
