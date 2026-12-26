#![allow(unused_imports)]
use super::*;

pub(super) fn op_range_win(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            ap.p = a.p;
            ap.d = a.d;
            a.d[0] = op_e(1, 0, ap)?.d[0];
        }
        1 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            ap.i = a.i;
            let _ = op_e(1, 1, ap)?;
        }
        2 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(1, 2, ap)?;
        }
        3 => {
            ap.u[2] = a.u[1];
            ap.i = a.i;
            a.u[0] = op_e(1, 3, ap)?.u[0];
        }
        4 => {
            ap.p = a.p;
            a.p[0] = op_e(1, 4, ap)?.p[0];
        }
        5 => {
            let s = a.p[0];
            let mut ex = ptr::null_mut();
            if !a.p[2].is_null() {
                let [ntd, lc, nbb, tde, msv, bbv, lfv] = fd_batch(
                    s,
                    [
                        FD_SCOPESPEC_NTOPK_DIMS,
                        FD_SCOPESPEC_LIST_CUBE,
                        FD_SCOPESPEC_NBIN_BANDS,
                        FD_SCOPESPEC_TOPK_DIM_EXPRS,
                        FD_SCOPESPEC_MAP_SLOT_VALS,
                        FD_SCOPESPEC_BIN_BAND_VALS,
                        FD_SCOPESPEC_LC_FILTER_VALS,
                    ],
                );
                let mut qs = ptr::null_mut();
                for k in 0..ntd as i64 {
                    let mut qa = SiftApArgs::default();
                    qa.p[0] = s;
                    qa.u[2] = 2;
                    qa.i[0] = k;
                    qs = list_op(0, qs, op_e(1, 8, qa)?.p[0], 0, 0)?.p[0];
                }
                let mut la = SiftApArgs::default();
                la.u[0] = if lc != 0 || (nbb as i64) > 0 { 9 } else { 8 };
                la.p[0] = a.p[2];
                la.p[1] = qs;
                la.p[2] = u2p(tde);
                la.p[3] = u2p(msv);
                la.p[4] = u2p(bbv);
                ap_op(1, &mut la)?;
                ex = if lc != 0 {
                    list_op(0, la.p[0], u2p(lfv), 0, 0)?.p[0]
                } else {
                    la.p[0]
                };
            }
            let [mm, pl] = fd_batch(s, [FD_SCOPESPEC_MAP_MEAS, FD_SCOPESPEC_PERIOD_LABELS]);
            let dp = u2p(tfn(21, sift_agg_scope_dim_pack as *mut c_void, &[p2u(s)])?);
            let mut la = SiftApArgs::default();
            la.u[0] = 9;
            la.p[0] = a.p[1];
            la.p[1] = u2p(mm);
            la.p[2] = dp;
            la.p[3] = u2p(pl);
            la.p[4] = ex;
            ap_op(1, &mut la)?;
            a.p[0] = la.p[0];
        }
        6 => {
            let pk = a.p[0];
            let sp = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                672,
                0,
                0,
            )?;
            fd_set_batch(
                sp,
                [
                    (FD_SCOPESPEC_MAP_MEAS, list_q(1, pk, 1, ptr::null_mut(), 0)),
                    (
                        FD_SCOPESPEC_PERIOD_LABELS,
                        list_q(1, pk, 3, ptr::null_mut(), 0),
                    ),
                ],
            );
            let d = if list_q(0, pk, 0, ptr::null_mut(), 0) >= 3 {
                list_q(1, pk, 2, ptr::null_mut(), 0)
            } else {
                0
            };
            tfn(32, sift_agg_scope_dim_unpack as *mut c_void, &[d, p2u(sp)])?;
            a.p[0] = sp;
        }
        7 => {
            let [s, ex] = [a.p[0], a.p[1]];
            let n = list_q(0, ex, 0, ptr::null_mut(), 0);
            fd_set_batch(
                s,
                [
                    (
                        FD_SCOPESPEC_TOPK_DIM_EXPRS,
                        list_q(1, ex, 2, ptr::null_mut(), 0),
                    ),
                    (
                        FD_SCOPESPEC_MAP_SLOT_VALS,
                        if n >= 4 {
                            list_q(1, ex, 3, ptr::null_mut(), 0)
                        } else {
                            0
                        },
                    ),
                    (
                        FD_SCOPESPEC_BIN_BAND_VALS,
                        if n >= 5 {
                            list_q(1, ex, 4, ptr::null_mut(), 0)
                        } else {
                            0
                        },
                    ),
                    (
                        FD_SCOPESPEC_LC_FILTER_VALS,
                        if n >= 6 {
                            list_q(1, ex, 5, ptr::null_mut(), 0)
                        } else {
                            0
                        },
                    ),
                ],
            );
            a.i[0] = fd_get(s, FD_SCOPESPEC_NPERIODS) as i64;
        }
        8 => {
            ap.p = a.p;
            ap.u[2] = 0;
            a.p = op_e(1, 8, ap)?.p;
        }
        9 => {
            for k in 0..a.i[0] {
                let mut qa = SiftApArgs::default();
                qa.p[0] = a.p[0];
                qa.p[1] = u2p(list_q(1, a.p[1], k, ptr::null_mut(), 0));
                qa.u[2] = 3;
                qa.i[0] = k;
                let _ = op_e(1, 8, qa)?;
            }
        }
        10 => {
            ap.p = a.p;
            ap.u[2] = 1;
            a.p = op_e(1, 8, ap)?.p;
        }
        11 => {
            let mut il = SiftApArgs::default();
            il.u[0] = 16;
            il.p[0] = a.p[0];
            ap_op(103, &mut il)?;
            let mut ixs = ptr::null_mut();
            for i in 0..list_q(0, il.p[0], 0, ptr::null_mut(), 0) as i64 {
                let ix = list_q(3, il.p[0], i, ptr::null_mut(), 0);
                let mut am = SiftApArgs::default();
                am.u[0] = 6;
                am.u[1] = ix;
                ap_op(103, &mut am)?;
                if am.u[0] == a.u[1] || am.u[0] == a.u[2] {
                    let mut sy = SiftApArgs::default();
                    sy.u[0] = 3;
                    sy.u[1] = ix;
                    ap_op(104, &mut sy)?;
                    if sy.u[0] != 0 && (sy.u[1] & 12) == 12 {
                        ixs = list_op(2, ixs, ptr::null_mut(), 0, ix)?.p[0];
                    }
                }
            }
            a.p[0] = ixs;
        }
        12 => {
            let arg = [p2u(a.p[0])];
            a.u[0] = u64::from(
                tfn(
                    230,
                    sift_scope_run as *mut c_void,
                    &[60, 0, p2u(pb_cb(10)), p2u(arg.as_ptr().cast()), 1, 0],
                )? != 0,
            );
        }
        13 => {
            ap.p[0] = a.p[0];
            a.u[0] = op_e(1, 5, ap)?.u[0];
        }
        14 => {
            ap.u[2] = a.u[1];
            let _ = op_e(1, 6, ap)?;
        }
        15 => {
            ap.p[0] = a.p[0];
            a.u[0] = op_e(1, 7, ap)?.u[0];
        }
        16 => {
            ap.u[0] = 4;
            ap.p[0] = a.p[0];
            ap_op(108, &mut ap)?;
            *a = SiftPbLeafArgs {
                u: [ap.u[0], 0, 0, 0, 0, 0, 0, 0],
                d: [ap.d[0], ap.d[1], 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
        }
        17 => {
            let mut tc = SiftApArgs::default();
            tc.u[0] = 1;
            tc.u[1] = a.u[2];
            tc.i[0] = 0x200;
            ap_op(103, &mut tc)?;
            a.i[0] = if tc.u[3] != 0 {
                let mut om = SiftApArgs::default();
                om.u[0] = 8;
                om.u[1] = a.u[1];
                om.u[2] = tc.u[3];
                ap_op(102, &mut om)?;
                om.u[0] as i64
            } else {
                0
            };
        }
        18 => {
            let mut ho = SiftApArgs::default();
            ho.u[0] = 19;
            ho.u[1] = a.u[1];
            ho.i[0] = 1;
            ap_op(103, &mut ho)?;
            let hp = ho.p[0];
            let ixs = u2p(tfn(21, sift_scope_read_indexes as *mut c_void, &[p2u(hp)])?);
            let buf = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                192 * 8,
                0,
                0,
            )?;
            let mut cnt = 0i64;
            for i in 0..list_q(0, ixs, 0, ptr::null_mut(), 0) as i64 {
                let mut ir_a = SiftApArgs::default();
                ir_a.u[0] = 19;
                ir_a.u[1] = list_q(3, ixs, i, ptr::null_mut(), 0);
                ir_a.u[2] = 1;
                ir_a.i[0] = 1;
                ap_op(103, &mut ir_a)?;
                if !ir_a.p[0].is_null() {
                    let _ = collect_legs_buf(ir_a.p[0], buf.cast(), &mut cnt)?;
                    let mut cl = SiftApArgs::default();
                    cl.u[0] = 11;
                    cl.p[0] = ir_a.p[0];
                    cl.i[0] = 1;
                    ap_op(103, &mut cl)?;
                }
            }
            let mut clh = SiftApArgs::default();
            clh.u[0] = 11;
            clh.p[0] = hp;
            clh.i[0] = 1;
            ap_op(103, &mut clh)?;
            *a = SiftPbLeafArgs {
                p: [
                    buf,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                i: [cnt, 0, 0, 0],
                ..Default::default()
            };
        }
        19 => {
            let [sa, te] = [a.p[0], a.p[1]];
            let [te_ex, rno] = fd_batch(te, [FD_TARGETENTRY_EXPR, FD_TARGETENTRY_RESNO]);
            let mut et = SiftApArgs::default();
            et.p[0] = u2p(te_ex);
            ap_op(100, &mut et)?;
            let mut pma = SiftApArgs::default();
            pma.u[1] = 8; // Param
            let pm = make_node_op(&mut pma)?;
            fd_set_batch(
                pm,
                [
                    (FD_PARAM_PARAMKIND, 2),
                    (FD_PARAM_PARAMID, rno),
                    (FD_PARAM_PARAMTYPE, et.u[0]),
                    (FD_PARAM_PARAMTYPMOD, et.i[0] as u64),
                ],
            );
            fd_set_batch(
                pm,
                [
                    (FD_PARAM_PARAMCOLLID, et.u[1]),
                    (FD_PARAM_LOCATION, (-1i64) as u64),
                ],
            );
            let [opno, coll, sargs] = fd_batch(
                sa,
                [
                    FD_SCALARARRAYOPEXPR_OPNO,
                    FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                    FD_SCALARARRAYOPEXPR_ARGS,
                ],
            );
            let mut oc = SiftApArgs::default();
            oc.u[0] = 3;
            oc.u[1] = opno;
            oc.u[2] = 16;
            oc.u[4] = coll;
            oc.p[0] = u2p(list_q(1, u2p(sargs), 0, ptr::null_mut(), 0));
            oc.p[1] = pm;
            oc.i[0] = 1;
            let oe = make_node_op(&mut oc)?;
            let mut sla = SiftApArgs::default();
            sla.u[1] = 19; // SubLink
            let inn = make_node_op(&mut sla)?;
            let sub2 = fd_get(
                u2p(list_q(1, u2p(sargs), 1, ptr::null_mut(), 0)),
                FD_SUBLINK_SUBSELECT,
            );
            fd_set_batch(
                inn,
                [
                    (FD_SUBLINK_SUBLINKTYPE, 2),
                    (FD_SUBLINK_SUBSELECT, sub2),
                    (FD_SUBLINK_TESTEXPR, p2u(oe)),
                    (FD_SUBLINK_LOCATION, (-1i64) as u64),
                ],
            );
            a.p[0] = inn;
        }
        20 => {
            let [inn, lhs] = [a.p[0], a.p[1]];
            let [te, ss] = fd_batch(inn, [FD_SUBLINK_TESTEXPR, FD_SUBLINK_SUBSELECT]);
            let [opno, fnid, coll] = fd_batch(
                u2p(te),
                [FD_OPEXPR_OPNO, FD_OPEXPR_OPFUNCID, FD_OPEXPR_INPUTCOLLID],
            );
            let mut sla = SiftApArgs::default();
            sla.u[1] = 19;
            let ar = make_node_op(&mut sla)?;
            fd_set_batch(
                ar,
                [
                    (FD_SUBLINK_SUBLINKTYPE, 6),
                    (FD_SUBLINK_SUBSELECT, ss),
                    (FD_SUBLINK_LOCATION, (-1i64) as u64),
                ],
            );
            let cp = ast_op(20, lhs, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            let mut saa = SiftApArgs::default();
            saa.u[1] = 18;
            let sa = make_node_op(&mut saa)?;
            fd_set_batch(
                sa,
                [
                    (FD_SCALARARRAYOPEXPR_OPNO, opno),
                    (FD_SCALARARRAYOPEXPR_OPFUNCID, fnid),
                    (FD_SCALARARRAYOPEXPR_USEOR, 1),
                    (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
                ],
            );
            fd_set_batch(
                sa,
                [
                    (
                        FD_SCALARARRAYOPEXPR_ARGS,
                        p2u(list_op(6, cp, ar, 0, 0)?.p[0]),
                    ),
                    (FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64),
                ],
            );
            a.p[0] = sa;
        }
        21 => {
            let _ = op_e(1, 14, ap)?;
        }
        22 => {
            let (mut ln, mut bv) = (-1i64, 0i64);
            if a.u[2] != 0 {
                let mut ti = SiftApArgs::default();
                ti.u[0] = 0;
                ti.u[1] = a.u[2];
                ap_op(101, &mut ti)?;
                ln = ti.i[0];
                bv = ti.u[0] as i64;
            }
            ap.u[0] = 1;
            ap.u[1] = a.u[1];
            ap.i[0] = bv;
            ap.i[1] = ln;
            ap_op(106, &mut ap)?;
            a.u[0] = ap.u[0];
        }
        23 => {
            // sift_int_key_datum
            a.u[0] = if a.u[1] == 21 {
                a.i[0] as i16 as u16 as u64
            } else if a.u[1] == 23 || a.u[1] == 1082 {
                a.i[0] as i32 as u32 as u64
            } else {
                a.i[0] as u64
            };
        }
        _ => {}
    }
    Ok(())
}
