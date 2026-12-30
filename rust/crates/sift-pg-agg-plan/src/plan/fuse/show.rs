use crate::hooks::{sift_agg_unnest_group_of, sift_explain_wanted};
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::bridge::support::{BinaryOperator, binary_operator};
use crate::plan::bridge::support::{
    array_op_fields, bind_relation_leaves, const_fields, err_internal, func_expr_fields,
    heap_vet_stats, list_len, list_nth, node_kind, scope_show_fields, strip_relabel_node,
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
        let args = si[0] as usize as *const sift_abi::PgList;
        if list_len(args.cast()) != 2 {
            return Ok(());
        }
        let l = strip_relabel_node(list_nth(args.cast(), 0));
        let r = strip_relabel_node(list_nth(args.cast(), 1));
        let opno = si[1] as u32;
        let use_or = si[2] != 0;
        let icoll = si[3] as u32;
        let a = sift_pg_base::req!(planner::AggScopeRuntimeStableExpr; value0: u64::from(opno), arg0: l.cast_mut(), arg1: r.cast_mut()).run()?;
        let want = if use_or {
            i64::from(BTEQUAL_STRATEGY_NUMBER)
        } else {
            AGG_CMP_NE
        };
        if a.number1 != want || a.value1 == 0 {
            return Ok(());
        }
        let mut da =
            sift_pg_base::req!(planner::AggScopeScalarDim; arg0: p, arg1: l.cast_mut()).run()?;
        let (mut d, mut kind) = (da.number1 as c_int, da.value0 as u32);
        let (mut funcid, mut collid) = (0u32, 0u32);
        if d < 0 {
            if node_kind(l) != 3 {
                return Ok(());
            }
            let mut fi = [0u64; 5];
            let _ = func_expr_fields(l, fi.as_mut_ptr().cast());
            let fargs = fi[4] as usize as *const sift_abi::PgList;
            if list_len(fargs.cast()) != 1 || fi[2] != 0 || (fi[1] as u32) != TEXTOID {
                return Ok(());
            }
            if !planner::pg_try(|| unsafe {
                crate::plan::host::scope::run::func_volatile(fi[0] as u32) == b'i' as c_char
                    && sift_pg_base::pg::externs::func_strict(fi[0] as u32)
            })? {
                return Ok(());
            }
            da.arg1 = strip_relabel_node(list_nth(fargs.cast(), 0)).cast_mut();
            da.execute()?;
            d = da.number1 as c_int;
            kind = da.value0 as u32;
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
        let add = sift_pg_base::req!(planner::AggScopeAddDimFilter; number1: i64::from(d), arg0: p, arg1: r.cast_mut(), value1: u64::from(!use_or), value2: u64::from(funcid), value3: u64::from(collid)).run()?;
        ok = add.value0 != 0;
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
            let a =
                sift_pg_base::req!(planner::GetElementType253; arg0: c.cast_mut().cast()).run()?;
            if a.value0 == 0 {
                u = 1;
                return Ok(());
            }
            let vals = a.arg1.cast::<usize>();
            let nulls = a.arg2.cast::<bool>();
            let n = a.number1 as usize;
            let typlen = a.number2;
            let typbyval = a.value1;
            for i in 0..n {
                let mut seen = *nulls.add(i);
                for j in 0..i {
                    if seen {
                        break;
                    }
                    if !*nulls.add(j) {
                        seen = planner::pg_try(|| {
                            sift_pg_base::pg::externs::datumIsEqual(
                                *vals.add(i),
                                *vals.add(j),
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
            let rel = rel_w as usize as *mut sift_abi::PgNode;
            let ord = ord_w as c_int;
            let key_rel = key_rel_w != 0;
            let key = key_w as usize as *const sift_abi::PgNode;
            let nkeys = nkeys_w as i64;
            let once = once_w != 0;
            let show_grp = show_grp_w != 0;
            let fallback = fallback_w as usize as *const c_char;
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
                let name = if !specs.is_null() && ord >= 0 && ord < (*specs).n {
                    (*specs)
                        .s
                        .get(ord as usize)
                        .filter(|p| !p.is_null())
                        .map_or(c"?".as_ptr(), |&p| (*p).key_name)
                } else {
                    c"?".as_ptr()
                };
                let fa = sift_pg_base::req!(planner::Psprintf; arg0: summary.cast(), arg2: name.cast_mut().cast()).run()?;
                explain_text(c"Scope Index", fa.value0 as usize as *const c_char, es)?;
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
                    let da = sift_pg_base::req!(planner::DeparseExpression; arg0: key.cast_mut(), arg1: es, arg2: ps.cast(), arg4: ancestors.cast()).run()?;
                    explain_text(c"Scope Key", da.value0 as usize as *const c_char, es)?;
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
            si[3] as usize as *mut sift_abi::PgNode,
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
            sift_pg_base::req!(planner::AggExplainHeapChecks; arg0: es, arg1: vet_why, value0: vet_blocks, value1: dead).execute()?;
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
            let na = sift_pg_base::req!(planner::GetNegator; value0: u64::from(opno)).run()?;
            let neg = na.value0 as u32;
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
        let fargs = fi[4] as usize as *const sift_abi::PgList;
        let da = sift_pg_base::req!(planner::AggDocChain; arg0: list_nth(fargs.cast(), 0), arg1: rel.cast_mut().cast()).run()?;
        if da.value0 == 0 {
            return Ok(());
        }
        let att = da.number1 as c_int;
        let leaf = unsafe { sift_agg_unnest_group_of((&raw const leaves), att, da.arg2.cast()) };
        if leaf < 0 {
            return Ok(());
        }
        let la = sift_pg_base::req!(planner::ListMake5; number1: i64::from(att), number2: i64::from(leaf), number3: i64::from(strat), value0: n_i32 as u64).run()?;
        out = la.arg0;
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
        let a = sift_pg_base::req!(planner::MemoryContextAlloc; arg0: payload.cast_mut().cast(), arg1: cx.cast(), value0: u64::from(len)).run()?;
        unsafe { *n = a.number1 };
        ok = a.value1 != 0;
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
        sift_pg_base::req!(planner::DirectFunctionCall1; arg0: payload.cast_mut().cast(), arg1: cx.cast(), value0: u64::from(len)).execute()?;
        Err(err_internal(
            "jsonb_array_length of a value that is no array raises",
        ))
    });
}
