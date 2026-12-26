#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::consts::LIMIT_OPTION_COUNT;
use crate::plan::host::client::read;
use crate::plan::host::inlines::{guc_args, host_op, read_fields};

pub fn jpg_structs_part(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    inp: &[u64],
) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut ap = SiftApArgs::default();
    let p = u2p(a);
    let mut out = [0u64; 4];
    match op {
        63 => {
            read_fields!(
                p,
                oid = FD_INDEXOPTINFO_INDEXOID,
                am = FD_INDEXOPTINFO_RELAM,
                nkc = FD_INDEXOPTINFO_NKEYCOLUMNS,
                nc = FD_INDEXOPTINFO_NCOLUMNS,
                hy = FD_INDEXOPTINFO_HYPOTHETICAL,
                pd = FD_INDEXOPTINFO_INDPRED,
                ts = FD_INDEXOPTINFO_RELTABLESPACE
            );
            out = [
                oid,
                am,
                (nkc & 0xFFFF)
                    | ((nc & 0xFFFF) << 16)
                    | (u64::from(hy != 0) << 32)
                    | (u64::from(pd != 0) << 33),
                ts,
            ];
        }
        64 => {
            read_fields!(
                p,
                pg = FD_INDEXOPTINFO_PAGES,
                tp = FD_INDEXOPTINFO_TUPLES,
                nc = FD_INDEXOPTINFO_NCOLUMNS,
                ik = FD_INDEXOPTINFO_INDEXKEYS
            );
            out = [
                pg,
                tp,
                if b < nc {
                    ap_host::arr_rw(u2p(ik), 4, b, false, 1)
                } else {
                    0
                },
                0,
            ];
        }
        65 => {
            read_fields!(
                p,
                jt = FD_SPECIALJOININFO_JOINTYPE,
                oj = FD_SPECIALJOININFO_OJRELID,
                ml = FD_SPECIALJOININFO_MIN_LEFTHAND,
                mr = FD_SPECIALJOININFO_MIN_RIGHTHAND
            );
            host_op!(ap, 202, u = [3, jt], i = [8])?;
            out = [ap.u[0], oj, ml, mr];
        }
        66 => {
            let [sl, sr, cal, car, cbr] = fd_batch(p, JOIN_SIDES_FIELDS);
            out = [sl, sr, cal, if b == 1 { cbr } else { car }];
        }
        67 => {
            read_fields!(
                p,
                rw = FD_PATH_ROWS,
                sc = FD_PATH_STARTUP_COST,
                tc = FD_PATH_TOTAL_COST,
                pw = FD_PATH_PARALLEL_WORKERS
            );
            host_op!(ap, 202, u = [3], i = [1], p = [p])?;
            out = [
                rw,
                sc,
                tc,
                (pw & 0xFFFF_FFFF) | ((ap.u[0] & 0xFFFF_FFFF) << 32),
            ];
        }
        68 => {
            let [ptg, pk] = fd_batch(p, [FD_PATH_PATHTARGET, FD_PATH_PATHKEYS]);
            let [ex, w] = if ptg != 0 {
                fd_batch(u2p(ptg), [FD_PATHTARGET_EXPRS, FD_PATHTARGET_WIDTH])
            } else {
                [0; 2]
            };
            out = [ptg, ex, w, pk];
        }
        69 => {
            read_fields!(
                p,
                jt = FD_JOINPATH_JOINTYPE,
                iu = FD_JOINPATH_INNER_UNIQUE,
                jri = FD_JOINPATH_JOINRESTRICTINFO,
                ojp = FD_JOINPATH_OUTERJOINPATH,
                ijp = FD_JOINPATH_INNERJOINPATH
            );
            host_op!(ap, 202, u = [3, jt], i = [8])?;
            out = [
                (ap.u[0] & 0xFFFF_FFFF) | (u64::from(iu != 0) << 32),
                jri,
                ojp,
                ijp,
            ];
        }
        70 => {
            let hc = fd_get(p, FD_HASHPATH_PATH_HASHCLAUSES);
            host_op!(ap, 202, u = [3], i = [4], p = [p])?;
            out = [hc, ap.u[0], 0, 0];
        }
        71 => {
            let [mc, isk] = fd_batch(
                p,
                [FD_MERGEPATH_PATH_MERGECLAUSES, FD_MERGEPATH_INNERSORTKEYS],
            );
            host_op!(ap, 202, u = [3], i = [5], p = [p])?;
            out = [mc, ap.u[0], u64::from(isk != 0), 0];
        }
        72 => {
            let [pe, sp] = fd_batch(p, [FD_MEMOIZEPATH_PARAM_EXPRS, FD_MEMOIZEPATH_SUBPATH]);
            let par = if sp != 0 { read::path_parent(sp) } else { 0 };
            let rids = fd_get(u2p(par), FD_RELOPTINFO_RELIDS);
            out = [pe, sp, rids, 0];
        }
        73 => {
            let [ro, cl] = fd_batch(
                p,
                [FD_PARAMPATHINFO_PPI_REQ_OUTER, FD_PARAMPATHINFO_PPI_CLAUSES],
            );
            out = [ro, cl, 0, 0];
        }
        74 => {
            ap_q(10, &mut ap);
            out = [
                ap.d[3].to_bits(),
                ap.d[1].to_bits(),
                ap.d[0].to_bits(),
                ap.d[2].to_bits(),
            ];
        }
        75 => {
            ap_q(10, &mut ap);
            let fl = ap.u[0];
            let wm = ap.i[0] as u64;
            let mpw = ap.i[1] as u64;
            let blksz = ap.u[4] & 0xFFFF_FFFF;
            let g6 = guc_args(6);
            let flags = (g6.u[6] & 1)
                | (((fl >> 11) & 1) << 1)
                | (((g6.u[6] >> 1) & 1) << 2)
                | (((fl >> 8) & 1) << 3)
                | ((fl & 1) << 4)
                | (((fl >> 6) & 1) << 5)
                | ((mpw & 0xFFFF_FFFF) << 16);
            out = [
                g6.d[0].to_bits(),
                wm,
                flags,
                blksz | (g6.u[6] & 0xFFFF_FFFF_0000_0000),
            ];
        }
        76 => {
            host_op!(ap, 202, u = [3], i = [2], p = [p, u2p(b)])?;
            out = [ap.u[0], ap.u[1], 0, 0];
        }
        77 => {
            let [rl, iu] = fd_batch(
                p,
                [
                    FD_JOINPATHEXTRADATA_RESTRICTLIST,
                    FD_JOINPATHEXTRADATA_INNER_UNIQUE,
                ],
            );
            host_op!(ap, 202, u = [3], i = [6], p = [p])?;
            out = [rl, iu, ap.u[0], 0];
        }
        78 => {
            let (raw, _, pt, _, _) = node_tags(p, false);
            read_fields!(
                p,
                pa = FD_PLAN_PARALLEL_AWARE,
                tl = FD_PLAN_TARGETLIST,
                ql = FD_PLAN_QUAL,
                lt = FD_PLAN_LEFTTREE
            );
            out = [
                jpg_plan_tag_code(pt) | (u64::from(pa != 0) << 16) | (u64::from(raw) << 32),
                tl,
                ql,
                lt,
            ];
        }
        79 => {
            out = fd_batch(
                p,
                [
                    FD_PLAN_RIGHTTREE,
                    FD_PLAN_INITPLAN,
                    FD_PLAN_EXTPARAM,
                    FD_PLAN_ALLPARAM,
                ],
            )
        }
        80 => {
            let (_, _, pt, _, _) = node_tags(p, false);
            let [aprm, rid] = fd_batch(p, [FD_PLAN_ALLPARAM, FD_SCAN_SCANRELID]);
            let ch = match pt {
                20 => fd_get(p, FD_CUSTOMSCAN_CUSTOM_PLANS),
                21 => fd_get(p, FD_APPEND_APPENDPLANS),
                22 => fd_get(p, FD_MERGEAPPEND_MERGEPLANS),
                _ => 0,
            };
            let cp = if pt == 20 {
                fd_get(p, FD_CUSTOMSCAN_CUSTOM_PRIVATE)
            } else {
                0
            };
            out = [aprm, rid, ch, cp];
        }
        81 => {
            let (_, _, pt, _, _) = node_tags(p, false);
            let is_cs = pt == 20;
            let [fl, meth] = if is_cs {
                fd_batch(p, [FD_CUSTOMSCAN_FLAGS, FD_CUSTOMSCAN_METHODS])
            } else {
                [0; 2]
            };
            let g5 = guc_args(5);
            let is_agg_m = is_cs && meth == p2u(g5.p[1]);
            let is_fam = if is_cs {
                ap.u[0] = 7;
                ap.p[0] = p;
                (ap_q(11, &mut ap) >> 4) & 1
            } else {
                0
            };
            let o3 = match pt {
                7 => fd_get(p, FD_SUBQUERYSCAN_SUBPLAN),
                32 => fd_get(p, FD_VALUESSCAN_VALUES_LISTS),
                4 => fd_get(p, FD_HASH_HASHKEYS),
                _ => 0,
            };
            out = [fl, u64::from(is_agg_m), is_fam, o3];
        }
        82 => {
            let (raw, _, pt, _, _) = node_tags(p, false);
            read_fields!(
                p,
                pl = FD_PLANSTATE_PLAN,
                st = FD_PLANSTATE_STATE,
                ec = FD_PLANSTATE_PS_EXPRCONTEXT
            );
            out = [
                u64::from(raw)
                    | (u64::from(pt == 34) << 16)
                    | (u64::from(pt == 43) << 17)
                    | (u64::from(pt == 44) << 18)
                    | (u64::from(pt == 45) << 19),
                pl,
                st,
                ec,
            ];
        }
        83 => {
            let [sp, ql, pi, cp, ins] = fd_batch(p, PLAN_STATE_FIELDS);
            out = [sp, ql, pi, if b == 1 { cp } else { ins }];
        }
        84 => {
            let (_, _, pt, _, _) = node_tags(p, false);
            let [lt, rt] = fd_batch(p, [FD_PLANSTATE_LEFTTREE, FD_PLANSTATE_RIGHTTREE]);
            let sq = if pt == 34 {
                fd_get(p, FD_SUBQUERYSCANSTATE_SUBPLAN)
            } else {
                0
            };
            let cs = if pt == 46 {
                fd_get(p, FD_CTESCANSTATE_CTEPLANSTATE)
            } else {
                0
            };
            out = [lt, rt, sq, cs];
        }
        85 => out = fd_batch(p, APPEND_STATE_FIELDS),
        86 => {
            let [qc, sn, pl] = fd_batch(p, EXEC_STATE_FIELDS);
            let rid = if b != 0 {
                host_op!(ap, 406, u = [9, b], p = [p])?;
                ap.u[0]
            } else {
                0
            };
            out = [qc, sn, pl, rid];
        }
        87 => {
            ap.u[0] = 10;
            ap.p[0] = p;
            ap_q(11, &mut ap);
            let (relid, td) = (ap.u[4], p2u(ap.p[1]));
            let mut ra = SiftApArgs::default();
            host_op!(ra, 304, u = [1], i = [1], p = [p])?;
            out = [relid, td, ra.u[3], 0];
        }
        88 => {
            read_fields!(
                p,
                sp = FD_SIFTAGGSTATE_SPEC,
                fb = FD_SIFTAGGSTATE_PG_FALLBACK,
                cps = FD_SIFTAGGSTATE_CSS_CUSTOM_PS,
                sl = FD_SIFTAGGSTATE_CSS_SS_SS_SCANTUPLESLOT
            );
            let td = if sl != 0 {
                host_op!(ap, 404, u = [14], p = [u2p(sl)])?;
                p2u(ap.p[2])
            } else {
                0
            };
            out = [sp, fb, cps, td];
        }
        89 => out = fd_batch(p, AGG_PLAN_FIELDS),
        90 => {
            let [er, em, es] = fd_batch(p, ELEMENT_PLAN_FIELDS);
            out = [p2u(fd_addr(p, FD_AGGPLAN_SPEC)), er, em, es];
        }
        91 => {
            out = fd_batch(
                p,
                [
                    FD_AGGPLAN_TEST_DIMS,
                    FD_AGGPLAN_OPS,
                    FD_AGGPLAN_RELID,
                    FD_AGGPLAN_INDEX,
                ],
            )
        }
        92 => {
            read_fields!(
                p,
                it = FD_AGGPLAN_IS_TABLE,
                dr = FD_AGGPLAN_DERIVE_RAISES,
                kr = FD_AGGPLAN_KEXPR_RAISES,
                ops = FD_AGGPLAN_OPS,
                dm = FD_AGGPLAN_DIM_RELS,
                ddi = FD_AGGPLAN_DEAD_DIM_IDX
            );
            let ps = p2u(fd_addr(p, FD_AGGPLAN_PAIR_SRC));
            ap.u[0] = 11;
            ap.p[0] = u2p(ops);
            ap_q(11, &mut ap);
            let mors = (ap.u[1] & 2) != 0; // SIFT_ROWS_MORSELS == 2
            let urr = ((ap.u[2] >> 3) & 1) != 0;
            let f8b = ap.u[0] != 0 && ((ap.u[2] >> 13) & 1) != 0;
            out = [
                u64::from(it != 0)
                    | (u64::from(dr != 0) << 1)
                    | (u64::from(kr != 0) << 2)
                    | (u64::from(mors) << 3)
                    | (u64::from(urr) << 4)
                    | (u64::from(f8b) << 5),
                dm,
                ps,
                ddi,
            ];
        }
        93 => {
            // TupleDesc attribute read! Use direct `TupleDesc` via `ap_q(11, sub=10)`? Wait: `a` is `TupleDesc`, not `Relation`!
            // Read via helper in `ext::tupdesc_attr(a, b)`!
            out = super::super::ext::tupdesc_attr(a, b)?;
        }
        94 => {
            if c == 1 {
                fd_set(p, FD_CUSTOMSCANSTATE_CUSTOM_PS, b);
            } else if c == 2 {
                host_op!(ap, 404, u = [32], p = [p, u2p(b)], i = [1])?;
            }
            let [sl, cps] = fd_batch(
                p,
                [FD_SCANSTATE_SS_SCANTUPLESLOT, FD_CUSTOMSCANSTATE_CUSTOM_PS],
            );
            ap = SiftApArgs::default();
            host_op!(ap, 404, u = [32], p = [p])?;
            out = [sl, cps, p2u(ap.p[0]), 0];
        }
        95 => match c {
            0 => {
                let [id, dir, ops, iq, iqo] = fd_batch(p, JOIN_INDEX_SCAN_FIELDS);
                out = [id | ((dir & 0xFFFF_FFFF) << 32), ops, iq, iqo];
            }
            1 => {
                let [id, dir, iq, rc, itl] = fd_batch(p, JOIN_INDEX_ONLY_SCAN_FIELDS);
                out = [id | ((dir & 0xFFFF_FFFF) << 32), iq, rc, itl];
            }
            2 => {
                let (_, _, pt, _, _) = node_tags(p, false);
                read_fields!(
                    p,
                    jt = FD_JOIN_JOINTYPE,
                    iu = FD_JOIN_INNER_UNIQUE,
                    jq = FD_JOIN_JOINQUAL
                );
                let o2 = if pt == 3 {
                    fd_get(p, FD_NESTLOOP_NESTPARAMS)
                } else {
                    fd_get(p, FD_HASHJOIN_HASHOPERATORS)
                };
                let o3 = if pt == 1 {
                    fd_get(p, FD_HASHJOIN_HASHCOLLATIONS)
                } else {
                    0
                };
                out = [jt | (u64::from(iu != 0) << 32), jq, o2, o3];
            }
            3 => {
                let [pid, prm] = fd_batch(p, [FD_CTESCAN_CTEPLANID, FD_CTESCAN_CTEPARAM]);
                out = [pid, prm, 0, 0];
            }
            _ => {
                read_fields!(
                    p,
                    lc = FD_LIMIT_LIMITCOUNT,
                    lo = FD_LIMIT_LIMITOFFSET,
                    lopt = FD_LIMIT_LIMITOPTION
                );
                out = [lc, lo, u64::from(lopt == LIMIT_OPTION_COUNT), 0];
            }
        },
        96 => match c {
            0 => {
                let [io, ioo] = fd_batch(
                    p,
                    [FD_INDEXSCAN_INDEXORDERBY, FD_INDEXSCAN_INDEXORDERBYORIG],
                );
                out = [io, ioo, 0, 0];
            }
            1 => out[0] = fd_get(p, FD_INDEXONLYSCAN_INDEXORDERBY),
            2 => {
                let [hc, hk] = fd_batch(p, [FD_HASHJOIN_HASHCLAUSES, FD_HASHJOIN_HASHKEYS]);
                out = [hc, hk, 0, 0];
            }
            _ => {
                let [pn, pv] = fd_batch(p, [FD_NESTLOOPPARAM_PARAMNO, FD_NESTLOOPPARAM_PARAMVAL]);
                out = [pn, pv, 0, 0];
            }
        },
        97 => match c {
            0 => {
                let [sp, st] = fd_batch(p, [FD_AGGPATH_SUBPATH, FD_AGGPATH_AGGSTRATEGY]);
                out = [
                    fd_get(u2p(sp), FD_PATH_PATHTARGET),
                    u64::from(st == 2 || st == 0),
                    0,
                    0,
                ];
            }
            1 => {
                read_fields!(
                    p,
                    lo = FD_LIMITPATH_LIMITOFFSET,
                    lc = FD_LIMITPATH_LIMITCOUNT,
                    sp = FD_LIMITPATH_SUBPATH
                );
                out = [lo, lc, sp, 0];
            }
            2 => {
                let sp = fd_get(p, FD_SORTPATH_SUBPATH);
                out[0] = fd_get(u2p(sp), FD_PATH_PATHTARGET);
            }
            _ => out[0] = fd_get(p, FD_MATERIALPATH_SUBPATH),
        },
        98 => match c {
            0 => out[0] = ap_host::arr_rw(fd_addr(p, FD_AGGPLAN_PAIR_SRC), 8, b, false, 0),
            1 => {
                ap_host::arr_rw(fd_addr(p, FD_AGGPLAN_PAIR_SRC), 8, b, true, g(0));
            }
            2 => fd_set(p, FD_AGGPLAN_TEST_DIMS, b),
            3 => fd_set(p, FD_AGGPLAN_DIM_RELS, b),
            4 => fd_set_batch(p, [(FD_AGGPLAN_SPEC_EXT, b), (FD_AGGPLAN_XSEED, b)]),
            _ => fd_set_batch(p, [(FD_PATH_STARTUP_COST, b), (FD_PATH_TOTAL_COST, g(0))]),
        },
        _ => {}
    }
    Ok(out)
}

