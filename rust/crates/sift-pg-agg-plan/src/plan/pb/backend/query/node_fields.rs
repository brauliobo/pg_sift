#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::read;
use crate::plan::host::inlines::read_fields;
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    let p0 = a.p[0];
    let p1 = a.p[1];
    let u0 = a.u[0];
    let i0 = a.i[0];

    match op {
        44 => match u0 {
            0 => {
                *a = SiftPbLeafArgs::default().with_p(&[u2p(fd_get(p0, FD_INDEXCLAUSE_RINFO))]);
                0
            }
            1 => {
                *a = SiftPbLeafArgs::default().with_p(&[u2p(fd_get(
                    u2p(fd_get(p0, FD_INDEXCLAUSE_RINFO)),
                    FD_RESTRICTINFO_CLAUSE,
                ))]);
                0
            }
            2 => fd_get(p0, FD_INDEXCLAUSE_INDEXCOL),
            4 => fd_get(p0, FD_SUBPLAN_PLAN_ID),
            5 => {
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(fd_get(p0, FD_RANGETBLFUNCTION_FUNCEXPR))]);
                0
            }
            6 => fd_get(p0, FD_JOINEXPR_JOINTYPE),
            7 => {
                *a = SiftPbLeafArgs::default().with_p(&[u2p(fd_get(p0, FD_PLACEHOLDERVAR_PHEXPR))]);
                0
            }
            8 => {
                *a = SiftPbLeafArgs::default().with_p(&[u2p(fd_get(p0, FD_GROUPINGFUNC_REFS))]);
                0
            }
            9 => fd_get(p0, FD_PLACEHOLDERVAR_PHID),
            10 => read::param_kind(p0 as u64),
            11 => {
                read_fields!(
                    p0,
                    arg = FD_NULLTEST_ARG,
                    ar = FD_NULLTEST_ARGISROW,
                    nt = FD_NULLTEST_NULLTESTTYPE
                );
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(arg)])
                    .with_u(&[ar, nt]);
                0
            }
            12 => {
                let [args, bo] = fd_batch(p0, [FD_BOOLEXPR_ARGS, FD_BOOLEXPR_BOOLOP]);
                *a = SiftPbLeafArgs::default().with_p(&[u2p(args)]).with_u(&[bo]);
                0
            }
            13 => fd_get(p0, FD_STATISTICEXTINFO_KIND) & 0xFF,
            14 => {
                let [nm, rc] = fd_batch(
                    p0,
                    [FD_COMMONTABLEEXPR_CTENAME, FD_COMMONTABLEEXPR_CTERECURSIVE],
                );
                *a = SiftPbLeafArgs::default().with_p(&[u2p(nm)]).with_u(&[rc]);
                0
            }
            15 => {
                let ids = u2p(fd_get(p1, FD_PLANNERINFO_CTE_PLAN_IDS));
                let sr = if i0 < list_length(ids) as i64 {
                    let pid = crate::plan::host::client::list_int(ids, i0) as i64;
                    if pid > 0 {
                        crate::plan::host::client::list_ptr(
                            u2p(fd_get(
                                u2p(fd_get(p0, FD_PLANNERINFO_GLOB)),
                                FD_PLANNERGLOBAL_SUBROOTS,
                            )),
                            pid - 1,
                        )
                    } else {
                        0
                    }
                } else {
                    0
                };
                *a = SiftPbLeafArgs::default().with_p(&[u2p(sr)]);
                0
            }
            16 => {
                *a = SiftPbLeafArgs::default().with_p(&[u2p(fd_get(p0, FD_RELABELTYPE_ARG))]);
                0
            }
            17 => {
                *a = SiftPbLeafArgs::default().with_p(&[u2p(fd_get(p0, FD_PLANNERINFO_AGGINFOS))]);
                0
            }
            18 => {
                // AggInfo: aggrefs (List *), transno (int) — wait, check if AggInfo is in ap_fds!
                // If not, add FD(AggInfo, aggrefs), FD(AggInfo, transno) to agg_plan_pg_ast.c!
                let [ar, tn] = fd_batch(p0, [FD_AGGINFO_AGGREFS, FD_AGGINFO_TRANSNO]);
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(list_ptr(u2p(ar), 0))])
                    .with_i(&[tn as i64]);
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
                *a = SiftPbLeafArgs::default().with_p(&[u2p(fl), u2p(q)]);
                0
            }
            21 => {
                let [la, ra, q, jt] = fd_batch(p0, JOIN_EXPR_FIELDS);
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(la), u2p(ra), u2p(q)])
                    .with_u(&[jt]);
                0
            }
            22 => {
                let [ss, slt] = fd_batch(p0, [FD_SUBLINK_SUBSELECT, FD_SUBLINK_SUBLINKTYPE]);
                *a = SiftPbLeafArgs::default().with_p(&[u2p(ss)]).with_u(&[slt]);
                0
            }
            23 => {
                let [ptl, parse] =
                    fd_batch(p0, [FD_PLANNERINFO_PROCESSED_TLIST, FD_PLANNERINFO_PARSE]);
                let hq = fd_get(u2p(parse), FD_QUERY_HAVINGQUAL);
                let g8 = crate::plan::host::snapshot::scan_settings();
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(ptl), u2p(hq)])
                    .with_u(&[g8.score, g8.max_score]);
                0
            }
            24 => {
                let [so, eo, oc, pc, wr, fo] = fd_batch(p0, WINDOW_BOUNDS_FIELDS);
                *a = SiftPbLeafArgs::default()
                    .with_p(&[so, eo, oc, pc].map(u2p))
                    .with_u(&[wr])
                    .with_i(&[fo as i64]);
                0
            }
            25 => {
                let [wf, wr] = fd_batch(p0, [FD_WINDOWFUNC_WINFNOID, FD_WINDOWFUNC_WINREF]);
                *a = SiftPbLeafArgs::default().with_u(&[wf, wr]);
                0
            }
            26 => {
                *a =
                    SiftPbLeafArgs::default().with_p(&[u2p(fd_get(p0, FD_INDEXOPTINFO_INDEXKEYS))]);
                0
            }
            27 => {
                read_fields!(
                    p1,
                    nc = FD_INDEXOPTINFO_NCOLUMNS,
                    ik = FD_INDEXOPTINFO_INDEXKEYS,
                    ot = FD_INDEXOPTINFO_OPCINTYPE
                );
                read_fields!(
                    p0,
                    ma = FD_RELOPTINFO_MAX_ATTR,
                    mna = FD_RELOPTINFO_MIN_ATTR,
                    aw = FD_RELOPTINFO_ATTR_WIDTHS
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
                *a = SiftPbLeafArgs::default().with_d(&[w]);
                0
            }
            _ => {
                *a = SiftPbLeafArgs::default();
                0
            }
        },
        45 => {
            let relation_info = inspect::relation_info(p0);
            let rid = relation_info.oid;
            let mut r2 = SiftApArgs::default();
            r2.u[0] = 1;
            r2.p[0] = p0;
            r2.i[0] = 1;
            let _ = operations::scope_catalog(&mut r2);
            let k0 = if !r2.p[0].is_null() {
                arr_rw(r2.p[0], 2, 0, false, 1) as i64
            } else {
                0
            };
            *a = SiftPbLeafArgs::default()
                .with_u(&[rid, r2.u[0], u64::from(!r2.p[0].is_null()), r2.u[3]])
                .with_i(&[k0]);
            0
        }
        48 => match u0 {
            0 => inspect::agg_path(p0),
            8 => inspect::group_path(p0),
            6 => inspect::scan_order(p0),
            1..=5 => (inspect::method_flags(p0) >> u0) & 1,
            _ => (inspect::method_flags(p0) >> 7) & 1,
        },
        50 => {
            use crate::plan::host::snapshot::*;
            // SAFETY: these counters are local to the current backend.
            unsafe {
                if u0 == 0 {
                    sift_ap_count_specs()
                } else {
                    sift_ap_count_legs()
                }
            }
            0
        }
        51 => {
            if u0 == 0 {
                read_fields!(
                    p0,
                    rg = FD_SIFTSCOPEMEMORING_RING,
                    st = FD_SIFTSCOPEMEMORING_STRIDE,
                    n = FD_SIFTSCOPEMEMORING_N
                );
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(rg)])
                    .with_u(&[st])
                    .with_i(&[n as i64]);
            } else {
                let [cx, us] = fd_batch(p0, [FD_SIFTSCOPEMEMOSLOT_CX, FD_SIFTSCOPEMEMOSLOT_USED]);
                let in_x = if cx != 0 {
                    invoke::call!(sift_cache_used_in_xact, bool_u64, us).unwrap_or(0)
                } else {
                    0
                };
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(cx)])
                    .with_u(&[us, in_x]);
            }
            0
        }
        52 => {
            read_fields!(
                p0,
                rt = FD_AGGPLAN_ROOT,
                rl = FD_AGGPLAN_REL,
                out = FD_AGGPLAN_OUT,
                xs = FD_AGGPLAN_XSEED,
                stl = FD_AGGPLAN_SCAN_TLIST,
                kb = FD_AGGPLAN_KEY_BIT,
                inf = FD_AGGPLAN_IN_FILTER,
                bo = FD_AGGPLAN_BATCH_OK
            );
            let sp = fd_addr(p0, FD_AGGPLAN_SPEC);
            let (un, nd) = if xs != 0 {
                let [u, n] = fd_batch(u2p(xs), [FD_SIFTAGGEXT_UNNEST, FD_SIFTAGGEXT_NDIMS]);
                (u, n as i64)
            } else {
                (0, 0)
            };
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(rt), u2p(rl), sp, u2p(out), u2p(xs), u2p(stl), u2p(kb)])
                .with_u(&[inf | (bo << 1) | (un << 2)])
                .with_i(&[nd]);
            0
        }
        53 => {
            let [sm, tr, tl, th, nk, na, ns] = fd_batch(p0, AGG_SETS_FIELDS);
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(sm)])
                .with_u(&[0, 0, 0, tr, tl, th])
                .with_i(&[nk as i64, na as i64, ns as i64]);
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
            read_fields!(
                p0,
                io_ = FD_SIFTREFUSALCANDIDATE_INDEXOID,
                am = FD_SIFTREFUSALCANDIDATE_AMOID,
                co = FD_SIFTREFUSALCANDIDATE_CUBE_ORDINAL,
                cv = FD_SIFTREFUSALCANDIDATE_COVERAGE,
                lr = FD_SIFTREFUSALCANDIDATE_LINKED_RATIO
            );
            *a = SiftPbLeafArgs::default()
                .with_u(&[io_, am])
                .with_i(&[co as i64])
                .with_d(&[f64::from_bits(cv), f64::from_bits(lr)]);
            0
        }
        56 => {
            let tuple_attr = inspect::tuple_attr(p0, 0);
            tuple_attr.flags >> 32
        }
        57 => {
            read_fields!(
                p0,
                lk = FD_SIFTTEXTQUAL_LIKE,
                ng = FD_SIFTTEXTQUAL_NEGATE,
                sh = FD_SIFTTEXTQUAL_SHAPE,
                by = FD_SIFTTEXTQUAL_BYTES,
                ln = FD_SIFTTEXTQUAL_LEN
            );
            let nd = fd_addr(p0, FD_SIFTTEXTQUAL_NEEDLE);
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(by), nd])
                .with_u(&[lk | (ng << 1), sh, ln]);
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
            read_fields!(
                p0,
                k = FD_SIFTAGGCALL_KIND,
                ty = FD_SIFTAGGCALL_ARG_TYPID,
                jl = FD_SIFTAGGCALL_ARG_JLEAF
            );
            *a = SiftPbLeafArgs::default()
                .with_u(&[k, ty])
                .with_i(&[jl as i64]);
            0
        }
        61 => {
            a.p[0] = pg_leaf::chunk_context(p0);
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
        63 => inspect::group_entry(p0),
        _ => 0,
    }
}

const JOIN_EXPR_FIELDS: [u16; 4] = [
    FD_JOINEXPR_LARG,
    FD_JOINEXPR_RARG,
    FD_JOINEXPR_QUALS,
    FD_JOINEXPR_JOINTYPE,
];
const WINDOW_BOUNDS_FIELDS: [u16; 6] = [
    FD_WINDOWCLAUSE_STARTOFFSET,
    FD_WINDOWCLAUSE_ENDOFFSET,
    FD_WINDOWCLAUSE_ORDERCLAUSE,
    FD_WINDOWCLAUSE_PARTITIONCLAUSE,
    FD_WINDOWCLAUSE_WINREF,
    FD_WINDOWCLAUSE_FRAMEOPTIONS,
];
const AGG_SETS_FIELDS: [u16; 7] = [
    FD_SIFTAGGSPEC_SET_MASK,
    FD_SIFTAGGSPEC_TID_RANGE,
    FD_SIFTAGGSPEC_TID_LO,
    FD_SIFTAGGSPEC_TID_HI,
    FD_SIFTAGGSPEC_NKEYS,
    FD_SIFTAGGSPEC_NAGGS,
    FD_SIFTAGGSPEC_NSETS,
];
