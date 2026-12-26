#![allow(unused_imports)]
use super::*;

pub(crate) fn star_leaves_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let i1 = io.i[1];
    let [a0, a1, a2, a3, a4, _] = io.a;
    let mut ap = SiftApArgs::default();
    match sub {
        0 => {
            ap.p[0] = u2p(a0);
            ap.i[0] = 0;
            let r = op_e(408, 2, ap)?;
            io.out[1] = p2u(r.p[0]);
            io.out[2] = p2u(r.p[1]);
            io.out[3] = p2u(r.p[2]);
            Ok(r.u[0])
        }
        1 => {
            let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
            match i1 {
                2 => {
                    let rd = fd_get(u2p(a0), FD_INDEXSCANSTATE_ISS_RELATIONDESC);
                    let [iob, iqo, qual, idx] = fd_batch(
                        pl,
                        [
                            FD_INDEXSCAN_INDEXORDERBY,
                            FD_INDEXSCAN_INDEXQUALORIG,
                            FD_PLAN_QUAL,
                            FD_INDEXSCAN_INDEXID,
                        ],
                    );
                    if rd == 0 || iob != 0 {
                        return Ok(0);
                    }
                    io.out[1] = iqo;
                    io.out[2] = qual;
                    io.out[3] = idx;
                    Ok(rd)
                }
                3 => {
                    let [bmo, qual] =
                        fd_batch(pl, [FD_BITMAPHEAPSCAN_BITMAPQUALORIG, FD_PLAN_QUAL]);
                    io.out[1] = bmo;
                    io.out[2] = qual;
                    Ok(fd_get(u2p(a0), FD_PLANSTATE_LEFTTREE))
                }
                4 => {
                    let rd = fd_get(u2p(a0), FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC);
                    let [iob, itl, iq, rq] = fd_batch(
                        pl,
                        [
                            FD_INDEXONLYSCAN_INDEXORDERBY,
                            FD_INDEXONLYSCAN_INDEXTLIST,
                            FD_INDEXONLYSCAN_INDEXQUAL,
                            FD_INDEXONLYSCAN_RECHECKQUAL,
                        ],
                    );
                    if rd == 0 || iob != 0 {
                        return Ok(0);
                    }
                    io.out[1] = itl;
                    io.out[2] = iq;
                    io.out[3] = rq;
                    Ok(rd)
                }
                _ => Ok(fd_get(pl, FD_PLAN_QUAL)),
            }
        }
        2 => {
            ap.p[0] = u2p(a0);
            ap.i[0] = 1;
            let r = op_e(408, 2, ap)?;
            io.out[1] = p2u(r.p[0]);
            io.out[2] = r.u[1];
            Ok(r.u[0])
        }
        3 => {
            ap.u[0] = 15;
            ap.p[0] = u2p(a1);
            ap.i[0] = i1 - 1;
            ap_q(11, &mut ap);
            let mut va = SiftApArgs::default();
            va.u[0] = 1;
            va.u[1] = 1;
            va.u[2] = ap.u[0];
            va.u[3] = ap.u[2];
            va.i[0] = i1;
            va.i[1] = ap.u[1] as i64;
            let v = ap_host::make_node_op(&mut va)?;
            tfn(58, sift_agg_input_add_value as *mut c_void, &[a0, p2u(v)])
        }
        4 => match i1 {
            0 => {
                let ops = tfn(
                    27,
                    sift_store_ops_for_oid as *mut c_void,
                    &[a0, u64::from(a1 != 0)],
                )?;
                if ops == 0 {
                    return Ok(0);
                }
                let nm = fd_get(u2p(ops), FD_SIFTSTOREOPS_NAME);
                io.out[1] = u64::from(
                    nm != 0 && unsafe { CStr::from_ptr(u2p(nm).cast()) }.to_bytes() == b"f1",
                );
                Ok(1)
            }
            1 => {
                ap.u[0] = 20;
                ap.u[1] = a0;
                ap.i[0] = 1; // AccessShareLock
                ap_op(103, &mut ap)?;
                let ix = ap.p[0];
                let mut r2 = SiftApArgs::default();
                r2.p[0] = ix;
                r2.i[0] = 2;
                let r = op_e(408, 2, r2)?;
                io.out[1] = r.u[2];
                Ok(p2u(ix))
            }
            2 => {
                tfn(32, sift_agg_input_init_rel as *mut c_void, &[a2, a3])?;
                Ok(0)
            }
            3 => {
                tfn(32, sift_agg_input_init_table as *mut c_void, &[a2, a3])?;
                Ok(0)
            }
            4 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a2);
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                Ok(0)
            }
            _ => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a2);
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                Ok(0)
            }
        },
        5 => {
            ap.u[0] = if a1 != 0 { 18 } else { 20 };
            ap.u[1] = a0;
            ap.i[0] = 1;
            ap_op(103, &mut ap)?;
            let r = ap.p[0];
            let snap = fd_get(u2p(a2), FD_ESTATE_ES_SNAPSHOT);
            tfn(
                146,
                sift_agg_source_enter as *mut c_void,
                &[p2u(r), u64::from(a1 != 0), snap],
            )?;
            io.out[1] = tfn(123, sift_agg_rel_open as *mut c_void, &[a2, a3, a4, 0])?;
            Ok(p2u(r))
        }
        6 => {
            let atts = ast_op(34, u2p(a0), ptr::null_mut(), ptr::null_mut(), a1, 0, 0, 0)?.p[0];
            Ok(p2u(if a2 != 0 {
                ap_host::bms_op(5, u2p(a2), atts, 0, 0)?
            } else {
                atts
            }))
        }
        7 => {
            ap.u[0] = 17;
            ap.p[0] = u2p(a0);
            ap_op(103, &mut ap)?;
            Ok(p2u(ap.p[0]))
        }
        8 => {
            ap.u[0] = 16;
            ap.p[0] = u2p(a0);
            ap_op(103, &mut ap)?;
            Ok(p2u(ap.p[0]))
        }
        9 => Ok(list_q(3, u2p(a0), i1, ptr::null_mut(), 0)),
        10 => {
            ap.u[0] = 10;
            ap.p[0] = u2p(a0);
            ap_q(11, &mut ap);
            Ok(ap.u[4])
        }
        11 => {
            tfn(32, sift_agg_input_bind as *mut c_void, &[a0, a1])?;
            Ok(0)
        }
        12 => {
            ap.u[0] = 14;
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap_op(406, &mut ap)?;
            Ok(ap.u[0])
        }
        13 => {
            ap.u[0] = 15;
            ap.p[0] = u2p(a0);
            ap.u[1] = a1;
            ap.u[2] = a2;
            ap.i[0] = 1;
            ap_op(406, &mut ap)?;
            Ok(0)
        }
        14 => {
            ap.u[0] = 15;
            ap.p[0] = u2p(a0);
            ap_op(406, &mut ap)?;
            Ok(0)
        }
        15 => Ok(fd_get(u2p(a0), FD_PLANSTATE_STATE)),
        16 => Ok(fd_get(u2p(a0), FD_ESTATE_ES_PARAM_LIST_INFO)),
        17 => Ok(fd_get(
            u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN)),
            FD_INDEXONLYSCAN_INDEXID,
        )),
        _ => Ok(fd_get(u2p(a0), FD_ESTATE_ES_QUERY_CXT)),
    }
}

