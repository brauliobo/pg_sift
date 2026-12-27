//! Rust replacement for `plan_fuse_scope.c`:
//! Cohort fusion registry/dependencies/lead/keep/explain/dispatch, scope dim-set &
//! EXPLAIN show shims, and JSONB array-length quals.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_host::SiftError;

use crate::hooks::sift_agg_unnest_group_of;
use crate::plan::cost::scope::{sift_rs_scope_dim_set_elem_ok, sift_rs_scope_repair_reason};
use crate::plan::qual::normalize::sift_rs_json_len_int4_const;

use crate::hooks::sift_explain_wanted;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::pg::planner::Request;
use crate::plan::bridge::shells::CSiftAggLeaves;
use crate::plan::bridge::support::err_internal;
use crate::plan::bridge::support::leaf_q;
use crate::plan::bridge::support::list_len;
use crate::plan::bridge::support::list_nth;
use crate::plan::bridge::support::node_kind;
use crate::plan::bridge::support::strip_relabel_node;

use crate::plan::fuse::scope::*;
/* ---- 2. Scope Dim-Set & EXPLAIN Show ---- */

pub unsafe fn sift_agg_scope_compile_dim_set(p: *mut c_void, sa: *const c_void) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let mut si = [0u64; 4];
        let _ = leaf_q(2, sa, si.as_mut_ptr().cast(), 8);
        let args = si[0] as usize as *const sift_abi::PgList;
        if list_len(args.cast()) != 2 {
            return Ok(());
        }
        let l = strip_relabel_node(list_nth(args.cast(), 0));
        let r = strip_relabel_node(list_nth(args.cast(), 1));
        let opno = si[1] as u32;
        let use_or = si[2] != 0;
        let icoll = si[3] as u32;
        let mut a = planner::AggScopeRuntimeStableExpr::default();

        a.value0 = u64::from(opno);
        a.arg0 = l.cast_mut();
        a.arg1 = r.cast_mut();
        a.execute()?;
        let want = if use_or {
            i64::from(BTEQUAL_STRATEGY_NUMBER)
        } else {
            AGG_CMP_NE
        };
        if a.number1 != want || a.value1 == 0 {
            return Ok(());
        }
        let mut da = planner::AggScopeScalarDim::default();

        da.arg0 = p;
        da.arg1 = l.cast_mut();
        da.execute()?;
        let (mut d, mut kind) = (da.number1 as c_int, da.value0 as u32);
        let (mut funcid, mut collid) = (0u32, 0u32);
        if d < 0 {
            if node_kind(l) != 3 {
                return Ok(());
            }
            let mut fi = [0u64; 5];
            let _ = leaf_q(2, l, fi.as_mut_ptr().cast(), 1);
            let fargs = fi[4] as usize as *const sift_abi::PgList;
            if list_len(fargs.cast()) != 1 || fi[2] != 0 || (fi[1] as u32) != TEXTOID {
                return Ok(());
            }
            let mut fa = planner::FuncVolatile::default();

            fa.value0 = fi[0];
            fa.execute()?;
            if fa.value0 == 0 {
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
        let mut ea = planner::GetElementType::default();

        ea.arg0 = r.cast_mut();
        ea.execute()?;
        let elem = ea.value0 as u32;
        let mut ca = planner::OidIsValid::default();

        ca.value0 = u64::from(icoll);
        ca.execute()?;
        let dk = match kind {
            SIFT_SLDIM_INT => 0u8,
            SIFT_SLDIM_DICT => 1u8,
            _ => 255u8,
        };
        if !sift_rs_scope_dim_set_elem_ok(dk, elem, icoll != 0, ca.value0 != 0) {
            return Ok(());
        }
        let mut add = planner::AggScopeAddDimFilter::default();

        add.number1 = i64::from(d);
        add.arg0 = p;
        add.arg1 = r.cast_mut();
        add.value1 = u64::from(!use_or);
        add.value2 = u64::from(funcid);
        add.value3 = u64::from(collid);
        add.execute()?;
        ok = add.value0 != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_scope_repair_reason(
    distinct: bool,
    minmax: bool,
    updated: bool,
) -> *const c_char {
    sift_rs_scope_repair_reason(distinct, minmax, updated)
}

pub unsafe extern "C" fn sift_agg_scope_const_keys(c: *const c_void) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut u = 0;
        crate::plan::bridge::support::pg_call(|| {
            let mut ci = [0u64; 4];
            let _ = leaf_q(2, c, ci.as_mut_ptr().cast(), 0);
            if ci[0] != 0 {
                return Ok(());
            }
            let mut a = planner::GetElementType253::default();

            a.arg0 = c.cast_mut();
            a.execute()?;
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
                        let mut eq = planner::DatumIsEqual::default();

                        eq.number1 = typlen;
                        eq.value0 = (*vals.add(i)) as u64;
                        eq.value1 = (*vals.add(j)) as u64;
                        eq.value2 = typbyval;
                        eq.execute()?;
                        seen = eq.value0 != 0;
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
    crate::plan::bridge::support::pg_call(|| {
        let mut si = [0u64; 9];
        let _ = leaf_q(6, s, si.as_mut_ptr().cast(), 5);
        let summary_oid = si[0] as u32;
        let rel = si[1] as usize as *mut c_void;
        let ord = si[2] as c_int;
        let key_rel = si[3] != 0;
        let key = si[4] as usize as *const c_void;
        let nkeys = si[5] as i64;
        let once = si[6] != 0;
        let show_grp = si[7] != 0;
        let fallback = si[8] as usize as *const c_char;

        let summary = if summary_oid != 0 {
            let mut oa = planner::IndexOpen::default();

            oa.value0 = u64::from(summary_oid);
            oa.execute()?;
            oa.value0 as usize as *mut c_void
        } else {
            rel
        };
        let body = (|| -> Result<(), SiftError> {
            let mut spa = planner::ScopeSpecs::default();

            spa.arg0 = summary;
            spa.execute()?;
            let specs = spa.value0 as usize as *const CScopeSpecsHead;
            let name = if !specs.is_null() && ord < unsafe { (*specs).n } {
                // SAFETY: `ord < (*specs).n`.
                unsafe { (*(*specs).s[ord as usize]).key_name }
            } else {
                c"?".as_ptr()
            };
            let mut fa = planner::Psprintf::default();

            fa.arg0 = summary;
            fa.arg2 = name.cast_mut().cast();
            fa.execute()?;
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
                // SAFETY: `key` is a valid Const node.
                let cnt = unsafe { sift_agg_scope_const_keys(key) };
                explain_int(c"Scope Key Count", i64::from(cnt), es)?;
            } else {
                let mut da = planner::DeparseExpression::default();

                da.arg0 = key.cast_mut();
                da.arg1 = es;
                da.arg2 = ps;
                da.arg4 = ancestors;
                da.execute()?;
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
            let mut ca = planner::IndexClose::default();

            ca.arg0 = summary;
            let _ = ca.execute();
        }
        body?;
        if !fallback.is_null() {
            explain_text(c"Scope Fallback", fallback, es)?;
        }
        Ok(())
    });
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
        let _ = leaf_q(6, stats, si.as_mut_ptr().cast(), 9);
        let (vet_rows, vet_blocks, dead, vet_why, reread, grans, pz, ps) = (
            si[0],
            si[1],
            si[2],
            si[3] as usize as *mut c_void,
            si[4],
            si[5],
            si[6],
            si[7],
        );
        if workers > 0 {
            explain_int(c"Workers Launched", i64::from(workers), es)?;
        }
        explain_uint(c"Rows Checked Against Heap", vet_rows, es)?;
        // SAFETY: pure check.
        let wanted = unsafe { sift_explain_wanted(es) };
        if vet_rows > 0 && wanted {
            let mut ha = planner::AggExplainHeapChecks::default();

            ha.arg0 = es;
            ha.arg1 = vet_why;
            ha.value0 = vet_blocks;
            ha.value1 = dead;
            ha.execute()?;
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
        if node_kind(clause) != 4 {
            return Ok(());
        }
        let mut oi = [0u64; 4];
        let _ = leaf_q(2, clause, oi.as_mut_ptr().cast(), 2);
        let args = oi[3] as usize as *const sift_abi::PgList;
        if list_len(args.cast()) != 2 {
            return Ok(());
        }
        let mut l = list_nth(args.cast(), 0);
        let mut r = list_nth(args.cast(), 1);
        let mut opno = oi[0] as u32;
        if node_kind(l) == 2 {
            core::mem::swap(&mut l, &mut r);
            let mut ca = planner::GetCommutator::default();

            ca.value0 = u64::from(opno);
            ca.execute()?;
            opno = ca.value0 as u32;
        }
        if opno == 0 || node_kind(r) != 2 {
            return Ok(());
        }
        let mut c = [0u64; 4];
        let _ = leaf_q(2, r, c.as_mut_ptr().cast(), 0);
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
        let mut sa = planner::GetOpOpfamilyStrategy::default();

        sa.value0 = u64::from(opno);
        sa.value1 = u64::from(INTEGER_BTREE_FAM_OID);
        sa.execute()?;
        let mut strat = sa.value0 as i32;
        if strat == 0 {
            let mut na = planner::GetNegator::default();

            na.value0 = u64::from(opno);
            na.execute()?;
            let neg = na.value0 as u32;
            if neg != 0 {
                sa.value0 = u64::from(neg);
                sa.execute()?;
                if sa.value0 as i32 == BTEQUAL_STRATEGY_NUMBER {
                    strat = COL_STRAT_NE;
                }
            }
        }
        if strat == 0 || node_kind(l) != 3 {
            return Ok(());
        }
        // SAFETY: `CSiftAggLeaves` is POD.
        let mut leaves: CSiftAggLeaves = unsafe { core::mem::zeroed() };
        if leaf_q(6, rel, (&raw mut leaves).cast(), 4) == 0 {
            return Ok(());
        }
        let mut fi = [0u64; 5];
        let _ = leaf_q(2, l, fi.as_mut_ptr().cast(), 1);
        if (fi[0] as u32) != F_JSONB_ARRAY_LENGTH {
            return Ok(());
        }
        let fargs = fi[4] as usize as *const sift_abi::PgList;
        let mut da = planner::AggDocChain::default();

        da.arg0 = list_nth(fargs.cast(), 0);
        da.arg1 = rel.cast_mut();
        da.execute()?;
        if da.value0 == 0 {
            return Ok(());
        }
        let att = da.number1 as c_int;
        // SAFETY: `leaves` and `da.arg2` (nullable C string) are valid.
        let leaf = unsafe { sift_agg_unnest_group_of((&raw const leaves), att, da.arg2.cast()) };
        if leaf < 0 {
            return Ok(());
        }
        let mut la = planner::ListMake5::default();

        la.number1 = i64::from(att);
        la.number2 = i64::from(leaf);
        la.number3 = i64::from(strat);
        la.value0 = n_i32 as u64;
        la.execute()?;
        out = la.arg0;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_array_length(
    payload: *const c_char,
    len: u32,
    cx: *mut c_void,
    n: *mut i64,
) -> bool {
    let mut ok = false;
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::MemoryContextAlloc::default();

        a.arg0 = payload.cast_mut().cast();
        a.arg1 = cx;
        a.value0 = u64::from(len);
        a.execute()?;
        // SAFETY: `n` is writable.
        unsafe { *n = a.number1 };
        ok = a.value1 != 0;
        Ok(())
    });
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_array_length_raise(
    payload: *const c_char,
    len: u32,
    cx: *mut c_void,
) {
    crate::plan::bridge::support::pg_call(|| {
        let mut a = planner::DirectFunctionCall1::default();

        a.arg0 = payload.cast_mut().cast();
        a.arg1 = cx;
        a.value0 = u64::from(len);
        a.execute()?;
        Err(err_internal(
            "jsonb_array_length of a value that is no array raises",
        ))
    });
}
