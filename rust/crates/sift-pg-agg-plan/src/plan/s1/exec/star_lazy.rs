#![allow(unused_imports)]
use super::*;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn star_lazy_leaf(io: &mut S1Io) -> Result<u64, SiftError> {
    let [sub, i1, ..] = io.i;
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
                read_fields!(
                    pl,
                    lo = FD_LIMIT_LIMITOFFSET,
                    lc = FD_LIMIT_LIMITCOUNT,
                    lop = FD_LIMIT_LIMITOPTION
                );
                if lo == 0 && lop == 0 && lc != 0 && node_tags(u2p(lc), false).1 == 7 {
                    read_fields!(
                        u2p(lc),
                        ct = FD_CONST_CONSTTYPE,
                        nl = FD_CONST_CONSTISNULL,
                        cv = FD_CONST_CONSTVALUE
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
            io.out[1..3].copy_from_slice(&[
                fd_get(u2p(a0), FD_PLANSTATE_LEFTTREE),
                fd_get(u2p(a0), FD_PLANSTATE_RIGHTTREE),
            ]);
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
            0 => Ok(p2u(pg_leaf::ast_tle_by_resno(
                u2p(fd_get(
                    u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN)),
                    FD_PLAN_TARGETLIST,
                )),
                a1 as i64,
            ))),
            1 => {
                pack!(ap, p = [u2p(a0)], i = [3]);
                Ok(op_e(operations::star_build, 6, ap)?.u[0])
            }
            2 => {
                let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
                io.out[1..3].copy_from_slice(&[
                    fd_get(pl, FD_NESTLOOP_NESTPARAMS),
                    fd_get(u2p(a0), FD_SCANSTATE_SS_CURRENTRELATION),
                ]);
                Ok(fd_get(pl, FD_SCAN_SCANRELID))
            }
            3 => {
                let pl = u2p(fd_get(u2p(a0), FD_PLANSTATE_PLAN));
                let pt = node_tags(pl, false).2;
                if pt == 19 {
                    let [iq, itl, dir] = fd_batch(pl, STAR_INDEX_ONLY_SCAN_FIELDS);
                    io.out[1..4].copy_from_slice(&[iq, itl, dir as u32 as u64]);
                    Ok(fd_get(u2p(a0), FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC))
                } else if pt == 18 {
                    let [iqo, q, dir] = fd_batch(pl, STAR_INDEX_SCAN_FIELDS);
                    io.out[1..4].copy_from_slice(&[iqo, q, dir as u32 as u64]);
                    Ok(fd_get(u2p(a0), FD_INDEXSCANSTATE_ISS_RELATIONDESC))
                } else if pt == 25 {
                    let [bmo, q] = fd_batch(pl, [FD_BITMAPHEAPSCAN_BITMAPQUALORIG, FD_PLAN_QUAL]);
                    let lt = u2p(fd_get(u2p(a0), FD_PLANSTATE_LEFTTREE));
                    io.out[1..3].copy_from_slice(&[bmo, q]);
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
                read_fields!(
                    pl,
                    nc = FD_SORT_NUMCOLS,
                    ci = FD_SORT_SORTCOLIDX,
                    ops = FD_SORT_SORTOPERATORS,
                    col = FD_SORT_COLLATIONS
                );
                io.out[1..4].copy_from_slice(&[ci, ops, col]);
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
                io.out[1] = read::var_attno(pv);
                Ok(pno as u32 as u64)
            }
        },
        2 => match i1 {
            0 => scan_state(io, 2),
            1 => {
                pack!(ap, p = [u2p(a0)], i = [2]);
                let r = op_e(operations::star_exec, 2, ap)?;
                io.out[1] = p2u(r.p[4]);
                Ok(p2u(r.p[3]))
            }
            2 => invoke::call!(
                sift_star_lazy_match_index_keys_at,
                bool_ptr_int_int_ptr_ptr_ptr_ptr_ptr,
                a0,
                a1,
                a2,
                a3,
                a4,
                a5,
                io.i[2] as u64,
                io.i[3] as u64
            ),
            3 => invoke::call!(
                sift_star_lazy_match_const_col,
                bool_ptr_int_ptr_u32_ptr_ptr,
                a0,
                a1,
                a2,
                a3,
                a4,
                a5
            ),
            4 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2, a3], i = [3]);
                Ok(op_e(operations::star_exec, 2, ap)?.u[0])
            }
            _ => {
                pack!(ap, p = [u2p(a0)], i = [2]);
                let r = op_e(operations::star_exec, 2, ap)?;
                io.out[1] = r.d[0].to_bits();
                Ok(r.u[1])
            }
        },
        3 => match i1 {
            0 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2, a3, a4], i = [0]);
                op_e(operations::star_exec, 3, ap).map(|_| 0)
            }
            1 => {
                io.out[1..4].copy_from_slice(&[
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_SPEC)),
                    fd_get(u2p(a0), FD_SIFTSTARLAZY_SPEC_QUAL_NODES),
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_RD)),
                ]);
                Ok(fd_get(u2p(a0), FD_SIFTSTARLAZY_CX))
            }
            2 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a4], i = [1]);
                Ok(p2u(op_e(operations::star_exec, 3, ap)?.p[0]))
            }
            3 => {
                pack!(ap, p = [u2p(a0)], i = [2]);
                op_e(operations::star_exec, 3, ap).map(|_| 0)
            }
            4 => {
                invoke::call!(
                    sift_star_lazy_set_index,
                    void_ptr_ptr_ptr_ptr_int_ptr_int,
                    a0,
                    a1,
                    a2,
                    a3,
                    a4,
                    a5,
                    io.i[2] as u64
                )?;
                Ok(0)
            }
            5 => {
                io.out[1..4].copy_from_slice(&[
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_IDX_COL)),
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_KEY_EQ_PROC)),
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_CONST_SKEY)),
                ]);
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
                io.out[1..4].copy_from_slice(&[
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_COL_TO_KEY)),
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_SHARED_PAY_MAP)),
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO)),
                ]);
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
                let [sn, ix, hp, pc] = fd_batch(u2p(a0), LAZY_SNAPSHOT_FIELDS);
                io.out[1..4].copy_from_slice(&[sn, ix, hp]);
                Ok(pc)
            }
            _ => {
                pack!(ap, p = [u2p(a1)], i = [12]);
                Ok(p2u(op_e(operations::star_exec, 3, ap)?.p[0]))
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
                io.out[1..4].copy_from_slice(&[
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_CAP)),
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_USED)),
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_ARENA)),
                ]);
                Ok(p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_ARENA_USED)))
            }
            2 => {
                read_fields!(
                    u2p(a0),
                    sh = FD_SIFTSTARLAZY_SHARED,
                    ob = FD_SIFTSTARLAZY_ORIG_BUDGET,
                    cr = FD_SIFTSTARLAZY_CAN_RANGE,
                    spm = FD_SIFTSTARLAZY_SHARED_PAY_MASK
                );
                io.out[1..4].copy_from_slice(&[
                    p2u(fd_addr(u2p(a0), FD_SIFTSTARLAZY_MEMO_ARENA_CAP)),
                    sh,
                    ob,
                ]);
                Ok(cr | (spm << 32))
            }
            3 => {
                let _ = pg_leaf::on_reset(u2p(a0), u2p(a2), u2p(a1))?;
                Ok(0)
            }
            4 => {
                let [sl, bs, ql, ec] = fd_batch(u2p(a0), LAZY_SLOT_FIELDS);
                io.out[1..4].copy_from_slice(&[sl, bs, ql]);
                Ok(ec)
            }
            5 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2, a3, a4, a5], i = [10]);
                Ok(op_e(operations::star_exec, 3, ap)?.i[0] as u64)
            }
            6 => {
                fd_set(u2p(a0), FD_SIFTSTARLAZY_NPAY, a1);
                Ok(0)
            }
            _ => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1], i = [11]);
                Ok(op_e(operations::star_exec, 3, ap)?.u[0])
            }
        },
        5 => {
            pack!(ap, p = [u2p(a0), u2p(a1)], u[1] = [a2], i = [3, i1]);
            op_e(operations::star_exec, 3, ap).map(|_| 0)
        }
        6 => match i1 {
            0 => {
                pack!(ap, p = [u2p(a0)], u[1] = [a1, a2], i = [4]);
                Ok(op_e(operations::star_exec, 3, ap)?.u[0])
            }
            1 => {
                pack!(
                    ap,
                    p = [u2p(a0), u2p(a5)],
                    u[1] = [a1, a2, a3, a4],
                    i = [5, io.i[2]]
                );
                op_e(operations::star_exec, 3, ap).map(|_| 0)
            }
            2 => {
                pack!(ap, p = [a0, a1, a3].map(u2p), u[1] = [a2, a4], i = [6]);
                op_e(operations::star_exec, 3, ap).map(|_| 0)
            }
            3 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], i = [7]);
                Ok(op_e(operations::star_exec, 3, ap)?.u[0])
            }
            4 => {
                pack!(ap, p = [u2p(a0), u2p(a1)], i = [8]);
                op_e(operations::star_exec, 3, ap).map(|_| 0)
            }
            5 => {
                pack!(ap, p = [u2p(a0)], i = [9]);
                op_e(operations::star_exec, 3, ap).map(|_| 0)
            }
            _ => Ok(crate::plan::host::inlines::sift_int_key(a0, a1) as u64),
        },
        7 => invoke::call!(
            agg_lookup_skip_unsafe,
            bool_ptr_bool_ptr,
            a0,
            u64::from(a1 != 0),
            a2
        ),
        8 => invoke::call!(sift_star_lazy_resolve_ios_var, ptr_ptr_ptr, a0, a1),
        9 => invoke::call!(sift_star_lazy_rewrite_ios_expr, ptr_ptr_ptr, a0, a1),
        10 => Ok(pg_leaf::ast_implied(u2p(a0), u2p(a1), 0)?),
        11 => {
            let ap = pg_leaf::type_cache(a0, 1)?;
            Ok(ap.eq)
        }
        12 => {
            pack!(ap, p = [u2p(a1)], u[1] = [a0, a2], i = [15]);
            Ok(op_e(operations::star_exec, 3, ap)?.u[0])
        }
        _ => {
            invoke::call!(
                sift_star_read_of,
                void_ptr_int_u64_ptr,
                a0,
                i1 as u64,
                a1,
                a2
            )?;
            Ok(0)
        }
    }
}

const STAR_INDEX_ONLY_SCAN_FIELDS: [u16; 3] = [
    FD_INDEXONLYSCAN_INDEXQUAL,
    FD_INDEXONLYSCAN_INDEXTLIST,
    FD_INDEXONLYSCAN_INDEXORDERDIR,
];
const STAR_INDEX_SCAN_FIELDS: [u16; 3] = [
    FD_INDEXSCAN_INDEXQUALORIG,
    FD_PLAN_QUAL,
    FD_INDEXSCAN_INDEXORDERDIR,
];
const LAZY_SNAPSHOT_FIELDS: [u16; 4] = [
    FD_SIFTSTARLAZY_SNAPSHOT,
    FD_SIFTSTARLAZY_INDEX,
    FD_SIFTSTARLAZY_HEAP,
    FD_SIFTSTARLAZY_PROBE_CX,
];
const LAZY_SLOT_FIELDS: [u16; 4] = [
    FD_SIFTSTARLAZY_SLOT,
    FD_SIFTSTARLAZY_BEST_SLOT,
    FD_SIFTSTARLAZY_QUAL,
    FD_SIFTSTARLAZY_ECONTEXT,
];
