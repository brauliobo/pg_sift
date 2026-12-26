#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn op_jstar_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        10 => {
            let [rt, p, dr] = [a.p[0], a.p[1], a.p[2]];
            let nb = a.u[1] != 0;
            let pt = node_tags(p, false).3;
            let wi = u2p(tfn(
                21,
                sift_agg_join_whole_input as *mut c_void,
                &[p2u(p)],
            )?);
            if tfn(0, sift_agg_join_is_sip_path as *mut c_void, &[p2u(p)])? != 0 {
                a.u[0] = 0;
            } else if !wi.is_null() {
                let blk = tfn(
                    2,
                    sift_agg_join_whole_input_block as *mut c_void,
                    &[p2u(rt), p2u(p), u64::from(nb)],
                )?;
                *a = SiftPbLeafArgs {
                    p: [
                        wi,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [2, blk, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else if tfn(0, sift_agg_join_scan_path as *mut c_void, &[p2u(p)])? != 0 {
                let pr = crate::agg_plan_ffi::ap_inlines::sift_agg_join_rels_of(p)?;
                a.u[0] = u64::from(
                    bms_q(6, pr, dr, 0) != 0
                        && (!nb
                            || tfn(
                                1,
                                sift_agg_join_subquery_blocking as *mut c_void,
                                &[p2u(rt), p2u(p)],
                            )? != 0),
                );
            } else if pt == 11 {
                let [ou, inn, jri] = fd_batch(
                    p,
                    [
                        FD_JOINPATH_OUTERJOINPATH,
                        FD_JOINPATH_INNERJOINPATH,
                        FD_JOINPATH_JOINRESTRICTINFO,
                    ],
                );
                let blk = nb
                    || tfn(
                        3,
                        sift_agg_join_path_raises as *mut c_void,
                        &[p2u(rt), inn, jri],
                    )? != 0;
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(ou),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [2, u64::from(blk), 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else if pt == 13 {
                let [ou, inn, jri, jt] = fd_batch(
                    p,
                    [
                        FD_JOINPATH_OUTERJOINPATH,
                        FD_JOINPATH_INNERJOINPATH,
                        FD_JOINPATH_JOINRESTRICTINFO,
                        FD_JOINPATH_JOINTYPE,
                    ],
                );
                if !crate::agg_plan_ffi::ap_inlines::sift_agg_join_hash_outer_first(p) {
                    *a = SiftPbLeafArgs {
                        p: [
                            u2p(inn),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [2, 0, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                } else {
                    let blk = !crate::agg_plan_ffi::ap_inlines::sift_agg_join_keeps_side(jt, true)
                        || nb
                        || tfn(
                            3,
                            sift_agg_join_path_raises as *mut c_void,
                            &[p2u(rt), inn, jri],
                        )? != 0;
                    *a = SiftPbLeafArgs {
                        p: [
                            u2p(ou),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [2, u64::from(blk), 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                }
            } else if pt == 12 {
                let ou = fd_get(p, FD_JOINPATH_OUTERJOINPATH);
                let blk = !crate::agg_plan_ffi::ap_inlines::sift_agg_join_merge_sorts_outer(p)?;
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(ou),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [2, u64::from(blk), 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else {
                a.u[0] = 0;
            }
        }
        11 => {
            let ow = u2p(tfn(
                22,
                sift_agg_join_own_paths as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?);
            let nb = tfn(0, sift_agg_join_need_block as *mut c_void, &[p2u(a.p[0])])?;
            *a = SiftPbLeafArgs {
                p: [
                    ow,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [nb, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        12 => {
            let jt = u2p(fd_get(
                u2p(fd_get(a.p[0], FD_PLANNERINFO_PARSE)),
                FD_QUERY_JOINTREE,
            ));
            let jq = if !jt.is_null() {
                u2p(fd_get(jt, FD_FROMEXPR_QUALS))
            } else {
                ptr::null_mut()
            };
            let mut qs = if !jq.is_null() {
                list_op(
                    12,
                    ast_op(23, jq, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                    ptr::null_mut(),
                    0,
                    0,
                )?
                .p[0]
            } else {
                ptr::null_mut()
            };
            let bri = u2p(fd_get(
                u2p(fd_get(a.p[1], FD_SIFTAGGJOINSHAPE_FACT)),
                FD_RELOPTINFO_BASERESTRICTINFO,
            ));
            if !bri.is_null() {
                let ac = ast_op(54, bri, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                qs = list_op(15, qs, ac, 0, 0)?.p[0];
            }
            a.p[0] = if !qs.is_null() {
                ast_op(24, qs, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]
            } else {
                ptr::null_mut()
            };
        }
        13 => {
            let [rt, d, pq] = [a.p[0], a.p[1], a.p[2]];
            let [on, nk] = fd_batch(d, [FD_SIFTAGGJOINDIM_ON, FD_SIFTAGGJOINDIM_NKEYS]);
            let mut rz = tfn(0, agg_rinfos_may_raise as *mut c_void, &[on])? != 0
                && tfn(
                    1,
                    agg_planned_rinfos_may_raise as *mut c_void,
                    &[p2u(rt), on],
                )? != 0;
            let probes = fd_addr(d, FD_SIFTAGGJOINDIM_PROBE);
            for k in 0..nk as i64 {
                let pr = arr_rw(probes, 8, k as u64, false, 0);
                rz |= tfn(
                    3,
                    agg_planned_expr_may_raise_after as *mut c_void,
                    &[p2u(rt), pr, p2u(pq)],
                )? != 0;
            }
            a.u[0] = u64::from(rz);
        }
        14 => {
            let [el, elem, resid] = fd_batch(
                a.p[0],
                [
                    FD_SIFTAGGJOINSHAPE_ELEM_LEFT,
                    FD_SIFTAGGJOINSHAPE_ELEM,
                    FD_SIFTAGGJOINSHAPE_RESID,
                ],
            );
            let bri = fd_get(u2p(elem), FD_RELOPTINFO_BASERESTRICTINFO);
            let ok = !(el != 0 && bri != 0);
            a.u[0] = u64::from(ok);
            if ok {
                let nw = list_op(17, u2p(resid), u2p(bri), 0, 0)?.p[0];
                fd_set(a.p[0], FD_SIFTAGGJOINSHAPE_RESID, p2u(nw));
            }
        }
        15 => {
            let n = a.p[0];
            if node_tags(n, false).1 == 13 {
                let [arg, bt] = fd_batch(n, [FD_BOOLEANTEST_ARG, FD_BOOLEANTEST_BOOLTESTTYPE]);
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(arg),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [1, bt, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else if ast_op(3, n, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.u[0] != 0 {
                let arg = ast_op(39, n, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                *a = SiftPbLeafArgs {
                    p: [
                        arg,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
            } else {
                *a = SiftPbLeafArgs::default();
            }
        }
        16 => {
            let [p, c, rs] = [a.p[0], a.p[1], a.p[2]];
            let ps = a.u[1] as u32;
            let fl = member_flags(p, c, rs.cast())?;
            if ps == 1 || fl.is_null() {
                a.p[0] = fl;
                return Ok(());
            }
            if unsafe { !(*rs.cast::<*mut c_void>()).is_null() } {
                unsafe { *rs.cast::<*mut c_void>() = ptr::null_mut() };
                a.p[0] = ptr::null_mut();
                return Ok(());
            }
            let dc = u2p(tfn(21, sift_agg_unnest_path_doc as *mut c_void, &[p2u(c)])?);
            let rel_nn = fd_get(u2p(fd_get(p, FD_AGGPLAN_REL)), FD_RELOPTINFO_NOTNULLATTNUMS);
            let nb = node_tags(dc, false).1 != 6
                || bms_q(
                    2,
                    u2p(rel_nn),
                    ptr::null(),
                    fd_get(dc, FD_VAR_VARATTNO) as i64,
                ) == 0;
            let mut ar = ptr::null_mut();
            for i in 0..list_q(0, fl, 0, ptr::null_mut(), 0) as i64 {
                let f = u2p(list_q(1, fl, i, ptr::null_mut(), 0));
                let [opno, fargs] = fd_batch(f, [FD_OPEXPR_OPNO, FD_OPEXPR_ARGS]);
                let fa0 = u2p(list_q(1, u2p(fargs), 0, ptr::null_mut(), 0));
                let mut bc = SiftApArgs::default();
                bc.u[0] = 5;
                bc.u[1] = 0;
                let bf = make_node_op(&mut bc)?;
                let mut oc = SiftApArgs::default();
                oc.u[0] = 3;
                oc.u[1] = opno;
                oc.u[2] = 16;
                oc.p[0] = fa0;
                oc.p[1] = bf;
                let eqf = make_node_op(&mut oc)?;
                let nt = make_null_test(
                    ast_op(20, fa0, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                    0,
                )?;
                let l2 = list_op(6, eqf, nt, 0, 0)?.p[0];
                let mut be = SiftApArgs::default();
                be.u[0] = 7;
                be.p[0] = l2;
                be.i[0] = 1;
                be.i[1] = -1;
                ar = list_op(0, ar, make_node_op(&mut be)?, 0, 0)?.p[0];
            }
            a.p[0] = if ps == 6 {
                list_op(
                    5,
                    ast_op(26, ar, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                    ptr::null_mut(),
                    0,
                    0,
                )?
                .p[0]
            } else if ps == 2 {
                let orc = ast_op(26, ar, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                if !nb {
                    list_op(5, orc, ptr::null_mut(), 0, 0)?.p[0]
                } else {
                    let nt = make_null_test(
                        ast_op(20, dc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        1,
                    )?;
                    let q = u2p(tfn(
                        22,
                        sift_agg_index_qual as *mut c_void,
                        &[p2u(p), p2u(nt)],
                    )?);
                    if !q.is_null() {
                        list_op(6, orc, q, 0, 0)?.p[0]
                    } else {
                        ptr::null_mut()
                    }
                }
            } else if ps == 5 {
                let ws = fd_get(p, FD_AGGPLAN_IN_FILTER);
                fd_set(p, FD_AGGPLAN_IN_FILTER, 1);
                let q = if nb {
                    let nt = make_null_test(
                        ast_op(20, dc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        0,
                    )?;
                    u2p(tfn(
                        22,
                        sift_agg_index_qual as *mut c_void,
                        &[p2u(p), p2u(nt)],
                    )?)
                } else {
                    ptr::null_mut()
                };
                fd_set(p, FD_AGGPLAN_IN_FILTER, ws);
                if !nb {
                    fl
                } else if !q.is_null() {
                    let l2 = list_op(
                        6,
                        ast_op(24, fl, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        q,
                        0,
                        0,
                    )?
                    .p[0];
                    list_op(
                        5,
                        ast_op(26, l2, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                        ptr::null_mut(),
                        0,
                        0,
                    )?
                    .p[0]
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            };
        }
        17 => {
            let [p, c] = [a.p[0], a.p[1]];
            let mut rs = ptr::null_mut();
            let pt0 = member_flags(p, c, &mut rs)?;
            if pt0.is_null() {
                a.u[0] = 0;
                return Ok(());
            }
            let pt = u2p(tfn(
                22,
                sift_agg_unnest_path_members as *mut c_void,
                &[p2u(c), p2u((&mut rs as *mut *mut c_void).cast())],
            )?);
            let op0 = u2p(list_q(1, pt, 0, ptr::null_mut(), 0));
            let op1 = u2p(list_q(
                1,
                u2p(fd_get(op0, FD_OPEXPR_ARGS)),
                0,
                ptr::null_mut(),
                0,
            ));
            let dc = u2p(list_q(
                1,
                u2p(fd_get(op1, FD_OPEXPR_ARGS)),
                0,
                ptr::null_mut(),
                0,
            ));
            let lst = if !rs.is_null() {
                list_op(0, pt, rs, 0, 0)?.p[0]
            } else {
                pt
            };
            let mut bta = SiftApArgs::default();
            bta.u[1] = 10; // BooleanTest
            let hd = make_node_op(&mut bta)?;
            fd_set_batch(
                hd,
                [
                    (
                        FD_BOOLEANTEST_ARG,
                        p2u(ast_op(24, lst, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0]),
                    ),
                    (FD_BOOLEANTEST_BOOLTESTTYPE, 0),
                    (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
                ],
            );
            let rel_nn = fd_get(u2p(fd_get(p, FD_AGGPLAN_REL)), FD_RELOPTINFO_NOTNULLATTNUMS);
            let res = if node_tags(dc, false).1 == 6
                && bms_q(
                    2,
                    u2p(rel_nn),
                    ptr::null(),
                    fd_get(dc, FD_VAR_VARATTNO) as i64,
                ) != 0
            {
                hd
            } else {
                let mut cwa = SiftApArgs::default();
                cwa.u[1] = 12;
                let nd = make_node_op(&mut cwa)?;
                let mut nca = SiftApArgs::default();
                nca.u[0] = 6;
                nca.u[1] = 16;
                nca.i[0] = -1;
                let nc = make_node_op(&mut nca)?;
                let nt = make_null_test(
                    ast_op(20, dc, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0],
                    0,
                )?;
                fd_set_batch(
                    nd,
                    [
                        (FD_CASEWHEN_EXPR, p2u(nt)),
                        (FD_CASEWHEN_RESULT, p2u(nc)),
                        (FD_CASEWHEN_LOCATION, (-1i64) as u64),
                    ],
                );
                let mut cea = SiftApArgs::default();
                cea.u[1] = 11;
                let vl = make_node_op(&mut cea)?;
                fd_set_batch(
                    vl,
                    [
                        (FD_CASEEXPR_CASETYPE, 16),
                        (
                            FD_CASEEXPR_ARGS,
                            p2u(list_op(5, nd, ptr::null_mut(), 0, 0)?.p[0]),
                        ),
                        (FD_CASEEXPR_DEFRESULT, p2u(hd)),
                        (FD_CASEEXPR_LOCATION, (-1i64) as u64),
                    ],
                );
                vl
            };
            *a = SiftPbLeafArgs {
                p: [
                    res,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [1, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        18 => {
            ap.u[0] = 2;
            ap.p[0] = a.p[0];
            ap.i[0] = 2;
            ap_op(408, &mut ap)?;
            let idx = a.i[0] as u64;
            *a = SiftPbLeafArgs {
                u: [
                    arr_rw(ap.p[3], 4, idx, false, 0),
                    arr_rw(ap.p[2], 4, idx, false, 0),
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
                i: [arr_rw(ap.p[0], 2, idx, false, 1) as i64, 0, 0, 0],
                ..Default::default()
            };
        }
        19 => {
            let [cv, bv, cl] = fd_batch(
                a.p[1],
                [FD_CONST_CONSTVALUE, FD_CONST_CONSTBYVAL, FD_CONST_CONSTLEN],
            );
            let mut dc = SiftApArgs::default();
            dc.u[0] = 1;
            dc.u[1] = cv;
            dc.i[0] = bv as i64;
            dc.i[1] = cl as i64;
            ap_op(106, &mut dc)?;
            ap.p[0] = a.p[0];
            ap.u[2] = 0;
            ap.i[0] = a.i[0];
            ap.i[1] = 3;
            ap.u[3] = 0;
            ap.u[4] = a.u[2];
            ap.u[5] = a.u[1];
            ap.u[6] = dc.u[0];
            let _ = op_e(0, 9, ap)?;
        }
        20 => {
            let [ps, v] = [a.p[0], a.p[1]];
            let pl = u2p(fd_get(ps, FD_PLANSTATE_PLAN));
            let mut g2 = SiftApArgs::default();
            g2.u[0] = 2;
            ap_q(10, &mut g2);
            let idx_var = g2.u[7] & 0xFFFF_FFFF;
            if !v.is_null() && node_tags(pl, false).2 == 19 && fd_get(v, FD_VAR_VARNO) == idx_var {
                let te = ast_op(
                    50,
                    u2p(fd_get(pl, FD_INDEXONLYSCAN_INDEXTLIST)),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    fd_get(v, FD_VAR_VARATTNO) as i64,
                    0,
                )?
                .p[0];
                if !te.is_null() {
                    let (_, tg, _, _, e) = node_tags(u2p(fd_get(te, FD_TARGETENTRY_EXPR)), true);
                    a.p[0] = if tg == 6 { e } else { ptr::null_mut() };
                } else {
                    a.p[0] = ptr::null_mut();
                }
            } else {
                a.p[0] = v;
            }
        }
        21 => {
            ap.u[0] = 2;
            ap.p[0] = a.p[0];
            ap.i[0] = 2;
            ap_op(408, &mut ap)?;
            *a = SiftPbLeafArgs {
                p: [
                    ap.p[0],
                    ap.p[2],
                    pb_cb(12),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                i: [(ap.u[0] & 0xFFFF_FFFF) as i32 as i64, 0, 0, 0],
                ..Default::default()
            };
        }
        23 => {
            let [lz, ix, ic, ep, cs] = [a.p[0], a.p[1], a.p[2], a.p[3], a.p[4]];
            let [ci, oix] = fd_batch(lz, [FD_SIFTSTARLAZY_CLOSE_INDEX, FD_SIFTSTARLAZY_INDEX]);
            if ci != 0 && oix != 0 {
                ap.u[0] = 12;
                ap.p[0] = u2p(oix);
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
            }
            let nk = fd_get(fd_addr(lz, FD_SIFTSTARLAZY_SPEC), FD_SIFTAGGSPEC_NKEYS) as usize; // wait: SiftStarLazy.spec.nkeys!
            let _ = nk;
            // Forward to existing `sift_star_lazy_set_index`? No, this IS `sift_star_lazy_set_index`!
            // Read `lz->spec.nkeys` via FD_SIFTSTARLAZY_SPEC_NKEYS and copy!
            let nkeys = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NKEYS) as usize;
            let nc = a.i[0] as usize;
            // SAFETY: caller provides valid buffers of lengths `nkeys` and `nc`.
            unsafe {
                ptr::copy_nonoverlapping(
                    ic.cast::<u8>(),
                    fd_addr(lz, FD_SIFTSTARLAZY_IDX_COL).cast::<u8>(),
                    nkeys * 2,
                );
                ptr::copy_nonoverlapping(
                    ep.cast::<u8>(),
                    fd_addr(lz, FD_SIFTSTARLAZY_KEY_EQ_PROC).cast::<u8>(),
                    nkeys * 4,
                );
                if nc > 0 {
                    ptr::copy_nonoverlapping(
                        cs.cast::<u8>(),
                        fd_addr(lz, FD_SIFTSTARLAZY_CONST_SKEY).cast::<u8>(),
                        nc * 72,
                    ); // sizeof(ScanKeyData) = 72
                }
            }
            fd_set_batch(
                lz,
                [
                    (FD_SIFTSTARLAZY_SPEC_NCONST, nc as u64),
                    (FD_SIFTSTARLAZY_INDEX, p2u(ix)),
                    (FD_SIFTSTARLAZY_CLOSE_INDEX, 1),
                    (FD_SIFTSTARLAZY_SPEC_DIR, a.i[1] as u64),
                ],
            );
        }
        24 => {
            a.u[0] = tfn(
                1,
                agg_planned_qual_may_raise as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?
        }
        25 => {
            let [rs, fc, sr, el, nd] = fd_batch(
                a.p[0],
                [
                    FD_SIFTAGGJOINSHAPE_RESID,
                    FD_SIFTAGGJOINSHAPE_FACT,
                    FD_SIFTAGGJOINSHAPE_SERIES,
                    FD_SIFTAGGJOINSHAPE_ELEM,
                    FD_SIFTAGGJOINSHAPE_ND,
                ],
            );
            let ji = fd_get(u2p(fc), FD_RELOPTINFO_JOININFO);
            let sa = if sr != 0 {
                fd_get(u2p(sr), FD_FUNCEXPR_ARGS)
            } else {
                0
            };
            *a = SiftPbLeafArgs {
                p: [
                    u2p(rs),
                    u2p(ji),
                    u2p(sa),
                    u2p(el),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                i: [nd as i64, 0, 0, 0],
                ..Default::default()
            };
        }
        26 => {
            a.u[0] = tfn(
                1,
                agg_planned_expr_may_raise as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?
        }
        27 | 28 => {
            // Access `sh->dim[a.i[0]]` using `FD_SIFTAGGJOINSHAPE_DIM` and `sizeof(SiftAggJoinDim)`
            let dim_base = p2u(fd_addr(
                a.p[if a.u[0] == 27 { 0 } else { 1 }],
                FD_SIFTAGGJOINSHAPE_DIM,
            ));
            let d = (dim_base + (a.i[0] as u64) * 384) as usize as *mut c_void;
            if a.u[0] == 27 {
                let [on, rel, nk] = fd_batch(
                    d,
                    [
                        FD_SIFTAGGJOINDIM_ON,
                        FD_SIFTAGGJOINDIM_REL,
                        FD_SIFTAGGJOINDIM_NKEYS,
                    ],
                );
                let ji = if rel != 0 {
                    fd_get(u2p(rel), FD_RELOPTINFO_JOININFO)
                } else {
                    0
                };
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(on),
                        u2p(ji),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    i: [nk as i64, 0, 0, 0],
                    ..Default::default()
                };
            } else {
                let pr = arr_rw(
                    fd_addr(d, FD_SIFTAGGJOINDIM_PROBE),
                    8,
                    a.i[1] as u64,
                    false,
                    0,
                );
                a.u[0] = tfn(
                    3,
                    agg_planned_expr_may_raise_after as *mut c_void,
                    &[p2u(a.p[0]), pr, p2u(a.p[2])],
                )?;
            }
        }
        29 => a.u[0] = u64::from(fd_get(a.p[0], FD_AGGPLAN_TESTS) != 0),
        _ => {}
    }
    Ok(())
}
