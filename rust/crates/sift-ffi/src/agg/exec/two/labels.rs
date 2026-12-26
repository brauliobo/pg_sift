//! Two-level EXPLAIN labels, sort alignment, and distinct-fuse key assignment
//! (replaces Part 2 of `src/host_pg/agg_exec_win_spill.c`).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::agg::exec::consts::INT8OID;
use crate::agg::exec::two::plan_exports::{
    sift_rs_two_dist_fuse_class_ok, sift_rs_two_format_agg_label, sift_rs_two_plan_sort_decision,
    sift_rs_two_reduce_cell_read,
};

use crate::agg::exec::abi::{
    par::{
        PG_RTE_FUNCTION, PG_RTE_RELATION, PWT_TAG_AGGREF, PWT_TAG_CASEEXPR, PWT_TAG_CONST,
        PWT_TAG_FUNCEXPR, PWT_TAG_PHV, PWT_TAG_RELABEL, PWT_TAG_VAR,
    },
    win_topn::{CTwoArm, CTwoPlan},
};
use crate::{
    agg::exec::abi::pg_leaves::{
        alloc_null_safe_cstr, c_try, contain_volatile_functions, cstr_from_ptr, equal,
        exprCollation, exprType, fast, get_attname, get_sortgroupclause_expr,
        get_sortgroupclause_tle, getBaseType, lappend, lappend_int, list_len, list_member,
        list_nth_ptr, makeString, node_fields, node_tag, p_u64, plan_op, pwt_pg_entry,
        quote_identifier, u64_p,
    },
    agg_core::plan::qual_exports::sift_agg_doc_chain,
    pg::externs::{bms_is_member, get_func_name},
};

unsafe fn stripped(mut e: *mut c_void) -> Result<*mut c_void, SiftError> {
    while !e.is_null() && matches!(node_tag(e), PWT_TAG_RELABEL | PWT_TAG_PHV) {
        e = u64_p(node_fields(22, e)?[0]);
    }
    Ok(e)
}

unsafe fn elem_label(sub: *mut c_void, vno: u64, vatt: i16) -> Result<String, SiftError> {
    let rte = plan_op(2, &[p_u64(sub), 0, vno, i64::from(vatt) as u64])?;
    let alias = cstr_from_ptr(u64_p(rte[2]));
    let colname = cstr_from_ptr(u64_p(rte[4]));
    let funcs: *mut c_void = u64_p(rte[5]);
    let f = if list_len(funcs) == 1 {
        list_nth_ptr(funcs, 0)
    } else {
        ptr::null_mut()
    };
    let fe: *mut c_void = if !f.is_null() {
        let fx = u64_p(node_fields(22, f)?[0]);
        if node_tag(fx) == PWT_TAG_FUNCEXPR {
            fx
        } else {
            ptr::null_mut()
        }
    } else {
        ptr::null_mut()
    };
    let mut path: *mut c_void = ptr::null_mut();
    let doc = if !fe.is_null() {
        let args: *mut c_void = u64_p(node_fields(4, fe)?[2]);
        if !args.is_null() {
            let a0 = list_nth_ptr(args, 0);
            // SAFETY: `sift_agg_doc_chain` runs under `c_try`.
            unsafe { c_try(|| sift_agg_doc_chain(a0, &raw mut path))? }
        } else {
            ptr::null()
        }
    } else {
        ptr::null()
    };
    if doc.is_null() {
        return Ok(format!("{}.{}", alias, colname));
    }
    let mut buf = unsafe { expr_label(sub, doc as *mut c_void)? };
    let np = list_len(path);
    for i in 0..np {
        let key = list_nth_ptr(path, i);
        let ks = cstr_from_ptr(u64_p(fast(13, p_u64(key), 0, 0)));
        buf.push('.');
        buf.push_str(ks);
    }
    buf.push_str("[].");
    buf.push_str(colname);
    Ok(buf)
}

unsafe fn expr_label(sub: *mut c_void, e_in: *mut c_void) -> Result<String, SiftError> {
    // SAFETY: walks PG expression node using `node_fields` and `get_attname`.
    unsafe {
        let e = stripped(e_in)?;
        if node_tag(e) == PWT_TAG_CONST {
            let cf = node_fields(1, e)?;
            return Ok(if cf[1] != 0 {
                "NULL".to_owned()
            } else {
                "(constant)".to_owned()
            });
        }
        if node_tag(e) != PWT_TAG_VAR {
            return Ok("(expression)".to_owned());
        }
        let vf = node_fields(0, e)?;
        let vno = vf[0];
        let vatt = vf[1] as i64 as i16;
        if vf[2] != 0 || vatt <= 0 {
            return Ok("(expression)".to_owned());
        }
        let rte = plan_op(2, &[p_u64(sub), 0, vno, i64::from(vatt) as u64])?;
        if rte[1] == PG_RTE_RELATION {
            let an = c_try(|| get_attname(rte[0] as u32, vatt, false))?;
            return Ok(cstr_from_ptr(an).to_owned());
        }
        if rte[1] == PG_RTE_FUNCTION {
            return elem_label(sub, vno, vatt);
        }
        Ok(format!(
            "{}.{}",
            cstr_from_ptr(u64_p(rte[2])),
            cstr_from_ptr(u64_p(rte[4]))
        ))
    }
}

