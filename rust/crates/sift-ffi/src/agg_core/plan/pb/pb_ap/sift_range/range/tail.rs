#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn op_range_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        2 => {
            let [rt, rl, ri] = [a.p[0], a.p[1], a.p[2]];
            let [cl, ns] = fd_batch(ri, [FD_RESTRICTINFO_CLAUSE, FD_RESTRICTINFO_NORM_SELEC]);
            if f64::from_bits(ns) >= 0.0 || node_tags(u2p(cl), false).1 != 9 {
                return Ok(());
            }
            let [args, fnid] = fd_batch(u2p(cl), [FD_OPEXPR_ARGS, FD_OPEXPR_OPFUNCID]);
            // F_ELEM_CONTAINED_BY_RANGE == 3860, F_RANGE_CONTAINS_ELEM == 3858
            if list_q(0, u2p(args), 0, ptr::null_mut(), 0) != 2 || (fnid != 3860 && fnid != 3858) {
                return Ok(());
            }
            let na = u2p(list_q(
                1,
                u2p(args),
                i64::from(fnid == 3858),
                ptr::null_mut(),
                0,
            ));
            let nb = u2p(list_q(
                1,
                u2p(args),
                i64::from(fnid != 3858),
                ptr::null_mut(),
                0,
            ));
            if node_tags(na, false).1 != 6 || node_tags(nb, false).1 != 6 {
                return Ok(());
            }
            let [relid, rs] = fd_batch(rl, [FD_RELOPTINFO_RELID, FD_RELOPTINFO_BASERESTRICTINFO]);
            let [cl_no, cl_att, cl_lvl, cl_ty, cl_tm, cl_co] = fd_batch(
                na,
                [
                    FD_VAR_VARNO,
                    FD_VAR_VARATTNO,
                    FD_VAR_VARLEVELSUP,
                    FD_VAR_VARTYPE,
                    FD_VAR_VARTYPMOD,
                    FD_VAR_VARCOLLID,
                ],
            );
            let [rn_no, rn_att, rn_lvl, rn_ty] = fd_batch(
                nb,
                [
                    FD_VAR_VARNO,
                    FD_VAR_VARATTNO,
                    FD_VAR_VARLEVELSUP,
                    FD_VAR_VARTYPE,
                ],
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
            let mut rta = SiftApArgs::default();
            rta.u[0] = 3;
            rta.p[0] = rt;
            rta.u[1] = rn_no;
            ap_op(201, &mut rta)?;
            let mut rgs: *mut c_void = ptr::null_mut();
            if tfn(
                221,
                sift_agg_range_join_list_vals as *mut c_void,
                &[
                    p2u(rt),
                    p2u(rta.p[0]),
                    rn_att,
                    0,
                    p2u((&mut rgs as *mut *mut c_void).cast()),
                ],
            )? == 0
                || rgs.is_null()
            {
                return Ok(());
            }
            let sel = |l: *mut c_void| -> Result<f64, SiftError> {
                let mut sa = SiftApArgs::default();
                sa.u[0] = 0;
                sa.p[0] = rt;
                sa.p[1] = l;
                sa.i[0] = relid as i64;
                ap_op(105, &mut sa)?;
                Ok(sa.d[0])
            };
            let bs = if rs != 0 { sel(u2p(rs))? } else { 1.0 };
            if bs <= 0.0 {
                return Ok(());
            }
            let (mut uc, mut cls) = (ptr::null_mut(), ptr::null_mut());
            let mut ti = SiftApArgs::default();
            ti.u[0] = 0;
            ti.u[1] = cl_ty;
            ap_op(101, &mut ti)?;
            let nrgs = list_q(0, rgs, 0, ptr::null_mut(), 0);
            for i in 0..nrgs as i64 {
                let r = u2p(list_q(1, rgs, i, ptr::null_mut(), 0));
                if fd_get(r, FD_CONST_CONSTTYPE) != rn_ty {
                    return Ok(());
                }
                let mut tc = SiftApArgs::default();
                tc.u[0] = 1;
                tc.u[1] = rn_ty;
                tc.i[0] = 0x800;
                ap_op(103, &mut tc)?;
                if tc.u[6] != cl_ty {
                    return Ok(());
                }
                let mut rd = SiftApArgs::default();
                rd.u[0] = 2;
                rd.u[1] = rn_ty;
                rd.u[2] = fd_get(r, FD_CONST_CONSTVALUE);
                ap_op(108, &mut rd)?;
                if (rd.u[0] & 1) != 0 {
                    continue;
                }
                let mut cd = ptr::null_mut();
                for sd in 0..2 {
                    let inf = (rd.u[0] & (if sd == 0 { 2 } else { 8 })) != 0;
                    let inc = (rd.u[0] & (if sd == 0 { 4 } else { 16 })) != 0;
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
                    let vcp = ast_op(20, na, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    let bv = if sd == 0 { rd.u[1] } else { rd.u[2] };
                    let mut mc = SiftApArgs::default();
                    mc.u[0] = 2;
                    mc.u[1] = cl_ty;
                    mc.u[2] = cl_co;
                    mc.u[3] = bv;
                    mc.u[5] = ti.u[0];
                    mc.i[0] = cl_tm as i64;
                    mc.i[1] = ti.i[0];
                    let bc = make_node_op(&mut mc)?;
                    let mut oc = SiftApArgs::default();
                    oc.u[0] = 3;
                    oc.u[1] = eo;
                    oc.u[2] = 16;
                    oc.u[4] = cl_co;
                    oc.p[0] = vcp;
                    oc.p[1] = bc;
                    let cl_n = make_node_op(&mut oc)?;
                    cd = list_op(0, cd, cl_n, 0, 0)?.p[0];
                }
                cls = list_op(0, cls, cd, 0, 0)?.p[0];
                let arm = if !cd.is_null() {
                    ast_op(25, cd, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                } else {
                    let mut bc = SiftApArgs::default();
                    bc.u[0] = 5;
                    bc.u[1] = 1;
                    make_node_op(&mut bc)?
                };
                uc = list_op(0, uc, arm, 0, 0)?.p[0];
            }
            let mut tg = -1.0f64;
            if rs != 0 && !uc.is_null() {
                let orc = ast_op(26, uc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                let l1 = list_op(5, orc, ptr::null_mut(), 0, 0)?.p[0];
                if ast_op(16, l1, u2p(rs), ptr::null_mut(), 0, 0, 0, 0)?.u[0] != 0 {
                    let r0 = if list_q(0, u2p(rs), 0, ptr::null_mut(), 0) == 1 {
                        u2p(list_q(1, u2p(rs), 0, ptr::null_mut(), 0))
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
                        let _ = ast_op(31, orc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?;
                        sm = ast_op(
                            0,
                            u2p(fd_get(r0, FD_RESTRICTINFO_CLAUSE)),
                            orc,
                            ptr::null_mut(),
                            0,
                            0,
                            0,
                            0,
                        )?
                        .u[0]
                            != 0;
                        if sm {
                            let arms = u2p(fd_get(r0_or, FD_BOOLEXPR_ARGS));
                            for j in 0..list_q(0, arms, 0, ptr::null_mut(), 0) as i64 {
                                if ast_op(
                                    1,
                                    u2p(list_q(1, arms, j, ptr::null_mut(), 0)),
                                    ptr::null_mut(),
                                    ptr::null_mut(),
                                    0,
                                    0,
                                    0,
                                    0,
                                )?
                                .u[0]
                                    == 0
                                {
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
                            for j in 0..list_q(0, arms, 0, ptr::null_mut(), 0) as i64 {
                                al += sel(u2p(fd_get(
                                    u2p(list_q(1, arms, j, ptr::null_mut(), 0)),
                                    FD_BOOLEXPR_ARGS,
                                )))?;
                            }
                        } else {
                            for j in 0..list_q(0, cls, 0, ptr::null_mut(), 0) as i64 {
                                al += sel(u2p(list_q(1, cls, j, ptr::null_mut(), 0)))?;
                            }
                        }
                        tg = (al / ov).max(1.0);
                    }
                }
            }
            if tg < 0.0 {
                tg = 0.0;
                for j in 0..list_q(0, cls, 0, ptr::null_mut(), 0) as i64 {
                    let cd = u2p(list_q(1, cls, j, ptr::null_mut(), 0));
                    let cp = list_op(12, u2p(rs), ptr::null_mut(), 0, 0)?.p[0];
                    let cat = list_op(15, cp, cd, 0, 0)?.p[0];
                    tg += (sel(cat)? / bs).min(1.0);
                }
            }
            let ns_val = (tg / nrgs as f64).max(0.0).to_bits();
            fd_set(ri, FD_RESTRICTINFO_NORM_SELEC, ns_val);
            fd_set(ri, FD_RESTRICTINFO_OUTER_SELEC, ns_val);
        }
        3 => {
            ap.p[0] = a.p[0];
            ap.u[2] = a.u[1];
            ap.u[3] = a.u[2];
            let r = op_d(4, 4, ap)?;
            *a = SiftPbLeafArgs {
                u: [r.u[0], r.u[1], 0, 0, 0, 0, 0, 0],
                i: [r.i[0], r.i[1], 0, 0],
                ..Default::default()
            };
        }
        4 => {
            let (r, ft) = (a.p[0], a.u[1]);
            let [rty, rnl, rv] = fd_batch(
                r,
                [
                    FD_CONST_CONSTTYPE,
                    FD_CONST_CONSTISNULL,
                    FD_CONST_CONSTVALUE,
                ],
            );
            let mut tc = SiftApArgs::default();
            tc.u[0] = 1;
            tc.u[1] = rty;
            tc.i[0] = 0x800;
            ap_op(103, &mut tc)?;
            if tc.u[6] != ft {
                a.u[0] = 0;
                return Ok(());
            }
            if rnl != 0 {
                *a = SiftPbLeafArgs {
                    u: [1, 1, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                return Ok(());
            }
            let mut rd = SiftApArgs::default();
            rd.u[0] = 2;
            rd.u[1] = rty;
            rd.u[2] = rv;
            ap_op(108, &mut rd)?;
            if (rd.u[0] & 1) != 0 {
                *a = SiftPbLeafArgs {
                    u: [1, 1, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                return Ok(());
            }
            let (li, linc, hi_inf, hinc) = (
                (rd.u[0] & 2) != 0,
                (rd.u[0] & 4) != 0,
                (rd.u[0] & 8) != 0,
                (rd.u[0] & 16) != 0,
            );
            let mut lv = if li { i64::MIN } else { rd.u[1] as i64 };
            let mut hv = if hi_inf { i64::MAX } else { rd.u[2] as i64 };
            if (!li && !linc && lv == i64::MAX) || (!hi_inf && !hinc && hv == i64::MIN) {
                *a = SiftPbLeafArgs {
                    u: [1, 1, 0, 0, 0, 0, 0, 0],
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
            *a = SiftPbLeafArgs {
                u: [1, u64::from(lv > hv), 0, 0, 0, 0, 0, 0],
                i: [lv, hv, 0, 0],
                ..Default::default()
            };
        }
        6 => {
            let [rt, cl, mg] = [a.p[0], a.p[1], a.p[2]];
            let [vt, vm, vc] = fd_batch(cl, [FD_VAR_VARTYPE, FD_VAR_VARTYPMOD, FD_VAR_VARCOLLID]);
            let (ge, le) = (elem_op(vt as u32, 4)?, elem_op(vt as u32, 2)?);
            if ge == 0 || le == 0 {
                a.p[0] = ptr::null_mut();
                return Ok(());
            }
            let mut ti = SiftApArgs::default();
            ti.u[0] = 0;
            ti.u[1] = vt;
            ap_op(101, &mut ti)?;
            let mut uc = ptr::null_mut();
            for i in 0..a.i[0] as usize {
                // SAFETY: `mg` is `const SiftStarRange[a.i[0]]` (`{ i64 lo, hi }`).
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
                    let vcp = ast_op(20, cl, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    let mut mc = SiftApArgs::default();
                    mc.u[0] = 2;
                    mc.u[1] = vt;
                    mc.u[2] = vc;
                    mc.u[3] = d;
                    mc.u[5] = ti.u[0];
                    mc.i[0] = vm as i64;
                    mc.i[1] = ti.i[0];
                    let cc = make_node_op(&mut mc)?;
                    let mut oc = SiftApArgs::default();
                    oc.u[0] = 3;
                    oc.u[1] = opno;
                    oc.u[2] = 16;
                    oc.u[4] = vc;
                    oc.p[0] = vcp;
                    oc.p[1] = cc;
                    cd = list_op(0, cd, make_node_op(&mut oc)?, 0, 0)?.p[0];
                }
                let arm = if cd.is_null() {
                    let mut bc = SiftApArgs::default();
                    bc.u[0] = 5;
                    bc.u[1] = 1;
                    make_node_op(&mut bc)?
                } else if list_q(0, cd, 0, ptr::null_mut(), 0) == 1 {
                    u2p(list_q(1, cd, 0, ptr::null_mut(), 0))
                } else {
                    ast_op(25, cd, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                };
                uc = list_op(0, uc, arm, 0, 0)?.p[0];
            }
            let mut rf = ptr::null_mut();
            if !uc.is_null() {
                let top = if list_q(0, uc, 0, ptr::null_mut(), 0) == 1 {
                    u2p(list_q(1, uc, 0, ptr::null_mut(), 0))
                } else {
                    ast_op(26, uc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
                };
                let im = ast_op(23, top, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                for j in 0..list_q(0, im, 0, ptr::null_mut(), 0) as i64 {
                    let mut sr = SiftApArgs::default();
                    sr.u[0] = 30;
                    sr.p[0] = rt;
                    sr.p[1] = u2p(list_q(1, im, j, ptr::null_mut(), 0));
                    ap_op(200, &mut sr)?;
                    rf = list_op(0, rf, sr.p[0], 0, 0)?.p[0];
                }
            }
            a.p[0] = rf;
        }
        9 => {
            let [rt, rl, ix, xd, vw] = [a.p[0], a.p[1], a.p[2], a.p[3], a.p[4]];
            let la = if !ix.is_null() && a.d[0] > 1.0 {
                tfn(152, sift_agg_lead_heap_att as *mut c_void, &[p2u(ix)])? as i64
            } else {
                0
            };
            a.u[0] = 0;
            if la <= 0 || vw.is_null() {
                return Ok(());
            }
            let [nsamp, tgran, vw_ncols] = fd_batch(
                vw,
                [
                    FD_SIFTCARDSTATSVIEW_N_SAMPLE,
                    FD_SIFTCARDSTATSVIEW_TOTAL_GRANULES,
                    FD_SIFTCARDSTATSVIEW_NCOLS,
                ],
            );
            if nsamp == 0 && tgran == 0 {
                return Ok(());
            }
            let [ix_nc, ix_ik] =
                fd_batch(ix, [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS]);
            let [rl_id, rl_eci] = fd_batch(rl, [FD_RELOPTINFO_RELID, FD_RELOPTINFO_ECLASS_INDEXES]);
            let [ecs, sras, srtes, srels] = fd_batch(
                rt,
                [
                    FD_PLANNERINFO_EQ_CLASSES,
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                    FD_PLANNERINFO_SIMPLE_RTE_ARRAY,
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY,
                ],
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
                let lf = tfn(
                    57,
                    sift_agg_card_leaf as *mut c_void,
                    &[p2u(ix), (fatt - 1) as u64],
                )? as i64;
                if lf < 0 || lf as u64 >= vw_ncols {
                    continue;
                }
                let mut eci = -1i64;
                loop {
                    eci = bms_q(3, u2p(rl_eci), ptr::null(), eci) as i64;
                    if eci < 0 {
                        break;
                    }
                    let ec = u2p(list_q(1, u2p(ecs), eci, ptr::null_mut(), 0));
                    let ms = u2p(fd_get(ec, FD_EQUIVALENCECLASS_EC_MEMBERS));
                    let nm = list_q(0, ms, 0, ptr::null_mut(), 0) as i64;
                    let mut hc = false;
                    for j in 0..nm {
                        let em = u2p(list_q(1, ms, j, ptr::null_mut(), 0));
                        let (_, vt, _, _, v) =
                            node_tags(u2p(fd_get(em, FD_EQUIVALENCEMEMBER_EM_EXPR)), true);
                        if vt == 6
                            && fd_get(v, FD_VAR_VARLEVELSUP) == 0
                            && fd_get(v, FD_VAR_VARNO) == rl_id
                            && fd_get(v, FD_VAR_VARATTNO) as i64 == la
                        {
                            hc = true;
                        }
                    }
                    if !hc {
                        continue;
                    }
                    for j in 0..nm {
                        let em = u2p(list_q(1, ms, j, ptr::null_mut(), 0));
                        let (_, vt, _, _, ot) =
                            node_tags(u2p(fd_get(em, FD_EQUIVALENCEMEMBER_EM_EXPR)), true);
                        if vt != 6 || fd_get(ot, FD_VAR_VARLEVELSUP) != 0 {
                            continue;
                        }
                        let [ono, oatt] = fd_batch(ot, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
                        if ono == rl_id || ono == 0 || ono as i64 >= sras as i64 {
                            continue;
                        }
                        let ore = u2p(arr_rw(u2p(srtes), 8, ono, false, 0));
                        let (mut qs, mut qr, mut qa) = (ptr::null_mut(), ono, oatt);
                        if !ore.is_null() {
                            let ork = fd_get(ore, FD_RANGETBLENTRY_RTEKIND);
                            if ork == 0 {
                                let orel = u2p(arr_rw(u2p(srels), 8, ono, false, 0));
                                if !orel.is_null() {
                                    qs = u2p(fd_get(orel, FD_RELOPTINFO_BASERESTRICTINFO));
                                }
                            } else if ork == 6 {
                                let bd = u2p(tfn(
                                    22,
                                    sift_agg_cte_root as *mut c_void,
                                    &[p2u(rt), p2u(ore)],
                                )?);
                                if !bd.is_null() {
                                    let bq = u2p(fd_get(bd, FD_PLANNERINFO_PARSE));
                                    let [bjt, btl] =
                                        fd_batch(bq, [FD_QUERY_JOINTREE, FD_QUERY_TARGETLIST]);
                                    let bq_q = if bjt != 0 {
                                        u2p(fd_get(u2p(bjt), FD_FROMEXPR_QUALS))
                                    } else {
                                        ptr::null_mut()
                                    };
                                    if !bq_q.is_null()
                                        && (oatt as i64) >= 1
                                        && (oatt as i64)
                                            <= list_q(0, u2p(btl), 0, ptr::null_mut(), 0) as i64
                                    {
                                        let te = u2p(list_q(
                                            1,
                                            u2p(btl),
                                            oatt as i64 - 1,
                                            ptr::null_mut(),
                                            0,
                                        ));
                                        let (_, ct, _, _, cv) =
                                            node_tags(u2p(fd_get(te, FD_TARGETENTRY_EXPR)), true);
                                        if ct == 6 && fd_get(cv, FD_VAR_VARLEVELSUP) == 0 {
                                            qr = fd_get(cv, FD_VAR_VARNO);
                                            qa = fd_get(cv, FD_VAR_VARATTNO);
                                            qs = if node_tags(bq_q, false).1 == 20 {
                                                bq_q
                                            } else {
                                                list_op(5, bq_q, ptr::null_mut(), 0, 0)?.p[0]
                                            };
                                        }
                                    }
                                }
                            }
                        }
                        let (mut hl, mut hh, mut lo, mut hi) = (false, false, 0i64, 0i64);
                        for qi in 0..list_q(0, qs, 0, ptr::null_mut(), 0) as i64 {
                            let nd = u2p(list_q(1, qs, qi, ptr::null_mut(), 0));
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
                                list_op(5, cl, ptr::null_mut(), 0, 0)?.p[0]
                            };
                            for ai in 0..list_q(0, arms, 0, ptr::null_mut(), 0) as i64 {
                                let am = u2p(list_q(1, arms, ai, ptr::null_mut(), 0));
                                if node_tags(am, false).1 != 9 {
                                    continue;
                                }
                                let [oargs, mut on] =
                                    fd_batch(am, [FD_OPEXPR_ARGS, FD_OPEXPR_OPNO]);
                                if list_q(0, u2p(oargs), 0, ptr::null_mut(), 0) != 2 {
                                    continue;
                                }
                                let (a0, a1) = (
                                    u2p(list_q(1, u2p(oargs), 0, ptr::null_mut(), 0)),
                                    u2p(list_q(1, u2p(oargs), 1, ptr::null_mut(), 0)),
                                );
                                let (_, mut vt, _, _, mut v) = node_tags(a0, true);
                                let mut kn = a1;
                                if vt != 6
                                    || fd_get(v, FD_VAR_VARLEVELSUP) != 0
                                    || fd_get(v, FD_VAR_VARNO) != qr
                                    || fd_get(v, FD_VAR_VARATTNO) != qa
                                {
                                    let (_, vt2, _, _, v2) = node_tags(a1, true);
                                    vt = vt2;
                                    v = v2;
                                    kn = a0;
                                    let mut oa = SiftApArgs::default();
                                    oa.u[0] = 4;
                                    oa.u[1] = on;
                                    ap_op(102, &mut oa)?;
                                    on = oa.u[2];
                                }
                                let (_, kt, _, _, kc) = node_tags(kn, true);
                                if vt != 6
                                    || fd_get(v, FD_VAR_VARLEVELSUP) != 0
                                    || fd_get(v, FD_VAR_VARNO) != qr
                                    || fd_get(v, FD_VAR_VARATTNO) != qa
                                    || kt != 7
                                    || fd_get(kc, FD_CONST_CONSTISNULL) != 0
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
                                let vty = fd_get(v, FD_VAR_VARTYPE) as u32;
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
                            *a = SiftPbLeafArgs {
                                u: [1, lf as u64, 0, 0, 0, 0, 0, 0],
                                i: [fl, fh, 0, 0],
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
                                let v = (ov + (1.0 - ov) * rs).max(1.0 / a.d[0].max(1.0)).min(1.0);
                                *a = SiftPbLeafArgs {
                                    u: [2, 0, 0, 0, 0, 0, 0, 0],
                                    d: [v, 0.0, 0.0, 0.0, 0.0, 0.0],
                                    ..Default::default()
                                };
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}
