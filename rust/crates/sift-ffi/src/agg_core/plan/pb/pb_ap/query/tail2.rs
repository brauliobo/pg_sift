#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    let p0 = a.p[0];
    let p1 = a.p[1];
    let u0 = a.u[0];
    let i0 = a.i[0];
    let mut ap = SiftApArgs::default();
    match op {
        44 => match u0 {
            0 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(p0, FD_INDEXCLAUSE_RINFO)),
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
                0
            }
            1 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(
                            u2p(fd_get(p0, FD_INDEXCLAUSE_RINFO)),
                            FD_RESTRICTINFO_CLAUSE,
                        )),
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
                0
            }
            2 => fd_get(p0, FD_INDEXCLAUSE_INDEXCOL),
            4 => fd_get(p0, FD_SUBPLAN_PLAN_ID),
            5 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(p0, FD_RANGETBLFUNCTION_FUNCEXPR)),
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
                0
            }
            6 => fd_get(p0, FD_JOINEXPR_JOINTYPE),
            7 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(p0, FD_PLACEHOLDERVAR_PHEXPR)),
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
                0
            }
            8 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(p0, FD_GROUPINGFUNC_REFS)),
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
                0
            }
            9 => fd_get(p0, FD_PLACEHOLDERVAR_PHID),
            10 => fd_get(p0, FD_PARAM_PARAMKIND),
            11 => {
                let [arg, ar, nt] = fd_batch(
                    p0,
                    [
                        FD_NULLTEST_ARG,
                        FD_NULLTEST_ARGISROW,
                        FD_NULLTEST_NULLTESTTYPE,
                    ],
                );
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
                    u: [ar, nt, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            12 => {
                let [args, bo] = fd_batch(p0, [FD_BOOLEXPR_ARGS, FD_BOOLEXPR_BOOLOP]);
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(args),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [bo, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            13 => fd_get(p0, FD_STATISTICEXTINFO_KIND) & 0xFF,
            14 => {
                let [nm, rc] = fd_batch(
                    p0,
                    [FD_COMMONTABLEEXPR_CTENAME, FD_COMMONTABLEEXPR_CTERECURSIVE],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(nm),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [rc, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            15 => {
                let ids = u2p(fd_get(p1, FD_PLANNERINFO_CTE_PLAN_IDS));
                let sr = if i0 < list_q(0, ids, 0, ptr::null_mut(), 0) as i64 {
                    let pid = list_q(2, ids, i0, ptr::null_mut(), 0) as i64;
                    if pid > 0 {
                        list_q(
                            1,
                            u2p(fd_get(
                                u2p(fd_get(p0, FD_PLANNERINFO_GLOB)),
                                FD_PLANNERGLOBAL_SUBROOTS,
                            )),
                            pid - 1,
                            ptr::null_mut(),
                            0,
                        )
                    } else {
                        0
                    }
                } else {
                    0
                };
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(sr),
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
                0
            }
            16 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(p0, FD_RELABELTYPE_ARG)),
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
                0
            }
            17 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(p0, FD_PLANNERINFO_AGGINFOS)),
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
                0
            }
            18 => {
                // AggInfo: aggrefs (List *), transno (int) — wait, check if AggInfo is in ap_fds!
                // If not, add FD(AggInfo, aggrefs), FD(AggInfo, transno) to agg_plan_pg_a.c!
                let [ar, tn] = fd_batch(p0, [FD_AGGINFO_AGGREFS, FD_AGGINFO_TRANSNO]);
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(list_q(1, u2p(ar), 0, ptr::null_mut(), 0)),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    i: [tn as i64, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            19 => arr_rw(
                u2p(fd_get(p0, FD_INDEXOPTINFO_OPFAMILY)),
                4,
                i0 as u64,
                false,
                0,
            ),
            20 => {
                let [fl, q] = fd_batch(p0, [FD_FROMEXPR_FROMLIST, FD_FROMEXPR_QUALS]);
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fl),
                        u2p(q),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    ..Default::default()
                };
                0
            }
            21 => {
                let [la, ra, q, jt] = fd_batch(
                    p0,
                    [
                        FD_JOINEXPR_LARG,
                        FD_JOINEXPR_RARG,
                        FD_JOINEXPR_QUALS,
                        FD_JOINEXPR_JOINTYPE,
                    ],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(la),
                        u2p(ra),
                        u2p(q),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [jt, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            22 => {
                let [ss, slt] = fd_batch(p0, [FD_SUBLINK_SUBSELECT, FD_SUBLINK_SUBLINKTYPE]);
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(ss),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [slt, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            23 => {
                let [ptl, parse] =
                    fd_batch(p0, [FD_PLANNERINFO_PROCESSED_TLIST, FD_PLANNERINFO_PARSE]);
                let hq = fd_get(u2p(parse), FD_QUERY_HAVINGQUAL);
                let mut g8 = SiftApArgs::default();
                g8.u[0] = 8;
                ap_q(10, &mut g8);
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(ptl),
                        u2p(hq),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [g8.u[5], g8.u[6], 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            24 => {
                let [so, eo, oc, pc, wr, fo] = fd_batch(
                    p0,
                    [
                        FD_WINDOWCLAUSE_STARTOFFSET,
                        FD_WINDOWCLAUSE_ENDOFFSET,
                        FD_WINDOWCLAUSE_ORDERCLAUSE,
                        FD_WINDOWCLAUSE_PARTITIONCLAUSE,
                        FD_WINDOWCLAUSE_WINREF,
                        FD_WINDOWCLAUSE_FRAMEOPTIONS,
                    ],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(so),
                        u2p(eo),
                        u2p(oc),
                        u2p(pc),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [wr, 0, 0, 0, 0, 0, 0, 0],
                    i: [fo as i64, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            25 => {
                let [wf, wr] = fd_batch(p0, [FD_WINDOWFUNC_WINFNOID, FD_WINDOWFUNC_WINREF]);
                *a = SiftPbLeafArgs {
                    u: [wf, wr, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                0
            }
            26 => {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(fd_get(p0, FD_INDEXOPTINFO_INDEXKEYS)),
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
                0
            }
            27 => {
                let [nc, ik, ot] = fd_batch(
                    p1,
                    [
                        FD_INDEXOPTINFO_NCOLUMNS,
                        FD_INDEXOPTINFO_INDEXKEYS,
                        FD_INDEXOPTINFO_OPCINTYPE,
                    ],
                );
                let [ma, mna, aw] = fd_batch(
                    p0,
                    [
                        FD_RELOPTINFO_MAX_ATTR,
                        FD_RELOPTINFO_MIN_ATTR,
                        FD_RELOPTINFO_ATTR_WIDTHS,
                    ],
                );
                let w = if i0 >= 0 && i0 < nc as i64 {
                    let att = arr_rw(u2p(ik), 4, i0 as u64, false, 1) as i64;
                    let ty = arr_rw(u2p(ot), 4, i0 as u64, false, 0);
                    if att > 0 && (ty == 25 || ty == 1043 || ty == 1042) && att <= ma as i64 {
                        arr_rw(u2p(aw), 4, (att - mna as i64) as u64, false, 1) as i64 as f64
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                *a = SiftPbLeafArgs {
                    d: [w, 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
                0
            }
            _ => {
                *a = SiftPbLeafArgs::default();
                0
            }
        },
        45 => {
            ap.u[0] = 10;
            ap.p[0] = p0;
            ap_q(11, &mut ap);
            let rid = ap.u[4];
            let mut r2 = SiftApArgs::default();
            r2.u[0] = 1;
            r2.p[0] = p0;
            r2.i[0] = 1;
            let _ = crate::agg_plan_ffi::ap_host::ap_op(304, &mut r2);
            let k0 = if !r2.p[0].is_null() {
                arr_rw(r2.p[0], 2, 0, false, 1) as i64
            } else {
                0
            };
            *a = SiftPbLeafArgs {
                u: [
                    rid,
                    r2.u[0],
                    u64::from(!r2.p[0].is_null()),
                    r2.u[3],
                    0,
                    0,
                    0,
                    0,
                ],
                i: [k0, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        48 => {
            ap.u[0] = 16;
            ap.u[1] = u0;
            ap.p[0] = p0;
            ap_q(11, &mut ap)
        }
        50 => {
            ap.u[0] = 4;
            ap.u[1] = if u0 == 0 { 4 } else { 5 };
            ap_q(10, &mut ap);
            0
        }
        51 => {
            if u0 == 0 {
                let [rg, st, n] = fd_batch(
                    p0,
                    [
                        FD_SIFTSCOPEMEMORING_RING,
                        FD_SIFTSCOPEMEMORING_STRIDE,
                        FD_SIFTSCOPEMEMORING_N,
                    ],
                );
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(rg),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [st, 0, 0, 0, 0, 0, 0, 0],
                    i: [n as i64, 0, 0, 0],
                    ..Default::default()
                };
            } else {
                let [cx, us] = fd_batch(p0, [FD_SIFTSCOPEMEMOSLOT_CX, FD_SIFTSCOPEMEMOSLOT_USED]);
                let in_x = if cx != 0 {
                    tfn(246, sift_cache_used_in_xact as *mut c_void, &[us]).unwrap_or(0)
                } else {
                    0
                };
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(cx),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [us, in_x, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            0
        }
        52 => {
            let [rt, rl, out, xs, stl, kb, inf, bo] = fd_batch(
                p0,
                [
                    FD_AGGPLAN_ROOT,
                    FD_AGGPLAN_REL,
                    FD_AGGPLAN_OUT,
                    FD_AGGPLAN_XSEED,
                    FD_AGGPLAN_SCAN_TLIST,
                    FD_AGGPLAN_KEY_BIT,
                    FD_AGGPLAN_IN_FILTER,
                    FD_AGGPLAN_BATCH_OK,
                ],
            );
            let sp = fd_addr(p0, FD_AGGPLAN_SPEC);
            let (un, nd) = if xs != 0 {
                let [u, n] = fd_batch(u2p(xs), [FD_SIFTAGGEXT_UNNEST, FD_SIFTAGGEXT_NDIMS]);
                (u, n as i64)
            } else {
                (0, 0)
            };
            *a = SiftPbLeafArgs {
                p: [
                    u2p(rt),
                    u2p(rl),
                    sp,
                    u2p(out),
                    u2p(xs),
                    u2p(stl),
                    u2p(kb),
                    ptr::null_mut(),
                ],
                u: [inf | (bo << 1) | (un << 2), 0, 0, 0, 0, 0, 0, 0],
                i: [nd, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        53 => {
            let [sm, tr, tl, th, nk, na, ns] = fd_batch(
                p0,
                [
                    FD_SIFTAGGSPEC_SET_MASK,
                    FD_SIFTAGGSPEC_TID_RANGE,
                    FD_SIFTAGGSPEC_TID_LO,
                    FD_SIFTAGGSPEC_TID_HI,
                    FD_SIFTAGGSPEC_NKEYS,
                    FD_SIFTAGGSPEC_NAGGS,
                    FD_SIFTAGGSPEC_NSETS,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(sm),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [0, 0, 0, tr, tl, th, 0, 0],
                i: [nk as i64, na as i64, ns as i64, 0],
                ..Default::default()
            };
            0
        }
        54 => {
            fd_set_batch(
                p0,
                [
                    (FD_SIFTAGGSPEC_TID_RANGE, 1),
                    (FD_SIFTAGGSPEC_TID_LO, a.u[1]),
                    (FD_SIFTAGGSPEC_TID_HI, a.u[2]),
                ],
            );
            0
        }
        55 => {
            let [io_, am, co, cv, lr] = fd_batch(
                p0,
                [
                    FD_SIFTREFUSALCANDIDATE_INDEXOID,
                    FD_SIFTREFUSALCANDIDATE_AMOID,
                    FD_SIFTREFUSALCANDIDATE_CUBE_ORDINAL,
                    FD_SIFTREFUSALCANDIDATE_COVERAGE,
                    FD_SIFTREFUSALCANDIDATE_LINKED_RATIO,
                ],
            );
            *a = SiftPbLeafArgs {
                u: [io_, am, 0, 0, 0, 0, 0, 0],
                i: [co as i64, 0, 0, 0],
                d: [f64::from_bits(cv), f64::from_bits(lr), 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
            0
        }
        56 => {
            ap.u[0] = 15;
            ap.p[0] = p0;
            ap.i[0] = 0;
            ap_q(11, &mut ap);
            ap.u[3] >> 32
        }
        57 => {
            let [lk, ng, sh, by, ln] = fd_batch(
                p0,
                [
                    FD_SIFTTEXTQUAL_LIKE,
                    FD_SIFTTEXTQUAL_NEGATE,
                    FD_SIFTTEXTQUAL_SHAPE,
                    FD_SIFTTEXTQUAL_BYTES,
                    FD_SIFTTEXTQUAL_LEN,
                ],
            );
            let nd = fd_addr(p0, FD_SIFTTEXTQUAL_NEEDLE);
            *a = SiftPbLeafArgs {
                p: [
                    u2p(by),
                    nd,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [lk | (ng << 1), sh, ln, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        0x8039 => {
            // 57 | 0x8000: write SiftTextQual
            fd_set_batch(
                p0,
                [
                    (FD_SIFTTEXTQUAL_LIKE, u64::from((u0 & 1) != 0)),
                    (FD_SIFTTEXTQUAL_NEGATE, u64::from((u0 & 2) != 0)),
                    (FD_SIFTTEXTQUAL_SHAPE, a.u[1]),
                    (FD_SIFTTEXTQUAL_BYTES, p2u(p1)),
                ],
            );
            fd_set(p0, FD_SIFTTEXTQUAL_LEN, a.u[2] & 0xFFFF_FFFF);
            0
        }
        60 => {
            let [k, ty, jl] = fd_batch(
                p0,
                [
                    FD_SIFTAGGCALL_KIND,
                    FD_SIFTAGGCALL_ARG_TYPID,
                    FD_SIFTAGGCALL_ARG_JLEAF,
                ],
            );
            *a = SiftPbLeafArgs {
                u: [k, ty, 0, 0, 0, 0, 0, 0],
                i: [jl as i64, 0, 0, 0],
                ..Default::default()
            };
            0
        }
        61 => {
            let mut ma = SiftApArgs::default();
            ma.u[0] = 12;
            ma.p[0] = p0;
            let _ = crate::agg_plan_ffi::ap_host::ap_op(3, &mut ma);
            a.p[0] = ma.p[0];
            0
        }
        62 => {
            match u0 {
                0 => fd_set(p0, FD_TARGETENTRY_EXPR, p2u(p1)),
                1 => fd_set(p0, FD_PLACEHOLDERVAR_PHEXPR, p2u(p1)),
                2 => fd_set(p0, FD_RELOPTINFO_ROWS, a.d[0].to_bits()),
                3 => fd_set(p0, FD_FROMEXPR_QUALS, p2u(p1)),
                4 => fd_set_batch(
                    p0,
                    [
                        (FD_QUERY_TARGETLIST, p2u(p1)),
                        (FD_QUERY_HAVINGQUAL, p2u(a.p[2])),
                    ],
                ),
                _ => {}
            }
            0
        }
        63 => {
            ap.u[0] = 14;
            ap.p[0] = p0;
            ap_q(11, &mut ap)
        }
        _ => 0,
    }
}