pub(crate) fn star_run_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let i1 = io.i[1];
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let mut ap = SiftApArgs::default();
    match sub {
        0 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a2);
            ap.p[2] = u2p(a3);
            ap.p[3] = u2p(a5);
            ap.u[1] = a1;
            ap.u[2] = a4;
            ap.i[0] = 4;
            ap.i[1] = i1;
            Ok(op_e(408, 2, ap)?.u[0])
        }
        1 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.i[0] = 13;
            ap.i[1] = i1;
            let r = op_e(408, 3, ap)?;
            if i1 == 0 {
                io.out[1] = p2u(r.p[1]);
                io.out[2] = p2u(r.p[2]);
                io.out[3] = p2u(r.p[3]);
                Ok(p2u(r.p[0]))
            } else if i1 == 1 {
                Ok(r.u[0])
            } else {
                io.out[1] = p2u(r.p[0]);
                Ok(0)
            }
        }
        2 => match i1 {
            0 => {
                let [qcx, css] = fd_batch(u2p(a0), [FD_SIFTAGGSTARRUN_QCX, FD_SIFTAGGSTARRUN_CSS]);
                let old = mem_op(6, u2p(qcx), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                let pl = u2p(fd_get(u2p(css), FD_PLANSTATE_PLAN));
                let es = fd_get(u2p(css), FD_PLANSTATE_STATE);
                let cp = list_q(
                    1,
                    u2p(fd_get(pl, FD_CUSTOMSCAN_CUSTOM_PLANS)),
                    a1 as i64,
                    ptr::null_mut(),
                    0,
                );
                ap.u[0] = 0;
                ap.p[0] = u2p(cp);
                ap.p[1] = u2p(es);
                ap.i[0] = 0;
                ap_op(404, &mut ap)?;
                let ps = ap.p[0];
                let cps = u2p(fd_get(u2p(css), FD_CUSTOMSCANSTATE_CUSTOM_PS));
                let nw = list_op(0, cps, ps, 0, 0)?.p[0];
                fd_set(u2p(css), FD_CUSTOMSCANSTATE_CUSTOM_PS, p2u(nw));
                let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                Ok(p2u(ps))
            }
            1 => {
                let css = fd_get(u2p(a0), FD_SIFTAGGSTARRUN_CSS);
                Ok(if css != 0 {
                    fd_get(u2p(css), FD_CUSTOMSCANSTATE_CUSTOM_PS)
                } else {
                    0
                })
            }
            2..=5 => {
                let pss = fd_addr(u2p(a0), FD_SIFTAGGSTARRUN_PS);
                let ps = arr_rw(pss, 8, a1, false, 0);
                if ps == 0 {
                    return Ok(0);
                }
                match i1 {
                    2 => Ok(u64::from(fd_get(u2p(ps), FD_PLANSTATE_CHGPARAM) != 0)),
                    3 => {
                        let [es, pl] = fd_batch(u2p(ps), [FD_PLANSTATE_STATE, FD_PLANSTATE_PLAN]);
                        let pst = fd_get(u2p(es), FD_ESTATE_ES_PLANNEDSTMT);
                        Ok(u64::from(
                            tfn(1, sift_agg_subplan_is_quiet as *mut c_void, &[pst, pl])? == 0,
                        ))
                    }
                    4 => {
                        let pl = fd_get(u2p(ps), FD_PLANSTATE_PLAN);
                        Ok(if pl != 0 {
                            fd_get(u2p(pl), FD_PLAN_TOTAL_COST)
                        } else {
                            0
                        })
                    }
                    _ => {
                        let pl = fd_get(u2p(ps), FD_PLANSTATE_PLAN);
                        if pl == 0 {
                            return Ok(0);
                        }
                        let [pw, pr] = fd_batch(u2p(pl), [FD_PLAN_PLAN_WIDTH, FD_PLAN_PLAN_ROWS]);
                        io.out[1] = (pw as i64).max(0) as u64;
                        Ok(pr)
                    }
                }
            }
            _ => {
                fd_set(u2p(a1), FD_SIFTAGGPIPE_HELD, a2 & 0xFFFF_FFFF);
                Ok(0)
            }
        },
        3 => match i1 {
            0 => {
                tfn(169, sift_star_shape_of as *mut c_void, &[a0, a1, a2, a3])?;
                Ok(0)
            }
            1 => {
                tfn(31, sift_star_dim_free as *mut c_void, &[a0])?;
                Ok(0)
            }
            2 => {
                tfn(31, sift_star_dim_finish as *mut c_void, &[a0])?;
                Ok(0)
            }
            3 => tfn(1, sift_star_dim_add as *mut c_void, &[a0, a1]),
            4 => tfn(1, sift_star_dim_add_key as *mut c_void, &[a0, a1]),
            5 => Ok(crate::agg::plan::host::inlines::sift_star_dim_peak_extra(
                u2p(a0),
            )),
            6 => Ok(u64::from(
                crate::agg::plan::host::inlines::sift_star_dense_shape(u2p(a0)),
            )),
            7 => tfn(
                170,
                sift_star_take_row as *mut c_void,
                &[a0, a1, a2, a3, u64::from(a4 != 0), a5],
            ),
            8 => tfn(0, sift_star_intersect_empty as *mut c_void, &[a0]),
            _ => {
                // SAGG_SRC_ATTR == 0, SAGG_SRC_ELEM == 2
                let src = if a1 != 0 { 0u64 } else { 2u64 };
                if a1 != 0 {
                    tfn(
                        171,
                        sift_star_intersect_pushes as *mut c_void,
                        &[a0, src, 1, a2, a3, a4, a5, io.i[2] as u64],
                    )
                } else {
                    tfn(
                        171,
                        sift_star_intersect_pushes as *mut c_void,
                        &[a0, src, 0, a2, 0, a3, a4, a5],
                    )
                }
            }
        },
        4 => match i1 {
            0 => tfn(21, sift_star_radix_new as *mut c_void, &[a0]),
            1 => {
                tfn(31, sift_star_radix_free as *mut c_void, &[a0])?;
                Ok(0)
            }
            2 => {
                tfn(
                    172,
                    sift_star_radix_put as *mut c_void,
                    &[a0, a1, a2, u64::from(a3 != 0)],
                )?;
                Ok(0)
            }
            3 => {
                tfn(148, sift_star_radix_spill_dim as *mut c_void, &[a0, a1, a2])?;
                Ok(0)
            }
            4 => {
                let mut g7 = SiftApArgs::default();
                g7.u[0] = 7;
                ap_q(10, &mut g7);
                let maxp = (g7.u[0] >> 32) & 0xFFFF;
                let mut ok = false;
                let r = tfn(
                    173,
                    sift_star_radix_fit as *mut c_void,
                    &[
                        a0,
                        a1,
                        a2,
                        a3,
                        maxp,
                        u64::from(a4 != 0),
                        a5,
                        p2u((&mut ok as *mut bool).cast()),
                    ],
                )?;
                io.out[1] = u64::from(ok);
                Ok(r)
            }
            5 => {
                let mut ok = false;
                let r = tfn(
                    174,
                    sift_star_radix_load as *mut c_void,
                    &[
                        a0,
                        a1,
                        a2,
                        a3,
                        u64::from((a4 & 1) != 0),
                        u64::from((a4 & 2) != 0),
                        u64::from((a4 & 4) != 0),
                        p2u((&mut ok as *mut bool).cast()),
                    ],
                )?;
                io.out[1] = u64::from(ok);
                Ok(r)
            }
            6 => {
                // SAFETY: `sift_ap_s1_cb(4)` returns static fn ptr `ap_s1_star_emit_nulls`.
                let cb = unsafe { sift_ap_s1_cb(4) };
                tfn(
                    147,
                    sift_star_radix_stream_nulls as *mut c_void,
                    &[a0, a1, a2, p2u(cb), a3],
                )?;
                Ok(0)
            }
            _ => {
                let [ps, nn] = fd_batch(u2p(a0), [FD_SIFTSTARRADIX_PARTS, FD_SIFTSTARRADIX_NNULL]);
                io.out[1] = u64::from(ps != 0);
                Ok(nn)
            }
        },
        5 => match i1 {
            0 => tfn(1, sift_agg_found_serves as *mut c_void, &[a0, a1]),
            1 => tfn(
                175,
                sift_agg_found_open as *mut c_void,
                &[a0, a1, a2, a3, a4, a5],
            ),
            2 => tfn(22, sift_agg_found_flat_map as *mut c_void, &[a0, a1]),
            3 => {
                ap.u[0] = 176; // sift_agg_found_col returns SiftAggCol by value — handle via op_e or try_fn!
                // Wait: call via try_fn sig 176!
                tfn(176, ptr::null_mut(), &[a0, a1])?;
                Ok(0)
            }
            4 => tfn(22, sift_dimcache_keyed_open as *mut c_void, &[a0, a1]),
            5 => tfn(21, sift_dimcache_keyed_next as *mut c_void, &[a0]),
            6 => {
                tfn(31, sift_dimcache_keyed_close as *mut c_void, &[a0])?;
                Ok(0)
            }
            7 => tfn(29, sift_dimcache_try as *mut c_void, &[a0, a1, a2, a3]),
            8 => tfn(177, sift_dimcache_find as *mut c_void, &[a0, a1, a2]),
            9 => tfn(0, sift_dimcache_stamped as *mut c_void, &[a0]),
            10 => tfn(21, sift_dimcache_read_cx as *mut c_void, &[a0]),
            _ => tfn(1, sift_dimcache_keep as *mut c_void, &[a0, a1]),
        },
        _ => match i1 {
            0 => {
                let mut ld = false;
                let r = tfn(
                    178,
                    sift_agg_shared_dim_open as *mut c_void,
                    &[a0, a1, a2, a3, p2u((&mut ld as *mut bool).cast())],
                )?;
                io.out[1] = u64::from(ld);
                Ok(r)
            }
            1 => {
                tfn(31, sift_agg_shared_dim_abort as *mut c_void, &[a0])?;
                Ok(0)
            }
            2 => tfn(21, sift_agg_shared_dim_cx as *mut c_void, &[a0]),
            3 => {
                tfn(32, sift_agg_shared_dim_publish as *mut c_void, &[a0, a1])?;
                Ok(0)
            }
            4 => {
                tfn(
                    179,
                    sift_mem_init as *mut c_void,
                    &[a0, p2u(c"agg_lookup".as_ptr().cast()), a1, 0, 1, 1, 2],
                )?;
                Ok(0)
            }
            5 => {
                tfn(31, sift_mem_used as *mut c_void, &[a0])?;
                Ok(0)
            }
            6 => {
                if a0 != 0 {
                    tfn(180, sift_mem_trim_os as *mut c_void, &[])?;
                } else {
                    tfn(181, sift_mem_release_os as *mut c_void, &[a1])?;
                }
                Ok(0)
            }
            7 => {
                crate::agg::plan::host::inlines::sift_agg_budget_update(
                    u2p(a0),
                    2,
                    u2p(a1).cast(),
                    a2,
                );
                Ok(0)
            }
            8 => Ok(crate::agg::plan::host::inlines::sift_agg_budget_room(
                u2p(a0),
                a1,
            )),
            9 => {
                tfn(31, sift_agg_pipe_finish as *mut c_void, &[a0])?;
                Ok(0)
            }
            10 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a2);
                ap.p[2] = u2p(a3);
                ap.u[1] = a1;
                ap.u[2] = a4;
                ap.u[3] = a5;
                ap.i[0] = 14;
                let _ = op_e(408, 3, ap)?;
                Ok(0)
            }
            11 => {
                let mut g7 = SiftApArgs::default();
                g7.u[0] = 7;
                ap_q(10, &mut g7);
                Ok((g7.u[0] >> 32) & 0xFFFF)
            }
            12 => {
                ap.u[0] = 9;
                ap_op(201, &mut ap)?;
                Ok(ap.u[0])
            }
            _ => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 2;
                Ok(op_e(408, 2, ap)?.d[0].to_bits())
            }
        },
    }
}
