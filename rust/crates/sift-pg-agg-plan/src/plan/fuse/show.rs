use crate::hooks::{sift_agg_unnest_group_of, sift_explain_wanted};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::bridge::support::{BinaryOperator, binary_operator};
use crate::plan::bridge::support::{
    array_op_fields, bind_relation_leaves, const_fields, err_internal, func_expr_fields,
    heap_vet_stats, list_first, list_len, list_nth, node_kind, scope_show_fields,
    strip_relabel_node,
};
use crate::plan::cost::scope::{sift_rs_scope_dim_set_elem_ok, sift_rs_scope_repair_reason};
use crate::plan::fuse::scope::*;
use crate::plan::qual::normalize::sift_rs_json_len_int4_const;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_host::SiftError;
/* ---- 2. Scope Dim-Set & EXPLAIN Show ---- */
pub unsafe fn sift_agg_scope_compile_dim_set(
    p: *mut sift_abi::PgNode,
    sa: *const sift_abi::PgNode,
) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let mut si = [0u64; 4];
        let _ = array_op_fields(sa, si.as_mut_ptr().cast());
        let args = crate::pg::u64_const::<sift_abi::PgList>(si[0]);
        if list_len(args.cast()) != 2 {
            return Ok(());
        }
        let l = strip_relabel_node(list_first(args.cast()));
        let r = strip_relabel_node(list_nth(args.cast(), 1));
        let opno = si[1] as u32;
        let use_or = si[2] != 0;
        let icoll = si[3] as u32;
        let (mut strat_n, mut stable) = (0, 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_scope_runtime_stable_expr(
                l.cast_mut(),
                r.cast_mut(),
                &raw mut strat_n,
                u64::from(opno),
                &raw mut stable,
                e,
            )
        })?;
        let want = if use_or {
            i64::from(BTEQUAL_STRATEGY_NUMBER)
        } else {
            AGG_CMP_NE
        };
        if strat_n != want || stable == 0 {
            return Ok(());
        }
        let (d0, kind0) = planner::agg_scope_scalar_dim(p, l.cast_mut())?;
        let (mut d, mut kind) = (d0 as c_int, kind0 as u32);
        let (mut funcid, mut collid) = (0u32, 0u32);
        if d < 0 {
            if node_kind(l) != 3 {
                return Ok(());
            }
            let mut fi = [0u64; 5];
            let _ = func_expr_fields(l, fi.as_mut_ptr().cast());
            let fargs = crate::pg::u64_const::<sift_abi::PgList>(fi[4]);
            if list_len(fargs.cast()) != 1 || fi[2] != 0 || (fi[1] as u32) != TEXTOID {
                return Ok(());
            }
            if !planner::pg_try(|| unsafe {
                crate::plan::host::scope::run::func_volatile(fi[0] as u32) == b'i' as c_char
                    && sift_pg_base::pg::externs::func_strict(fi[0] as u32)
            })? {
                return Ok(());
            }
            let (d1, kind1) = planner::agg_scope_scalar_dim(
                p,
                strip_relabel_node(list_first(fargs.cast())).cast_mut(),
            )?;
            d = d1 as c_int;
            kind = kind1 as u32;
            if d < 0 || kind != SIFT_SLDIM_DICT {
                return Ok(());
            }
            funcid = fi[0] as u32;
            collid = fi[3] as u32;
        }
        let elem = planner::pg_try(|| unsafe {
            sift_pg_base::pg::externs::get_element_type(sift_pg_base::pg::server::exprType(
                r.cast_mut(),
            ))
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
                r.cast_mut(),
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
pub extern "C" fn sift_agg_scope_repair_reason(
    distinct: bool,
    minmax: bool,
    updated: bool,
) -> *const c_char {
    sift_rs_scope_repair_reason(distinct, minmax, updated)
}
pub unsafe extern "C" fn sift_agg_scope_const_keys(c: *const c_void) -> c_int {
    unsafe {
        let mut u = 0;
        crate::plan::bridge::support::pg_call(|| {
            let mut ci = [0u64; 4];
            let _ = const_fields(c.cast(), ci.as_mut_ptr().cast());
            if ci[0] != 0 {
                return Ok(());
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
                u = 1;
                return Ok(());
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
            Ok(())
        });
        u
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
        crate::plan::bridge::support::pg_call(|| {
            let mut si = [0u64; 9];
            let _ = scope_show_fields(s.cast(), si.as_mut_ptr().cast());
            let [
                summary_w,
                rel_w,
                ord_w,
                key_rel_w,
                key_w,
                nkeys_w,
                once_w,
                show_grp_w,
                fallback_w,
            ] = si;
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
                    sift_pg_base::pg::server::index_open(
                        summary_oid,
                        sift_pg_base::abi::consts::ACCESS_SHARE_LOCK,
                    )
                    .cast()
                })?
            } else {
                rel
            };
            let body = (|| -> Result<(), SiftError> {
                let specs = planner::scope_specs(summary)?.cast::<CScopeSpecsHead>();
                let name = if let Some(specs) = specs.as_ref()
                    && ord >= 0
                    && ord < specs.n
                {
                    specs
                        .s
                        .get(ord as usize)
                        .and_then(|p| p.as_ref())
                        .map_or(c"?".as_ptr(), |spec| spec.key_name)
                } else {
                    c"?".as_ptr()
                };
                let mut fa_out = 0;
                planner::call_host(|e| {
                    planner::sift_pg_plan_psprintf(
                        summary.cast(),
                        name.cast_mut(),
                        &raw mut fa_out,
                        e,
                    )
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
                } else if node_kind(key) == 2 {
                    let cnt = sift_agg_scope_const_keys(key.cast());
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
                    if once {
                        c"Once per member"
                    } else {
                        c"Once per matching key and member"
                    }
                    .as_ptr(),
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
    crate::plan::bridge::support::pg_call(|| {
        let mut si = [0u64; 8];
        let _ = heap_vet_stats(stats.cast(), si.as_mut_ptr().cast());
        let (vet_rows, vet_blocks, dead, vet_why, reread, grans, pz, ps) = (
            si[0],
            si[1],
            si[2],
            crate::pg::node_ptr(si[3]),
            si[4],
            si[5],
            si[6],
            si[7],
        );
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
pub unsafe extern "C" fn sift_agg_json_length_qual(
    rel: *const c_void,
    clause: *const c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        if node_kind(clause.cast()) != 4 {
            return Ok(());
        }
        let Some(BinaryOperator {
            mut opno,
            left: mut l,
            right: mut r,
            ..
        }) = binary_operator(clause.cast())
        else {
            return Ok(());
        };
        if node_kind(l) == 2 {
            core::mem::swap(&mut l, &mut r);
            opno = planner::get_commutator(opno)?;
        }
        if opno == 0 || node_kind(r) != 2 {
            return Ok(());
        }
        let mut c = [0u64; 4];
        let _ = const_fields(r, c.as_mut_ptr().cast());
        if c[0] != 0 {
            return Ok(());
        }
        let ctype = c[1] as u32;
        let raw = match ctype {
            INT2OID | INT4OID | INT8OID => c[3] as i64,
            _ => 0,
        };
        let mut n_i32 = 0i32;
        if !sift_rs_json_len_int4_const(ctype, raw, &mut n_i32) {
            return Ok(());
        }
        let mut strat = planner::get_op_opfamily_strategy(opno, INTEGER_BTREE_FAM_OID)?;
        if strat == 0 {
            let mut neg_u64 = u64::from(opno);
            planner::call_host(|e| unsafe {
                planner::sift_pg_plan_get_negator(&raw mut neg_u64, e)
            })?;
            let neg = neg_u64 as u32;
            if neg != 0
                && planner::get_op_opfamily_strategy(neg, INTEGER_BTREE_FAM_OID)?
                    == BTEQUAL_STRATEGY_NUMBER
            {
                strat = COL_STRAT_NE;
            }
        }
        if strat == 0 || node_kind(l) != 3 {
            return Ok(());
        }
        let mut leaves = CSiftAggLeaves::default();
        if bind_relation_leaves(rel.cast(), (&raw mut leaves).cast()) == 0 {
            return Ok(());
        }
        let mut fi = [0u64; 5];
        let _ = func_expr_fields(l, fi.as_mut_ptr().cast());
        if (fi[0] as u32) != F_JSONB_ARRAY_LENGTH {
            return Ok(());
        }
        let fargs = crate::pg::u64_const::<sift_abi::PgList>(fi[4]);
        let (mut chain_p, mut att_i, mut found_v) = (ptr::null_mut(), 0, 0);
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_agg_doc_chain(
                list_first(fargs.cast()),
                rel as *mut sift_abi::PgNode,
                &raw mut chain_p,
                &raw mut att_i,
                &raw mut found_v,
                e,
            )
        })?;
        if found_v == 0 {
            return Ok(());
        }
        let att = att_i as c_int;
        let leaf = unsafe { sift_agg_unnest_group_of((&raw const leaves), att, chain_p.cast()) };
        if leaf < 0 {
            return Ok(());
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
        Ok(())
    });
    out.cast()
}
pub unsafe extern "C" fn sift_agg_json_array_length(
    payload: *const c_char,
    len: u32,
    cx: *mut c_void,
    n: *mut i64,
) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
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
pub unsafe extern "C" fn sift_agg_json_array_length_raise(
    payload: *const c_char,
    len: u32,
    cx: *mut c_void,
) {
    crate::plan::bridge::support::pg_call(|| {
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_direct_function_call1(
                payload as *mut sift_abi::PgNode,
                cx.cast(),
                u64::from(len),
                e,
            )
        })?;
        Err(err_internal(
            "jsonb_array_length of a value that is no array raises",
        ))
    });
}
