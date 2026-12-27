#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

#[derive(Default)]
pub(crate) struct RangeClause {
    pub(crate) root: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) restriction: *mut c_void,
}
impl RangeClause {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rt, rl, ri] = [a.root, a.relation, a.restriction];
        let [cl, ns] = fd_batch(ri, [FD_RESTRICTINFO_CLAUSE, FD_RESTRICTINFO_NORM_SELEC]);
        if f64::from_bits(ns) >= 0.0 || node_tags(u2p(cl), false).1 != 9 {
            return Ok(());
        }
        let [args, fnid] = fd_batch(u2p(cl), [FD_OPEXPR_ARGS, FD_OPEXPR_OPFUNCID]);
        // F_ELEM_CONTAINED_BY_RANGE == 3860, F_RANGE_CONTAINS_ELEM == 3858
        if list_length(u2p(args).cast()) != 2 || (fnid != 3860 && fnid != 3858) {
            return Ok(());
        }
        let na = u2p(crate::plan::host::client::list_ptr(
            u2p(args).cast(),
            i64::from(fnid == 3858),
        ));
        let nb = u2p(crate::plan::host::client::list_ptr(
            u2p(args).cast(),
            i64::from(fnid != 3858),
        ));
        if node_tags(na, false).1 != 6 || node_tags(nb, false).1 != 6 {
            return Ok(());
        }
        let [relid, rs] = fd_batch(rl, [FD_RELOPTINFO_RELID, FD_RELOPTINFO_BASERESTRICTINFO]);
        read_fields!(
            na,
            cl_no = FD_VAR_VARNO,
            cl_att = FD_VAR_VARATTNO,
            cl_lvl = FD_VAR_VARLEVELSUP,
            cl_ty = FD_VAR_VARTYPE,
            cl_tm = FD_VAR_VARTYPMOD,
            cl_co = FD_VAR_VARCOLLID
        );
        read_fields!(
            nb,
            rn_no = FD_VAR_VARNO,
            rn_att = FD_VAR_VARATTNO,
            rn_lvl = FD_VAR_VARLEVELSUP,
            rn_ty = FD_VAR_VARTYPE
        );
        if cl_no != relid
            || cl_lvl != 0
            || rn_lvl != 0
            || rn_no == relid
            || (cl_att as i64) <= 0
            || (rn_att as i64) <= 0
        {
            return Ok(());
        }
        let rta = pg_leaf::planner_rte(rt, rn_no)?;
        let mut rgs: *mut c_void = ptr::null_mut();
        if invoke::call!(
            sift_agg_range_join_list_vals,
            bool_ptr_ptr_int_bool_ptr,
            p2u(rt),
            p2u(rta),
            rn_att,
            0,
            p2u((&mut rgs as *mut *mut c_void).cast())
        )? == 0
            || rgs.is_null()
        {
            return Ok(());
        }
        let sel = |l: *mut c_void| -> Result<f64, SiftError> {
            let sa =
                pg_leaf::clauselist_selectivity(rt, l, relid as i64, 0, core::ptr::null_mut())?;
            Ok(sa)
        };
        let bs = if rs != 0 { sel(u2p(rs))? } else { 1.0 };
        if bs <= 0.0 {
            return Ok(());
        }
        let (mut uc, mut cls) = (ptr::null_mut(), ptr::null_mut());
        let ti = pg_leaf::type_layout(cl_ty as u32)?;
        let nrgs = list_length(rgs.cast());
        for i in 0..nrgs as i64 {
            let r = u2p(list_ptr(rgs.cast(), i));
            if read::const_type(r as u64) != rn_ty {
                return Ok(());
            }
            let tc = pg_leaf::type_cache(rn_ty, 0x800)?;
            if tc.element_type != cl_ty {
                return Ok(());
            }
            let rd = pg_leaf::range_bounds(rn_ty, read::const_value(r as u64))?;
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
                let vcp = pg_leaf::ast_copy(na)?;
                let bv = if sd == 0 { rd.lo } else { rd.hi };
                let clause = range_clause(vcp, eo, cl_ty, cl_co, cl_tm as i64, bv, &ti)?;
                cd = pg_leaf::append(cd, clause)?;
            }
            cls = pg_leaf::append(cls, cd)?;
            let arm = if !cd.is_null() {
                pg_leaf::ast_make_and(cd)?
            } else {
                pg_leaf::bool_const(1, 0)?
            };
            uc = pg_leaf::append(uc, arm)?;
        }
        let mut tg = -1.0f64;
        if rs != 0 && !uc.is_null() {
            let orc = pg_leaf::ast_make_or(uc)?;
            let l1 = pg_leaf::list1(orc)?;
            if pg_leaf::ast_implied(l1, u2p(rs), 0)? != 0 {
                let r0 = if list_length(u2p(rs).cast()) == 1 {
                    u2p(list_ptr(u2p(rs).cast(), 0))
                } else {
                    ptr::null_mut()
                };
                let r0_or = if !r0.is_null() {
                    u2p(fd_get(r0, FD_RESTRICTINFO_ORCLAUSE))
                } else {
                    ptr::null_mut()
                };
                let mut sm = !r0_or.is_null();
                if sm {
                    let _ = pg_leaf::ast_fix_ops(orc)?;
                    sm = pg_leaf::ast_equal(u2p(fd_get(r0, FD_RESTRICTINFO_CLAUSE)), orc)? != 0;
                    if sm {
                        let arms = u2p(fd_get(r0_or, FD_BOOLEXPR_ARGS));
                        for j in 0..list_length(arms.cast()) as i64 {
                            if pg_leaf::ast_is_and(u2p(list_ptr(arms.cast(), j))) == 0 {
                                sm = false;
                            }
                        }
                    }
                }
                let ov = sel(if sm { u2p(rs) } else { l1 })?;
                if ov > 0.0 {
                    let mut al = 0.0f64;
                    if sm {
                        let arms = u2p(fd_get(r0_or, FD_BOOLEXPR_ARGS));
                        for j in 0..list_length(arms.cast()) as i64 {
                            al +=
                                sel(u2p(fd_get(u2p(list_ptr(arms.cast(), j)), FD_BOOLEXPR_ARGS)))?;
                        }
                    } else {
                        for j in 0..list_length(cls.cast()) as i64 {
                            al += sel(u2p(list_ptr(cls.cast(), j)))?;
                        }
                    }
                    tg = (al / ov).max(1.0);
                }
            }
        }
        if tg < 0.0 {
            tg = 0.0;
            for j in 0..list_length(cls.cast()) as i64 {
                let cd = u2p(list_ptr(cls.cast(), j));
                let cp = pg_leaf::copy_list(u2p(rs))?;
                let cat = pg_leaf::concat(cp, cd)?;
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
    pub(crate) relation: *mut c_void,
    pub(crate) nulls: u64,
    pub(crate) flags: u64,
    pub(crate) column: u64,
}
impl RangeStats {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut ap = SiftApArgs::default();

        pack!(ap, p = [a.relation], u[2] = [a.flags, a.column]);
        let r = op_d(4, 4, ap)?;
        *a = Self {
            nulls: r.u[0],
            flags: r.u[1],
            min: r.i[0],
            max: r.i[1],
            ..Default::default()
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct RangeBound {
    pub(crate) low: i64,
    pub(crate) high: i64,
    pub(crate) constant: *mut c_void,
    pub(crate) valid: u64,
    pub(crate) type_id: u64,
}
impl RangeBound {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let (r, ft) = (a.constant, a.type_id);
        read_fields!(
            r,
            rty = FD_CONST_CONSTTYPE,
            rnl = FD_CONST_CONSTISNULL,
            rv = FD_CONST_CONSTVALUE
        );
        let tc = pg_leaf::type_cache(rty, 0x800)?;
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
        let rd = pg_leaf::range_bounds(rty, rv)?;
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
    pub(crate) root: *mut c_void,
    pub(crate) clause: *mut c_void,
    pub(crate) merge: *mut c_void,
}
impl MergeClause {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rt, cl, mg] = [a.root, a.clause, a.merge];
        read_fields!(
            cl,
            vt = FD_VAR_VARTYPE,
            vm = FD_VAR_VARTYPMOD,
            vc = FD_VAR_VARCOLLID
        );
        let (ge, le) = (elem_op(vt as u32, 4)?, elem_op(vt as u32, 2)?);
        if ge == 0 || le == 0 {
            a.root = ptr::null_mut();
            return Ok(());
        }
        let ti = pg_leaf::type_layout(vt as u32)?;
        let mut uc = ptr::null_mut();
        for i in 0..a.count as usize {
            // SAFETY: `mg` is `const SiftStarRange[a.count]` (`{ i64 lo, hi }`).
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
                let vcp = pg_leaf::ast_copy(cl)?;
                let clause = range_clause(vcp, opno, vt, vc, vm as i64, d, &ti)?;
                cd = pg_leaf::append(cd, clause)?;
            }
            let arm = if cd.is_null() {
                pg_leaf::bool_const(1, 0)?
            } else if list_length(cd.cast()) == 1 {
                u2p(list_ptr(cd.cast(), 0))
            } else {
                pg_leaf::ast_make_and(cd)?
            };
            uc = pg_leaf::append(uc, arm)?;
        }
        let mut rf = ptr::null_mut();
        if !uc.is_null() {
            let top = if list_length(uc.cast()) == 1 {
                u2p(list_ptr(uc.cast(), 0))
            } else {
                pg_leaf::ast_make_or(uc)?
            };
            let im = pg_leaf::ast_ands_implicit(top)?;
            for j in 0..list_length(im.cast()) as i64 {
                let sr = pg_leaf::restrict_info(rt, u2p(list_ptr(im.cast(), j)))?;
                rf = pg_leaf::append(rf, sr)?;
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
    pub(crate) root: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) metadata: *mut sift_abi::HostIndexOptInfo,
    pub(crate) details: *mut c_void,
    pub(crate) view: *mut c_void,
    pub(crate) valid: u64,
    pub(crate) flags: u64,
}
impl RangeIndex {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [rt, rl, ix, xd, vw] = [a.root, a.relation, a.metadata.cast(), a.details, a.view];
        let la = if !ix.is_null() && a.cost > 1.0 {
            invoke::call!(sift_agg_lead_heap_att, i16_ptr, p2u(ix))? as i64
        } else {
            0
        };
        a.valid = 0;
        if la <= 0 || vw.is_null() {
            return Ok(());
        }
        read_fields!(
            vw,
            nsamp = FD_SIFTCARDSTATSVIEW_N_SAMPLE,
            tgran = FD_SIFTCARDSTATSVIEW_TOTAL_GRANULES,
            vw_ncols = FD_SIFTCARDSTATSVIEW_NCOLS
        );
        if nsamp == 0 && tgran == 0 {
            return Ok(());
        }
        let [ix_nc, ix_ik] = fd_batch(ix, [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS]);
        let [rl_id, rl_eci] = fd_batch(rl, [FD_RELOPTINFO_RELID, FD_RELOPTINFO_ECLASS_INDEXES]);
        read_fields!(
            rt,
            ecs = FD_PLANNERINFO_EQ_CLASSES,
            sras = FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
            srtes = FD_PLANNERINFO_SIMPLE_RTE_ARRAY,
            srels = FD_PLANNERINFO_SIMPLE_REL_ARRAY
        );
        let nk = fd_get(xd, FD_SIFTAGGXDIM_NKEYS) as i64;
        for k in 0..nk {
            let fsrc = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FSRC), 4, k as u64, false, 0);
            let kx = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_KX), 4, k as u64, false, 1) as i64;
            let fatt = arr_rw(fd_addr(xd, FD_SIFTAGGXDIM_FATT), 4, k as u64, false, 1) as i64;
            if fsrc != 0
                || kx != 0
                || fatt <= 0
                || fatt > ix_nc as i64
                || arr_rw(u2p(ix_ik), 4, (fatt - 1) as u64, false, 1) as i64 != la
            {
                continue;
            }
            let lf =
                invoke::call!(sift_agg_card_leaf, int_ptr_int, p2u(ix), (fatt - 1) as u64)? as i64;
            if lf < 0 || lf as u64 >= vw_ncols {
                continue;
            }
            let mut eci = -1i64;
            loop {
                eci = crate::plan::host::client::bitmap(u2p(rl_eci).cast()).next((eci) as i32)
                    as u64 as i64;
                if eci < 0 {
                    break;
                }
                let ec = u2p(list_ptr(u2p(ecs).cast(), eci));
                let ms = u2p(fd_get(ec, FD_EQUIVALENCECLASS_EC_MEMBERS));
                let nm = list_length(ms.cast()) as i64;
                let mut hc = false;
                for j in 0..nm {
                    let em = u2p(list_ptr(ms.cast(), j));
                    let (_, vt, _, _, v) =
                        node_tags(u2p(fd_get(em, FD_EQUIVALENCEMEMBER_EM_EXPR)), true);
                    if vt == 6
                        && read::var_levelsup(v as u64) == 0
                        && read::var_no(v as u64) == rl_id
                        && read::var_attno(v as u64) as i64 == la
                    {
                        hc = true;
                    }
                }
                if !hc {
                    continue;
                }
                for j in 0..nm {
                    let em = u2p(list_ptr(ms.cast(), j));
                    let (_, vt, _, _, ot) =
                        node_tags(u2p(fd_get(em, FD_EQUIVALENCEMEMBER_EM_EXPR)), true);
                    if vt != 6 || read::var_levelsup(ot as u64) != 0 {
                        continue;
                    }
                    let [ono, oatt] = fd_batch(ot, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
                    if ono == rl_id || ono == 0 || ono as i64 >= sras as i64 {
                        continue;
                    }
                    let ore = u2p(arr_rw(u2p(srtes), 8, ono, false, 0));
                    let (mut qs, mut qr, mut qa) = (ptr::null_mut(), ono, oatt);
                    if !ore.is_null() {
                        let ork = read::rte_kind(ore as u64);
                        if ork == 0 {
                            let orel = u2p(arr_rw(u2p(srels), 8, ono, false, 0));
                            if !orel.is_null() {
                                qs = u2p(fd_get(orel, FD_RELOPTINFO_BASERESTRICTINFO));
                            }
                        } else if ork == 6 {
                            let bd = u2p(invoke::call!(
                                sift_agg_cte_root,
                                ptr_ptr_ptr,
                                p2u(rt),
                                p2u(ore)
                            )?);
                            if !bd.is_null() {
                                let bq = u2p(read::planner_parse(bd as u64));
                                let [bjt, btl] =
                                    fd_batch(bq, [FD_QUERY_JOINTREE, FD_QUERY_TARGETLIST]);
                                let bq_q = if bjt != 0 {
                                    u2p(fd_get(u2p(bjt), FD_FROMEXPR_QUALS))
                                } else {
                                    ptr::null_mut()
                                };
                                if !bq_q.is_null()
                                    && (oatt as i64) >= 1
                                    && (oatt as i64) <= list_length(u2p(btl).cast()) as i64
                                {
                                    let te = u2p(crate::plan::host::client::list_ptr(
                                        u2p(btl).cast(),
                                        oatt as i64 - 1,
                                    ));
                                    let (_, ct, _, _, cv) =
                                        node_tags(u2p(read::tle_expr(te as u64)), true);
                                    if ct == 6 && read::var_levelsup(cv as u64) == 0 {
                                        qr = read::var_no(cv as u64);
                                        qa = read::var_attno(cv as u64);
                                        qs = if node_tags(bq_q, false).1 == 20 {
                                            bq_q
                                        } else {
                                            pg_leaf::list1(bq_q)?
                                        };
                                    }
                                }
                            }
                        }
                    }
                    let (mut hl, mut hh, mut lo, mut hi) = (false, false, 0i64, 0i64);
                    for qi in 0..list_length(qs.cast()) as i64 {
                        let nd = u2p(list_ptr(qs.cast(), qi));
                        let cl = if node_tags(nd, false).1 == 42 {
                            u2p(fd_get(nd, FD_RESTRICTINFO_CLAUSE))
                        } else {
                            nd
                        };
                        let arms = if node_tags(cl, false).1 == 12
                            && fd_get(cl, FD_BOOLEXPR_BOOLOP) == 0
                        {
                            u2p(fd_get(cl, FD_BOOLEXPR_ARGS))
                        } else {
                            pg_leaf::list1(cl)?
                        };
                        for ai in 0..list_length(arms.cast()) as i64 {
                            let am = u2p(list_ptr(arms.cast(), ai));
                            if node_tags(am, false).1 != 9 {
                                continue;
                            }
                            let [oargs, mut on] = fd_batch(am, [FD_OPEXPR_ARGS, FD_OPEXPR_OPNO]);
                            if list_length(u2p(oargs).cast()) != 2 {
                                continue;
                            }
                            let (a0, a1) = (
                                u2p(list_ptr(u2p(oargs).cast(), 0)),
                                u2p(list_ptr(u2p(oargs).cast(), 1)),
                            );
                            let (_, mut vt, _, _, mut v) = node_tags(a0, true);
                            let mut kn = a1;
                            if vt != 6
                                || read::var_levelsup(v as u64) != 0
                                || read::var_no(v as u64) != qr
                                || read::var_attno(v as u64) != qa
                            {
                                let (_, vt2, _, _, v2) = node_tags(a1, true);
                                vt = vt2;
                                v = v2;
                                kn = a0;
                                let oa = pg_leaf::operator_info(on)?;
                                on = oa.commutator;
                            }
                            let (_, kt, _, _, kc) = node_tags(kn, true);
                            if vt != 6
                                || read::var_levelsup(v as u64) != 0
                                || read::var_no(v as u64) != qr
                                || read::var_attno(v as u64) != qa
                                || kt != 7
                                || read::const_isnull(kc as u64) != 0
                                || on == 0
                            {
                                continue;
                            }
                            let [kty, kval] =
                                fd_batch(kc, [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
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
                            let vty = read::var_type(v as u64) as u32;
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
    var: *mut c_void,
    op: u64,
    ty: u64,
    coll: u64,
    typmod: i64,
    value: u64,
    info: &pg_leaf::ApTypeLayout,
) -> Result<*mut c_void, SiftError> {
    let bound = pg_leaf::make_const(ty, typmod, coll, info.len, value, 0, info.byval)?;
    pg_leaf::make_op(op, 16, 0, var, bound, 0, coll, 0)
}
