use crate::abi::pg_leaves::p_u64;
use crate::generic::eval::*;
use core::ffi::c_void;
use sift_pg_base::guard;
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub fn spec_has_gen_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        r.out[0] = u64::from(spec_has_gen(&*(r.subject as usize as *const CSiftAggSpec)));
    }
    Ok(())
}
pub fn vec_of_gen_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let index = r.mode;

        let s = &*(r.subject as usize as *const CSiftAggSpec);
        let (v, mut hit) = (index as c_int, false);
        for (j, c) in guard::opt_slice(s.agg, s.naggs.max(0) as usize)
            .iter()
            .enumerate()
        {
            if is_gen_call(c) {
                let ji = j as c_int;
                let xv = agg_xvec(s, j);
                if v == ji || v == s.naggs + ji || (v >= xv && v < xv + c.nxcols) {
                    hit = true;
                    break;
                }
            }
        }
        r.out[0] = u64::from(hit);
    }
    Ok(())
}
pub fn gen_fits_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let s = &*(r.subject as usize as *const CSiftAggSpec);
        let lim = crate::host::s1_memory_settings()?;
        r.out[0] = u64::from(gen_fits(
            spec_has_gen(s),
            r.estimate,
            s.naggs,
            lim.1 as usize,
            lim.2 as usize,
            lim.0 as usize,
        ));
    }
    Ok(())
}
pub fn gen_compile_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (p, a, out_ptr) = (
            r.subject,
            r.input as usize as *mut sift_abi::PgNode,
            r.context as usize as *mut CSiftAggCall,
        );
        let fnoid = native_ast::agg_info(a.cast_const()) as u32;
        let aggtype = (native_ast::agg_info(a.cast_const()) >> 32) as u32;
        let args = native_ast::agg_args(a.cast_const()) as usize as *mut sift_abi::PgList;
        let fl = native_ast::agg_flags(a.cast_const());
        let aggkind = fl & 0xff;
        let has_distinct = ((fl >> 11) & 1) != 0;
        let sc = crate::host::s1_serial_function_info(u64::from(fnoid), 0)?.0;
        let ck = crate::host::s1_aggregate_checks(p_u64(a))?;
        let nargs = native_ast::length(args.cast_const()) as usize;
        if (ck.0 & 1) != 0
            || nargs > FUNC_MAX_ARGS
            || (sc & 1) != 0
            || (aggkind != AGGKIND_NORMAL && (ck.0 & 2) == 0)
            || (has_distinct && (aggkind != AGGKIND_NORMAL || ck.2 as usize != nargs))
        {
            r.out[0] = 0;
            return Ok(());
        }
        let ndir = native_ast::length((ck.1) as *const _) as i64;
        for i in 0..ndir {
            let d = native_ast::nth((ck.1) as *const _, i);
            if crate::host::s1_has_vars((d as usize as *mut u8).cast())? != 0
                || !stable_arg(d)?
                || tree_has_any_tag(d, &[TAG_PHV])?
            {
                r.out[0] = 0;
                return Ok(());
            }
        }
        let out = &mut *out_ptr;
        *out = sift_pg_base::zero::FromZeros::new_zeroed();
        out.kind = if aggkind == AGGKIND_NORMAL {
            SAGG_GEN_PG
        } else {
            SAGG_OSA
        };
        out.restype = aggtype;
        let aref = native_ast::copy(a.cast_const())?;
        let rargs = native_ast::agg_args(aref as *const _) as usize as *mut sift_abi::PgList;
        let mut vars: Vec<(u32, i16, u64)> = Vec::new();
        for i in 0..(nargs as i64) {
            let te = native_ast::nth(rargs.cast_const(), i);
            let expr = native_ast::target_expr(te as *const _);
            if !stable_arg(expr)? {
                r.out[0] = 0;
                return Ok(());
            }
            let stripped = crate::host::s1_strip_placeholders(p, te, expr)?;
            if stripped == 0 || tree_has_any_tag(stripped, &[TAG_PHV])? {
                r.out[0] = 0;
                return Ok(());
            }
            let vl = (crate::host::s1_var_clause(
                (stripped as usize as *mut u8).cast(),
                i64::from(pg_layout().pvc_recurse_placeholders),
            )?)
            .cast::<sift_abi::PgList>();
            for vi in 0..(native_ast::length(vl.cast_const()) as i64) {
                let v = native_ast::nth(vl.cast_const(), vi);
                let vp = native_ast::var_info(v as *const _);
                let pair = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                if !vars.iter().any(|&(no, att, _)| (no, att) == pair) {
                    vars.push((pair.0, pair.1, v));
                }
            }
        }
        if vars.len() > AGGGEN_MAX_COLS {
            r.out[0] = 0;
            return Ok(());
        }
        for (col, &(_, _, v)) in vars.iter().enumerate() {
            let dst = if col == 0 {
                &mut out.arg
            } else if col == 1 {
                &mut out.arg2
            } else {
                &mut out.xcol[col - 2]
            };
            if crate::host::s1_plan_read_column(p, v, p_u64(core::ptr::from_mut(dst)))? == 0 {
                r.out[0] = 0;
                return Ok(());
            }
        }
        out.nxcols = (vars.len() as c_int - 2).max(0);
        let mut gen_vars = crate::host::s1_generated_variables(p)?;
        for i in 0..(nargs as i64) {
            let te = native_ast::nth(rargs.cast_const(), i);
            let ne = gen_attr_step(
                native_ast::target_expr(te as *const _) as usize as *mut sift_abi::PgNode,
                &raw mut gen_vars,
            )?;
            let _ = crate::host::s1_set_target_expression(te, ne)?;
        }
        let _ = crate::host::s1_set_generated_variables(p, gen_vars)?;
        let _ = crate::host::s1_record_function_dependency(p, u64::from(fnoid))?;
        r.out[0] = aref;
    }
    Ok(())
}
pub fn gen_serial_why_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (root, a) = (r.subject, r.input);
        let fnoid = native_ast::agg_info(a as *const _) as u32;
        let fl = native_ast::agg_flags(a as *const _);
        let kind = fl & 0xff;
        let has_ord = ((fl >> 10) & 1) != 0;
        let has_dist = ((fl >> 11) & 1) != 0;
        let sc = crate::host::s1_serial_function_info(u64::from(fnoid), a)?;
        let bits = sc.0;
        let mut why: Option<&'static CStr> = None;
        if has_dist {
            why = Some(WHY_DISTINCT);
        } else if (bits & 512) == 0 {
            let unb = if (bits & 128) != 0 {
                gen_unbounded_builtin(sc.1 as usize as *const c_char)
            } else {
                (bits & 256) != 0
            };
            if has_ord || kind != AGGKIND_NORMAL {
                why = Some(WHY_ORDER);
            } else if unb {
                why = Some(WHY_UNBOUNDED);
            } else if (bits & 2) == 0
                || (bits & 4) != 0
                || (bits & 8) != 0
                || ((bits & 16) != 0 && (bits & 32) == 0)
            {
                why = Some(WHY_NO_COMBINE);
            }
        }
        if why.is_none() && (bits & 64) == 0 {
            why = Some(WHY_UNSAFE);
        }
        r.out[0] = match why {
            None => 0,
            Some(w) => crate::host::s1_deparse_planning(root, a, p_u64(w.as_ptr()))?,
        };
    }
    Ok(())
}
pub fn agg_gen_new_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (spec_u64, cx, limit) = (
            r.subject as usize as *mut u8,
            r.input as usize as *mut u8,
            r.context,
        );
        let spec = &*spec_u64.cast::<CSiftAggSpec>();
        let kb = sort_kb_of(spec)?;
        let old = crate::host::s1_switch(cx.cast());
        let ag_u64 = crate::host::s1_context_zero(cx.cast(), size_of::<CAggGen>() as u64)?;
        let tmp = crate::host::s1_expression_context(core::ptr::null_mut())?;
        let as_ptr = crate::host::s1_fake_agg_state(tmp)? as usize as *mut u8;
        let res_cx = crate::host::s1_small_context(
            cx.cast(),
            c"sift agg generic results"
                .as_ptr()
                .cast_mut()
                .cast::<c_void>(),
        )?;
        let agg_arr = crate::host::s1_context_zero(
            cx.cast(),
            (spec.naggs.max(1) as usize * size_of::<*mut CAggGenAggHead>()) as u64,
        )?;
        let ag = &mut *ag_u64.cast::<CAggGen>();
        ag.spec = spec_u64.cast();
        ag.cx = cx.cast();
        ag.r#as = as_ptr.cast();
        ag.tmp = tmp;
        ag.res = res_cx;
        ag.agg = agg_arr.cast();
        ag.limit = limit;
        let _ = crate::host::s1_switch(old);
        let (genref, mut at) = ((spec.genref).cast::<sift_abi::PgList>(), 0i64);
        for j in 0..(spec.naggs.max(0) as usize) {
            if is_gen_call(&*spec.agg.add(j)) {
                let aref = native_ast::nth(genref.cast_const(), at);
                at += 1;
                let ga = gen_agg_new(ag_u64.cast(), aref, j)?;
                if (*ga.cast::<CAggGenAggHead>()).sorted {
                    begin_inputs(ga.cast(), cx.cast(), kb)?;
                }
            }
        }
        if ag.natts > 0 {
            let old2 = crate::host::s1_switch(cx.cast());
            let desc = crate::host::s1_template_desc(ag.natts as u64 as i64)?;
            for i in 1..=ag.natts {
                let _ = crate::host::s1_init_attribute(
                    desc,
                    i as u64,
                    c"a".as_ptr().cast_mut().cast::<c_void>(),
                    u64::from(INT4OID),
                    -1,
                )?;
            }
            for &ga in guard::opt_slice(ag.agg, spec.naggs.max(0) as usize) {
                if !ga.is_null() {
                    let rargs = native_ast::agg_args(((*ga).r#ref) as *const _) as usize
                        as *mut sift_abi::PgList;
                    for ti in 0..(native_ast::length(rargs.cast_const()) as i64) {
                        let vl = (crate::host::s1_var_clause(
                            (native_ast::target_expr(
                                (native_ast::nth(rargs.cast_const(), ti)) as *const _,
                            ) as usize as *mut u8)
                                .cast(),
                            i64::from(pg_layout().pvc_recurse_placeholders),
                        )?)
                        .cast::<sift_abi::PgList>();
                        for vi in 0..(native_ast::length(vl.cast_const()) as i64) {
                            let v = native_ast::nth(vl.cast_const(), vi) as usize
                                as *mut sift_abi::PgNode;
                            let att = ((native_ast::var_info(v.cast_const()) >> 16) & 0xffff) as i16
                                as u64;
                            let vt = native_ast::var_type(v.cast_const());
                            let vm = native_ast::typmod(v.cast_const())? as i64;
                            let vc = native_ast::var_collation(v.cast_const());
                            let _ = crate::host::s1_init_attribute(
                                desc,
                                att,
                                c"a".as_ptr().cast_mut().cast::<c_void>(),
                                vt,
                                vm,
                            )?;
                            if vc != 0 {
                                let _ = crate::host::s1_init_attribute_collation(desc, att, vc)?;
                            }
                        }
                    }
                }
            }
            let _ = crate::host::s1_finish_tuple_desc(desc)?;
            let slot = crate::host::s1_single_slot(desc, 0)?;
            let _ = crate::host::s1_clear_tuple(slot)?;
            let _ = crate::host::s1_set_slot_nulls(slot)?;
            let _ = crate::host::s1_store_virtual(slot)?;
            let _ = crate::host::s1_set_scan_tuple(tmp, slot);
            ag.slot = slot;
            let _ = crate::host::s1_switch(old2);
        }
        r.out[0] = p_u64(ag_u64);
    }
    Ok(())
}
pub fn agg_gen_free_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let ag = &mut *(r.subject as usize as *mut CAggGen);
        let naggs = (*ag.spec).naggs;
        for &ga in guard::opt_slice(ag.agg, naggs.max(0) as usize) {
            if !ga.is_null() {
                end_inputs(ga.cast())?;
                let _ = crate::host::s1_free_expression_context((*ga).cx)?;
            }
        }
        if !ag.slot.is_null() {
            let _ = crate::host::s1_drop_slot(ag.slot.cast())?;
        }
        let _ = crate::host::s1_free_expression_context(ag.tmp.cast())?;
        let _ = crate::host::s1_delete_context(ag.res.cast())?;
        if !ag.results.is_null() {
            let _ = crate::host::s1_spill_close(ag.results.cast())?;
            ag.results = ptr::null_mut();
        }
    }
    Ok(())
}
pub fn agg_gen_fold_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let index = r.mode;
        let option = r.detail;

        let (ag_u64, acc, argvec) = (
            r.subject as usize as *mut u8,
            r.input as usize as *mut CAggAcc,
            r.context as usize as *mut u8,
        );
        let (j, row) = (index as c_int, option as u16);
        let (ag, ga) = {
            let ag = &*ag_u64.cast::<CAggGen>();
            (ag, &mut *(*ag.agg.add(j as usize)))
        };
        let ga_u64 = (ga as *mut CAggGenAggHead).cast::<c_void>();
        let vec_ptrs = argvec.cast::<u64>();
        if ga.hll_vec {
            let v = *vec_ptrs.add(ga.col[(*ga.arg).col as usize].vec as usize);
            let _ = crate::host::s1_fold_approx_row(ga_u64, acc.cast(), v, u64::from(row))?;
        } else {
            let tmp = ag.tmp;
            let tmp_mem = crate::host::s1_tuple_memory(tmp);
            let old = crate::host::s1_switch(tmp_mem);
            let mut args = [0u64; FUNC_MAX_ARGS];
            let mut nulls = [false; FUNC_MAX_ARGS];
            for (k, a) in guard::opt_slice(ga.arg, ga.nargs.max(0) as usize)
                .iter()
                .enumerate()
            {
                if !a.expr.is_null() {
                    let slot = ag.slot;
                    for vi in 0..(a.nvars as usize) {
                        let ci = (*a.var.add(vi)) as usize;
                        let col = &ga.col[ci];
                        let vp = (*vec_ptrs.add(col.vec as usize)) as usize as *mut u8;
                        let cd = crate::host::s1_sort_comparator(
                            (col as *const CAggGenCol).cast_mut().cast(),
                            vp.cast(),
                            u64::from(row),
                        )?;
                        let _ = crate::host::s1_set_slot_value(
                            slot,
                            (col.att - 1) as u64,
                            cd.0,
                            cd.1 != 0,
                        )?;
                    }
                    let ev = crate::host::s1_evaluate(a.expr.cast(), tmp)?;
                    args[k] = ev.0;
                    nulls[k] = ev.1 != 0;
                } else if a.varies {
                    let col = &ga.col[a.col as usize];
                    let vp = (*vec_ptrs.add(col.vec as usize)) as usize as *mut u8;
                    let cd = crate::host::s1_sort_comparator(
                        (col as *const CAggGenCol).cast_mut().cast(),
                        vp.cast(),
                        u64::from(row),
                    )?;
                    args[k] = cd.0;
                    nulls[k] = cd.1 != 0;
                } else {
                    args[k] = a.k;
                    nulls[k] = a.knull;
                }
            }
            let (mut act, mut sid0, mut sort_p) = (0u8, 0u32, 0u64);
            if !ga.sorted {
                act = 1;
            } else if !ga.ordered
                || crate::host::s1_osa_takes(ga_u64, nulls.as_ptr().cast_mut().cast::<c_void>())?
                    != 0
            {
                let ac = &mut *acc;
                if ac.v1 == 0 {
                    let cur_nsid = crate::host::s1_aggregate_transition_state(ga_u64)?.1 as u32 + 1;
                    let _ = crate::host::s1_set_current_set(
                        ga_u64,
                        (u64::from(cur_nsid) as usize as *mut u8).cast(),
                    )?;
                    ac.v1 = i64::from(cur_nsid);
                }
                ac.aux += 1;
                sid0 = (ac.v1 - 1) as u32;
                let has_mode = crate::host::s1_aggregate_transition_state(ga_u64)?.0 != 0;
                if !has_mode
                    || crate::host::s1_mode_take(
                        ga_u64,
                        (u64::from(sid0) as usize as *mut u8).cast(),
                        args[0],
                    )? == 0
                {
                    act = 2;
                    sort_p = crate::host::s1_aggregate_properties(ga_u64)?.0;
                }
            }
            let _ = crate::host::s1_switch(old);
            if act == 1 {
                gen_advance(ag_u64.cast(), ga_u64, acc, args.as_ptr(), nulls.as_ptr())?;
            } else if act == 2 {
                gensort_put_weighted(sort_p, sid0, args.as_ptr(), nulls.as_ptr(), 1)?;
            }
        }
        let tmp = ag.tmp;
        let mem = crate::host::s1_allocated(crate::host::s1_tuple_memory(tmp), 0)?;
        if (mem as usize) > gen_tmp_reset_thresh(ag.limit) {
            let _ = crate::host::s1_reset_expression_context(tmp)?;
        }
    }
    Ok(())
}
pub fn agg_gen_combine_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let index = r.mode;

    gen_combine(
        (r.subject as usize as *mut u8).cast(),
        index as c_int,
        r.input as usize as *mut CAggAcc,
        r.context as usize as *const CAggAcc,
    )?;
    Ok(())
}
pub fn agg_gen_datum_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let index = r.mode;

        let (ag_u64, acc_u64) = (r.subject as usize as *mut u8, r.input as usize as *mut u8);
        let (ag, acc, ga) = {
            let ag = &*ag_u64.cast::<CAggGen>();
            (
                ag,
                &*acc_u64.cast::<CAggAcc>(),
                (*ag.agg.add(index as usize)).cast::<c_void>(),
            )
        };
        if (acc.n & AGGGEN_DONE) != 0 {
            r.out[1] = u64::from((acc.n & AGGGEN_RNULL) != 0);
            if (acc.n & AGGGEN_FILE) == 0 {
                r.out[0] = acc.v0;
            } else {
                let rf = ag.results;
                if u64::from(crate::host::s1_spill_seek(
                    rf,
                    acc.v0 >> 32,
                    acc.v0 & 0xffff_ffff,
                )?) != 0
                {
                    return Err(SiftError::prereq(
                        "could not seek in the results file of an aggregate",
                        "Check the free space of the temporary tablespace.",
                    ));
                }
                let mut n = 0usize;
                let _ =
                    crate::host::s1_spill_read(rf, (&raw mut n).cast(), size_of::<usize>() as u64)?;
                let p = crate::host::s1_context_alloc(core::ptr::null_mut(), n as u64)?;
                let _ = crate::host::s1_spill_read(rf, p, n as u64)?;
                r.out[0] = p_u64(p);
            }
        } else {
            let (val, nl) = eval_final(ag_u64.cast(), ga, acc_u64.cast(), false)?;
            r.out[0] = val;
            r.out[1] = u64::from(nl);
        }
    }
    Ok(())
}
pub fn agg_gen_finish_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let (ag_u64, g) = (r.subject, r.input as usize as *mut u8);
        let (ag, naggs) = {
            let ag = &*(ag_u64 as usize as *const CAggGen);
            (ag, (*ag.spec).naggs)
        };
        let nsets = crate::host::s1_grouping_set_count(g.cast(), core::ptr::null_mut())? as usize;
        for j in 0..naggs {
            let ga = *ag.agg.add(j as usize);
            if ga.is_null() || !(*ga).sorted {
                continue;
            }
            let ga_u64 = ga.cast::<c_void>();
            let sort = crate::host::s1_aggregate_properties(ga_u64)?.0;
            let f1 = crate::host::s1_aggregate_transition_state(ga_u64)?;
            let (has_mode, nsid) = (f1.0 != 0, f1.1 as u32);
            let mut accs = vec![ptr::null_mut::<CAggAcc>(); (nsid as usize).max(1)];
            let mut empty_accs = Vec::<*mut CAggAcc>::new();
            for s in 0..nsets {
                let si = crate::host::s1_grouping_set_info(
                    g.cast(),
                    (s as u64 as usize as *mut u8).cast(),
                    j as u64,
                )?;
                let (nk, plain_row, plain_a, cap, off) = (
                    (si.0 & 0xffff_ffff) as u32,
                    (si.0 >> 32) != 0,
                    si.1 as usize as *mut u8,
                    si.2,
                    si.3,
                );
                if nk == 0 {
                    if plain_row {
                        let ap = plain_a.cast::<CAggAcc>();
                        let v1 = (*ap).v1;
                        if v1 != 0 {
                            accs[(v1 - 1) as usize] = ap;
                        } else {
                            empty_accs.push(ap);
                        }
                    }
                    continue;
                }
                let mut pos = 0u64;
                while pos < cap {
                    let nx = crate::host::s1_next_set_state(
                        g.cast(),
                        (s as u64 as usize as *mut u8).cast(),
                        pos,
                        off,
                    )?;
                    if nx.0 == 0 {
                        break;
                    }
                    let ap = nx.0 as usize as *mut CAggAcc;
                    let v1 = (*ap).v1;
                    if v1 != 0 {
                        accs[(v1 - 1) as usize] = ap;
                    } else {
                        empty_accs.push(ap);
                    }
                    pos = nx.1 + 1;
                }
            }
            for ea in empty_accs {
                gen_final((ag_u64 as usize as *mut u8).cast(), ga_u64, ea)?;
            }
            if has_mode {
                let _ = crate::host::s1_mode_finish(
                    (ag_u64 as usize as *mut u8).cast(),
                    ga_u64,
                    p_u64(accs.as_mut_ptr()),
                    u64::from(nsid),
                )?;
            } else {
                gensort_drain(ag_u64, p_u64(ga_u64), sort, accs.as_ptr(), nsid)?;
            }
            end_inputs(ga_u64)?;
        }
    }
    Ok(())
}
pub fn agg_gen_state_stream_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let index = r.mode;
        let option = r.detail;

        let (ag, acc, out_a, buf) = (
            r.subject as usize as *mut u8,
            r.input as usize as *const CAggAcc,
            r.context,
            r.target,
        );
        let (j, first) = (index as c_int, option != 0);
        let ga = *(*ag.cast::<CAggGen>()).agg.add(j as usize);
        if (*ga).sorted {
            let v1 = (*acc).v1;
            r.out[0] = if v1 != 0 {
                crate::host::s1_osa_put(ga.cast(), (v1 - 1) as u64, out_a, buf)?
            } else {
                0
            };
        } else {
            if first {
                gen_state_put(ag.cast(), j, acc, buf)?;
            }
            r.out[0] = 0;
        }
    }
    Ok(())
}
pub fn agg_gen_state_put_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let index = r.mode;

    gen_state_put(
        (r.subject as usize as *mut u8).cast(),
        index as c_int,
        r.input as usize as *const CAggAcc,
        r.context,
    )?;
    Ok(())
}
pub fn agg_gen_state_take_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let index = r.mode;

    r.out[0] = gen_state_take(
        (r.subject as usize as *mut u8).cast(),
        index as c_int,
        r.input as usize as *mut CAggAcc,
        r.context as usize as *const CAggAcc,
        r.target,
    )?;
    Ok(())
}
pub fn agg_gen_hold_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let ag_u64 = r.subject as usize as *mut u8;
        let (ag, spec) = {
            let ag = &*ag_u64.cast::<CAggGen>();
            (ag, &*ag.spec)
        };
        let kb = sort_kb_of(spec)?;
        for &ga in guard::opt_slice(ag.agg, spec.naggs.max(0) as usize) {
            if !ga.is_null() && (*ga).sorted {
                let ga_u64 = ga.cast::<c_void>();
                let _ = crate::host::s1_osa_hold(ag_u64.cast(), ga_u64)?;
                end_inputs(ga_u64)?;
                begin_inputs(ga_u64, ag.cx, kb)?;
            }
        }
    }
    Ok(())
}
pub fn agg_gen_release_entry(r: &mut S1Io) -> Result<(), SiftError> {
    gen_release((r.subject as usize as *mut u8).cast())?;
    Ok(())
}
pub fn agg_gen_restart_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let ag_u64 = r.subject as usize as *mut u8;
        let (res_cx, results_p, cx_u64, spec_p, agg_p) = {
            let ag = &mut *ag_u64.cast::<CAggGen>();
            let rp = ag.results;
            ag.results = ptr::null_mut();
            (ag.res, rp, ag.cx, ag.spec, ag.agg)
        };
        let _ = crate::host::s1_reset_context(res_cx)?;
        if !results_p.is_null() {
            let _ = crate::host::s1_spill_close(results_p.cast())?;
        }
        gen_release(ag_u64.cast())?;
        let spec = &*spec_p;
        let kb = sort_kb_of(spec)?;
        for &ga in guard::opt_slice(agg_p, spec.naggs.max(0) as usize) {
            if !ga.is_null() && (*ga).sorted {
                let ga_u64 = ga.cast::<c_void>();
                let _ = crate::host::s1_set_current_set(ga_u64, core::ptr::null_mut())?;
                begin_inputs(ga_u64, cx_u64, kb)?;
            }
        }
    }
    Ok(())
}
pub fn agg_gen_unbound_entry(r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        (*(r.subject as usize as *mut CAggGen)).limit = u64::MAX;
    }
    Ok(())
}
pub fn agg_gen_bytes_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = gen_mem_bytes_impl(r.subject as usize as *mut u8)?;
    Ok(())
}
pub fn agg_gen_can_spill_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = u64::from(gen_can_spill_impl(r.subject as usize as *mut u8)?);
    Ok(())
}
pub fn agg_gen_keep_result_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let index = r.mode;

    gen_keep_result(
        (r.subject as usize as *mut u8).cast(),
        (r.input as usize as *mut u8).cast(),
        r.context as usize as *mut CAggAcc,
        r.target,
        index != 0,
    )?;
    Ok(())
}
pub fn agg_gen_sort_put_weighted_entry(r: &mut S1Io) -> Result<(), SiftError> {
    let index = r.mode;

    gensort_put_weighted(
        r.subject,
        r.input as u32,
        r.context as usize as *const u64,
        r.target as usize as *const bool,
        index,
    )?;
    Ok(())
}
pub fn agg_gen_sort_each_entry(r: &mut S1Io) -> Result<(), SiftError> {
    gensort_each(r.subject, r.input, r.context)?;
    Ok(())
}
pub fn renumber_vars_entry(r: &mut S1Io) -> Result<(), SiftError> {
    r.out[0] = gen_attr_step(
        r.subject as usize as *mut sift_abi::PgNode,
        r.input as usize as *mut u64,
    )?;
    Ok(())
}
