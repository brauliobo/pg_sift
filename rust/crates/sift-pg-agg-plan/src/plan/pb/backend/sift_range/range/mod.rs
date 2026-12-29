use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, field_pointer, list_node};
use crate::plan::host::inlines::pack;
use crate::plan::host::pg;
use core::ffi::c_void;
use sift_pg_base::pg::pg_try_call;
pub(crate) fn range_dimension(
    dm: *mut sift_abi::PgNode,
    rn: *mut sift_abi::PgNode,
) -> Result<Option<*mut sift_abi::PgNode>, sift_host::SiftError> {
    let rk = fd_get(dm, FD_RELOPTINFO_RTEKIND);
    let sr = fd_ptr(dm, FD_RELOPTINFO_SUBROOT);
    let bri = fd_ptr(dm, FD_RELOPTINFO_BASERESTRICTINFO);
    let rn_no = fd_get(rn, FD_VAR_VARNO);
    let rn_att = fd_get(rn, FD_VAR_VARATTNO);
    if rk == 1 && !sr.is_null() {
        let q = read::planner_parse(sr).cast::<c_void>();
        let ha = fd_get(q.cast_const().cast(), FD_QUERY_HASAGGS);
        let hwf = fd_get(q.cast_const().cast(), FD_QUERY_HASWINDOWFUNCS);
        let hts = fd_get(q.cast_const().cast(), FD_QUERY_HASTARGETSRFS);
        let so = fd_ptr(q.cast_const().cast(), FD_QUERY_SETOPERATIONS);
        let lc = fd_get(q.cast_const().cast(), FD_QUERY_LIMITCOUNT);
        let jt = fd_ptr(q.cast_const().cast(), FD_QUERY_JOINTREE);
        let tl = fd_ptr(q.cast_const().cast(), FD_QUERY_TARGETLIST);
        let rt = fd_ptr(q.cast_const().cast(), FD_QUERY_RTABLE);
        if ha == 0
            && hwf == 0
            && hts == 0
            && so.is_null()
            && lc == 0
            && !jt.is_null()
            && fd_ptr(jt, FD_FROMEXPR_QUALS).is_null()
            && list_length(field_pointer(jt, FD_FROMEXPR_FROMLIST).cast()) == 1
        {
            let mut te = ptr::null_mut();
            for t in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(tl.cast()) }
            {
                if read::tle_resno(t) == rn_att && read::tle_resjunk(t) == 0 {
                    te = t;
                }
            }
            if !te.is_null() {
                let (_, tg, _, _, v) = node_tags(read::tle_expr(te).cast_const().cast(), true);
                if tg == 6 && read::var_levelsup(v) == 0 {
                    let vn = fd_get(v, FD_VAR_VARNO);
                    let va = fd_get(v, FD_VAR_VARATTNO);
                    let rte = list_node(rt.cast(), vn as i64 - 1);
                    let mut ls = ptr::null_mut::<sift_abi::PgNode>();
                    if unsafe {
                        sift_agg_range_join_list_vals(
                            sr.cast(),
                            rte.cast(),
                            va as i32,
                            true,
                            (&raw mut ls).cast(),
                        )
                    }? {
                        return Ok(Some(ls));
                    }
                }
            }
        }
    }
    if rk == 0 {
        for ri in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(bri.cast()) } {
            let cl = field_pointer(ri.cast(), FD_RESTRICTINFO_CLAUSE);
            let tg = node_tags(cl, false).1;
            if tg == 9 {
                let args = fd_ptr(cl, FD_OPEXPR_ARGS);
                let on = fd_get(cl, FD_OPEXPR_OPNO);
                let fnid = fd_get(cl, FD_OPEXPR_OPFUNCID);
                if list_length(args.cast()) == 2 {
                    let na = list_node(args.cast(), 0).cast();
                    let nb = list_node(args.cast(), 1).cast();
                    let (_, mut vt, _, _, mut v) = node_tags(na, true);
                    let mut c = if node_tags(nb, false).1 == 7 {
                        nb
                    } else {
                        ptr::null_mut()
                    };
                    let oa = pg::operator_info(on)?;
                    let eq = oa.restriction == 101; // F_EQSEL == 101
                    let mut sb = fnid == 3861;
                    if (vt != 6 || read::var_levelsup(v) != 0) && node_tags(na, false).1 == 7 {
                        let (_, vt2, _, _, v2) = node_tags(nb, true);
                        vt = vt2;
                        v = v2;
                        c = na;
                        sb = fnid == 3859;
                    }
                    if vt == 6
                        && read::var_levelsup(v) == 0
                        && !c.is_null()
                        && read::var_no(v) == rn_no
                        && read::var_attno(v) == rn_att
                        && (eq || sb)
                    {
                        return Ok(Some(constant_list(c)?));
                    }
                }
            } else if tg == 14 {
                let args = fd_ptr(cl, FD_SCALARARRAYOPEXPR_ARGS);
                let on = fd_get(cl, FD_SCALARARRAYOPEXPR_OPNO);
                let uo = fd_get(cl, FD_SCALARARRAYOPEXPR_USEOR);
                if uo != 0 && list_length(args.cast()) == 2 {
                    let (_, vt, _, _, v) = node_tags(list_node(args.cast(), 0).cast(), true);
                    let ar = list_node(args.cast(), 1).cast();
                    let oa = pg::operator_info(on)?;
                    if vt == 6
                        && read::var_levelsup(v) == 0
                        && read::var_no(v) == rn_no
                        && read::var_attno(v) == rn_att
                        && oa.restriction == 101
                        && node_tags(ar, false).1 == 7
                        && read::const_isnull(ar) == 0
                    {
                        let aa = pg::array_info(read::const_value(ar))?;
                        let et = aa.element;
                        let ti = pg::type_layout(et as u32)?;
                        let da = pg::array_values(
                            aa.array,
                            et,
                            ti.len,
                            ti.byval as i64,
                            ti.align as i64,
                        )?;
                        let mut ls = ptr::null_mut::<sift_abi::PgNode>();
                        for j in 0..da.count as usize {
                            if unsafe { *da.nulls.cast::<bool>().add(j) } {
                                continue;
                            }
                            let val =
                                unsafe { ptr::read_unaligned(da.values.cast::<u64>().add(j)) };
                            let c = pg::make_const(et, -1, 0, ti.len, val, 0, ti.byval)?;
                            ls = pg::append(ls.cast(), c)?.cast();
                        }
                        return Ok(Some(ls));
                    }
                }
            }
        }
    }
    Ok(None)
}
pub(crate) fn range_var(
    root: *mut sift_abi::PgNode,
    variable: *mut sift_abi::PgNode,
) -> Result<Option<*mut sift_abi::PgNode>, sift_host::SiftError> {
    let rn_no = fd_get(variable, FD_VAR_VARNO);
    let rn_att = fd_get(variable, FD_VAR_VARATTNO);
    let ecs = field_pointer(root, FD_PLANNERINFO_EQ_CLASSES);
    for ec in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ecs.cast()) } {
        let hc = fd_get(ec, FD_EQUIVALENCECLASS_EC_HAS_CONST);
        let br = fd_get(ec, FD_EQUIVALENCECLASS_EC_BROKEN);
        let ms = fd_ptr(ec, FD_EQUIVALENCECLASS_EC_MEMBERS);
        if hc == 0 || br != 0 {
            continue;
        }
        let (mut hr, mut c) = (false, ptr::null_mut());
        for em in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(ms.cast()) } {
            let ex = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_EXPR);
            let ic = fd_get(em, FD_EQUIVALENCEMEMBER_EM_IS_CONST);
            let (_, vt, _, _, v) = node_tags(ex, true);
            if vt == 6
                && read::var_levelsup(v) == 0
                && read::var_no(v) == rn_no
                && read::var_attno(v) == rn_att
            {
                hr = true;
            } else if ic != 0 && node_tags(ex, false).1 == 7 {
                c = ex;
            }
        }
        if hr && !c.is_null() {
            return Ok(Some(constant_list(c)?));
        }
    }
    Ok(None)
}
fn constant_list(value: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if read::const_isnull(value) != 0 {
        Ok(ptr::null_mut())
    } else {
        pg::list1(value)
    }
}
pub(crate) fn range_clause_selec(
    rt: *mut sift_abi::PgNode,
    rl: *mut sift_abi::PgNode,
    ri: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    let cl = fd_ptr(ri, FD_RESTRICTINFO_CLAUSE);
    let ns = fd_get(ri, FD_RESTRICTINFO_NORM_SELEC);
    if f64::from_bits(ns) >= 0.0 || node_tags(cl, false).1 != 9 {
        return Ok(());
    }
    let args = fd_ptr(cl, FD_OPEXPR_ARGS);
    let fnid = fd_get(cl, FD_OPEXPR_OPFUNCID);
    if list_length(args.cast()) != 2 || (fnid != 3860 && fnid != 3858) {
        return Ok(());
    }
    let na = list_node(args.cast(), i64::from(fnid == 3858)).cast();
    let nb = list_node(args.cast(), i64::from(fnid != 3858)).cast();
    if node_tags(na, false).1 != 6 || node_tags(nb, false).1 != 6 {
        return Ok(());
    }
    let relid = fd_get(rl, FD_RELOPTINFO_RELID);
    let rs = fd_ptr(rl, FD_RELOPTINFO_BASERESTRICTINFO);
    let cl_no = fd_get(na, FD_VAR_VARNO);
    let cl_att = fd_get(na, FD_VAR_VARATTNO);
    let cl_lvl = fd_get(na, FD_VAR_VARLEVELSUP);
    let cl_ty = fd_get(na, FD_VAR_VARTYPE);
    let cl_tm = fd_get(na, FD_VAR_VARTYPMOD);
    let cl_co = fd_get(na, FD_VAR_VARCOLLID);
    let rn_no = fd_get(nb, FD_VAR_VARNO);
    let rn_att = fd_get(nb, FD_VAR_VARATTNO);
    let rn_lvl = fd_get(nb, FD_VAR_VARLEVELSUP);
    let rn_ty = fd_get(nb, FD_VAR_VARTYPE);
    if cl_no != relid
        || cl_lvl != 0
        || rn_lvl != 0
        || rn_no == relid
        || (cl_att as i64) <= 0
        || (rn_att as i64) <= 0
    {
        return Ok(());
    }
    let rta = pg::planner_rte(rt.cast(), rn_no)?;
    let mut rgs: *mut sift_abi::PgNode = ptr::null_mut();
    if unsafe {
        sift_agg_range_join_list_vals(
            rt.cast(),
            rta.cast(),
            (rn_att) as i32,
            (0) != 0,
            (&raw mut rgs).cast(),
        )
    }
    .map(u64::from)?
        == 0
        || rgs.is_null()
    {
        return Ok(());
    }
    let sel = |l: *mut sift_abi::PgNode| -> Result<f64, SiftError> {
        pg::clauselist_selectivity(rt, l, relid as i64, 0, core::ptr::null_mut())
    };
    let bs = if !rs.is_null() { sel(rs)? } else { 1.0 };
    if bs <= 0.0 {
        return Ok(());
    }
    let (mut uc, mut cls) = (ptr::null_mut(), ptr::null_mut());
    let ti = pg::type_layout(cl_ty as u32)?;
    let nrgs = list_length(rgs.cast());
    for i in 0..nrgs as i64 {
        let r = list_node(rgs.cast(), i);
        if read::const_type(r) != rn_ty {
            return Ok(());
        }
        let tc = pg::type_cache(rn_ty, 0x800)?;
        if tc.element_type != cl_ty {
            return Ok(());
        }
        let rd = pg::range_bounds(rn_ty, read::const_value(r))?;
        if (rd.flags & 1) != 0 {
            continue;
        }
        let mut cd = ptr::null_mut();
        for sd in 0..2 {
            let inf = (rd.flags & (if sd == 0 { 2 } else { 8 })) != 0;
            let inc = (rd.flags & (if sd == 0 { 4 } else { 16 })) != 0;
            if inf {
                continue;
            }
            let strat = if sd == 0 {
                if inc { 4 } else { 5 }
            } else if inc {
                2
            } else {
                1
            };
            let eo = elem_op(cl_ty as u32, strat)?;
            if eo == 0 {
                return Ok(());
            }
            let vcp = pg::ast_copy(na)?;
            let bv = if sd == 0 { rd.lo } else { rd.hi };
            let clause = range_clause(vcp, eo, cl_ty, cl_co, cl_tm as i64, bv, &ti)?;
            cd = pg::append(cd, clause)?;
        }
        cls = pg::append(cls, cd)?;
        let arm = if !cd.is_null() {
            pg::ast_make_and(cd)?
        } else {
            pg::bool_const(1, 0)?
        };
        uc = pg::append(uc, arm)?;
    }
    let mut tg = -1.0f64;
    if !rs.is_null() && !uc.is_null() {
        let orc = pg::ast_make_or(uc)?;
        let l1 = pg::list1(orc)?;
        if pg::ast_implied(l1, rs, 0)? != 0 {
            let r0 = if list_length(rs.cast()) == 1 {
                list_node(rs.cast(), 0)
            } else {
                ptr::null_mut()
            };
            let r0_or = if !r0.is_null() {
                field_pointer(r0, FD_RESTRICTINFO_ORCLAUSE)
            } else {
                ptr::null_mut()
            };
            let mut sm = !r0_or.is_null();
            if sm {
                let _ = pg::ast_fix_ops(orc)?;
                sm = pg::ast_equal(field_pointer(r0.cast(), FD_RESTRICTINFO_CLAUSE), orc)? != 0;
                if sm {
                    let arms = field_pointer(r0_or, FD_BOOLEXPR_ARGS);
                    for j in 0..list_length(arms.cast()) as i64 {
                        if pg::ast_is_and(list_node(arms.cast(), j).cast()) == 0 {
                            sm = false;
                        }
                    }
                }
            }
            let ov = sel(if sm { rs } else { l1 })?;
            if ov > 0.0 {
                let mut al = 0.0f64;
                if sm {
                    let arms = field_pointer(r0_or, FD_BOOLEXPR_ARGS);
                    for j in 0..list_length(arms.cast()) as i64 {
                        al += sel(field_pointer(
                            list_node(arms.cast(), j).cast(),
                            FD_BOOLEXPR_ARGS,
                        ))?;
                    }
                } else {
                    for j in 0..list_length(cls.cast()) as i64 {
                        al += sel(list_node(cls.cast(), j).cast())?;
                    }
                }
                tg = (al / ov).max(1.0);
            }
        }
    }
    if tg < 0.0 {
        tg = 0.0;
        for j in 0..list_length(cls.cast()) as i64 {
            let cd = list_node(cls.cast(), j).cast();
            let cp = pg::copy_list(rs)?;
            let cat = pg::concat(cp, cd)?;
            tg += (sel(cat)? / bs).min(1.0);
        }
    }
    let ns_val = (tg / nrgs as f64).max(0.0).to_bits();
    fd_set(ri, FD_RESTRICTINFO_NORM_SELEC, ns_val);
    fd_set(ri, FD_RESTRICTINFO_OUTER_SELEC, ns_val);
    Ok(())
}
pub(crate) fn range_stats(
    relation: *mut sift_abi::PgNode,
    leaf: u64,
    column: u64,
) -> Result<(u64, u64, i64, i64), sift_host::SiftError> {
    let mut ap = crate::plan::host::operations::ApPlanHooks::default();
    pack!(ap, p = [relation], u[2] = [leaf, column]);
    let r = op_d(4, 4, ap)?;
    Ok((r.action, r.hook, r.kind, r.index))
}
pub(crate) fn range_bound(
    r: *mut sift_abi::PgNode,
    ft: u64,
) -> Result<Option<Option<(i64, i64)>>, sift_host::SiftError> {
    let rty = fd_get(r, FD_CONST_CONSTTYPE);
    let rnl = fd_get(r, FD_CONST_CONSTISNULL);
    let rv = fd_get(r, FD_CONST_CONSTVALUE);
    let tc = pg::type_cache(rty, 0x800)?;
    if tc.element_type != ft {
        return Ok(None);
    }
    if rnl != 0 {
        return Ok(Some(None));
    }
    let rd = pg::range_bounds(rty, rv)?;
    if (rd.flags & 1) != 0 {
        return Ok(Some(None));
    }
    let (li, linc, hi_inf, hinc) = (
        (rd.flags & 2) != 0,
        (rd.flags & 4) != 0,
        (rd.flags & 8) != 0,
        (rd.flags & 16) != 0,
    );
    let mut lv = if li { i64::MIN } else { rd.lo as i64 };
    let mut hv = if hi_inf { i64::MAX } else { rd.hi as i64 };
    if (!li && !linc && lv == i64::MAX) || (!hi_inf && !hinc && hv == i64::MIN) {
        return Ok(Some(None));
    }
    if !li && !linc {
        lv += 1;
    }
    if !hi_inf && !hinc {
        hv -= 1;
    }
    Ok(Some((lv <= hv).then_some((lv, hv))))
}
pub(crate) fn merge_clause(
    rt: *mut sift_abi::PgNode,
    cl: *mut sift_abi::PgNode,
    mg: *mut sift_abi::PgNode,
    count: usize,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let vt = fd_get(cl, FD_VAR_VARTYPE);
    let vm = fd_get(cl, FD_VAR_VARTYPMOD);
    let vc = fd_get(cl, FD_VAR_VARCOLLID);
    let (ge, le) = (elem_op(vt as u32, 4)?, elem_op(vt as u32, 2)?);
    if ge == 0 || le == 0 {
        return Ok(ptr::null_mut());
    }
    let ti = pg::type_layout(vt as u32)?;
    let mut uc = ptr::null_mut();
    for i in 0..count {
        let [lo, hi] = unsafe {
            [
                ptr::read_unaligned(mg.cast::<i64>().add(2 * i)),
                ptr::read_unaligned(mg.cast::<i64>().add(2 * i + 1)),
            ]
        };
        let mut cd = ptr::null_mut();
        for (cond, opno, val) in [(lo > i64::MIN, ge, lo), (hi < i64::MAX, le, hi)] {
            if !cond {
                continue;
            }
            let d = if vt == 21 {
                val as i16 as u16 as u64
            } else if vt == 23 || vt == 1082 {
                val as i32 as u32 as u64
            } else {
                val as u64
            };
            let vcp = pg::ast_copy(cl)?;
            let clause = range_clause(vcp, opno, vt, vc, vm as i64, d, &ti)?;
            cd = pg::append(cd, clause)?;
        }
        let arm = if cd.is_null() {
            pg::bool_const(1, 0)?
        } else if list_length(cd.cast()) == 1 {
            list_node(cd.cast(), 0).cast()
        } else {
            pg::ast_make_and(cd)?
        };
        uc = pg::append(uc, arm)?;
    }
    let mut rf = ptr::null_mut();
    if !uc.is_null() {
        let top = if list_length(uc.cast()) == 1 {
            list_node(uc.cast(), 0).cast()
        } else {
            pg::ast_make_or(uc)?
        };
        let im = pg::ast_ands_implicit(top)?;
        for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(im.cast()) } {
            let sr = pg::restrict_info(rt, item)?;
            rf = pg::append(rf, sr)?;
        }
    }
    Ok(rf)
}
pub(crate) enum RangeIndexHit {
    None,
    Sample { leaf: u32, lo: i64, hi: i64 },
    Share(f64),
}
pub(crate) fn range_index(
    rt: *mut sift_abi::PgNode,
    rl: *mut sift_abi::PgNode,
    ix: *mut sift_abi::HostIndexOptInfo,
    xd: *mut sift_abi::PgNode,
    vw: *mut sift_abi::PgNode,
    granules: f64,
) -> Result<RangeIndexHit, sift_host::SiftError> {
    let ix = ix.cast::<sift_abi::PgNode>();
    let la = if !ix.is_null() && granules > 1.0 {
        unsafe { sift_agg_lead_heap_att(ix.cast()) }? as i64
    } else {
        0
    };
    if la <= 0 || vw.is_null() {
        return Ok(RangeIndexHit::None);
    }
    let nsamp = fd_get(vw, FD_SIFTCARDSTATSVIEW_N_SAMPLE);
    let tgran = fd_get(vw, FD_SIFTCARDSTATSVIEW_TOTAL_GRANULES);
    let vw_ncols = fd_get(vw, FD_SIFTCARDSTATSVIEW_NCOLS);
    if nsamp == 0 && tgran == 0 {
        return Ok(RangeIndexHit::None);
    }
    let ix_nc = fd_get(ix, FD_INDEXOPTINFO_NCOLUMNS);
    let ix_ik = fd_ptr(ix, FD_INDEXOPTINFO_INDEXKEYS);
    let rl_id = fd_get(rl, FD_RELOPTINFO_RELID);
    let rl_eci = fd_ptr(rl, FD_RELOPTINFO_ECLASS_INDEXES);
    let ecs = fd_ptr(rt, FD_PLANNERINFO_EQ_CLASSES);
    let sras = fd_get(rt, FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE);
    let srtes = fd_ptr(rt, FD_PLANNERINFO_SIMPLE_RTE_ARRAY);
    let srels = fd_ptr(rt, FD_PLANNERINFO_SIMPLE_REL_ARRAY);
    let nk = fd_get(xd, FD_SIFTAGGXDIM_NKEYS) as i64;
    for k in 0..nk {
        let fsrc = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FSRC), 4, k as u64, false, 0);
        let kx = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KX), 4, k as u64, false, 1) as i64;
        let fatt = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FATT), 4, k as u64, false, 1) as i64;
        if fsrc != 0
            || kx != 0
            || fatt <= 0
            || fatt > ix_nc as i64
            || arr_rw(ix_ik, 4, (fatt - 1) as u64, false, 1) as i64 != la
        {
            continue;
        }
        let lf = unsafe {
            pg_try_call(|| {
                (sift_agg_card_leaf(ix.cast(), ((fatt - 1) as u64) as i32)) as i64 as u64
            })
        }? as i64;
        if lf < 0 || lf as u64 >= vw_ncols {
            continue;
        }
        let mut eci = -1i64;
        loop {
            eci = crate::plan::host::client::bitmap(rl_eci.cast()).next((eci) as i32) as u64 as i64;
            if eci < 0 {
                break;
            }
            let ec = list_node(ecs.cast(), eci);
            let ms = field_pointer(ec, FD_EQUIVALENCECLASS_EC_MEMBERS);
            let nm = list_length(ms.cast()) as i64;
            let mut hc = false;
            for j in 0..nm {
                let em = list_node(ms.cast(), j).cast();
                let (_, vt, _, _, v) =
                    node_tags(field_pointer(em, FD_EQUIVALENCEMEMBER_EM_EXPR), true);
                if vt == 6
                    && read::var_levelsup(v) == 0
                    && read::var_no(v) == rl_id
                    && read::var_attno(v) as i64 == la
                {
                    hc = true;
                }
            }
            if !hc {
                continue;
            }
            for j in 0..nm {
                let em = list_node(ms.cast(), j).cast();
                let (_, vt, _, _, ot) =
                    node_tags(field_pointer(em, FD_EQUIVALENCEMEMBER_EM_EXPR), true);
                if vt != 6 || read::var_levelsup(ot) != 0 {
                    continue;
                }
                let ono = fd_get(ot, FD_VAR_VARNO);
                let oatt = fd_get(ot, FD_VAR_VARATTNO);
                if ono == rl_id || ono == 0 || ono as i64 >= sras as i64 {
                    continue;
                }
                let ore = unsafe { *srtes.cast::<*mut sift_abi::PgNode>().add(ono as usize) };
                let (mut qs, mut qr, mut qa) = (ptr::null_mut(), ono, oatt);
                if !ore.is_null() {
                    let ork = read::rte_kind(ore);
                    if ork == 0 {
                        let orel =
                            unsafe { *srels.cast::<*mut sift_abi::PgNode>().add(ono as usize) };
                        if !orel.is_null() {
                            qs = field_pointer(orel, FD_RELOPTINFO_BASERESTRICTINFO);
                        }
                    } else if ork == 6 {
                        let bd = unsafe { sift_agg_cte_root(rt.cast(), ore.cast()) }
                            .map(|p| p.cast::<sift_abi::PgNode>())?;
                        if !bd.is_null() {
                            let bq = read::planner_parse(bd).cast::<c_void>();
                            let bjt = fd_ptr(bq.cast_const().cast(), FD_QUERY_JOINTREE);
                            let btl = fd_ptr(bq.cast_const().cast(), FD_QUERY_TARGETLIST);
                            let bq_q = if !bjt.is_null() {
                                field_pointer(bjt, FD_FROMEXPR_QUALS)
                            } else {
                                ptr::null_mut()
                            };
                            if !bq_q.is_null()
                                && (oatt as i64) >= 1
                                && (oatt as i64) <= list_length(btl.cast()) as i64
                            {
                                let te = list_node(btl.cast(), oatt as i64 - 1);
                                let (_, ct, _, _, cv) =
                                    node_tags(read::tle_expr(te).cast_const().cast(), true);
                                if ct == 6 && read::var_levelsup(cv) == 0 {
                                    qr = read::var_no(cv);
                                    qa = read::var_attno(cv);
                                    qs = if node_tags(bq_q, false).1 == 20 {
                                        bq_q
                                    } else {
                                        pg::list1(bq_q)?
                                    };
                                }
                            }
                        }
                    }
                }
                let (mut hl, mut hh, mut lo, mut hi) = (false, false, 0i64, 0i64);
                for qi in 0..list_length(qs.cast()) as i64 {
                    let nd = list_node(qs.cast(), qi).cast();
                    let cl = if node_tags(nd, false).1 == 42 {
                        field_pointer(nd, FD_RESTRICTINFO_CLAUSE)
                    } else {
                        nd
                    };
                    let arms =
                        if node_tags(cl, false).1 == 12 && fd_get(cl, FD_BOOLEXPR_BOOLOP) == 0 {
                            field_pointer(cl, FD_BOOLEXPR_ARGS)
                        } else {
                            pg::list1(cl)?
                        };
                    for ai in 0..list_length(arms.cast()) as i64 {
                        let am = list_node(arms.cast(), ai).cast();
                        if node_tags(am, false).1 != 9 {
                            continue;
                        }
                        let oargs = fd_ptr(am, FD_OPEXPR_ARGS);
                        let mut on = fd_get(am, FD_OPEXPR_OPNO);
                        if list_length(oargs.cast()) != 2 {
                            continue;
                        }
                        let (a0, a1) = (
                            list_node(oargs.cast(), 0).cast(),
                            list_node(oargs.cast(), 1).cast(),
                        );
                        let (_, mut vt, _, _, mut v) = node_tags(a0, true);
                        let mut kn = a1;
                        if vt != 6
                            || read::var_levelsup(v) != 0
                            || read::var_no(v) != qr
                            || read::var_attno(v) != qa
                        {
                            let (_, vt2, _, _, v2) = node_tags(a1, true);
                            vt = vt2;
                            v = v2;
                            kn = a0;
                            let oa = pg::operator_info(on)?;
                            on = oa.commutator;
                        }
                        let (_, kt, _, _, kc) = node_tags(kn, true);
                        if vt != 6
                            || read::var_levelsup(v) != 0
                            || read::var_no(v) != qr
                            || read::var_attno(v) != qa
                            || kt != 7
                            || read::const_isnull(kc) != 0
                            || on == 0
                        {
                            continue;
                        }
                        let kty = fd_get(kc, FD_CONST_CONSTTYPE);
                        let kval = fd_get(kc, FD_CONST_CONSTVALUE);
                        if !matches!(kty, 21 | 23 | 20) {
                            continue;
                        }
                        let cv = if kty == 21 {
                            kval as i16 as i64
                        } else if kty == 23 {
                            kval as i32 as i64
                        } else {
                            kval as i64
                        };
                        let vty = read::var_type(v) as u32;
                        let st = if on == elem_op(vty, 3)? {
                            3
                        } else if on == elem_op(vty, 4)? {
                            4
                        } else if on == elem_op(vty, 5)? {
                            5
                        } else if on == elem_op(vty, 2)? {
                            2
                        } else if on == elem_op(vty, 1)? {
                            1
                        } else {
                            0
                        };
                        match st {
                            3 => {
                                hl = true;
                                hh = true;
                                lo = cv;
                                hi = cv;
                            }
                            4 | 5 => {
                                let b = cv + i64::from(st == 5);
                                if !hl || b > lo {
                                    lo = b;
                                }
                                hl = true;
                            }
                            2 | 1 => {
                                let b = cv - i64::from(st == 1);
                                if !hh || b < hi {
                                    hi = b;
                                }
                                hh = true;
                            }
                            _ => {}
                        }
                    }
                }
                if !hl && !hh {
                    continue;
                }
                let (fl, fh) = (
                    if hl { lo } else { i64::MIN },
                    if hh { hi } else { i64::MAX },
                );
                if nsamp > 0 {
                    return Ok(RangeIndexHit::Sample {
                        leaf: lf as u32,
                        lo: fl,
                        hi: fh,
                    });
                }
                if let Some((cflags, _, _, mn, mx, _, ov_raw)) =
                    card_col_stats(vw, lf as u32 as u64)?
                {
                    if (cflags & 1) != 0 && mx >= mn {
                        let sp = (mx as f64) - (mn as f64);
                        let c0 = (fl as f64).max(mn as f64);
                        let c1 = (fh as f64).min(mx as f64);
                        let rs = if c1 >= c0 {
                            ((c1 - c0 + 1.0) / (sp + 1.0)).min(1.0)
                        } else {
                            0.0
                        };
                        let ov = ov_raw.clamp(0.0, 1.0);
                        let v = (ov + (1.0 - ov) * rs).max(1.0 / granules.max(1.0)).min(1.0);
                        return Ok(RangeIndexHit::Share(v));
                    }
                }
            }
        }
    }
    Ok(RangeIndexHit::None)
}
fn range_clause(
    var: *mut sift_abi::PgNode,
    op: u64,
    ty: u64,
    coll: u64,
    typmod: i64,
    value: u64,
    info: &pg::ApTypeLayout,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let bound = pg::make_const(ty, typmod, coll, info.len, value, 0, info.byval)?;
    pg::make_op(op, 16, 0, var, bound, 0, coll, 0)
}
