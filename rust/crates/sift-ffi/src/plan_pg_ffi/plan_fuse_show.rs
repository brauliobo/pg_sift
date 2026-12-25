//! Rust replacement for `plan_fuse_scope.c`:
//! Cohort fusion registry/dependencies/lead/keep/explain/dispatch, scope dim-set &
//! EXPLAIN show shims, and JSONB array-length quals.

use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_host::SiftError;

use crate::c_host::{sift_host_free, sift_host_realloc};
use crate::planner_ir_ffi::cost_scope_ffi::{
    sift_rs_scope_dim_set_elem_ok, sift_rs_scope_repair_reason,
};
use crate::planner_ir_ffi::fuse_ffi::{
    SiftRsFuseArmDesc, sift_rs_fuse_arm_excluded, sift_rs_fuse_arms_may_fuse,
    sift_rs_fuse_union_keys, sift_rs_fuse_union_time,
};
use crate::planner_ir_ffi::qual_jsonb_ffi::sift_rs_json_len_int4_const;
use crate::r3_aex_ffi::unnest_leaf_ffi::sift_agg_unnest_group_of;
use crate::r3_f2_pc_ffi::pg_alloc_in;

use super::agg2_shells::CSiftAggLeaves;
use super::{
    SiftPmLeafArgs, bms_member, err_internal, leaf_op, leaf_q, list_len, list_nth, node_kind,
    sift_agg_fuse_cursor_exec, sift_agg_scope_route_same, sift_agg_spec_part_info,
    sift_explain_wanted, strip_relabel_node,
};

