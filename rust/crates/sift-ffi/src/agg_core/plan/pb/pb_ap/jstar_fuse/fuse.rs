#![allow(unused_imports)]
use super::*;

pub(super) fn op_qual_fuse(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            let [s0, l0, k0] = fd_batch(
                a.p[0],
                [
                    FD_SIFTAGGFUSEARM_SPEC,
                    FD_SIFTAGGFUSEARM_LEAD_ATT,
                    FD_SIFTAGGFUSEARM_KEY_SET_N,
                ],
            );
            let [s1, l1, k1] = fd_batch(
                a.p[1],
                [
                    FD_SIFTAGGFUSEARM_SPEC,
                    FD_SIFTAGGFUSEARM_LEAD_ATT,
                    FD_SIFTAGGFUSEARM_KEY_SET_N,
                ],
            );
            let [q0, e0] = fd_batch(u2p(s0), [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
            let [q1, e1] = fd_batch(u2p(s1), [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
            let p0 = u64::from(crate::agg_plan_ffi::ap_inlines::sift_agg_ext_piped(u2p(e0)));
            let p1 = u64::from(crate::agg_plan_ffi::ap_inlines::sift_agg_ext_piped(u2p(e1)));
            *a = SiftPbLeafArgs {
                p: [
                    u2p(q0),
                    u2p(q1),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [p0 | (p1 << 1), 0, 0, 0, 0, 0, 0, 0],
                i: [l0 as i64, l1 as i64, k0 as i64, k1 as i64],
                ..Default::default()
            };
        }
        1 => {
            let [ar, rl, sp] = [a.p[0], a.p[1], a.p[2]];
            let tb = a.u[1] != 0;
            let mut td = SiftApArgs::default();
            td.u[0] = 10;
            td.p[0] = rl;
            ap_q(11, &mut td);
            let rid = td.u[4];
            let ops = u2p(tfn(
                27,
                sift_store_ops_for_oid as *mut c_void,
                &[rid, u64::from(tb)],
            )?);
            let [np, iq, jq] = fd_batch(
                sp,
                [
                    FD_SIFTAGGSPEC_NPARTS,
                    FD_SIFTAGGSPEC_INDEXQUAL,
                    FD_SIFTAGGSPEC_JSONQUAL,
                ],
            );
            let la = if np > 0 {
                0
            } else {
                let mut oa = SiftApArgs::default();
                oa.u[0] = 11;
                oa.p[0] = ops;
                ap_q(11, &mut oa);
                if (oa.u[1] & (1 << 10)) != 0 {
                    let ins = [rid, u64::from(tb)];
                    let mut la_a = SiftApArgs::default();
                    la_a.u[0] = 7;
                    la_a.u[1] = 12;
                    la_a.p[0] = ops;
                    la_a.p[2] = ins.as_ptr().cast_mut().cast();
                    ap_op(405, &mut la_a)?;
                    la_a.u[0] as i64
                } else {
                    0
                }
            };
            let opf = if la > 0 {
                let mut ta = SiftApArgs::default();
                ta.u[0] = 10;
                ta.p[0] = rl;
                ta.i[0] = la;
                ap_q(11, &mut ta);
                rel_opf(rl, tb, la, ta.u[0])?
            } else {
                0
            };
            fd_set_batch(
                ar,
                [
                    (FD_SIFTAGGFUSEARM_SPEC, p2u(sp)),
                    (FD_SIFTAGGFUSEARM_LEAD_ATT, la as u64),
                    (FD_SIFTAGGFUSEARM_QUALS, iq),
                    (FD_SIFTAGGFUSEARM_JSONQUAL, jq),
                ],
            );
            fd_set_batch(
                ar,
                [
                    (FD_SIFTAGGFUSEARM_MAY_UNION, p2u(pb_cb(11))),
                    (FD_SIFTAGGFUSEARM_KEY_SET_N, 0),
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(iq),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [opf, 0, 0, 0, 0, 0, 0, 0],
                i: [la, 0, 0, 0],
                ..Default::default()
            };
        }
        2 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(1, 10, ap)?;
        }
        3 => {
            ap.u[0] = 17;
            ap.p[0] = a.p[0];
            ap_op(106, &mut ap)?;
            a.p[0] = ap.p[0];
        }
        4 => {
            let mut ta = SiftApArgs::default();
            ta.u[0] = 11;
            ta.u[1] = fd_get(a.p[0], FD_CONST_CONSTVALUE);
            ap_op(106, &mut ta)?;
            let tz = tfn(21, sift_agg_resolve_tz as *mut c_void, &[p2u(ta.p[0])])?;
            a.u[0] = u64::from(tz != 0 && tfn(0, zone_is_utc as *mut c_void, &[tz])? != 0);
        }
        5 => {
            fd_set(a.p[1], FD_SIFTAGGSTEP_US, a.i[0] as u64);
            let z = if a.i[0] > 0 && a.u[1] != 0 {
                ap.p[0] = a.p[0];
                p2u(op_e(0, 7, ap)?.p[0])
            } else {
                0
            };
            fd_set(a.p[1], FD_SIFTAGGSTEP_ZONE, z);
        }
        6 => {
            ap.p = a.p;
            let r = op_e(0, 0, ap)?;
            *a = SiftPbLeafArgs {
                p: r.p,
                u: r.u,
                i: r.i,
                d: r.d,
            };
        }
        7 => {
            ap.p[0] = a.p[0];
            ap.u[2] = a.u[1];
            ap.u[3] = a.u[2];
            let _ = op_e(0, 8, ap)?;
        }
        8 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            ap.u[3] = a.u[2];
            ap.u[4] = a.u[3];
            a.u[0] = op_e(0, 1, ap)?.u[0];
        }
        9 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            ap.u[3] = a.u[2];
            ap.u[4] = a.u[3];
            let _ = op_e(0, 2, ap)?;
        }
        10 => {
            ap.u[2] = a.u[1];
            ap.d[0] = a.d[0];
            let _ = op_e(0, 3, ap)?;
        }
        11 => {
            let cx = mem_op(
                20,
                ptr::null_mut(),
                c"sift fuse gate check".as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                0,
                0,
                0,
            )?;
            let [sk, na, uk] = fd_batch(
                a.p[0],
                [
                    FD_SIFTAGGFUSECOHORT_SAME_KEYS,
                    FD_SIFTAGGFUSECOHORT_NARMS,
                    FD_SIFTAGGFUSECOHORT_UNION_KEYS_N,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    cx,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [sk, 0, 0, 0, 0, 0, 0, 0],
                i: [na as i64, uk as i64, 0, 0],
                ..Default::default()
            };
        }
        12 => {
            let ar = u2p(arr_rw(
                fd_addr(a.p[0], FD_SIFTAGGFUSECOHORT_ARMS),
                8,
                a.i[0] as u64,
                false,
                0,
            ));
            let sp = u2p(fd_get(ar, FD_SIFTAGGFUSEARM_SPEC));
            let [iq, ext] = fd_batch(sp, [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
            let pp = u64::from(crate::agg_plan_ffi::ap_inlines::sift_agg_ext_piped(u2p(
                ext,
            )));
            *a = SiftPbLeafArgs {
                p: [
                    sp,
                    u2p(iq),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [pp, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        13 => {
            ap.p = a.p;
            a.u[0] = op_e(0, 4, ap)?.u[0];
        }
        14 => {
            let [sk, na] = fd_batch(
                a.p[0],
                [FD_SIFTAGGFUSECOHORT_SAME_KEYS, FD_SIFTAGGFUSECOHORT_NARMS],
            );
            *a = SiftPbLeafArgs {
                u: [sk, 0, 0, 0, 0, 0, 0, 0],
                i: [na as i64, 0, 0, 0],
                ..Default::default()
            };
        }
        15 => {
            let sp = if a.u[1] != 0 {
                // SiftAggScanArm array
                let arm = (p2u(a.p[1]) + (a.i[0] as u64) * 40) as usize as *mut c_void; // verify sizeof(SiftAggScanArm)!
                u2p(fd_get(arm, FD_SIFTAGGSCANARM_SPEC))
            } else {
                let ar = u2p(arr_rw(
                    fd_addr(a.p[0], FD_SIFTAGGFUSECOHORT_ARMS),
                    8,
                    a.i[0] as u64,
                    false,
                    0,
                ));
                u2p(fd_get(ar, FD_SIFTAGGFUSEARM_SPEC))
            };
            a.p[0] = u2p(fd_get(sp, FD_SIFTAGGSPEC_INDEXQUAL));
        }
        16 => {
            let [c, sr, base_q] = [a.p[0], a.p[1], a.p[2]];
            let ld = u2p(arr_rw(
                fd_addr(c, FD_SIFTAGGFUSECOHORT_ARMS),
                8,
                0,
                false,
                0,
            ));
            let un = fd_get(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_N) as usize;
            let la = fd_get(ld, FD_SIFTAGGFUSEARM_LEAD_ATT) as i64;
            a.p[0] = base_q;
            if un == 0 || la <= 0 {
                return Ok(());
            }
            let [s_ix, s_hp] = fd_batch(sr, [FD_SIFTAGGSCANSRC_INDEX, FD_SIFTAGGSCANSRC_HEAP]);
            let rl = u2p(if s_ix != 0 { s_ix } else { s_hp });
            let mut ta = SiftApArgs::default();
            ta.u[0] = 10;
            ta.p[0] = rl;
            ta.i[0] = la;
            ap_q(11, &mut ta);
            let ty = ta.u[0];
            let spans = fd_addr(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_SPAN);
            let mut el = [0u64; 64];
            for i in 0..un.min(64) {
                let lo = arr_rw(spans, 8, (2 * i) as u64, false, 0) as i64;
                let hi = arr_rw(spans, 8, (2 * i + 1) as u64, false, 0) as i64;
                if hi - 1 != lo {
                    return Ok(());
                }
                el[i] = if matches!(ty, 20 | 1114 | 1184) {
                    lo as u64
                } else if ty == 21 {
                    lo as i16 as u16 as u64
                } else {
                    lo as i32 as u32 as u64
                };
            }
            let opf = rel_opf(rl, s_ix == 0, la, ty)?;
            let ono = if opf != 0 {
                let mut om = SiftApArgs::default();
                om.u[0] = 10;
                om.u[1] = opf;
                om.u[2] = ty;
                om.u[3] = ty;
                om.i[0] = 3;
                ap_op(102, &mut om)?;
                om.u[0]
            } else {
                0
            };
            if ono == 0 {
                return Ok(());
            }
            let mut ti = SiftApArgs::default();
            ti.u[0] = 0;
            ti.u[1] = ty;
            ap_op(101, &mut ti)?;
            let mut ca = SiftApArgs::default();
            ca.u[0] = 2;
            ca.p[0] = el.as_mut_ptr().cast();
            ca.u[1] = ty;
            ca.i[0] = un as i64;
            ca.i[1] = ti.i[0];
            ca.u[2] = ti.u[0] | (ti.u[1] << 8);
            ap_op(107, &mut ca)?;
            let mut g2 = SiftApArgs::default();
            g2.u[0] = 2;
            ap_q(10, &mut g2);
            let mut va = SiftApArgs::default();
            va.u[0] = 1;
            va.u[1] = g2.u[7] & 0xFFFF_FFFF;
            va.u[2] = ty;
            va.i[0] = la;
            va.i[1] = -1;
            let mv = make_node_op(&mut va)?;
            let mut aty = SiftApArgs::default();
            aty.u[0] = 1;
            aty.u[1] = ty;
            ap_op(101, &mut aty)?;
            let mut mc = SiftApArgs::default();
            mc.u[0] = 2;
            mc.u[1] = aty.u[2];
            mc.u[3] = p2u(ca.p[0]);
            mc.i[0] = -1;
            mc.i[1] = -1;
            let arr_c = make_node_op(&mut mc)?;
            let mut oa = SiftApArgs::default();
            oa.u[0] = 4;
            oa.u[1] = ono;
            ap_op(102, &mut oa)?;
            let mut saa = SiftApArgs::default();
            saa.u[1] = 18;
            let sa = make_node_op(&mut saa)?;
            fd_set_batch(
                sa,
                [
                    (FD_SCALARARRAYOPEXPR_OPNO, ono),
                    (FD_SCALARARRAYOPEXPR_OPFUNCID, oa.u[0]),
                    (FD_SCALARARRAYOPEXPR_USEOR, 1),
                    (
                        FD_SCALARARRAYOPEXPR_ARGS,
                        p2u(list_op(6, mv, arr_c, 0, 0)?.p[0]),
                    ),
                ],
            );
            fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
            let cp = list_op(12, base_q, ptr::null_mut(), 0, 0)?.p[0];
            a.p[0] = list_op(0, cp, sa, 0, 0)?.p[0];
        }
        17 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            a.p[0] = op_e(0, 5, ap)?.p[0];
        }
        18 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(0, 6, ap)?;
        }
        _ => {}
    }
    Ok(())
}
