#![allow(unused_imports)]
use super::*;
use crate::plan::host::inlines::{
    alloc_bytes, host_op, new_node, pack, read_fields, scalar_op, unary_ast,
};

pub fn op_range_win(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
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
                read_fields!(
                    s,
                    ntd = FD_SCOPESPEC_NTOPK_DIMS,
                    lc = FD_SCOPESPEC_LIST_CUBE,
                    nbb = FD_SCOPESPEC_NBIN_BANDS,
                    tde = FD_SCOPESPEC_TOPK_DIM_EXPRS,
                    msv = FD_SCOPESPEC_MAP_SLOT_VALS,
                    bbv = FD_SCOPESPEC_BIN_BAND_VALS,
                    lfv = FD_SCOPESPEC_LC_FILTER_VALS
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
                host_op!(
                    la,
                    1,
                    u = [if lc != 0 || (nbb as i64) > 0 { 9 } else { 8 }],
                    p = [a.p[2], qs, u2p(tde), u2p(msv), u2p(bbv)]
                )?;
                ex = if lc != 0 {
                    list_op(0, la.p[0], u2p(lfv), 0, 0)?.p[0]
                } else {
                    la.p[0]
                };
            }
            let [mm, pl] = fd_batch(s, [FD_SCOPESPEC_MAP_MEAS, FD_SCOPESPEC_PERIOD_LABELS]);
            let dp = u2p(tfn(21, sift_agg_scope_dim_pack as *mut c_void, &[p2u(s)])?);
            let mut la = SiftApArgs::default();
            host_op!(la, 1, u = [9], p = [a.p[1], u2p(mm), dp, u2p(pl), ex])?;
            a.p[0] = la.p[0];
        }
        6 => {
            let pk = a.p[0];
            let sp = alloc_bytes(1, 672)?;
            fd_set_batch(
                sp,
                [
                    (FD_SCOPESPEC_MAP_MEAS, list_ptr(pk, 1)),
                    (FD_SCOPESPEC_PERIOD_LABELS, list_ptr(pk, 3)),
                ],
            );
            let d = if list_length(pk) >= 3 {
                list_ptr(pk, 2)
            } else {
                0
            };
            tfn(32, sift_agg_scope_dim_unpack as *mut c_void, &[d, p2u(sp)])?;
            a.p[0] = sp;
        }
        7 => {
            let [s, ex] = [a.p[0], a.p[1]];
            let n = list_length(ex);
            fd_set_batch(
                s,
                [
                    (FD_SCOPESPEC_TOPK_DIM_EXPRS, list_ptr(ex, 2)),
                    (
                        FD_SCOPESPEC_MAP_SLOT_VALS,
                        if n >= 4 { list_ptr(ex, 3) } else { 0 },
                    ),
                    (
                        FD_SCOPESPEC_BIN_BAND_VALS,
                        if n >= 5 { list_ptr(ex, 4) } else { 0 },
                    ),
                    (
                        FD_SCOPESPEC_LC_FILTER_VALS,
                        if n >= 6 { list_ptr(ex, 5) } else { 0 },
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
                qa.p[1] = u2p(list_ptr(a.p[1], k));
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
            host_op!(il, 103, u = [16], p = [a.p[0]])?;
            let mut ixs = ptr::null_mut();
            for i in 0..list_length(il.p[0]) as i64 {
                let ix = list_q(3, il.p[0], i, ptr::null_mut(), 0);
                let am = scalar_op(103, &[6, ix])?;
                if am.u[0] == a.u[1] || am.u[0] == a.u[2] {
                    let sy = scalar_op(104, &[3, ix])?;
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
            host_op!(ap, 108, u = [4], p = [a.p[0]])?;
            *a = SiftPbLeafArgs::default()
                .with_u(&[ap.u[0]])
                .with_d(&[ap.d[0], ap.d[1]]);
        }
        17 => {
            let mut tc = SiftApArgs::default();
            host_op!(tc, 103, u = [1, a.u[2]], i = [0x200])?;
            a.i[0] = if tc.u[3] != 0 {
                let om = scalar_op(102, &[8, a.u[1], tc.u[3]])?;
                om.u[0] as i64
            } else {
                0
            };
        }
        18 => {
            let mut ho = SiftApArgs::default();
            host_op!(ho, 103, u = [19, a.u[1]], i = [1])?;
            let hp = ho.p[0];
            let ixs = u2p(tfn(21, sift_scope_read_indexes as *mut c_void, &[p2u(hp)])?);
            let buf = alloc_bytes(0, 192 * 8)?;
            let mut cnt = 0i64;
            for i in 0..list_length(ixs) as i64 {
                let mut ir_a = SiftApArgs::default();
                host_op!(
                    ir_a,
                    103,
                    u = [19, list_q(3, ixs, i, ptr::null_mut(), 0), 1],
                    i = [1]
                )?;
                if !ir_a.p[0].is_null() {
                    let _ = collect_legs_buf(ir_a.p[0], buf.cast(), &mut cnt)?;
                    let mut cl = SiftApArgs::default();
                    host_op!(cl, 103, u = [11], p = [ir_a.p[0]], i = [1])?;
                }
            }
            let mut clh = SiftApArgs::default();
            host_op!(clh, 103, u = [11], p = [hp], i = [1])?;
            *a = SiftPbLeafArgs::default().with_p(&[buf]).with_i(&[cnt]);
        }
        19 => {
            let [sa, te] = [a.p[0], a.p[1]];
            let [te_ex, rno] = fd_batch(te, [FD_TARGETENTRY_EXPR, FD_TARGETENTRY_RESNO]);
            let mut et = SiftApArgs::default();
            host_op!(et, 100, p = [u2p(te_ex)])?;
            let pm = new_node(
                8,
                [
                    (FD_PARAM_PARAMKIND, 2),
                    (FD_PARAM_PARAMID, rno),
                    (FD_PARAM_PARAMTYPE, et.u[0]),
                    (FD_PARAM_PARAMTYPMOD, et.i[0] as u64),
                ],
            )?;
            fd_set_batch(
                pm,
                [
                    (FD_PARAM_PARAMCOLLID, et.u[1]),
                    (FD_PARAM_LOCATION, (-1i64) as u64),
                ],
            );
            read_fields!(
                sa,
                opno = FD_SCALARARRAYOPEXPR_OPNO,
                coll = FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                sargs = FD_SCALARARRAYOPEXPR_ARGS
            );
            let mut oc = SiftApArgs::default();
            oc.u[0] = 3;
            oc.u[1] = opno;
            oc.u[2] = 16;
            oc.u[4] = coll;
            oc.p[0] = u2p(list_ptr(u2p(sargs), 0));
            oc.p[1] = pm;
            oc.i[0] = 1;
            let oe = make_node_op(&mut oc)?;
            let mut sla = SiftApArgs::default();
            pack!(sla, u[1] = [19]);
            let inn = make_node_op(&mut sla)?;
            let sub2 = fd_get(u2p(list_ptr(u2p(sargs), 1)), FD_SUBLINK_SUBSELECT);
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
            read_fields!(
                u2p(te),
                opno = FD_OPEXPR_OPNO,
                fnid = FD_OPEXPR_OPFUNCID,
                coll = FD_OPEXPR_INPUTCOLLID
            );
            let ar = new_node(
                19,
                [
                    (FD_SUBLINK_SUBLINKTYPE, 6),
                    (FD_SUBLINK_SUBSELECT, ss),
                    (FD_SUBLINK_LOCATION, (-1i64) as u64),
                ],
            )?;
            let cp = unary_ast(20, lhs, 0)?.p[0];
            let sa = new_node(
                18,
                [
                    (FD_SCALARARRAYOPEXPR_OPNO, opno),
                    (FD_SCALARARRAYOPEXPR_OPFUNCID, fnid),
                    (FD_SCALARARRAYOPEXPR_USEOR, 1),
                    (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
                ],
            )?;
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
                let ti = scalar_op(101, &[0, a.u[2]])?;
                ln = ti.i[0];
                bv = ti.u[0] as i64;
            }
            host_op!(ap, 106, u = [1, a.u[1]], i = [bv, ln])?;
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
