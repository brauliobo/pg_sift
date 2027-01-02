use crate::abi::par::{
    PG_RTE_FUNCTION, PG_RTE_RELATION, PWT_TAG_AGGREF, PWT_TAG_CASEEXPR, PWT_TAG_CONST, PWT_TAG_FUNCEXPR, PWT_TAG_PHV,
    PWT_TAG_RELABEL, PWT_TAG_VAR,
};
use crate::abi::pg_leaves::{
    alloc_null_safe_cstr, c_try, contain_volatile_functions, equal, exprCollation, exprType, fast_string, get_attname,
    get_sortgroupclause_expr, get_sortgroupclause_tle, getBaseType, lappend, lappend_int, list_iter_ptr, list_len,
    list_member, list_nth_ptr, makeString, node_fields, node_tag, plan_rte, quote_identifier, u64_p,
};
use crate::abi::win_topn::{CTwoArm, CTwoPlan};
use crate::consts::INT8OID;
use crate::host::sift_agg_doc_chain;
use crate::pg::externs::bms_is_member;
use crate::two::plan_exports::{sift_rs_two_format_agg_label, sift_rs_two_reduce_cell_read};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::get_func_name;
fn stripped(mut e: *mut u8) -> Result<*mut u8, SiftError> {
    unsafe {
        while !e.is_null() && matches!(node_tag(PgRef::from_raw(e.cast())), PWT_TAG_RELABEL | PWT_TAG_PHV) {
            e = u64_p(node_fields::unwrap(live(e)?)[0]);
        }
        Ok(e)
    }
}
fn elem_label(sub: Option<&sift_abi::HostPlannerInfo>, vno: u64, vatt: i16) -> Result<String, SiftError> {
    unsafe {
        let rte = plan_rte(sub, None, vno as u32, i32::from(vatt))?;
        let alias = cstr_or_empty(u64_p(rte[2]));
        let colname = cstr_or_empty(u64_p(rte[4]));
        let funcs: *mut PgList = u64_p(rte[5]);
        let f = if list_len(funcs.cast::<PgList>().as_ref()) == 1 {
            list_nth_ptr(funcs.cast::<PgList>().as_ref(), 0)
        } else {
            ptr::null_mut()
        };
        let fe: *mut u8 = if !f.is_null() {
            let fx: *mut u8 = u64_p(node_fields::unwrap(live(f)?)[0]);
            if node_tag(PgRef::from_raw(fx.cast())) == PWT_TAG_FUNCEXPR { fx.cast() } else { ptr::null_mut() }
        } else {
            ptr::null_mut()
        };
        let mut path = ptr::null_mut();
        let doc = if !fe.is_null() {
            let args: *mut PgList = u64_p(node_fields::function(live(fe)?)[2]);
            if !args.is_null() {
                let a0 = list_nth_ptr(args.cast::<PgList>().as_ref(), 0);
                c_try(|| sift_agg_doc_chain(a0.cast(), &raw mut path))?
            } else {
                ptr::null()
            }
        } else {
            ptr::null()
        };
        if doc.is_null() {
            return Ok(format!("{}.{}", alias, colname));
        }
        let mut buf = expr_label(sub, doc.cast::<sift_abi::PgNode>().as_ref())?;
        for key in list_iter_ptr::<u8>(path.cast()) {
            let ks = cstr_or_empty(u64_p(fast_string(&*key.cast())));
            buf.push('.');
            buf.push_str(ks);
        }
        buf.push_str("[].");
        buf.push_str(colname);
        Ok(buf)
    }
}
fn expr_label(sub: Option<&sift_abi::HostPlannerInfo>, e_in: Option<&sift_abi::PgNode>) -> Result<String, SiftError> {
    let e_ptr = e_in.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
    unsafe {
        let e = stripped(e_ptr)?;
        if node_tag(PgRef::from_raw(e.cast())) == PWT_TAG_CONST {
            let cf = node_fields::constant(live(e)?);
            return Ok(if cf[1] != 0 { "NULL".to_owned() } else { "(constant)".to_owned() });
        }
        if node_tag(PgRef::from_raw(e.cast())) != PWT_TAG_VAR {
            return Ok("(expression)".to_owned());
        }
        let vf = node_fields::var(live(e)?);
        let vno = vf[0];
        let vatt = vf[1] as i64 as i16;
        if vf[2] != 0 || vatt <= 0 {
            return Ok("(expression)".to_owned());
        }
        let rte = plan_rte(sub, None, vno as u32, i32::from(vatt))?;
        if rte[1] == PG_RTE_RELATION {
            let an = c_try(|| get_attname(rte[0] as u32, vatt, false))?;
            return Ok(cstr_or_empty(an).to_owned());
        }
        if rte[1] == PG_RTE_FUNCTION {
            return elem_label(sub, vno, vatt);
        }
        Ok(format!("{}.{}", cstr_or_empty(u64_p(rte[2])), cstr_or_empty(u64_p(rte[4]))))
    }
}
fn arm_col(t: &CTwoPlan, a: &CTwoArm, e: *const u8) -> Result<*mut u8, SiftError> {
    unsafe {
        if node_tag(PgRef::from_raw(e.cast())) != PWT_TAG_VAR {
            return Ok(ptr::null_mut());
        }
        let vf = node_fields::var(live(e)?);
        let vno = vf[0] as u32;
        let vatt = vf[1] as i64 as i32;
        let cols = a.cols.cast::<PgList>().as_ref();
        if vno == t.srti && vatt > 0 && vatt <= list_len(cols) {
            Ok(list_nth_ptr(cols, vatt - 1))
        } else {
            Ok(ptr::null_mut())
        }
    }
}
fn dim_var_in_plan(t: &CTwoPlan, varno: i32) -> Result<bool, SiftError> {
    unsafe {
        for d in 0..(t.ndims as usize) {
            let rels = (*t.dim.add(d)).rels;
            if c_try(|| bms_is_member(varno, rels))? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn keys_label(t: &CTwoPlan) -> Result<*mut u8, SiftError> {
    let mut keys: *mut u8 = ptr::null_mut();
    unsafe {
        let nk = (*t.spec).keys.count();
        for te in list_iter_ptr::<u8>(t.scan_tlist.cast()).take(nk as usize) {
            let e = stripped(u64_p(node_fields::target(live(te)?)[0]))?;
            let c = arm_col(&*(t), &*(t.arm), e)?;
            let label = if node_tag(PgRef::from_raw(e.cast())) == PWT_TAG_VAR
                && dim_var_in_plan(&*(t), node_fields::var(live(e)?)[0] as i32)?
            {
                let vf = node_fields::var(live(e)?);
                let rte =
                    plan_rte(t.root.cast::<sift_abi::HostPlannerInfo>().as_ref(), None, vf[0] as u32, vf[1] as i32)?;
                let qa = cstr_or_empty(c_try(|| quote_identifier(u64_p(rte[2])))?).to_owned();
                let qc = cstr_or_empty(c_try(|| quote_identifier(u64_p(rte[3])))?).to_owned();
                format!("{}.{}", qa, qc)
            } else if !c.is_null() {
                expr_label(
                    (*t.arm).sub.cast::<sift_abi::HostPlannerInfo>().as_ref(),
                    c.cast::<sift_abi::PgNode>().as_ref(),
                )?
            } else {
                "(expression)".to_owned()
            };
            let cs = alloc_null_safe_cstr(&label)?;
            let snode = c_try(|| makeString(cs))?;
            keys = c_try(|| lappend(keys.cast(), snode.cast()))?.cast();
        }
    }
    Ok(keys)
}
fn outer_key(t: &CTwoPlan, a: &CTwoArm, g: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    let g = g.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
    unsafe {
        let nk = (*t.spec).keys.count();
        let sg = stripped(g)?;
        for te in list_iter_ptr::<u8>(t.scan_tlist.cast()).take(nk as usize) {
            let e = stripped(u64_p(node_fields::target(live(te)?)[0]))?;
            let c = arm_col(&*(t), a, e)?;
            if !c.is_null() {
                let sc = stripped(c)?;
                if c_try(|| equal(sc.cast(), sg.cast()))? {
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }
}
fn cells_label(t: &CTwoPlan) -> Result<*mut c_char, SiftError> {
    let mut buf = String::new();
    let mut seen: *mut u8 = ptr::null_mut();
    unsafe {
        for k in 0..(t.narms as usize) {
            let a = t.arm.add(k);
            let a = &*a;
            let sub_f = node_fields::grouping(live(a.sub)?);
            let sub_rt = node_fields::root(live(a.sub)?);
            let sub_q = node_fields::query_properties(live(u64_p::<u8>(sub_rt[0]))?);
            let gc: *mut u8 = u64_p(sub_f[2]);
            let tlist: *mut u8 = u64_p(sub_q[2]);
            for sgc in list_iter_ptr::<u8>(gc.cast()) {
                let g = c_try(|| get_sortgroupclause_expr(sgc.cast(), tlist.cast()))?;
                if c_try(|| list_member(a.id.cast(), g.cast()))?
                    || node_tag(PgRef::from_raw(stripped(g.cast())?.cast())) == PWT_TAG_CONST
                    || outer_key(t, &*a, g.cast::<sift_abi::PgNode>().as_ref())?
                {
                    continue;
                }
                let l = expr_label(
                    a.sub.cast::<sift_abi::HostPlannerInfo>().as_ref(),
                    g.cast::<sift_abi::PgNode>().as_ref(),
                )?;
                let cs = alloc_null_safe_cstr(&l)?;
                let snode = c_try(|| makeString(cs))?;
                if c_try(|| list_member(seen.cast(), snode.cast()))? {
                    continue;
                }
                seen = c_try(|| lappend(seen.cast(), snode.cast()))?.cast();
                if !buf.is_empty() {
                    buf.push_str(", ");
                }
                buf.push_str(&l);
            }
        }
    }
    alloc_null_safe_cstr(&buf)
}
fn cell_read(t: &CTwoPlan, arg_in: Option<&sift_abi::PgNode>) -> Result<u8, SiftError> {
    let arg_in: *mut u8 = arg_in.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
    unsafe {
        let arg = if !arg_in.is_null() { stripped(arg_in)? } else { ptr::null_mut() };
        if arg.is_null() || node_tag(PgRef::from_raw(arg.cast())) != PWT_TAG_VAR {
            return Ok(3);
        }
        let narms = t.narms as usize;
        let mut states = vec![0u8; narms.max(1)];
        for (k, st) in states.iter_mut().enumerate().take(narms) {
            let a = t.arm.add(k);
            let c_raw = arm_col(&*(t), &*(a), arg)?;
            if c_raw.is_null() {
                *st = 1;
            } else {
                let c = stripped(c_raw)?;
                if node_tag(PgRef::from_raw(c.cast())) == PWT_TAG_CONST && node_fields::constant(live(c)?)[1] != 0 {
                    *st = 0;
                } else if node_tag(PgRef::from_raw(c.cast())) == PWT_TAG_AGGREF {
                    *st = 2;
                } else {
                    let a = &*a;
                    let is_id = if list_len(a.id.cast::<PgList>().as_ref()) == 1 {
                        let id0 = stripped(list_nth_ptr(a.id.cast::<PgList>().as_ref(), 0))?;
                        c_try(|| equal(c.cast(), id0.cast()))?
                    } else {
                        false
                    };
                    if is_id {
                        *st = 3;
                    } else {
                        let sub_f = node_fields::grouping(live(a.sub)?);
                        let sub_rt = node_fields::root(live(a.sub)?);
                        let sub_q = node_fields::query_properties(live(u64_p::<u8>(sub_rt[0]))?);
                        let gc: *mut u8 = u64_p(sub_f[2]);
                        let tlist: *mut u8 = u64_p(sub_q[2]);
                        let mut grouped = false;
                        for sgc in list_iter_ptr::<u8>(gc.cast()) {
                            let ge = stripped(c_try(|| get_sortgroupclause_expr(sgc.cast(), tlist.cast()))?.cast())?;
                            grouped |= c_try(|| equal(ge.cast(), c.cast()))?;
                        }
                        *st = if grouped { 4 } else { 5 };
                    }
                }
            }
        }
        Ok(sift_rs_two_reduce_cell_read(&states[..t.narms.max(0) as usize]))
    }
}
fn agg_label(t: &CTwoPlan, n: Option<&sift_abi::PgNode>) -> Result<*mut c_char, SiftError> {
    let n: *mut u8 = n.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
    unsafe {
        let is_agg = node_tag(PgRef::from_raw(n.cast())) == PWT_TAG_AGGREF;
        let (aggstar, has_dist, fnoid, arg) = if is_agg {
            let af = node_fields::aggregate(live(n)?);
            let star = af[1] != 0;
            let args: *mut PgList = u64_p(af[3]);
            let a: *mut u8 = if !star && !args.is_null() {
                let te = list_nth_ptr(args.cast::<PgList>().as_ref(), 0);
                u64_p(node_fields::target(live(te)?)[0])
            } else {
                ptr::null_mut()
            };
            (star, af[4] != 0, af[0] as u32, a)
        } else {
            (false, false, 0, ptr::null_mut())
        };
        let cr = if !arg.is_null() { cell_read(t, arg.cast::<sift_abi::PgNode>().as_ref())? } else { 0 };
        let is_i8 = !arg.is_null() && c_try(|| exprType(arg.cast()))? == INT8OID;
        let fname = if is_agg && !aggstar { c_try(|| get_func_name(fnoid))? } else { ptr::null_mut() };
        let fname_c = (!fname.is_null()).then(|| CStr::from_ptr(fname));
        let s = sift_rs_two_format_agg_label(is_agg, aggstar, has_dist, cr, is_i8, fname_c);
        alloc_null_safe_cstr(&s)
    }
}
pub(super) fn sift_two_labels(t: &CTwoPlan) -> Result<*mut PgList, SiftError> {
    unsafe {
        let kl = keys_label(t)?;
        let cl_s = cells_label(t)?;
        let cl = c_try(|| makeString(cl_s))?;
        let mut al: *mut u8 = ptr::null_mut();
        let nk = (&*t.spec).keys.len();
        let na = (&*t.spec).calls.len();
        for te in list_iter_ptr::<u8>(t.scan_tlist.cast()).skip(nk).take(na) {
            let expr: *mut u8 = u64_p(node_fields::target(live(te)?)[0]);
            let lbl = agg_label(t, expr.cast::<sift_abi::PgNode>().as_ref())?;
            let sn = c_try(|| makeString(lbl))?;
            al = c_try(|| lappend(al.cast(), sn.cast()))?.cast();
        }
        c_try(|| lappend(lappend(lappend(ptr::null_mut(), kl.cast()), cl.cast()), al.cast()))
    }
}
pub(super) fn sift_two_plan_sort(t: &mut CTwoPlan) -> Result<(), SiftError> {
    unsafe {
        let rt_f = node_fields::root(live(t.root)?);
        let rt_e = node_fields::grouping(live(t.root)?);
        let qf = node_fields::query_properties(live(u64_p::<u8>(rt_f[0]))?);
        t.sort_clauses = if t.sorted { u64_p(rt_e[0]) } else { ptr::null_mut() };
        let sc: *mut u8 = u64_p(qf[3]);
        if (qf[1] & 32) != 0 || sc.is_null() {
            return Ok(());
        }
        let proc_tl: *mut u8 = u64_p(rt_e[1]);
        let mut keys: *mut PgList = ptr::null_mut();
        let mut all_matched = true;
        for sgc in list_iter_ptr::<u8>(sc.cast()) {
            let sf = node_fields::sort(live(sgc)?);
            let sortop = sf[0] as u32;
            let nf = sf[1] != 0;
            let tle = c_try(|| get_sortgroupclause_tle(sgc.cast(), proc_tl.cast()))?;
            if tle.is_null() || sortop == 0 {
                all_matched = false;
                break;
            }
            let te_expr: *mut u8 = u64_p(node_fields::target(live(tle)?)[0]);
            if node_tag(PgRef::from_raw(te_expr.cast())) == PWT_TAG_CONST
                && node_fields::constant(live(te_expr)?)[1] == 0
            {
                continue;
            }
            let mut matched: *mut u8 = ptr::null_mut();
            for stle in list_iter_ptr::<u8>(t.scan_tlist.cast()) {
                let sexpr: *mut u8 = u64_p(node_fields::target(live(stle)?)[0]);
                if c_try(|| equal(sexpr.cast(), te_expr.cast()))? {
                    matched = stle;
                    break;
                }
            }
            if matched.is_null() {
                all_matched = false;
                break;
            }
            let mf = node_fields::target(live(matched)?);
            let mexpr: *mut u8 = u64_p(mf[0]);
            let resno = mf[1] as i64 as i32;
            let coll = c_try(|| exprCollation(mexpr.cast()))?;
            let klist = c_try(|| {
                lappend_int(
                    lappend_int(lappend_int(lappend_int(ptr::null_mut(), resno), sortop as i32), coll as i32),
                    i32::from(nf),
                )
            })?;
            keys = c_try(|| lappend(keys, klist.cast()))?;
        }
        let act = sift_agg_two::plan_cost::plan_sort_decision(
            false,
            true,
            all_matched,
            list_len(keys.cast::<PgList>().as_ref()),
            (qf[1] & 64) != 0,
            (qf[1] & 2) != 0,
        );
        if act == 1 {
            t.sort = keys.cast();
            t.sort_clauses = sc.cast();
            t.sorted = true;
        } else if act == 2 {
            t.sort = ptr::null_mut();
            t.sort_clauses = ptr::null_mut();
            t.sorted = false;
        }
        Ok(())
    }
}
pub(super) fn sift_two_dist_fuse_key(t: &mut CTwoPlan, a: &sift_abi::PgNode, typid: u32) -> Result<i16, SiftError> {
    let a = ptr::from_ref(a).cast::<u8>();
    unsafe {
        if !sift_agg_two::plan_cost::dist_fuse_class_ok(crate::common::agg_class_of_oid(typid)) {
            return Ok(0);
        }
        let af = node_fields::aggregate(live(a)?);
        let te0 = list_nth_ptr(u64_p::<PgList>(af[3]).as_ref(), 0);
        let mut base = stripped(u64_p(node_fields::target(live(te0)?)[0]))?;
        if node_tag(PgRef::from_raw(base.cast())) == PWT_TAG_CASEEXPR {
            let cf = node_fields::case(live(base)?);
            let cargs: *mut u8 = u64_p(cf[1]);
            let defres: *mut u8 = u64_p(cf[2]);
            let def_ok = defres.is_null()
                || (node_tag(PgRef::from_raw(defres.cast())) == PWT_TAG_CONST
                    && node_fields::constant(live(defres)?)[1] != 0);
            if cf[0] == 0 && list_len(cargs.cast::<PgList>().as_ref()) == 1 && def_ok {
                let cw = list_nth_ptr(cargs.cast::<PgList>().as_ref(), 0);
                base = stripped(u64_p(node_fields::unwrap(live(cw)?)[0]))?;
            }
        }
        let bt = c_try(|| getBaseType(exprType(base.cast())))?;
        if bt != typid || c_try(|| contain_volatile_functions(base.cast()))? {
            return Ok(0);
        }
        for (i, seen) in list_iter_ptr::<u8>(t.dist_bases.cast()).enumerate() {
            if c_try(|| equal(seen.cast(), base.cast()))? {
                return Ok((i + 1) as i16);
            }
        }
        t.dist_bases = c_try(|| lappend(t.dist_bases.cast(), base.cast()))?.cast();
        Ok(list_len(t.dist_bases.cast::<PgList>().as_ref()) as i16)
    }
}