const JOIN_SIDES_FIELDS: [u16; 5] = [
    FD_SPECIALJOININFO_SYN_LEFTHAND,
    FD_SPECIALJOININFO_SYN_RIGHTHAND,
    FD_SPECIALJOININFO_COMMUTE_ABOVE_L,
    FD_SPECIALJOININFO_COMMUTE_ABOVE_R,
    FD_SPECIALJOININFO_COMMUTE_BELOW_R,
];
const PLAN_STATE_FIELDS: [u16; 5] = [
    FD_PLANSTATE_SUBPLAN,
    FD_PLANSTATE_QUAL,
    FD_PLANSTATE_PS_PROJINFO,
    FD_PLANSTATE_CHGPARAM,
    FD_PLANSTATE_INSTRUMENT,
];
const APPEND_STATE_FIELDS: [u16; 4] = [
    FD_APPENDSTATE_AS_NPLANS,
    FD_APPENDSTATE_AS_SYNCDONE,
    FD_APPENDSTATE_AS_PSTATE,
    FD_APPENDSTATE_APPENDPLANS,
];
const EXEC_STATE_FIELDS: [u16; 3] = [
    FD_ESTATE_ES_QUERY_CXT,
    FD_ESTATE_ES_SNAPSHOT,
    FD_ESTATE_ES_PARAM_LIST_INFO,
];
const AGG_PLAN_FIELDS: [u16; 4] = [
    FD_AGGPLAN_ROOT,
    FD_AGGPLAN_REL,
    FD_AGGPLAN_OUT,
    FD_AGGPLAN_XSEED,
];
const ELEMENT_PLAN_FIELDS: [u16; 3] = [
    FD_AGGPLAN_ELEM_REL,
    FD_AGGPLAN_ELEM_MAP,
    FD_AGGPLAN_ELEM_STREAM,
];
const JOIN_INDEX_SCAN_FIELDS: [u16; 5] = [
    FD_INDEXSCAN_INDEXID,
    FD_INDEXSCAN_INDEXORDERDIR,
    FD_INDEXSCAN_INDEXORDERBYOPS,
    FD_INDEXSCAN_INDEXQUAL,
    FD_INDEXSCAN_INDEXQUALORIG,
];
const JOIN_INDEX_ONLY_SCAN_FIELDS: [u16; 5] = [
    FD_INDEXONLYSCAN_INDEXID,
    FD_INDEXONLYSCAN_INDEXORDERDIR,
    FD_INDEXONLYSCAN_INDEXQUAL,
    FD_INDEXONLYSCAN_RECHECKQUAL,
    FD_INDEXONLYSCAN_INDEXTLIST,
];
