use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::inlines::pack;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
#[derive(Default)]
pub(crate) struct RangeClause {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) restriction: *mut sift_abi::PgNode,
}
impl RangeClause {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, rl, ri] = [a.root, a.relation, a.restriction];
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
        if invoke::bool_ptr_ptr_int_bool_ptr(
            sift_agg_range_join_list_vals as *mut sift_abi::PgNode,
            rt,
            rta.cast(),
            rn_att,
            0,
            (&raw mut rgs).cast(),
        )? == 0
            || rgs.is_null()
        {
            return Ok(());
        }
        let sel = |l: *mut sift_abi::PgNode| -> Result<f64, SiftError> {
            let sa = pg::clauselist_selectivity(rt, l, relid as i64, 0, core::ptr::null_mut())?;
            Ok(sa)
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
}
#[derive(Default)]
pub(crate) struct RangeStats {
    pub(crate) min: i64,
    pub(crate) max: i64,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) nulls: u64,
    pub(crate) flags: u64,
    pub(crate) column: u64,
}
impl RangeStats {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = crate::plan::host::operations::ApPlanHooks::default();
        pack!(ap, p = [a.relation], u[2] = [a.flags, a.column]);
        let r = op_d(4, 4, ap)?;
        *a = Self {
            nulls: r.action,
            flags: r.hook,
            min: r.kind,
            max: r.index,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct RangeBound {
    pub(crate) low: i64,
    pub(crate) high: i64,
    pub(crate) constant: *mut sift_abi::PgNode,
    pub(crate) valid: u64,
    pub(crate) type_id: u64,
}
impl RangeBound {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let (r, ft) = (a.constant, a.type_id);
        let rty = fd_get(r, FD_CONST_CONSTTYPE);
        let rnl = fd_get(r, FD_CONST_CONSTISNULL);
        let rv = fd_get(r, FD_CONST_CONSTVALUE);
        let tc = pg::type_cache(rty, 0x800)?;
        if tc.element_type != ft {
            a.valid = 0;
            return Ok(());
        }
        if rnl != 0 {
            *a = Self {
                valid: 1,
                type_id: 1,
                ..Default::default()
            };
            return Ok(());
        }
        let rd = pg::range_bounds(rty, rv)?;
        if (rd.flags & 1) != 0 {
            *a = Self {
                valid: 1,
                type_id: 1,
                ..Default::default()
            };
            return Ok(());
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
            *a = Self {
                valid: 1,
                type_id: 1,
                ..Default::default()
            };
            return Ok(());
        }
        if !li && !linc {
            lv += 1;
        }
        if !hi_inf && !hinc {
            hv -= 1;
        }
        *a = Self {
            valid: 1,
            type_id: u64::from(lv > hv),
            low: lv,
            high: hv,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MergeClause {
    pub(crate) count: i64,
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) clause: *mut sift_abi::PgNode,
    pub(crate) merge: *mut sift_abi::PgNode,
}
impl MergeClause {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, cl, mg] = [a.root, a.clause, a.merge];
        let vt = fd_get(cl, FD_VAR_VARTYPE);
        let vm = fd_get(cl, FD_VAR_VARTYPMOD);
        let vc = fd_get(cl, FD_VAR_VARCOLLID);
        let (ge, le) = (elem_op(vt as u32, 4)?, elem_op(vt as u32, 2)?);
        if ge == 0 || le == 0 {
            a.root = ptr::null_mut();
            return Ok(());
        }
        let ti = pg::type_layout(vt as u32)?;
        let mut uc = ptr::null_mut();
        for i in 0..a.count as usize {
            let [lo, hi] = unsafe {
                [
                    *mg.cast::<i64>().add(2 * i),
                    *mg.cast::<i64>().add(2 * i + 1),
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
            for j in 0..list_length(im.cast()) as i64 {
                let sr = pg::restrict_info(rt, list_node(im.cast(), j).cast())?;
                rf = pg::append(rf, sr)?;
            }
        }
        a.root = rf;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct RangeIndex {
    pub(crate) cost: f64,
    pub(crate) index: i64,
    pub(crate) count: i64,
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) metadata: *mut sift_abi::HostIndexOptInfo,
    pub(crate) details: *mut sift_abi::PgNode,
    pub(crate) view: *mut sift_abi::PgNode,
    pub(crate) valid: u64,
    pub(crate) flags: u64,
}
impl RangeIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [rt, rl, ix, xd, vw] = [a.root, a.relation, a.metadata.cast(), a.details, a.view];
        let la = if !ix.is_null() && a.cost > 1.0 {
            invoke::i16_ptr(sift_agg_lead_heap_att as *mut sift_abi::PgNode, ix)? as i64
        } else {
            0
        };
        a.valid = 0;
        if la <= 0 || vw.is_null() {
            return Ok(());
        }
        let nsamp = fd_get(vw, FD_SIFTCARDSTATSVIEW_N_SAMPLE);
        let tgran = fd_get(vw, FD_SIFTCARDSTATSVIEW_TOTAL_GRANULES);
        let vw_ncols = fd_get(vw, FD_SIFTCARDSTATSVIEW_NCOLS);
        if nsamp == 0 && tgran == 0 {
            return Ok(());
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
            let lf = invoke::int_ptr_int(
                sift_agg_card_leaf as *mut sift_abi::PgNode,
                ix,
                (fatt - 1) as u64,
            )? as i64;
            if lf < 0 || lf as u64 >= vw_ncols {
                continue;
            }
            let mut eci = -1i64;
            loop {
                eci = crate::plan::host::client::bitmap(rl_eci.cast()).next((eci) as i32) as u64
                    as i64;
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
                    let ore = u2p(arr_rw(srtes, 8, ono, false, 0));
                    let (mut qs, mut qr, mut qa) = (ptr::null_mut(), ono, oatt);
                    if !ore.is_null() {
                        let ork = read::rte_kind(ore);
                        if ork == 0 {
                            let orel = u2p(arr_rw(srels, 8, ono, false, 0));
                            if !orel.is_null() {
                                qs = field_pointer(orel, FD_RELOPTINFO_BASERESTRICTINFO);
                            }
                        } else if ork == 6 {
                            let bd = invoke::ptr_ptr_ptr(
                                sift_agg_cte_root as *mut sift_abi::PgNode,
                                rt,
                                ore,
                            )?;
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
                                    let (_, ct, _, _, cv) = node_tags(
                                        read::tle_expr(te).cast::<c_void>().cast_const().cast(),
                                        true,
                                    );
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
                        let arms = if node_tags(cl, false).1 == 12
                            && fd_get(cl, FD_BOOLEXPR_BOOLOP) == 0
                        {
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
                        *a = Self {
                            valid: 1,
                            flags: lf as u64,
                            index: fl,
                            count: fh,
                            ..Default::default()
                        };
                        return Ok(());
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
                            let v = (ov + (1.0 - ov) * rs).max(1.0 / a.cost.max(1.0)).min(1.0);
                            *a = Self {
                                valid: 2,
                                cost: v,
                                ..Default::default()
                            };
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }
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
