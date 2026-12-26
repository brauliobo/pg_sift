#![allow(unused_imports)]
use super::*;

pub(crate) fn star_lazy_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let i1 = io.i[1];
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let mut ap = SiftApArgs::default();
    match sub {
        0 => {
            let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
            let pt = node_tags(pl, false).2;
            // ap_plan_tags 1-based: IndexScan=18, IndexOnlyScan=19, SeqScan=17, BitmapHeapScan=25, NestLoop=3, Limit=30, Sort=5, IncSort=6, Result=8, Memoize=41, SubqueryScan=7, Unique=42
            let tag: u64 = match pt {
                18 => 1,
                19 => 2,
                17 => 3,
                25 => 4,
                3 => 5,
                30 => 6,
                5 | 6 => 7,
                8 => 8,
                41 => 9,
                7 => 10,
                42 => 11,
                _ => 0,
            };
            let mut fl = u64::from(fd_get(pl, FD_PLAN_QUAL) != 0);
            if tag == 5 && fd_get(pl, FD_JOIN_JOINTYPE) == 0 && fd_get(pl, FD_JOIN_JOINQUAL) == 0 {
                fl |= 2;
            }
            if tag == 6 {
                let [lo, lc, lop] = fd_batch(
                    pl,
                    [
                        FD_LIMIT_LIMITOFFSET,
                        FD_LIMIT_LIMITCOUNT,
                        FD_LIMIT_LIMITOPTION,
                    ],
                );
                if lo == 0 && lop == 0 && lc != 0 && node_tags(u2p(lc), false).1 == 7 {
                    let [ct, nl, cv] = fd_batch(
                        u2p(lc),
                        [
                            FD_CONST_CONSTTYPE,
                            FD_CONST_CONSTISNULL,
                            FD_CONST_CONSTVALUE,
                        ],
                    );
                    if ct == 20 && nl == 0 && cv == 1 {
                        fl |= 4;
                    }
                }
            }
            if tag == 8 && fd_get(pl, FD_RESULT_RESCONSTANTQUAL) != 0 {
                fl |= 8;
            }
            let is_sqs = node_tags(u2p(a0), false).2 == 34;
            io.out[1] = fd_get(u2p(a0), FD_PLANSTATE_LEFTTREE);
            io.out[2] = fd_get(u2p(a0), FD_PLANSTATE_RIGHTTREE);
            io.out[3] = if is_sqs {
                fd_get(u2p(a0), FD_SUBQUERYSCANSTATE_SUBPLAN)
            } else {
                0
            };
            Ok(tag
                | (fl << 8)
                | ((if is_sqs {
                    fd_get(pl, FD_SCAN_SCANRELID)
                } else {
                    0
                }) << 16))
        }
        1 => match i1 {
            0 => Ok(p2u(ast_op(
                50,
                u2p(fd_get(
                    u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN)),
                    FD_PLAN_TARGETLIST,
                )),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                a1 as i64,
                0,
            )?
            .p[0])),
            1 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 3;
                Ok(op_e(407, 6, ap)?.u[0])
            }
            2 => {
                let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
                io.out[1] = fd_get(pl, FD_NESTLOOP_NESTPARAMS);
                io.out[2] = fd_get(u2p(a0), FD_SCANSTATE_SS_CURRENTRELATION);
                Ok(fd_get(pl, FD_SCAN_SCANRELID))
            }
            3 => {
                let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
                let pt = node_tags(pl, false).2;
                if pt == 19 {
                    let [iq, itl, dir] = fd_batch(
                        pl,
                        [
                            FD_INDEXONLYSCAN_INDEXQUAL,
                            FD_INDEXONLYSCAN_INDEXTLIST,
                            FD_INDEXONLYSCAN_INDEXORDERDIR,
                        ],
                    );
                    io.out[1] = iq;
                    io.out[2] = itl;
                    io.out[3] = dir as u32 as u64;
                    Ok(fd_get(u2p(a0), FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC))
                } else if pt == 18 {
                    let [iqo, q, dir] = fd_batch(
                        pl,
                        [
                            FD_INDEXSCAN_INDEXQUALORIG,
                            FD_PLAN_QUAL,
                            FD_INDEXSCAN_INDEXORDERDIR,
                        ],
                    );
                    io.out[1] = iqo;
                    io.out[2] = q;
                    io.out[3] = dir as u32 as u64;
                    Ok(fd_get(u2p(a0), FD_INDEXSCANSTATE_ISS_RELATIONDESC))
                } else if pt == 25 {
                    let [bmo, q] = fd_batch(pl, [FD_BITMAPHEAPSCAN_BITMAPQUALORIG, FD_PLAN_QUAL]);
                    let lt = u2p(fd_get(u2p(a0), FD_PLANSTATE_LEFTTREE));
                    io.out[1] = bmo;
                    io.out[2] = q;
                    io.out[3] = if !lt.is_null() && node_tags(lt, false).2 == 38 {
                        fd_get(lt, FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC)
                    } else {
                        0
                    };
                    Ok(0)
                } else {
                    io.out[2] = fd_get(pl, FD_PLAN_QUAL);
                    Ok(0)
                }
            }
            4 => {
                let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
                let [nc, ci, ops, col] = fd_batch(
                    pl,
                    [
                        FD_SORT_NUMCOLS,
                        FD_SORT_SORTCOLIDX,
                        FD_SORT_SORTOPERATORS,
                        FD_SORT_COLLATIONS,
                    ],
                );
                io.out[1] = ci;
                io.out[2] = ops;
                io.out[3] = col;
                Ok(nc as u32 as u64)
            }
            5 => Ok(fd_get(
                u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN)),
                FD_SORT_NULLSFIRST,
            )),
            6 => {
                let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
                io.out[1] = fd_get(pl, FD_UNIQUE_UNIQCOLIDX);
                Ok(fd_get(pl, FD_UNIQUE_NUMCOLS) as u32 as u64)
            }
            _ => {
                let [pno, pv] = fd_batch(
                    u2p(a0),
                    [FD_NESTLOOPPARAM_PARAMNO, FD_NESTLOOPPARAM_PARAMVAL],
                );
                io.out[1] = fd_get(u2p(pv), FD_VAR_VARATTNO);
                Ok(pno as u32 as u64)
            }
        },
        2 => match i1 {
            0 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 2;
                let r = op_e(408, 2, ap)?;
                io.out[1] = p2u(r.p[0]);
                io.out[2] = p2u(r.p[1]);
                io.out[3] = p2u(r.p[2]);
                Ok(r.u[0])
            }
            1 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 2;
                let r = op_e(408, 2, ap)?;
                io.out[1] = p2u(r.p[4]);
                Ok(p2u(r.p[3]))
            }
            2 => tfn(
                166,
                sift_star_lazy_match_index_keys_at as *mut c_void,
                &[a0, a1, a2, a3, a4, a5, io.i[2] as u64, io.i[3] as u64],
            ),
            3 => tfn(
                167,
                sift_star_lazy_match_const_col as *mut c_void,
                &[a0, a1, a2, a3, a4, a5],
            ),
            4 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.u[3] = a3;
                ap.i[0] = 3;
                Ok(op_e(408, 2, ap)?.u[0])
            }
            _ => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 2;
                let r = op_e(408, 2, ap)?;
                io.out[1] = r.d[0].to_bits();
                Ok(r.u[1])
            }
        },
        3 => match i1 {
            0 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.u[3] = a3;
                ap.u[4] = a4;
                ap.i[0] = 0;
                let _ = op_e(408, 3, ap)?;
                Ok(0)
            }
            1 => {
                io.out[1] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_SPEC));
                io.out[2] = fd_get(u2p(a0), FD_SIFTSTARLAZY_SPEC_QUAL_NODES);
                io.out[3] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_RD));
                Ok(fd_get(u2p(a0), FD_SIFTSTARLAZY_CX))
            }
            2 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.u[1] = a4;
                ap.i[0] = 1;
                Ok(p2u(op_e(408, 3, ap)?.p[0]))
            }
            3 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 2;
                let _ = op_e(408, 3, ap)?;
                Ok(0)
            }
            4 => {
                tfn(
                    168,
                    sift_star_lazy_set_index as *mut c_void,
                    &[a0, a1, a2, a3, a4, a5, io.i[2] as u64],
                )?;
                Ok(0)
            }
            5 => {
                io.out[1] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_IDX_COL));
                io.out[2] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_KEY_EQ_PROC));
                io.out[3] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_CONST_SKEY));
                Ok(p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_PAY_ATTNUM)))
            }
            6 => {
                fd_set_batch(
                    u2p(a0),
                    [
                        (FD_SIFTSTARLAZY_HEAP, a1),
                        (FD_SIFTSTARLAZY_INDEX, a2),
                        (FD_SIFTSTARLAZY_LIMIT_PS, a3),
                        (FD_SIFTSTARLAZY_ISS_PS, a4),
                    ],
                );
                fd_set(u2p(a0), FD_SIFTSTARLAZY_CLOSE_INDEX, u64::from(a5 != 0));
                Ok(0)
            }
            7 => {
                fd_set_batch(
                    u2p(a0),
                    [
                        (FD_SIFTSTARLAZY_SPEC_QUAL_NODES, a1),
                        (FD_SIFTSTARLAZY_QUAL, a2),
                        (FD_SIFTSTARLAZY_SHARED, a3),
                        (FD_SIFTSTARLAZY_SHARED_HIT, u64::from(a4 != 0)),
                    ],
                );
                fd_set(u2p(a0), FD_SIFTSTARLAZY_SHARED_PAY_MASK, a5 & 0xFFFF_FFFF);
                Ok(0)
            }
            8 => {
                io.out[1] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_COL_TO_KEY));
                io.out[2] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_SHARED_PAY_MAP));
                io.out[3] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO));
                let [np, sh] =
                    fd_batch(u2p(a0), [FD_SIFTSTARLAZY_NPAY, FD_SIFTSTARLAZY_SHARED_HIT]);
                Ok((np & 0xFFFF_FFFF) | (sh << 32))
            }
            9 => {
                fd_set_batch(
                    u2p(a0),
                    [
                        (FD_SIFTSTARLAZY_CAN_RANGE, 1),
                        (FD_SIFTSTARLAZY_RANGE_GE_PROC, a1),
                        (FD_SIFTSTARLAZY_RANGE_LE_PROC, a2),
                    ],
                );
                Ok(0)
            }
            10 => {
                let [sn, ix, hp, pc] = fd_batch(
                    u2p(a0),
                    [
                        FD_SIFTSTARLAZY_SNAPSHOT,
                        FD_SIFTSTARLAZY_INDEX,
                        FD_SIFTSTARLAZY_HEAP,
                        FD_SIFTSTARLAZY_PROBE_CX,
                    ],
                );
                io.out[1] = sn;
                io.out[2] = ix;
                io.out[3] = hp;
                Ok(pc)
            }
            _ => {
                ap.p[0] = u2p(a1);
                ap.i[0] = 12;
                Ok(p2u(op_e(408, 3, ap)?.p[0]))
            }
        },
        4 => match i1 {
            0 => {
                let snap = fd_get(
                    u2p(fd_get(u2p(a4), FD_PLANSTATE_STATE)),
                    FD_ESTATE_ES_SNAPSHOT,
                );
                fd_set_batch(
                    u2p(a0),
                    [
                        (FD_SIFTSTARLAZY_CX, a1),
                        (FD_SIFTSTARLAZY_DIM_CX, a2),
                        (FD_SIFTSTARLAZY_PROBE_CX, a3),
                        (FD_SIFTSTARLAZY_SNAPSHOT, snap),
                    ],
                );
                fd_set(u2p(a0), FD_SIFTSTARLAZY_ORIG_BUDGET, a5);
                Ok(0)
            }
            1 => {
                io.out[1] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_CAP));
                io.out[2] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_USED));
                io.out[3] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_ARENA));
                Ok(p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_ARENA_USED)))
            }
            2 => {
                let [sh, ob, cr, spm] = fd_batch(
                    u2p(a0),
                    [
                        FD_SIFTSTARLAZY_SHARED,
                        FD_SIFTSTARLAZY_ORIG_BUDGET,
                        FD_SIFTSTARLAZY_CAN_RANGE,
                        FD_SIFTSTARLAZY_SHARED_PAY_MASK,
                    ],
                );
                io.out[1] = p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_ARENA_CAP));
                io.out[2] = sh;
                io.out[3] = ob;
                Ok(cr | (spm << 32))
            }
            3 => {
                let _ = mem_op(16, u2p(a0), u2p(a2), u2p(a1), 0, 0, 0)?;
                Ok(0)
            }
            4 => {
                let [sl, bs, ql, ec] = fd_batch(
                    u2p(a0),
                    [
                        FD_SIFTSTARLAZY_SLOT,
                        FD_SIFTSTARLAZY_BEST_SLOT,
                        FD_SIFTSTARLAZY_QUAL,
                        FD_SIFTSTARLAZY_ECONTEXT,
                    ],
                );
                io.out[1] = sl;
                io.out[2] = bs;
                io.out[3] = ql;
                Ok(ec)
            }
            5 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.u[3] = a3;
                ap.u[4] = a4;
                ap.u[5] = a5;
                ap.i[0] = 10;
                Ok(op_e(408, 3, ap)?.i[0] as u64)
            }
            6 => {
                fd_set(u2p(a0), FD_SIFTSTARLAZY_NPAY, a1);
                Ok(0)
            }
            _ => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.i[0] = 11;
                Ok(op_e(408, 3, ap)?.u[0])
            }
        },
        5 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.u[1] = a2;
            ap.i[0] = 3;
            ap.i[1] = i1;
            let _ = op_e(408, 3, ap)?;
            Ok(0)
        }
        6 => match i1 {
            0 => {
                ap.p[0] = u2p(a0);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.i[0] = 4;
                Ok(op_e(408, 3, ap)?.u[0])
            }
            1 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a5);
                ap.u[1] = a1;
                ap.u[2] = a2;
                ap.u[3] = a3;
                ap.u[4] = a4;
                ap.i[0] = 5;
                ap.i[1] = io.i[2];
                let _ = op_e(408, 3, ap)?;
                Ok(0)
            }
            2 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.p[2] = u2p(a3);
                ap.u[1] = a2;
                ap.u[2] = a4;
                ap.i[0] = 6;
                let _ = op_e(408, 3, ap)?;
                Ok(0)
            }
            3 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.i[0] = 7;
                Ok(op_e(408, 3, ap)?.u[0])
            }
            4 => {
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.i[0] = 8;
                let _ = op_e(408, 3, ap)?;
                Ok(0)
            }
            5 => {
                ap.p[0] = u2p(a0);
                ap.i[0] = 9;
                let _ = op_e(408, 3, ap)?;
                Ok(0)
            }
            _ => Ok(crate::agg::plan::host::inlines::sift_int_key(a0, a1) as u64),
        },
        7 => tfn(
            143,
            agg_lookup_skip_unsafe as *mut c_void,
            &[a0, u64::from(a1 != 0), a2],
        ),
        8 => tfn(22, sift_star_lazy_resolve_ios_var as *mut c_void, &[a0, a1]),
        9 => tfn(
            22,
            sift_star_lazy_rewrite_ios_expr as *mut c_void,
            &[a0, a1],
        ),
        10 => Ok(ast_op(16, u2p(a0), u2p(a1), ptr::null_mut(), 0, 0, 0, 0)?.u[0]),
        11 => {
            ap.u[0] = 1;
            ap.u[1] = a0;
            ap.i[0] = 1;
            ap_op(103, &mut ap)?;
            Ok(ap.u[0])
        }
        12 => {
            ap.p[0] = u2p(a1);
            ap.u[1] = a0;
            ap.u[2] = a2;
            ap.i[0] = 15;
            Ok(op_e(408, 3, ap)?.u[0])
        }
        _ => {
            tfn(
                169,
                sift_star_read_of as *mut c_void,
                &[a0, i1 as u64, a1, a2],
            )?;
            Ok(0)
        }
    }
}