unsafe fn arm_col(
    t: *const CTwoPlan,
    a: *const CTwoArm,
    e: *const c_void,
) -> Result<*mut c_void, SiftError> {
    if node_tag(e) != PWT_TAG_VAR {
        return Ok(ptr::null_mut());
    }
    let vf = node_fields(0, e)?;
    let vno = vf[0] as u32;
    let vatt = vf[1] as i64 as i32;
    // SAFETY: reads `t->srti` and `a->cols`.
    unsafe {
        if vno == (*t).srti && vatt > 0 && vatt <= list_len((*a).cols) {
            Ok(list_nth_ptr((*a).cols, vatt - 1))
        } else {
            Ok(ptr::null_mut())
        }
    }
}

unsafe fn dim_var_in_plan(t: *const CTwoPlan, varno: i32) -> Result<bool, SiftError> {
    // SAFETY: checks `bms_is_member` across `t->dim[0..ndims]`.
    unsafe {
        for d in 0..((*t).ndims as usize) {
            let rels = (*(*t).dim.add(d)).rels;
            if c_try(|| bms_is_member(varno, rels))? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

unsafe fn keys_label(t: *const CTwoPlan) -> Result<*mut c_void, SiftError> {
    let mut keys: *mut c_void = ptr::null_mut();
    // SAFETY: builds list of String nodes for each outer grouping key.
    unsafe {
        let nk = (*(*t).spec).nkeys;
        for i in 0..nk {
            let te = list_nth_ptr((*t).scan_tlist, i);
            let e = stripped(u64_p(node_fields(8, te)?[0]))?;
            let c = arm_col(t, (*t).arm, e)?;
            let label = if node_tag(e) == PWT_TAG_VAR
                && dim_var_in_plan(t, node_fields(0, e)?[0] as i32)?
            {
                let vf = node_fields(0, e)?;
                let rte = plan_op(2, &[p_u64((*t).root), 0, vf[0], vf[1]])?;
                let qa = cstr_from_ptr(c_try(|| quote_identifier(u64_p(rte[2])))?).to_owned();
                let qc = cstr_from_ptr(c_try(|| quote_identifier(u64_p(rte[3])))?).to_owned();
                format!("{}.{}", qa, qc)
            } else if !c.is_null() {
                expr_label((*(*t).arm).sub, c)?
            } else {
                "(expression)".to_owned()
            };
            let cs = alloc_null_safe_cstr(&label)?;
            let snode = c_try(|| makeString(cs))?;
            keys = c_try(|| lappend(keys, snode))?;
        }
    }
    Ok(keys)
}

unsafe fn outer_key(
    t: *const CTwoPlan,
    a: *const CTwoArm,
    g: *mut c_void,
) -> Result<bool, SiftError> {
    // SAFETY: checks whether arm group expr `g` matches any outer key expression.
    unsafe {
        let nk = (*(*t).spec).nkeys;
        let sg = stripped(g)?;
        for i in 0..nk {
            let te = list_nth_ptr((*t).scan_tlist, i);
            let e = stripped(u64_p(node_fields(8, te)?[0]))?;
            let c = arm_col(t, a, e)?;
            if !c.is_null() {
                let sc = stripped(c)?;
                if c_try(|| equal(sc, sg))? {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

unsafe fn cells_label(t: *const CTwoPlan) -> Result<*mut c_char, SiftError> {
    let mut buf = String::new();
    let mut seen: *mut c_void = ptr::null_mut();
    // SAFETY: iterates arm group clauses to collect unique non-key cell labels.
    unsafe {
        for k in 0..((*t).narms as usize) {
            let a = (*t).arm.add(k);
            let sub_f = node_fields(21, (*a).sub)?;
            let sub_rt = node_fields(19, (*a).sub)?;
            let sub_q = node_fields(20, u64_p(sub_rt[0]))?;
            let gc: *mut c_void = u64_p(sub_f[2]);
            let tlist: *mut c_void = u64_p(sub_q[2]);
            let ngc = list_len(gc);
            for i in 0..ngc {
                let sgc = list_nth_ptr(gc, i);
                let g = c_try(|| get_sortgroupclause_expr(sgc, tlist))?;
                if c_try(|| list_member((*a).id, g))?
                    || node_tag(stripped(g)?) == PWT_TAG_CONST
                    || outer_key(t, a, g)?
                {
                    continue;
                }
                let l = expr_label((*a).sub, g)?;
                let cs = alloc_null_safe_cstr(&l)?;
                let snode = c_try(|| makeString(cs))?;
                if c_try(|| list_member(seen, snode))? {
                    continue;
                }
                seen = c_try(|| lappend(seen, snode))?;
                if !buf.is_empty() {
                    buf.push_str(", ");
                }
                buf.push_str(&l);
            }
        }
    }
    alloc_null_safe_cstr(&buf)
}

unsafe fn cell_read(t: *const CTwoPlan, arg_in: *mut c_void) -> Result<u8, SiftError> {
    // SAFETY: classifies arm column sources and reduces with `sift_rs_two_reduce_cell_read`.
    unsafe {
        let arg = if !arg_in.is_null() {
            stripped(arg_in)?
        } else {
            ptr::null_mut()
        };
        if arg.is_null() || node_tag(arg) != PWT_TAG_VAR {
            return Ok(3);
        }
        let narms = (*t).narms as usize;
        let mut states = vec![0u8; narms.max(1)];
        for (k, st) in states.iter_mut().enumerate().take(narms) {
            let a = (*t).arm.add(k);
            let c_raw = arm_col(t, a, arg)?;
            if c_raw.is_null() {
                *st = 1;
            } else {
                let c = stripped(c_raw)?;
                if node_tag(c) == PWT_TAG_CONST && node_fields(1, c)?[1] != 0 {
                    *st = 0;
                } else if node_tag(c) == PWT_TAG_AGGREF {
                    *st = 2;
                } else {
                    let is_id = if list_len((*a).id) == 1 {
                        let id0 = stripped(list_nth_ptr((*a).id, 0))?;
                        c_try(|| equal(c, id0))?
                    } else {
                        false
                    };
                    if is_id {
                        *st = 3;
                    } else {
                        let sub_f = node_fields(21, (*a).sub)?;
                        let sub_rt = node_fields(19, (*a).sub)?;
                        let sub_q = node_fields(20, u64_p(sub_rt[0]))?;
                        let gc: *mut c_void = u64_p(sub_f[2]);
                        let tlist: *mut c_void = u64_p(sub_q[2]);
                        let ngc = list_len(gc);
                        let mut grouped = false;
                        for i in 0..ngc {
                            let sgc = list_nth_ptr(gc, i);
                            let ge = stripped(c_try(|| get_sortgroupclause_expr(sgc, tlist))?)?;
                            grouped |= c_try(|| equal(ge, c))?;
                        }
                        *st = if grouped { 4 } else { 5 };
                    }
                }
            }
        }
        Ok(sift_rs_two_reduce_cell_read(states.as_ptr(), (*t).narms))
    }
}

unsafe fn agg_label(t: *const CTwoPlan, n: *mut c_void) -> Result<*mut c_char, SiftError> {
    // SAFETY: formats EXPLAIN label for one outer aggregate expression.
    unsafe {
        let is_agg = node_tag(n) == PWT_TAG_AGGREF;
        let (aggstar, has_dist, fnoid, arg) = if is_agg {
            let af = node_fields(14, n)?;
            let star = af[1] != 0;
            let args: *mut c_void = u64_p(af[3]);
            let a: *mut c_void = if !star && !args.is_null() {
                let te = list_nth_ptr(args, 0);
                u64_p(node_fields(8, te)?[0])
            } else {
                ptr::null_mut()
            };
            (star, af[4] != 0, af[0] as u32, a)
        } else {
            (false, false, 0, ptr::null_mut())
        };
        let cr = if !arg.is_null() {
            cell_read(t, arg)?
        } else {
            0
        };
        let is_i8 = !arg.is_null() && c_try(|| exprType(arg))? == INT8OID;
        let fname = if is_agg && !aggstar {
            c_try(|| get_func_name(fnoid))?
        } else {
            ptr::null_mut()
        };
        let mut buf: [c_char; 160] = [0; 160];
        sift_rs_two_format_agg_label(
            is_agg,
            aggstar,
            has_dist,
            cr,
            is_i8,
            fname,
            buf.as_mut_ptr(),
            buf.len(),
        );
        let s = CStr::from_ptr(buf.as_ptr()).to_str().unwrap_or("");
        alloc_null_safe_cstr(s)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_labels(t: *const CTwoPlan) -> *mut c_void {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let kl = keys_label(t)?;
            let cl_s = cells_label(t)?;
            let cl = c_try(|| makeString(cl_s))?;
            let mut al: *mut c_void = ptr::null_mut();
            let nk = (*(*t).spec).nkeys;
            let na = (*(*t).spec).naggs;
            for j in 0..na {
                let te = list_nth_ptr((*t).scan_tlist, nk + j);
                let expr: *mut c_void = u64_p(node_fields(8, te)?[0]);
                let lbl = agg_label(t, expr)?;
                let sn = c_try(|| makeString(lbl))?;
                al = c_try(|| lappend(al, sn))?;
            }
            c_try(|| lappend(lappend(lappend(ptr::null_mut(), kl), cl), al))
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_plan_sort(t: *mut CTwoPlan) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let rt_f = node_fields(19, (*t).root)?;
            let rt_e = node_fields(21, (*t).root)?;
            let qf = node_fields(20, u64_p(rt_f[0]))?;
            (*t).sort_clauses = if (*t).sorted {
                u64_p(rt_e[0])
            } else {
                ptr::null_mut()
            };
            let sc: *mut c_void = u64_p(qf[3]);
            if (qf[1] & 32) != 0 || sc.is_null() {
                return Ok(());
            }
            let proc_tl: *mut c_void = u64_p(rt_e[1]);
            let mut keys: *mut c_void = ptr::null_mut();
            let mut all_matched = true;
            let nsc = list_len(sc);
            let nst = list_len((*t).scan_tlist);
            for i in 0..nsc {
                let sgc = list_nth_ptr(sc, i);
                let sf = node_fields(12, sgc)?;
                let sortop = sf[0] as u32;
                let nf = sf[1] != 0;
                let tle = c_try(|| get_sortgroupclause_tle(sgc, proc_tl))?;
                if tle.is_null() || sortop == 0 {
                    all_matched = false;
                    break;
                }
                let te_expr: *mut c_void = u64_p(node_fields(8, tle)?[0]);
                if node_tag(te_expr) == PWT_TAG_CONST && node_fields(1, te_expr)?[1] == 0 {
                    continue;
                }
                let mut matched: *mut c_void = ptr::null_mut();
                for j in 0..nst {
                    let stle = list_nth_ptr((*t).scan_tlist, j);
                    let sexpr: *mut c_void = u64_p(node_fields(8, stle)?[0]);
                    if c_try(|| equal(sexpr, te_expr))? {
                        matched = stle;
                        break;
                    }
                }
                if matched.is_null() {
                    all_matched = false;
                    break;
                }
                let mf = node_fields(8, matched)?;
                let mexpr: *mut c_void = u64_p(mf[0]);
                let resno = mf[1] as i64 as i32;
                let coll = c_try(|| exprCollation(mexpr))?;
                let klist = c_try(|| {
                    lappend_int(
                        lappend_int(
                            lappend_int(lappend_int(ptr::null_mut(), resno), sortop as i32),
                            coll as i32,
                        ),
                        i32::from(nf),
                    )
                })?;
                keys = c_try(|| lappend(keys, klist))?;
            }
            let act = sift_rs_two_plan_sort_decision(
                false,
                true,
                all_matched,
                list_len(keys),
                (qf[1] & 64) != 0,
                (qf[1] & 2) != 0,
            );
            if act == 1 {
                (*t).sort = keys;
                (*t).sort_clauses = sc;
                (*t).sorted = true;
            } else if act == 2 {
                (*t).sort = ptr::null_mut();
                (*t).sort_clauses = ptr::null_mut();
                (*t).sorted = false;
            }
            Ok(())
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_dist_fuse_key(
    t: *mut CTwoPlan,
    a: *const c_void,
    typid: u32,
) -> i16 {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if !sift_rs_two_dist_fuse_class_ok(crate::agg::exec::common::agg_class_of_oid(typid)) {
                return Ok(0);
            }
            let af = node_fields(14, a)?;
            let te0 = list_nth_ptr(u64_p(af[3]), 0);
            let mut base = stripped(u64_p(node_fields(8, te0)?[0]))?;
            if node_tag(base) == PWT_TAG_CASEEXPR {
                let cf = node_fields(7, base)?;
                let cargs: *mut c_void = u64_p(cf[1]);
                let defres: *mut c_void = u64_p(cf[2]);
                let def_ok = defres.is_null()
                    || (node_tag(defres) == PWT_TAG_CONST && node_fields(1, defres)?[1] != 0);
                if cf[0] == 0 && list_len(cargs) == 1 && def_ok {
                    let cw = list_nth_ptr(cargs, 0);
                    base = stripped(u64_p(node_fields(22, cw)?[0]))?;
                }
            }
            let bt = c_try(|| getBaseType(exprType(base)))?;
            if bt != typid || c_try(|| contain_volatile_functions(base))? {
                return Ok(0);
            }
            let n = list_len((*t).dist_bases);
            for i in 0..n {
                let seen = list_nth_ptr((*t).dist_bases, i);
                if c_try(|| equal(seen, base))? {
                    return Ok((i + 1) as i16);
                }
            }
            (*t).dist_bases = c_try(|| lappend((*t).dist_bases, base))?;
            Ok(list_len((*t).dist_bases) as i16)
        })
    }
}
