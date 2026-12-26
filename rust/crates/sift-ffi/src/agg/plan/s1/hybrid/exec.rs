#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;

pub(crate) fn hyb_exec_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let k = io.i[0];
    let mut ap = SiftApArgs::default();
    match k {
        0 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.i[0] = 0;
            Ok(p2u(op_e(408, 4, ap)?.p[0]))
        }
        1 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.i[0] = 1;
            let _ = op_e(408, 4, ap)?;
            Ok(0)
        }
        2 => match a3 {
            1 => {
                ap.u[0] = if a2 != 0 { 18 } else { 20 };
                ap.u[1] = a1;
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            2 => {
                ap.u[0] = if a2 != 0 { 10 } else { 12 };
                ap.p[0] = u2p(a1);
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                Ok(0)
            }
            _ => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.i[0] = 2;
                let r = op_e(408, 4, ap)?;
                io.out[1] = p2u(r.p[1]);
                io.out[2] = r.u[0];
                Ok(p2u(r.p[0]))
            }
        },
        3 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.i[0] = 3;
            let r = op_e(408, 4, ap)?;
            io.out[1] = p2u(r.p[1]);
            io.out[2] = p2u(r.p[2]);
            io.out[3] = p2u(r.p[3]);
            Ok(p2u(r.p[0]))
        }
        5 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.i[0] = 4;
            let r = op_e(408, 4, ap)?;
            io.out[1] = p2u(r.p[1]);
            io.out[2] = r.u[0];
            io.out[3] = r.u[1];
            Ok(p2u(r.p[0]))
        }
        6 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = a2;
            ap.u[2] = a3;
            ap.i[0] = 6;
            let r = op_e(408, 4, ap)?;
            io.out[1] = r.u[1];
            Ok(r.u[0])
        }
        7 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a3);
            ap.u[1] = a2;
            ap.u[3] = a4;
            ap.i[0] = 5;
            let r = op_e(408, 4, ap)?;
            io.out[1] = r.u[1];
            io.out[2] = r.u[2];
            Ok(r.u[0])
        }
        8 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a3);
            ap.p[2] = u2p(a4);
            ap.u[1] = a1;
            ap.u[2] = a2;
            ap.i[0] = 7;
            let _ = op_e(408, 4, ap)?;
            Ok(0)
        }
        9 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(if a1 == 0 { a3 } else { a2 });
            ap.p[2] = u2p(a3);
            ap.p[3] = u2p(if a1 == 1 { a4 } else { a5 });
            ap.p[4] = u2p(a5);
            ap.u[1] = a1;
            ap.u[2] = if a1 == 0 { a2 } else { a4 };
            ap.u[3] = a4;
            ap.i[0] = 8;
            let r = op_e(408, 4, ap)?;
            if a1 == 0 {
                io.out[1] = p2u(r.p[1]);
                Ok(p2u(r.p[0]))
            } else if a1 == 1 {
                io.out[1] = r.u[1];
                Ok(r.u[0])
            } else {
                io.out[1] = r.u[1];
                io.out[2] = r.u[2];
                Ok(r.u[0])
            }
        }
        10 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a4);
            ap.u[1] = 2;
            ap.u[2] = a3;
            ap.i[0] = 10;
            Ok(p2u(op_e(408, 4, ap)?.p[0]))
        }
        11 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = 3;
            ap.u[2] = a3;
            ap.u[3] = a4;
            ap.i[0] = 10;
            ap.i[1] = a2 as i64;
            Ok(p2u(op_e(408, 4, ap)?.p[0]))
        }
        12 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = 4;
            ap.u[2] = a2;
            ap.i[0] = 10;
            Ok(p2u(op_e(408, 4, ap)?.p[0]))
        }
        13 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = 5;
            ap.u[2] = a2;
            ap.u[3] = a3;
            ap.u[4] = a4;
            ap.u[5] = a5;
            ap.i[0] = 10;
            Ok(p2u(op_e(408, 4, ap)?.p[0]))
        }
        14 => {
            let br = tfn(196, sift_hybrid_a_bridge as *mut c_void, &[a1, 0, 0])?;
            // read stats.{empty, point} via op 29 sub 21? Actually SiftHybridRun.stats is at offset via sub 21!
            let st = tfn(197, ptr::null_mut(), &[a1])?;
            io.out[1] = st;
            Ok(br)
        }
        15 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a3);
            ap.u[1] = 6;
            ap.u[2] = a2;
            ap.u[3] = a3;
            ap.u[4] = a4;
            ap.i[0] = 10;
            ap.i[1] = a4 as i64;
            Ok(op_e(408, 4, ap)?.u[0])
        }
        16 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a4);
            ap.p[4] = u2p(a5);
            ap.u[1] = 7;
            ap.u[2] = if a3 == 1 {
                4
            } else if a3 == 0 {
                5
            } else if a3 == 2 {
                6
            } else {
                7
            };
            ap.u[3] = a4;
            ap.i[0] = 10;
            let r = op_e(408, 4, ap)?;
            if a3 == 1 {
                io.f[0] = r.d[0];
            }
            Ok(r.u[0])
        }
        17 => {
            ap.p[0] = u2p(a0);
            ap.u[1] = 8;
            ap.u[2] = 9;
            ap.u[3] = a1;
            ap.u[4] = 0;
            ap.i[0] = 10;
            let r = op_e(408, 4, ap)?;
            io.out[1] = r.u[1];
            Ok(r.u[0])
        }
        18 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.u[1] = 1;
            ap.u[2] = a4;
            ap.u[3] = a3;
            ap.i[0] = 10;
            Ok(op_e(408, 4, ap)?.u[0])
        }
        19 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = 8;
            ap.u[2] = 9;
            ap.u[4] = 1;
            ap.i[0] = 10;
            let r = op_e(408, 4, ap)?;
            io.out[1] = r.u[1];
            io.f[0] = r.d[0];
            Ok(r.u[0])
        }
        20 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.u[1] = 0;
            ap.i[0] = 9;
            io.f[0] = op_e(408, 4, ap)?.d[0];
            Ok(0)
        }
        21 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a2);
            ap.p[2] = u2p(a3);
            ap.p[3] = u2p(a4);
            ap.p[4] = u2p(a5);
            ap.u[1] = 1;
            ap.u[2] = a1;
            ap.i[0] = 9;
            let _ = op_e(408, 4, ap)?;
            Ok(0)
        }
        22 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a3);
            ap.p[3] = u2p(a4);
            ap.p[4] = u2p(a5);
            ap.p[5] = u2p(io.i[2] as u64);
            ap.p[6] = u2p(io.i[3] as u64);
            ap.u[1] = 7;
            ap.u[2] = a2;
            ap.i[0] = 10;
            ap.i[1] = io.f[0] as i64;
            let r = op_e(408, 4, ap)?;
            if a2 == 0 {
                io.out[1] = p2u(r.p[1]);
                io.out[2] = r.u[0];
                Ok(p2u(r.p[0]))
            } else {
                Ok(0)
            }
        }
        23 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.p[4] = u2p(a4);
            ap.u[1] = 8;
            ap.u[2] = 0;
            ap.i[0] = 10;
            let r = op_e(408, 4, ap)?;
            let mut g7 = SiftApArgs::default();
            g7.u[0] = 7;
            ap_q(10, &mut g7);
            io.out[1] = r.u[1];
            io.out[2] = r.u[2];
            io.out[3] = r.u[3];
            io.f = [
                r.d[0],
                ((g7.u[1] >> 32) & 0xFFFF) as f64,
                ((g7.u[1] >> 16) & 0xFFFF) as f64,
                ((g7.u[1] >> 48) & 0xFFFF) as f64,
            ];
            Ok(r.u[0])
        }
        24 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a4);
            ap.u[1] = 8;
            ap.u[2] = 1;
            ap.u[3] = a3;
            ap.u[4] = a5;
            ap.d[0] = io.f[0];
            ap.i[0] = 10;
            ap.i[1] = io.i[2];
            Ok(op_e(408, 4, ap)?.u[0])
        }
        25 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a2);
            ap.u[1] = 2;
            ap.u[2] = a1;
            ap.u[3] = if a1 == 0 { a3 } else { a2 };
            ap.i[0] = 9;
            let r = op_e(408, 4, ap)?;
            if a1 == 0 {
                io.out[1] = p2u(r.p[0]);
                Ok(r.u[0])
            } else if a1 == 1 {
                Ok(0)
            } else {
                Ok(p2u(r.p[0]))
            }
        }
        26 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a4);
            ap.u[1] = 8;
            ap.u[2] = 2;
            ap.u[3] = a3;
            ap.i[0] = 10;
            ap.i[1] = io.i[2];
            let r = op_e(408, 4, ap)?;
            io.out[1] = p2u(r.p[1]);
            io.out[2] = r.u[0];
            Ok(p2u(r.p[0]))
        }
        27 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.p[4] = u2p(a4);
            ap.p[5] = u2p(a5);
            ap.p[6] = u2p(io.i[2] as u64);
            ap.u[1] = 3;
            ap.i[0] = 9;
            let r = op_e(408, 4, ap)?;
            io.out[1] = p2u(r.p[0]);
            Ok(r.u[0])
        }
        28 => match a1 {
            0 => {
                let mut ia = SiftApArgs::default();
                ia.u[0] = 3;
                ia.p[0] = u2p(a3);
                ia.i[0] = 1;
                let ng = ap_q(11, &mut ia);
                let mut td = SiftApArgs::default();
                td.u[0] = 23;
                td.i[0] = ng as i64;
                ap_op(404, &mut td)?;
                io.out[1] = p2u(td.p[0]);
                let es = fd_get(u2p(a0), FD_PLANSTATE_STATE);
                let pl = fd_get(u2p(es), FD_ESTATE_ES_PARAM_LIST_INFO);
                let sp = tfn(22, sift_agg_spec_unpack as *mut c_void, &[a2, pl])?;
                let rs = u64::from(crate::agg::plan::host::inlines::sift_agg_spec_reads_score(
                    u2p(sp),
                ));
                let [pw, ps] = fd_batch(
                    u2p(sp),
                    [FD_SIFTAGGSPEC_PAR_WORKERS, FD_SIFTAGGSPEC_PAR_STRATEGY],
                );
                io.out[2] = rs | ((ng as u32 as u64) << 32);
                io.out[3] = (pw as u32 as u64) | ((ps as u32 as u64) << 32);
                Ok(sp)
            }
            1 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = 8;
                ap.u[2] = 5;
                ap.i[0] = 10;
                let r = op_e(408, 4, ap)?;
                io.out[1] = r.u[0];
                Ok(p2u(r.p[0]))
            }
            2 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = 8;
                ap.u[2] = 3;
                ap.u[3] = a3;
                ap.i[0] = 10;
                let r = op_e(408, 4, ap)?;
                io.out[1] = p2u(r.p[1]);
                Ok(p2u(r.p[0]))
            }
            3 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.p[2] = u2p(a3);
                ap.u[1] = 8;
                ap.u[2] = 4;
                ap.i[0] = 10;
                let r = op_e(408, 4, ap)?;
                io.out[1] = r.u[1];
                Ok(r.u[0])
            }
            4 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 7;
                ap.u[3] = a2;
                ap.i[0] = 10;
                let r = op_e(408, 4, ap)?;
                io.out[1] = r.u[1];
                Ok(r.u[0])
            }
            5 => {
                let sl = u2p(fd_get(u2p(a0), FD_SCANSTATE_SS_SCANTUPLESLOT));
                let mut sa = SiftApArgs::default();
                sa.u[0] = 14;
                sa.p[0] = sl;
                ap_op(404, &mut sa)?;
                let mut ms = SiftApArgs::default();
                ms.u[0] = 19;
                ms.p[0] = sa.p[2];
                ms.i[0] = 1;
                ap_op(404, &mut ms)?;
                io.out[1] = p2u(ms.p[0]);
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 2;
                ap.i[0] = 10;
                Ok(p2u(op_e(408, 4, ap)?.p[0]))
            }
            6 => {
                io.out[1] = if a3 != 0 {
                    // ParallelContext.nworkers is read via try_fn/fd? Actually add simple check!
                    tfn(198, ptr::null_mut(), &[a3])?
                } else {
                    0
                };
                tfn(199, sift_vis_nblocks as *mut c_void, &[a2])
            }
            7 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 8;
                ap.u[3] = a2;
                ap.u[4] = a3;
                ap.u[5] = a4;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            8 => tfn(200, sift_state_query as *mut c_void, &[a2, a3, a4]),
            9 => {
                if a5 != 0 {
                    tfn(
                        201,
                        sift_plan_bind_bridge as *mut c_void,
                        &[a2, a3, a4, io.i[2] as u64, a5],
                    )
                } else {
                    tfn(
                        202,
                        sift_plan_bind as *mut c_void,
                        &[a2, a3, a4, io.i[2] as u64],
                    )
                }
            }
            10 => {
                let snap = fd_get(
                    u2p(fd_get(u2p(a0), FD_PLANSTATE_STATE)),
                    FD_ESTATE_ES_SNAPSHOT,
                );
                let mut sh_p = [0u64; 24];
                ap.p[0] = u2p(a0);
                ap.p[1] = sh_p.as_mut_ptr().cast();
                ap.i[0] = 0;
                let _ = op_e(408, 4, ap)?;
                tfn(
                    203,
                    sift_vis_begin as *mut c_void,
                    &[sh_p[8], a2, snap, a3, a4],
                )?;
                Ok(0)
            }
            11 => tfn(25, sift_agg_group_new as *mut c_void, &[a2, a3, a4]),
            12 => {
                tfn(31, sift_agg_group_finish as *mut c_void, &[a2])?;
                Ok(0)
            }
            13 => {
                tfn(31, sift_agg_group_free as *mut c_void, &[a2])?;
                Ok(0)
            }
            14 => {
                ap.u[0] = 14;
                ap.p[0] = u2p(a3);
                ap_op(404, &mut ap)?;
                tfn(
                    3,
                    sift_agg_group_next as *mut c_void,
                    &[a2, p2u(ap.p[0]), p2u(ap.p[1])],
                )
            }
            15 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 6;
                ap.u[4] = a3;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            16 => {
                ap.u[0] = 25;
                ap.p[0] = u2p(a2);
                ap_op(404, &mut ap)?;
                Ok(0)
            }
            17 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 9;
                ap.u[3] = a2;
                ap.u[4] = 2;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            18 => {
                ap.u[0] = 9;
                ap.p[0] = u2p(a0);
                ap_op(404, &mut ap)?;
                Ok(0)
            }
            19 => {
                ap.u[0] = 6;
                ap.i[0] = 5;
                ap.u[2] = 27;
                ap.p[0] = u2p(a2);
                ap_op(304, &mut ap)?;
                Ok(ap.u[0])
            }
            20 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 10;
                ap.i[0] = 10;
                let hs = op_e(408, 4, ap)?.p[0];
                let mut sa = SiftApArgs::default();
                sa.u[0] = 14;
                sa.p[0] = hs;
                ap_op(404, &mut sa)?;
                let mut td = SiftApArgs::default();
                td.u[0] = 15;
                td.p[0] = sa.p[2];
                td.i[0] = a2 as i64 - 1;
                ap_q(11, &mut td);
                Ok(td.u[0])
            }
            21 => {
                let [an, vb] =
                    fd_batch(u2p(a2), [FD_EXPLAINSTATE_ANALYZE, FD_EXPLAINSTATE_VERBOSE]);
                Ok(an | (vb << 1))
            }
            22 => {
                let qcx = fd_get(
                    u2p(fd_get(u2p(a0), FD_PLANSTATE_STATE)),
                    FD_ESTATE_ES_QUERY_CXT,
                );
                let ins = [a3, a4, 0, qcx];
                ap.u[0] = 7;
                ap.u[1] = 14;
                ap.p[0] = u2p(a2);
                ap.p[2] = ins.as_ptr().cast_mut().cast();
                ap_op(405, &mut ap)?;
                Ok(ap.u[0])
            }
            23 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 7;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            24 => {
                ap.u[0] = 8;
                ap.p[0] = u2p(a2);
                ap.p[1] = u2p(a3);
                ap.i[0] = a4 as i64;
                ap_op(404, &mut ap)?;
                Ok(0)
            }
            25 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.p[2] = u2p(a4);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 8;
                ap.u[4] = a3;
                ap.u[5] = a5;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            26 => Ok(u64::from(
                !crate::agg::plan::host::inlines::sift_ctype_is_c(a2)?,
            )),
            27 => {
                ap.p[0] = u2p(a2);
                ap.i[0] = 2;
                Ok(p2u(op_e(408, 2, ap)?.p[0]))
            }
            28 => Ok(fd_get(
                u2p(tfn(21, sift_col_rel as *mut c_void, &[a2])?),
                FD_SIFTCOLREL_FIRST,
            )),
            29 => {
                ap.p[0] = u2p(a2);
                ap.i[0] = 1;
                ap.u[0] = 1;
                ap_op(304, &mut ap)?;
                // Actually `rd_index->indnatts` via syscache or op_e(408, 2) -> let's use op_e(408, 2)!
                let mut r2 = SiftApArgs::default();
                r2.p[0] = u2p(a2);
                r2.i[0] = 2;
                let _ = r2;
                tfn(204, ptr::null_mut(), &[a2])
            }
            _ => match a2 {
                0 => {
                    ap.u[0] = 20;
                    ap.p[0] = u2p(a0);
                    ap.p[1] = u2p(a3);
                    ap.p[2] = u2p(a4);
                    ap_op(201, &mut ap)?;
                    Ok(0)
                }
                1 => {
                    let ins = [a5, a4];
                    ap.u[0] = 7;
                    ap.p[0] = u2p(a0);
                    ap.p[1] = u2p(a3);
                    ap.p[2] = ins.as_ptr().cast_mut().cast();
                    ap.i[0] = 2;
                    ap_op(406, &mut ap)?;
                    Ok(0)
                }
                2 => {
                    let ins = [a4];
                    ap.u[0] = 7;
                    ap.p[0] = u2p(a0);
                    ap.p[1] = u2p(a3);
                    ap.p[2] = ins.as_ptr().cast_mut().cast();
                    ap.i[0] = 1;
                    ap_op(406, &mut ap)?;
                    Ok(0)
                }
                _ => {
                    ap.p[0] = u2p(a0);
                    ap.p[1] = u2p(a3);
                    ap.p[2] = u2p(a4);
                    ap.p[3] = u2p(a5);
                    ap.u[1] = 8;
                    ap.u[2] = 10;
                    ap.u[3] = 9;
                    ap.i[0] = 10;
                    Ok(p2u(op_e(408, 4, ap)?.p[0]))
                }
            },
        },
        _ => match a1 {
            0 => tfn(1, sift_iter_next as *mut c_void, &[a2, a3]),
            1 => {
                tfn(
                    205,
                    sift_vis_blocks_allvisible as *mut c_void,
                    &[a2, a3, a4, a5],
                )?;
                Ok(0)
            }
            2 => tfn(206, sift_vis_filter_page as *mut c_void, &[a2, a3, a4]),
            3 => tfn(0, u2p(a2), &[a3]),
            4 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = 0;
                ap.u[2] = a3;
                ap.u[3] = a4;
                ap.i[0] = 10;
                ap.i[1] = io.i[2];
                let r = op_e(408, 4, ap)?;
                io.out[1] = r.u[1];
                io.out[2] = r.u[2];
                Ok(r.u[0])
            }
            5 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 0;
                ap.u[4] = a3;
                ap.i[0] = 10;
                Ok(op_e(408, 4, ap)?.u[0])
            }
            6 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.p[2] = u2p(a3);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 3;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            7 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.p[2] = u2p(a3);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 4;
                ap.i[0] = 10;
                Ok(op_e(408, 4, ap)?.u[0])
            }
            8 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 5;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            9 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 1;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            10 => {
                let mut sh_p = [0u64; 24];
                ap.p[0] = u2p(a0);
                ap.p[1] = sh_p.as_mut_ptr().cast();
                ap.i[0] = 0;
                let _ = op_e(408, 4, ap)?;
                tfn(31, sift_vis_end as *mut c_void, &[sh_p[8]])?;
                Ok(0)
            }
            11 => {
                tfn(31, sift_hybrid_end as *mut c_void, &[a2])?;
                Ok(0)
            }
            12 => tfn(183, sift_hybrid_a_accept as *mut c_void, &[a2, a3]),
            13 => tfn(199, sift_plan_dir_version as *mut c_void, &[a2]),
            14 => {
                tfn(31, sift_rank_end as *mut c_void, &[a2])?;
                Ok(0)
            }
            15 => {
                tfn(31, sift_iter_end as *mut c_void, &[a2])?;
                Ok(0)
            }
            16 => {
                tfn(31, sift_state_close as *mut c_void, &[a2])?;
                Ok(0)
            }
            17 => {
                io.f[0] = f64::from_bits(tfn(41, sift_plan_docs as *mut c_void, &[a2])?);
                io.f[1] = f64::from_bits(tfn(41, sift_plan_est_postings as *mut c_void, &[a2])?);
                Ok(0)
            }
            18 => tfn(126, sift_par_estimate as *mut c_void, &[a2]),
            19 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 6;
                ap.u[3] = 0;
                ap.i[0] = 10;
                Ok(op_e(408, 4, ap)?.u[0])
            }
            20 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 6;
                ap.u[3] = 1;
                ap.i[0] = 10;
                let _ = op_e(408, 4, ap)?;
                Ok(0)
            }
            21 => tfn(207, ptr::null_mut(), &[a2]),
            22 => match a2 {
                0 => {
                    ap.u[0] = 16;
                    ap.i[0] = 3;
                    ap.d[0] = io.f[0];
                    ap_op(106, &mut ap)?;
                    Ok(ap.u[0])
                }
                1 => {
                    ap.u[0] = 9;
                    ap.u[1] = a3;
                    ap_op(106, &mut ap)?;
                    io.f[0] = ap.d[0];
                    Ok(0)
                }
                2 => {
                    ap.u[0] = 12;
                    ap.u[1] = a3;
                    ap.u[2] = 1;
                    ap.i[0] = a4 as i64;
                    ap_op(107, &mut ap)?;
                    Ok(ap.u[0])
                }
                _ => {
                    io.f[0] = f64::from_bits(a3);
                    Ok(0)
                }
            },
            _ => Ok(fd_get(u2p(a2), FD_SIFTAGGSPEC_LOCK_K)),
        },
    }
}