use super::plan_fuse_scope::*;
/* ---- 2. Scope Dim-Set & EXPLAIN Show ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_compile_dim_set(p: *mut c_void, sa: *const c_void) -> bool {
    let mut ok = false;
    super::pg_call(|| {
        let mut si = [0u64; 4];
        let _ = leaf_q(2, sa, si.as_mut_ptr().cast(), 8);
        let args = si[0] as usize as *const c_void;
        if list_len(args) != 2 {
            return Ok(());
        }
        let l = strip_relabel_node(list_nth(args, 0));
        let r = strip_relabel_node(list_nth(args, 1));
        let opno = si[1] as u32;
        let use_or = si[2] != 0;
        let icoll = si[3] as u32;
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 0;
        a.u[0] = u64::from(opno);
        a.p[0] = l.cast_mut();
        a.p[1] = r.cast_mut();
        leaf_op(25, &mut a)?;
        let want = if use_or {
            i64::from(BTEQUAL_STRATEGY_NUMBER)
        } else {
            AGG_OP_NE
        };
        if a.i[1] != want || a.u[1] == 0 {
            return Ok(());
        }
        let mut da = SiftPmLeafArgs::default();
        da.i[0] = 1;
        da.p[0] = p;
        da.p[1] = l.cast_mut();
        leaf_op(25, &mut da)?;
        let (mut d, mut kind) = (da.i[1] as c_int, da.u[0] as u32);
        let (mut funcid, mut collid) = (0u32, 0u32);
        if d < 0 {
            if node_kind(l) != 3 {
                return Ok(());
            }
            let mut fi = [0u64; 5];
            let _ = leaf_q(2, l, fi.as_mut_ptr().cast(), 1);
            let fargs = fi[4] as usize as *const c_void;
            if list_len(fargs) != 1 || fi[2] != 0 || (fi[1] as u32) != TEXTOID {
                return Ok(());
            }
            let mut fa = SiftPmLeafArgs::default();
            fa.i[0] = 11;
            fa.u[0] = fi[0];
            leaf_op(6, &mut fa)?;
            if fa.u[0] == 0 {
                return Ok(());
            }
            da.p[1] = strip_relabel_node(list_nth(fargs, 0)).cast_mut();
            leaf_op(25, &mut da)?;
            d = da.i[1] as c_int;
            kind = da.u[0] as u32;
            if d < 0 || kind != SIFT_SLDIM_DICT {
                return Ok(());
            }
            funcid = fi[0] as u32;
            collid = fi[3] as u32;
        }
        let mut ea = SiftPmLeafArgs::default();
        ea.i[0] = 9;
        ea.p[0] = r.cast_mut();
        leaf_op(6, &mut ea)?;
        let elem = ea.u[0] as u32;
        let mut ca = SiftPmLeafArgs::default();
        ca.i[0] = 10;
        ca.u[0] = u64::from(icoll);
        leaf_op(6, &mut ca)?;
        let dk = match kind {
            SIFT_SLDIM_INT => 0u8,
            SIFT_SLDIM_DICT => 1u8,
            _ => 255u8,
        };
        if !sift_rs_scope_dim_set_elem_ok(dk, elem, icoll != 0, ca.u[0] != 0) {
            return Ok(());
        }
        let mut add = SiftPmLeafArgs::default();
        add.i[0] = 2;
        add.i[1] = i64::from(d);
        add.p[0] = p;
        add.p[1] = r.cast_mut();
        add.u[1] = u64::from(!use_or);
        add.u[2] = u64::from(funcid);
        add.u[3] = u64::from(collid);
        leaf_op(25, &mut add)?;
        ok = add.u[0] != 0;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_const_keys(c: *const c_void) -> c_int {
    let mut u = 0 as c_int;
    super::pg_call(|| {
        let mut ci = [0u64; 4];
        let _ = leaf_q(2, c, ci.as_mut_ptr().cast(), 0);
        if ci[0] != 0 {
            return Ok(());
        }
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 3;
        a.p[0] = c.cast_mut();
        leaf_op(25, &mut a)?;
        if a.u[0] == 0 {
            u = 1;
            return Ok(());
        }
        let vals = a.p[1].cast::<usize>();
        let nulls = a.p[2].cast::<bool>();
        let n = a.i[1] as usize;
        let typlen = a.i[2];
        let typbyval = a.u[1];
        for i in 0..n {
            // SAFETY: `nulls` has `n` entries.
            let mut seen = unsafe { *nulls.add(i) };
            for j in 0..i {
                if seen {
                    break;
                }
                // SAFETY: `nulls` and `vals` have `n` entries.
                if !unsafe { *nulls.add(j) } {
                    let mut eq = SiftPmLeafArgs::default();
                    eq.i[0] = 4;
                    eq.i[1] = typlen;
                    // SAFETY: `vals` has `n` entries.
                    eq.u[0] = unsafe { *vals.add(i) } as u64;
                    // SAFETY: `vals` has `n` entries.
                    eq.u[1] = unsafe { *vals.add(j) } as u64;
                    eq.u[2] = typbyval;
                    leaf_op(25, &mut eq)?;
                    seen = eq.u[0] != 0;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_show(
    s: *const c_void,
    ps: *mut c_void,
    ancestors: *mut c_void,
    es: *mut c_void,
) {
    super::pg_call(|| {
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
            let mut oa = SiftPmLeafArgs::default();
            oa.i[0] = 6;
            oa.u[0] = u64::from(summary_oid);
            leaf_op(24, &mut oa)?;
            oa.u[0] as usize as *mut c_void
        } else {
            rel
        };
        let body = (|| -> Result<(), SiftError> {
            let mut spa = SiftPmLeafArgs::default();
            spa.i[0] = 11;
            spa.p[0] = summary;
            leaf_op(10, &mut spa)?;
            let specs = spa.u[0] as usize as *const CScopeSpecsHead;
            let name = if !specs.is_null() && ord < unsafe { (*specs).n } {
                // SAFETY: `ord < (*specs).n`.
                unsafe { (*(*specs).s[ord as usize]).key_name }
            } else {
                c"?".as_ptr()
            };
            let mut fa = SiftPmLeafArgs::default();
            fa.i[0] = 7;
            fa.p[0] = summary;
            fa.p[2] = name.cast_mut().cast();
            leaf_op(24, &mut fa)?;
            explain_text(c"Scope Index", fa.u[0] as usize as *const c_char, es)?;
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
                let mut da = SiftPmLeafArgs::default();
                da.i[0] = 8;
                da.p[0] = key.cast_mut();
                da.p[1] = es;
                da.p[2] = ps;
                da.p[4] = ancestors;
                leaf_op(24, &mut da)?;
                explain_text(c"Scope Key", da.u[0] as usize as *const c_char, es)?;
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
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 14;
            ca.p[0] = summary;
            let _ = leaf_op(24, &mut ca);
        }
        body?;
        if !fallback.is_null() {
            explain_text(c"Scope Fallback", fallback, es)?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_show_scan(
    stats: *const c_void,
    workers: c_int,
    serial_because: *const c_char,
    unnest: bool,
    es: *mut c_void,
) {
    super::pg_call(|| {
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
            let mut ha = SiftPmLeafArgs::default();
            ha.i[0] = 13;
            ha.p[0] = es;
            ha.p[1] = vet_why;
            ha.u[0] = vet_blocks;
            ha.u[1] = dead;
            leaf_op(24, &mut ha)?;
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_length_qual(
    rel: *const c_void,
    clause: *const c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        if node_kind(clause) != 4 {
            return Ok(());
        }
        let mut oi = [0u64; 4];
        let _ = leaf_q(2, clause, oi.as_mut_ptr().cast(), 2);
        let args = oi[3] as usize as *const c_void;
        if list_len(args) != 2 {
            return Ok(());
        }
        let mut l = list_nth(args, 0);
        let mut r = list_nth(args, 1);
        let mut opno = oi[0] as u32;
        if node_kind(l) == 2 {
            core::mem::swap(&mut l, &mut r);
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 1;
            ca.u[0] = u64::from(opno);
            leaf_op(6, &mut ca)?;
            opno = ca.u[0] as u32;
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
        // SAFETY: `n_i32` is writable.
        if !unsafe { sift_rs_json_len_int4_const(ctype, raw, &mut n_i32) } {
            return Ok(());
        }
        let mut sa = SiftPmLeafArgs::default();
        sa.i[0] = 4;
        sa.u[0] = u64::from(opno);
        sa.u[1] = u64::from(INTEGER_BTREE_FAM_OID);
        leaf_op(6, &mut sa)?;
        let mut strat = sa.u[0] as i32;
        if strat == 0 {
            let mut na = SiftPmLeafArgs::default();
            na.i[0] = 2;
            na.u[0] = u64::from(opno);
            leaf_op(6, &mut na)?;
            let neg = na.u[0] as u32;
            if neg != 0 {
                sa.u[0] = u64::from(neg);
                leaf_op(6, &mut sa)?;
                if sa.u[0] as i32 == BTEQUAL_STRATEGY_NUMBER {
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
        let fargs = fi[4] as usize as *const c_void;
        let mut da = SiftPmLeafArgs::default();
        da.i[0] = 5;
        da.p[0] = list_nth(fargs, 0);
        da.p[1] = rel.cast_mut();
        leaf_op(25, &mut da)?;
        if da.u[0] == 0 {
            return Ok(());
        }
        let att = da.i[1] as c_int;
        // SAFETY: `leaves` and `da.p[2]` (nullable C string) are valid.
        let leaf =
            unsafe { sift_agg_unnest_group_of((&raw const leaves).cast(), att, da.p[2].cast()) };
        if leaf < 0 {
            return Ok(());
        }
        let mut la = SiftPmLeafArgs::default();
        la.i[0] = 6;
        la.i[1] = i64::from(att);
        la.i[2] = i64::from(leaf);
        la.i[3] = i64::from(strat);
        la.u[0] = n_i32 as u64;
        leaf_op(25, &mut la)?;
        out = la.p[0];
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
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 7;
        a.p[0] = payload.cast_mut().cast();
        a.p[1] = cx;
        a.u[0] = u64::from(len);
        leaf_op(25, &mut a)?;
        // SAFETY: `n` is writable.
        unsafe { *n = a.i[1] };
        ok = a.u[1] != 0;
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
    super::pg_call(|| {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 8;
        a.p[0] = payload.cast_mut().cast();
        a.p[1] = cx;
        a.u[0] = u64::from(len);
        leaf_op(25, &mut a)?;
        Err(err_internal(
            "jsonb_array_length of a value that is no array raises",
        ))
    });
}
