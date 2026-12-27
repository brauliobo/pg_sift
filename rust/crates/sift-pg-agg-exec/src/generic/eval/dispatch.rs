use crate::generic::eval::*;
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::crt::host_cb as native_ast;
pub fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    unsafe {
        let [index, option, ..] = r.i;
        match entry {
            60 => {
                r.out[0] = u64::from(spec_has_gen(&*(r.a[0] as usize as *const CSiftAggSpec)));
            }
            61 => {
                let s = &*(r.a[0] as usize as *const CSiftAggSpec);
                let (v, mut hit) = (index as c_int, false);
                for (j, c) in sift_pg_base::guard::opt_slice(s.agg, s.naggs.max(0) as usize)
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
            62 => {
                let s = &*(r.a[0] as usize as *const CSiftAggSpec);
                let lim = s1_ast_q(26, 0, 0, 0, 0, 5)?;
                r.out[0] = u64::from(gen_fits(
                    spec_has_gen(s),
                    r.f[0],
                    s.naggs,
                    lim[1] as usize,
                    lim[2] as usize,
                    lim[0] as usize,
                ));
            }
            63 => {
                let (p, a, out_ptr) = (r.a[0], r.a[1], r.a[2] as usize as *mut CSiftAggCall);
                let fnoid = native_ast::agg_info(a as *const _) as u32;
                let aggtype = (native_ast::agg_info(a as *const _) >> 32) as u32;
                let args = native_ast::agg_args(a as *const _);
                let fl = native_ast::agg_flags(a as *const _);
                let aggkind = fl & 0xff;
                let has_distinct = ((fl >> 11) & 1) != 0;
                let sc = s1_ast_q(25, u64::from(fnoid), 0, 0, 0, 0)?[0];
                let ck = s1_ast_q(26, p, a, 0, 0, 0)?;
                let nargs = native_ast::length(args as *const _) as usize;
                if (ck[0] & 1) != 0
                    || nargs > FUNC_MAX_ARGS
                    || (sc & 1) != 0
                    || (aggkind != AGGKIND_NORMAL && (ck[0] & 2) == 0)
                    || (has_distinct && (aggkind != AGGKIND_NORMAL || ck[2] as usize != nargs))
                {
                    r.out[0] = 0;
                    return Ok(());
                }
                let ndir = native_ast::length((ck[1]) as *const _) as i64;
                for i in 0..ndir {
                    let d = native_ast::nth((ck[1]) as *const _, i);
                    if s1_bms(13, d, 0, 0)? != 0
                        || !stable_arg(d)?
                        || tree_has_any_tag(d, &[TAG_PHV])?
                    {
                        r.out[0] = 0;
                        return Ok(());
                    }
                }
                let out = &mut *out_ptr;
                *out = core::mem::zeroed();
                out.kind = if aggkind == AGGKIND_NORMAL {
                    SAGG_GEN_PG
                } else {
                    SAGG_OSA
                };
                out.restype = aggtype;
                let aref = native_ast::copy(a as *const _)?;
                let rargs = native_ast::agg_args(aref as *const _);
                let mut vars: Vec<(u32, i16, u64)> = Vec::new();
                for i in 0..(nargs as i64) {
                    let te = native_ast::nth(rargs as *const _, i);
                    let expr = native_ast::target_expr(te as *const _);
                    if !stable_arg(expr)? {
                        r.out[0] = 0;
                        return Ok(());
                    }
                    let stripped = s1_ast_q(26, p, te, expr, 0, 1)?[0];
                    if stripped == 0 || tree_has_any_tag(stripped, &[TAG_PHV])? {
                        r.out[0] = 0;
                        return Ok(());
                    }
                    let vl = s1_bms(
                        12,
                        stripped,
                        0,
                        i64::from(pg_layout().pvc_recurse_placeholders),
                    )?;
                    for vi in 0..(native_ast::length(vl as *const _) as i64) {
                        let v = native_ast::nth(vl as *const _, vi);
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
                    if s1_ast_q(26, p, v, (dst as *mut _) as usize as u64, 0, 3)?[0] == 0 {
                        r.out[0] = 0;
                        return Ok(());
                    }
                }
                out.nxcols = (vars.len() as c_int - 2).max(0);
                let mut gen_vars = s1_ast_q(26, p, 0, 0, 0, 7)?[0];
                for i in 0..(nargs as i64) {
                    let te = native_ast::nth(rargs as *const _, i);
                    let ne =
                        gen_attr_step(native_ast::target_expr(te as *const _), &raw mut gen_vars)?;
                    let _ = s1_ast_q(26, te, ne, 0, 0, 9)?;
                }
                let _ = s1_ast_q(26, p, gen_vars, 0, 0, 8)?;
                let _ = s1_ast_q(26, p, u64::from(fnoid), 0, 0, 4)?;
                r.out[0] = aref;
            }
            64 => {
                let (root, a) = (r.a[0], r.a[1]);
                let fnoid = native_ast::agg_info(a as *const _) as u32;
                let fl = native_ast::agg_flags(a as *const _);
                let kind = fl & 0xff;
                let has_ord = ((fl >> 10) & 1) != 0;
                let has_dist = ((fl >> 11) & 1) != 0;
                let sc = s1_ast_q(25, u64::from(fnoid), root, a, 0, 0)?;
                let bits = sc[0];
                let mut why: Option<&'static CStr> = None;
                if has_dist {
                    why = Some(WHY_DISTINCT);
                } else if (bits & 512) == 0 {
                    let unb = if (bits & 128) != 0 {
                        gen_unbounded_builtin(sc[1] as usize as *const c_char)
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
                    Some(w) => s1_ast_q(25, root, a, w.as_ptr() as usize as u64, 0, 1)?[0],
                };
            }
            65 => {
                let (spec_u64, cx, limit) = (r.a[0], r.a[1], r.a[2]);
                let spec = &*(spec_u64 as usize as *const CSiftAggSpec);
                let kb = sort_kb_of(spec)?;
                let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
                let ag_u64 = s1_exec_q(1, cx, size_of::<CAggGen>() as u64, 0, 0, 1)?[0];
                let tmp = s1_exec_q(3, 0, 0, 0, 0, 0)?[0];
                let as_ptr = s1_exec_q(7, tmp, 0, 0, 0, 1)?[0];
                let res_cx = s1_exec_q(
                    1,
                    cx,
                    c"sift agg generic results".as_ptr() as usize as u64,
                    0,
                    0,
                    6,
                )?[0];
                let agg_arr = s1_exec_q(
                    1,
                    cx,
                    (spec.naggs.max(1) as usize * size_of::<*mut CAggGenAggHead>()) as u64,
                    0,
                    0,
                    1,
                )?[0];
                let ag = &mut *(ag_u64 as usize as *mut CAggGen);
                ag.spec = spec_u64 as usize as *const CSiftAggSpec;
                ag.cx = cx as usize as *mut c_void;
                ag.r#as = as_ptr as usize as *mut c_void;
                ag.tmp = tmp as usize as *mut c_void;
                ag.res = res_cx as usize as *mut c_void;
                ag.agg = agg_arr as usize as *mut *mut CAggGenAggHead;
                ag.limit = limit;
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                let (genref, mut at) = (spec.genref as usize as u64, 0i64);
                for j in 0..(spec.naggs.max(0) as usize) {
                    if is_gen_call(&*spec.agg.add(j)) {
                        let aref = native_ast::nth(genref as *const _, at);
                        at += 1;
                        let ga = gen_agg_new(ag_u64, aref, j)?;
                        if (*(ga as usize as *const CAggGenAggHead)).sorted {
                            begin_inputs(ga, cx, kb)?;
                        }
                    }
                }
                if ag.natts > 0 {
                    let old2 = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
                    let desc = s1_exec_q(2, ag.natts as u64, 0, 0, 0, 0)?[0];
                    for i in 1..=ag.natts {
                        let _ = s1_exec_6(
                            2,
                            [
                                desc,
                                i as u64,
                                c"a".as_ptr() as usize as u64,
                                u64::from(INT4OID),
                                0,
                                0,
                            ],
                            1,
                            -1,
                        )?;
                    }
                    for &ga in sift_pg_base::guard::opt_slice(ag.agg, spec.naggs.max(0) as usize) {
                        if !ga.is_null() {
                            let rargs = native_ast::agg_args(((*ga).r#ref) as *const _);
                            for ti in 0..(native_ast::length(rargs as *const _) as i64) {
                                let vl = s1_bms(
                                    12,
                                    native_ast::target_expr(
                                        (native_ast::nth(rargs as *const _, ti)) as *const _,
                                    ),
                                    0,
                                    i64::from(pg_layout().pvc_recurse_placeholders),
                                )?;
                                for vi in 0..(native_ast::length(vl as *const _) as i64) {
                                    let v = native_ast::nth(vl as *const _, vi);
                                    let att = ((native_ast::var_info(v as *const _) >> 16) & 0xffff)
                                        as i16 as u64;
                                    let vt = native_ast::var_type(v as *const _);
                                    let vm = native_ast::typmod(v as *const _)? as i64;
                                    let vc = native_ast::var_collation(v as *const _);
                                    let _ = s1_exec_6(
                                        2,
                                        [desc, att, c"a".as_ptr() as usize as u64, vt, 0, 0],
                                        1,
                                        vm,
                                    )?;
                                    if vc != 0 {
                                        let _ = s1_exec_q(2, desc, att, vc, 0, 2)?;
                                    }
                                }
                            }
                        }
                    }
                    let _ = s1_exec_q(2, desc, 0, 0, 0, 3)?;
                    let slot = s1_exec_q(2, desc, 0, 0, 0, 4)?[0];
                    let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
                    let _ = s1_exec_q(2, slot, 0, 0, 0, 10)?;
                    let _ = s1_exec_q(2, slot, 0, 0, 0, 7)?;
                    let _ = s1_exec_q(3, tmp, slot, 1, 0, 11)?;
                    ag.slot = slot as usize as *mut c_void;
                    let _ = s1_exec_q(1, old2, 0, 0, 0, 7)?;
                }
                r.out[0] = ag_u64;
            }
            66 => {
                let ag = &mut *(r.a[0] as usize as *mut CAggGen);
                let naggs = (*ag.spec).naggs;
                for &ga in sift_pg_base::guard::opt_slice(ag.agg, naggs.max(0) as usize) {
                    if !ga.is_null() {
                        end_inputs(ga as usize as u64)?;
                        let _ = s1_exec_q(3, (*ga).cx as usize as u64, 0, 0, 0, 3)?;
                    }
                }
                if !ag.slot.is_null() {
                    let _ = s1_exec_q(2, ag.slot as usize as u64, 0, 0, 0, 5)?;
                }
                let _ = s1_exec_q(3, ag.tmp as usize as u64, 0, 0, 0, 3)?;
                let _ = s1_exec_q(1, ag.res as usize as u64, 0, 0, 0, 3)?;
                if !ag.results.is_null() {
                    let _ = s1_exec_q(4, ag.results as usize as u64, 0, 0, 0, 1)?;
                    ag.results = ptr::null_mut();
                }
            }
            67 => {
                let (ag_u64, acc, argvec) = (r.a[0], r.a[1] as usize as *mut CAggAcc, r.a[2]);
                let (j, row) = (index as c_int, option as u16);
                let (ag, ga) = {
                    let ag = &*(ag_u64 as usize as *const CAggGen);
                    (ag, &mut *(*ag.agg.add(j as usize)))
                };
                let ga_u64 = (ga as *mut CAggGenAggHead) as usize as u64;
                let vec_ptrs = argvec as usize as *const u64;
                if ga.hll_vec {
                    let v = *vec_ptrs.add(ga.col[(*ga.arg).col as usize].vec as usize);
                    let _ = s1_exec_q(7, ga_u64, acc as usize as u64, v, u64::from(row), 13)?;
                } else {
                    let tmp = ag.tmp as usize as u64;
                    let tmp_mem = s1_exec_q(3, tmp, 0, 0, 0, 11)?[0];
                    let old = s1_exec_q(1, tmp_mem, 0, 0, 0, 7)?[0];
                    let mut args = [0u64; FUNC_MAX_ARGS];
                    let mut nulls = [false; FUNC_MAX_ARGS];
                    for (k, a) in sift_pg_base::guard::opt_slice(ga.arg, ga.nargs as usize)
                        .iter()
                        .enumerate()
                    {
                        if !a.expr.is_null() {
                            let slot = ag.slot as usize as u64;
                            for vi in 0..(a.nvars as usize) {
                                let ci = (*a.var.add(vi)) as usize;
                                let col = &ga.col[ci];
                                let vp = *vec_ptrs.add(col.vec as usize);
                                let cd = s1_exec_q(
                                    7,
                                    (col as *const CAggGenCol) as usize as u64,
                                    vp,
                                    u64::from(row),
                                    0,
                                    12,
                                )?;
                                let _ = s1_exec_q(2, slot, (col.att - 1) as u64, cd[0], cd[1], 9)?;
                            }
                            let ev = s1_exec_q(3, a.expr as usize as u64, tmp, 0, 0, 6)?;
                            args[k] = ev[0];
                            nulls[k] = ev[1] != 0;
                        } else if a.varies {
                            let col = &ga.col[a.col as usize];
                            let vp = *vec_ptrs.add(col.vec as usize);
                            let cd = s1_exec_q(
                                7,
                                (col as *const CAggGenCol) as usize as u64,
                                vp,
                                u64::from(row),
                                0,
                                12,
                            )?;
                            args[k] = cd[0];
                            nulls[k] = cd[1] != 0;
                        } else {
                            args[k] = a.k;
                            nulls[k] = a.knull;
                        }
                    }
                    let (mut act, mut sid0, mut sort_p) = (0u8, 0u32, 0u64);
                    if !ga.sorted {
                        act = 1;
                    } else if !ga.ordered
                        || s1_exec_q(7, ga_u64, nulls.as_ptr() as usize as u64, 0, 0, 14)?[0] != 0
                    {
                        let ac = &mut *acc;
                        if ac.v1 == 0 {
                            let cur_nsid =
                                s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 1)?[2] as u32 + 1;
                            let _ = s1_exec_6(7, [ga_u64, u64::from(cur_nsid), 0, 0, 0, 0], 4, 4)?;
                            ac.v1 = i64::from(cur_nsid);
                        }
                        ac.aux += 1;
                        sid0 = (ac.v1 - 1) as u32;
                        let has_mode = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 1)?[1] != 0;
                        if !has_mode
                            || s1_exec_q(7, ga_u64, u64::from(sid0), args[0], 0, 15)?[0] == 0
                        {
                            act = 2;
                            sort_p = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 0)?[0];
                        }
                    }
                    let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                    if act == 1 {
                        gen_advance(ag_u64, ga_u64, acc, args.as_ptr(), nulls.as_ptr())?;
                    } else if act == 2 {
                        gensort_put_weighted(sort_p, sid0, args.as_ptr(), nulls.as_ptr(), 1)?;
                    }
                }
                let tmp = ag.tmp as usize as u64;
                let mem = s1_exec_q(3, tmp, 0, 0, 0, 11)?[1];
                if (mem as usize) > gen_tmp_reset_thresh(ag.limit) {
                    let _ = s1_exec_q(3, tmp, 0, 0, 0, 1)?;
                }
            }
            68 => gen_combine(
                r.a[0],
                index as c_int,
                r.a[1] as usize as *mut CAggAcc,
                &*(r.a[2] as usize as *const CAggAcc),
            )?,
            69 => {
                let (ag_u64, acc_u64) = (r.a[0], r.a[1]);
                let (ag, acc, ga) = {
                    let ag = &*(ag_u64 as usize as *const CAggGen);
                    (
                        ag,
                        &*(acc_u64 as usize as *const CAggAcc),
                        *ag.agg.add(index as usize) as usize as u64,
                    )
                };
                if (acc.n & AGGGEN_DONE) != 0 {
                    r.out[1] = u64::from((acc.n & AGGGEN_RNULL) != 0);
                    if (acc.n & AGGGEN_FILE) == 0 {
                        r.out[0] = acc.v0;
                    } else {
                        let rf = ag.results as usize as u64;
                        if s1_exec_q(4, rf, acc.v0 >> 32, acc.v0 & 0xffff_ffff, 0, 3)?[0] != 0 {
                            return Err(SiftError::prereq(
                                "could not seek in the results file of an aggregate",
                                "Check the free space of the temporary tablespace.",
                            ));
                        }
                        let mut n = 0usize;
                        let _ = s1_exec_q(
                            4,
                            rf,
                            (&raw mut n) as usize as u64,
                            size_of::<usize>() as u64,
                            0,
                            5,
                        )?;
                        let p = s1_exec_q(1, 0, n as u64, 0, 0, 0)?[0];
                        let _ = s1_exec_q(4, rf, p, n as u64, 0, 5)?;
                        r.out[0] = p;
                    }
                } else {
                    let (val, nl) =
                        eval_final(ag_u64, ga, acc_u64 as usize as *mut CAggAcc, false)?;
                    r.out[0] = val;
                    r.out[1] = u64::from(nl);
                }
            }
            70 => {
                let (ag_u64, g) = (r.a[0], r.a[1]);
                let (ag, naggs) = {
                    let ag = &*(ag_u64 as usize as *const CAggGen);
                    (ag, (*ag.spec).naggs)
                };
                let nsets = s1_exec_6(7, [g, 0, 0, 0, 0, 0], 11, -1)?[0] as usize;
                for j in 0..naggs {
                    let ga = *ag.agg.add(j as usize);
                    if ga.is_null() || !(*ga).sorted {
                        continue;
                    }
                    let ga_u64 = ga as usize as u64;
                    let sort = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 0)?[0];
                    let f1 = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 1)?;
                    let (has_mode, nsid) = (f1[1] != 0, f1[2] as u32);
                    let mut accs = vec![ptr::null_mut::<CAggAcc>(); (nsid as usize).max(1)];
                    let mut empty_accs = Vec::<*mut CAggAcc>::new();
                    for s in 0..nsets {
                        let si = s1_exec_6(7, [g, s as u64, j as u64, 0, 0, 0], 11, 0)?;
                        let (nk, plain_row, plain_a, cap, off) = (
                            (si[0] & 0xffff_ffff) as u32,
                            (si[0] >> 32) != 0,
                            si[1],
                            si[2],
                            si[3],
                        );
                        if nk == 0 {
                            if plain_row {
                                let ap = plain_a as usize as *mut CAggAcc;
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
                            let nx = s1_exec_6(7, [g, s as u64, pos, off, 0, 0], 11, 1)?;
                            if nx[0] == 0 {
                                break;
                            }
                            let ap = nx[0] as usize as *mut CAggAcc;
                            let v1 = (*ap).v1;
                            if v1 != 0 {
                                accs[(v1 - 1) as usize] = ap;
                            } else {
                                empty_accs.push(ap);
                            }
                            pos = nx[1] + 1;
                        }
                    }
                    for ea in empty_accs {
                        gen_final(ag_u64, ga_u64, ea)?;
                    }
                    if has_mode {
                        let _ = s1_exec_6(
                            7,
                            [
                                ag_u64,
                                ga_u64,
                                accs.as_mut_ptr() as usize as u64,
                                u64::from(nsid),
                                0,
                                0,
                            ],
                            21,
                            0,
                        )?;
                    } else {
                        gensort_drain(ag_u64, ga_u64, sort, accs.as_ptr(), nsid)?;
                    }
                    end_inputs(ga_u64)?;
                }
            }
            71 => {
                let (ag, acc, out_a, buf) =
                    (r.a[0], r.a[1] as usize as *const CAggAcc, r.a[2], r.a[3]);
                let (j, first) = (index as c_int, option != 0);
                let ga = *(*(ag as usize as *const CAggGen)).agg.add(j as usize);
                if (*ga).sorted {
                    let v1 = (*acc).v1;
                    r.out[0] = if v1 != 0 {
                        s1_exec_6(
                            7,
                            [ag, ga as usize as u64, (v1 - 1) as u64, out_a, buf, 0],
                            17,
                            0,
                        )?[0]
                    } else {
                        0
                    };
                } else {
                    if first {
                        gen_state_put(ag, j, &*acc, buf)?;
                    }
                    r.out[0] = 0;
                }
            }
            72 => gen_state_put(
                r.a[0],
                index as c_int,
                &*(r.a[1] as usize as *const CAggAcc),
                r.a[2],
            )?,
            73 => {
                r.out[0] = gen_state_take(
                    r.a[0],
                    index as c_int,
                    r.a[1] as usize as *mut CAggAcc,
                    r.a[2] as usize as *const CAggAcc,
                    r.a[3],
                )?
            }
            74 => {
                let ag_u64 = r.a[0];
                let (ag, spec) = {
                    let ag = &*(ag_u64 as usize as *const CAggGen);
                    (ag, &*ag.spec)
                };
                let kb = sort_kb_of(spec)?;
                for &ga in sift_pg_base::guard::opt_slice(ag.agg, spec.naggs.max(0) as usize) {
                    if !ga.is_null() && (*ga).sorted {
                        let ga_u64 = ga as usize as u64;
                        let _ = s1_exec_q(7, ag_u64, ga_u64, 0, 0, 20)?;
                        end_inputs(ga_u64)?;
                        begin_inputs(ga_u64, ag.cx as usize as u64, kb)?;
                    }
                }
            }
            75 => gen_release(r.a[0])?,
            76 => {
                let ag_u64 = r.a[0];
                let (res_cx, results_p, cx_u64, spec_p, agg_p) = {
                    let ag = &mut *(ag_u64 as usize as *mut CAggGen);
                    let rp = ag.results;
                    ag.results = ptr::null_mut();
                    (
                        ag.res as usize as u64,
                        rp,
                        ag.cx as usize as u64,
                        ag.spec,
                        ag.agg,
                    )
                };
                let _ = s1_exec_q(1, res_cx, 0, 0, 0, 2)?;
                if !results_p.is_null() {
                    let _ = s1_exec_q(4, results_p as usize as u64, 0, 0, 0, 1)?;
                }
                gen_release(ag_u64)?;
                let spec = &*spec_p;
                let kb = sort_kb_of(spec)?;
                for &ga in sift_pg_base::guard::opt_slice(agg_p, spec.naggs.max(0) as usize) {
                    if !ga.is_null() && (*ga).sorted {
                        let ga_u64 = ga as usize as u64;
                        let _ = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 4)?;
                        begin_inputs(ga_u64, cx_u64, kb)?;
                    }
                }
            }
            77 => {
                (*(r.a[0] as usize as *mut CAggGen)).limit = u64::MAX;
            }
            78 => r.out[0] = gen_mem_bytes_impl(r.a[0])?,
            79 => r.out[0] = u64::from(gen_can_spill_impl(r.a[0])?),
            80 => gen_advance(
                r.a[0],
                r.a[1],
                r.a[2] as usize as *mut CAggAcc,
                r.a[3] as usize as *const u64,
                r.a[4] as usize as *const bool,
            )?,
            81 => gen_keep_result(
                r.a[0],
                r.a[1],
                r.a[2] as usize as *mut CAggAcc,
                r.a[3],
                index != 0,
            )?,
            82 => r.out[0] = gensort_begin(r.a[0], r.a[1], index as c_int)?,
            83 => gensort_put_weighted(
                r.a[0],
                r.a[1] as u32,
                r.a[2] as usize as *const u64,
                r.a[3] as usize as *const bool,
                index,
            )?,
            84 => {
                let sort = s1_exec_6(7, [r.a[1], 0, 0, 0, 0, 0], 4, 0)?[0];
                gensort_drain(
                    r.a[0],
                    r.a[1],
                    sort,
                    r.a[2] as usize as *const *mut CAggAcc,
                    index as u32,
                )?;
            }
            85 => gensort_each(r.a[0], r.a[1], r.a[2])?,
            86 => r.out[0] = gen_attr_step(r.a[0], r.a[1] as usize as *mut u64)?,
            _ => {
                return Err(SiftError::invalid(format!("s1_gen: unknown entry {entry}")));
            }
        }
        Ok(())
    }
}
