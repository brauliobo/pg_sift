#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::plan::host::inlines::{host_op, pack, pointer_op};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn hyb_exec_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let k = io.i[0];
    let mut ap = SiftApArgs::default();
    match k {
        0 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], i = [0]);
            Ok(p2u(op_e(operations::star_exec, 4, ap)?.p[0]))
        }
        1 => {
            pack!(ap, p = [a0, a1, a2, a3].map(u2p), i = [1]);
            op_e(operations::star_exec, 4, ap).map(|_| 0)
        }
        2 => match a3 {
            1 => {
                let opened = if a2 != 0 {
                    pg_leaf::table_open(a1, 1)?
                } else {
                    pg_leaf::index_open(a1, 1)?
                };
                Ok(p2u(opened))
            }
            2 => {
                if a2 != 0 {
                    pg_leaf::table_close(u2p(a1), 1)?
                } else {
                    pg_leaf::index_close(u2p(a1), 1)?
                };
                Ok(0)
            }
            _ => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2], i = [2]);
                let r = op_e(operations::star_exec, 4, ap)?;
                io.out[1..3].copy_from_slice(&[p2u(r.p[1]), r.u[0]]);
                Ok(p2u(r.p[0]))
            }
        },
        3 => {
            pack!(ap, p = [a0, a1, a2].map(u2p), i = [3]);
            let r = op_e(operations::star_exec, 4, ap)?;
            io.out[1..4].copy_from_slice(&[p2u(r.p[1]), p2u(r.p[2]), p2u(r.p[3])]);
            Ok(p2u(r.p[0]))
        }
        5 => {
            pack!(ap, p = [a0, a1, a2].map(u2p), i = [4]);
            let r = op_e(operations::star_exec, 4, ap)?;
            io.out[1..4].copy_from_slice(&[p2u(r.p[1]), r.u[0], r.u[1]]);
            Ok(p2u(r.p[0]))
        }
        6 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2, a3], i = [6]);
            let r = op_e(operations::star_exec, 4, ap)?;
            io.out[1] = r.u[1];
            Ok(r.u[0])
        }
        7 => {
            pack!(
                ap,
                p = [a0, a1, a3].map(u2p),
                u[1] = [a2],
                u[3] = [a4],
                i = [5]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
            io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
            Ok(r.u[0])
        }
        8 => {
            pack!(ap, p = [a0, a3, a4].map(u2p), u[1] = [a1, a2], i = [7]);
            op_e(operations::star_exec, 4, ap).map(|_| 0)
        }
        9 => {
            pack!(
                ap,
                p = [
                    u2p(a0),
                    u2p(if a1 == 0 { a3 } else { a2 }),
                    u2p(a3),
                    u2p(if a1 == 1 { a4 } else { a5 }),
                    u2p(a5)
                ],
                u[1] = [a1, if a1 == 0 { a2 } else { a4 }, a4],
                i = [8]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
            if a1 == 0 {
                io.out[1] = p2u(r.p[1]);
                Ok(p2u(r.p[0]))
            } else if a1 == 1 {
                io.out[1] = r.u[1];
                Ok(r.u[0])
            } else {
                io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
                Ok(r.u[0])
            }
        }
        10 => {
            pack!(ap, p = [a0, a1, a2, a4].map(u2p), u[1] = [2, a3], i = [10]);
            Ok(p2u(op_e(operations::star_exec, 4, ap)?.p[0]))
        }
        11 => {
            pack!(
                ap,
                p = [u2p(a0), u2p(a1)],
                u[1] = [3, a3, a4],
                i = [10, a2 as i64]
            );
            Ok(p2u(op_e(operations::star_exec, 4, ap)?.p[0]))
        }
        12 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [4, a2], i = [10]);
            Ok(p2u(op_e(operations::star_exec, 4, ap)?.p[0]))
        }
        13 => {
            pack!(
                ap,
                p = [u2p(a0), u2p(a1)],
                u[1] = [5, a2, a3, a4, a5],
                i = [10]
            );
            Ok(p2u(op_e(operations::star_exec, 4, ap)?.p[0]))
        }
        14 => {
            let br = invoke::call!(sift_hybrid_a_bridge, ptr_ptr_bool_bool, a1, 0, 0)?;
            // read stats.{empty, point} via op 29 sub 21? Actually SiftHybridRun.stats is at offset via sub 21!
            let st = invoke::hybrid_stats_flags(a1)?;
            io.out[1] = st;
            Ok(br)
        }
        15 => {
            pack!(
                ap,
                p = [a0, a1, a3].map(u2p),
                u[1] = [6, a2, a3, a4],
                i = [10, a4 as i64]
            );
            Ok(op_e(operations::star_exec, 4, ap)?.u[0])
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
            pack!(ap, u[3] = [a4], i = [10]);
            let r = op_e(operations::star_exec, 4, ap)?;
            if a3 == 1 {
                io.f[0] = r.d[0];
            }
            Ok(r.u[0])
        }
        17 => {
            pack!(ap, p = [u2p(a0)], u[1] = [8, 9, a1, 0], i = [10]);
            let r = op_e(operations::star_exec, 4, ap)?;
            io.out[1] = r.u[1];
            Ok(r.u[0])
        }
        18 => {
            pack!(
                ap,
                p = [a0, a1, a2, a3].map(u2p),
                u[1] = [1, a4, a3],
                i = [10]
            );
            Ok(op_e(operations::star_exec, 4, ap)?.u[0])
        }
        19 => {
            pack!(
                ap,
                p = [u2p(a0), u2p(a1)],
                u[1] = [8, 9],
                u[4] = [1],
                i = [10]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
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
            io.f[0] = op_e(operations::star_exec, 4, ap)?.d[0];
            Ok(0)
        }
        21 => {
            pack!(
                ap,
                p = [a0, a2, a3, a4, a5].map(u2p),
                u[1] = [1, a1],
                i = [9]
            );
            op_e(operations::star_exec, 4, ap).map(|_| 0)
        }
        22 => {
            pack!(
                ap,
                p = [a0, a1, a3, a4, a5, io.i[2] as u64, io.i[3] as u64].map(u2p),
                u[1] = [7, a2],
                i = [10, io.f[0] as i64]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
            if a2 == 0 {
                io.out[1..3].copy_from_slice(&[p2u(r.p[1]), r.u[0]]);
                Ok(p2u(r.p[0]))
            } else {
                Ok(0)
            }
        }
        23 => {
            pack!(
                ap,
                p = [a0, a1, a2, a3, a4].map(u2p),
                u[1] = [8, 0],
                i = [10]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
            let g7 = crate::plan::host::snapshot::store_settings();
            io.out[1..4].copy_from_slice(&[r.u[1], r.u[2], r.u[3]]);
            io.f = [
                r.d[0],
                ((g7.slot_sizes >> 32) & 0xFFFF) as f64,
                ((g7.slot_sizes >> 16) & 0xFFFF) as f64,
                ((g7.slot_sizes >> 48) & 0xFFFF) as f64,
            ];
            Ok(r.u[0])
        }
        24 => {
            pack!(
                ap,
                p = [a0, a1, a2, a4].map(u2p),
                u[1] = [8, 1, a3, a5],
                d = [io.f[0]],
                i = [10, io.i[2]]
            );
            Ok(op_e(operations::star_exec, 4, ap)?.u[0])
        }
        25 => {
            pack!(
                ap,
                p = [u2p(a0), u2p(a2)],
                u[1] = [2, a1, if a1 == 0 { a3 } else { a2 }],
                i = [9]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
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
            pack!(
                ap,
                p = [a0, a1, a2, a4].map(u2p),
                u[1] = [8, 2, a3],
                i = [10, io.i[2]]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
            io.out[1..3].copy_from_slice(&[p2u(r.p[1]), r.u[0]]);
            Ok(p2u(r.p[0]))
        }
        27 => {
            pack!(
                ap,
                p = [a0, a1, a2, a3, a4, a5, io.i[2] as u64].map(u2p),
                u[1] = [3],
                i = [9]
            );
            let r = op_e(operations::star_exec, 4, ap)?;
            io.out[1] = p2u(r.p[0]);
            Ok(r.u[0])
        }
        28 => match a1 {
            0 => {
                let ng = inspect::integer_value(u2p(a3));
                let td = pg_leaf::template_desc(ng as i64)?;
                io.out[1] = p2u(td);
                let es = fd_get(u2p(a0), FD_PLANSTATE_STATE);
                let pl = fd_get(u2p(es), FD_ESTATE_ES_PARAM_LIST_INFO);
                let sp =
                    crate::ile::host_spec::spec_unpack_impl(a2 as *mut _, pl as *mut _)? as u64;
                let rs = u64::from(crate::plan::host::inlines::sift_agg_spec_reads_score(u2p(
                    sp,
                )));
                let [pw, ps] = fd_batch(
                    u2p(sp),
                    [FD_SIFTAGGSPEC_PAR_WORKERS, FD_SIFTAGGSPEC_PAR_STRATEGY],
                );
                io.out[2] = rs | ((ng as u32 as u64) << 32);
                io.out[3] = (pw as u32 as u64) | ((ps as u32 as u64) << 32);
                Ok(sp)
            }
            1 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [8, 5], i = [10]);
                let r = op_e(operations::star_exec, 4, ap)?;
                io.out[1] = r.u[0];
                Ok(p2u(r.p[0]))
            }
            2 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [8, 3, a3], i = [10]);
                let r = op_e(operations::star_exec, 4, ap)?;
                io.out[1] = p2u(r.p[1]);
                Ok(p2u(r.p[0]))
            }
            3 => {
                pack!(ap, p = [a0, a2, a3].map(u2p), u[1] = [8, 4], i = [10]);
                let r = op_e(operations::star_exec, 4, ap)?;
                io.out[1] = r.u[1];
                Ok(r.u[0])
            }
            4 => {
                pack!(ap, p = [u2p(a0)], u[1] = [8, 7, a2], i = [10]);
                let r = op_e(operations::star_exec, 4, ap)?;
                io.out[1] = r.u[1];
                Ok(r.u[0])
            }
            5 => {
                let sl = u2p(fd_get(u2p(a0), FD_SCANSTATE_SS_SCANTUPLESLOT));
                let sa = pg_leaf::slot_info(sl, 0)?;
                let ms = pg_leaf::single_slot(sa.desc, 1)?;
                io.out[1] = p2u(ms);
                pack!(ap, p = [u2p(a0)], u[1] = [8, 10, 2], i = [10]);
                Ok(p2u(op_e(operations::star_exec, 4, ap)?.p[0]))
            }
            6 => {
                io.out[1] = if a3 != 0 {
                    // ParallelContext.nworkers is read via try_fn/fd? Actually add simple check!
                    invoke::worker_count(a3)?
                } else {
                    0
                };
                invoke::call!(sift_vis_nblocks, u32_ptr, a2)
            }
            7 => {
                pack!(ap, p = [u2p(a0)], u[1] = [8, 8, a2, a3, a4], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            8 => invoke::call!(sift_state_query, ptr_ptr_ptr_u32, a2, a3, a4),
            9 => {
                if a5 != 0 {
                    invoke::call!(
                        sift_plan_bind_bridge,
                        ptr_ptr_ptr_int_int_ptr,
                        a2,
                        a3,
                        a4,
                        io.i[2] as u64,
                        a5
                    )
                } else {
                    invoke::call!(
                        sift_plan_bind,
                        ptr_ptr_ptr_int_int,
                        a2,
                        a3,
                        a4,
                        io.i[2] as u64
                    )
                }
            }
            10 => {
                let snap = fd_get(
                    u2p(fd_get(u2p(a0), FD_PLANSTATE_STATE)),
                    FD_ESTATE_ES_SNAPSHOT,
                );
                let mut sh_p = [0u64; 24];
                pack!(ap, p = [u2p(a0), sh_p.as_mut_ptr().cast()], i = [0]);
                let _ = op_e(operations::star_exec, 4, ap)?;
                invoke::call!(
                    sift_vis_begin,
                    void_ptr_ptr_ptr_ptr_u32,
                    sh_p[8],
                    a2,
                    snap,
                    a3,
                    a4
                )?;
                Ok(0)
            }
            11 => invoke::call!(sift_agg_group_new, ptr_ptr_ptr_ptr, a2, a3, a4),
            12 => invoke::call!(sift_agg_group_finish, void_ptr, a2).map(|_| 0),
            13 => invoke::call!(sift_agg_group_free, void_ptr, a2).map(|_| 0),
            14 => {
                let ap = pg_leaf::slot_info(u2p(a3), 0)?;
                invoke::call!(
                    sift_agg_group_next,
                    bool_ptr_ptr_ptr,
                    a2,
                    p2u(ap.values),
                    p2u(ap.nulls)
                )
            }
            15 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [8, 10, 6, a3], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            16 => {
                crate::plan::host::inlines::sift_tupdesc_finalize(u2p(a2))?;
                Ok(0)
            }
            17 => {
                pack!(ap, p = [u2p(a0)], u[1] = [8, 9, a2, 2], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            18 => pg_leaf::custom_rescan(u2p(a0)).map(|_| 0),
            19 => {
                ap.u[0] = 6;
                ap.i[0] = 5;
                ap.u[2] = 27;
                ap.p[0] = u2p(a2);
                operations::scope_catalog(&mut ap)?;
                Ok(ap.u[0])
            }
            20 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = 8;
                ap.u[2] = 10;
                ap.u[3] = 10;
                ap.i[0] = 10;
                let hs = op_e(operations::star_exec, 4, ap)?.p[0];
                let sa = pg_leaf::slot_info(hs, 0)?;
                let tuple_attr = inspect::tuple_attr(sa.desc, a2 as i64 - 1);
                Ok(tuple_attr.ty)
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
                operations::scope_exec(&mut ap)?;
                Ok(ap.u[0])
            }
            23 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [8, 10, 7], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            24 => {
                pg_leaf::runtime_keys(u2p(a2), u2p(a3), a4 as i64)?;
                Ok(0)
            }
            25 => {
                pack!(
                    ap,
                    p = [a0, a2, a4].map(u2p),
                    u[1] = [8, 10, 8, a3, a5],
                    i = [10]
                );
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            26 => Ok(u64::from(!crate::plan::host::inlines::sift_ctype_is_c(a2)?)),
            27 => {
                pack!(ap, p = [u2p(a2)], i = [2]);
                Ok(p2u(op_e(operations::star_exec, 2, ap)?.p[0]))
            }
            28 => Ok(fd_get(
                u2p(invoke::call!(sift_col_rel, ptr_ptr, a2)?),
                FD_SIFTCOLREL_FIRST,
            )),
            29 => {
                host_op!(ap, scope_catalog, p = [u2p(a2)], i = [1], u = [1])?;
                // Actually `rd_index->indnatts` via syscache or op_e(operations::star_exec, 2) -> let's use op_e(operations::star_exec, 2)!
                let mut r2 = SiftApArgs::default();
                r2.p[0] = u2p(a2);
                r2.i[0] = 2;
                let _ = r2;
                invoke::index_attributes(a2)
            }
            _ => match a2 {
                0 => {
                    pg_leaf::explain_text(u2p(a0), u2p(a3), u2p(a4))?;
                    Ok(0)
                }
                1 => {
                    let ins = [a5, a4];
                    host_op!(
                        ap,
                        join_exec,
                        u = [7],
                        p = [u2p(a0), u2p(a3), ins.as_ptr().cast_mut().cast()],
                        i = [2]
                    )?;
                    Ok(0)
                }
                2 => {
                    let ins = [a4];
                    host_op!(
                        ap,
                        join_exec,
                        u = [7],
                        p = [u2p(a0), u2p(a3), ins.as_ptr().cast_mut().cast()],
                        i = [1]
                    )?;
                    Ok(0)
                }
                _ => {
                    pack!(
                        ap,
                        p = [a0, a3, a4, a5].map(u2p),
                        u[1] = [8, 10, 9],
                        i = [10]
                    );
                    Ok(p2u(op_e(operations::star_exec, 4, ap)?.p[0]))
                }
            },
        },
        _ => match a1 {
            0 => invoke::call!(sift_iter_next, bool_ptr_ptr, a2, a3),
            1 => {
                invoke::call!(
                    sift_vis_blocks_allvisible,
                    void_ptr_ptr_u32_ptr,
                    a2,
                    a3,
                    a4,
                    a5
                )?;
                Ok(0)
            }
            2 => invoke::call!(sift_vis_filter_page, int_ptr_u32_ptr, a2, a3, a4),
            3 => invoke::bool_ptr(u2p(a2), a3),
            4 => {
                pack!(
                    ap,
                    p = [u2p(a0), u2p(a2)],
                    u[1] = [0, a3, a4],
                    i = [10, io.i[2]]
                );
                let r = op_e(operations::star_exec, 4, ap)?;
                io.out[1..3].copy_from_slice(&[r.u[1], r.u[2]]);
                Ok(r.u[0])
            }
            5 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [8, 10, 0, a3], i = [10]);
                Ok(op_e(operations::star_exec, 4, ap)?.u[0])
            }
            6 => {
                pack!(ap, p = [a0, a2, a3].map(u2p), u[1] = [8, 10, 3], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            7 => {
                pack!(ap, p = [a0, a2, a3].map(u2p), u[1] = [8, 10, 4], i = [10]);
                Ok(op_e(operations::star_exec, 4, ap)?.u[0])
            }
            8 => {
                pack!(ap, p = [u2p(a0), u2p(a2)], u[1] = [8, 10, 5], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            9 => {
                pack!(ap, p = [u2p(a0)], u[1] = [8, 10, 1], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            10 => {
                let mut sh_p = [0u64; 24];
                pack!(ap, p = [u2p(a0), sh_p.as_mut_ptr().cast()], i = [0]);
                let _ = op_e(operations::star_exec, 4, ap)?;
                invoke::call!(sift_vis_end, void_ptr, sh_p[8])?;
                Ok(0)
            }
            11 => invoke::call!(sift_hybrid_end, void_ptr, a2).map(|_| 0),
            12 => invoke::call!(sift_hybrid_a_accept, bool_ptr_u64, a2, a3),
            13 => invoke::call!(sift_plan_dir_version, u32_ptr, a2),
            14 => invoke::call!(sift_rank_end, void_ptr, a2).map(|_| 0),
            15 => invoke::call!(sift_iter_end, void_ptr, a2).map(|_| 0),
            16 => invoke::call!(sift_state_close, void_ptr, a2).map(|_| 0),
            17 => {
                io.f[0] = f64::from_bits(invoke::call!(sift_plan_docs, f64_ptr, a2)?);
                io.f[1] = f64::from_bits(invoke::call!(sift_plan_est_postings, f64_ptr, a2)?);
                Ok(0)
            }
            18 => invoke::call!(sift_par_estimate, u64_int, a2),
            19 => {
                pack!(ap, p = [u2p(a0)], u[1] = [8, 6, 0], i = [10]);
                Ok(op_e(operations::star_exec, 4, ap)?.u[0])
            }
            20 => {
                pack!(ap, p = [u2p(a0)], u[1] = [8, 6, 1], i = [10]);
                op_e(operations::star_exec, 4, ap).map(|_| 0)
            }
            21 => invoke::hybrid_stats(a2),
            22 => match a2 {
                0 => {
                    let ap = pg_leaf::float4(io.f[0])?;
                    Ok(ap)
                }
                1 => {
                    let ap = pg_leaf::widen(a3)?;
                    io.f[0] = ap;
                    Ok(0)
                }
                2 => {
                    let ap = pg_leaf::numeric_key(a3, 1, a4 as i64)?;
                    Ok(ap.key)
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
