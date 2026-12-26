#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::read_fields;

pub fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> u64 {
    let p0 = a.p[0];
    let p1 = a.p[1];
    let u0 = a.u[0];
    let i0 = a.i[0];
    let mut ap = SiftApArgs::default();
    match op {
        33 => {
            let t = node_tags(p0, false).1;
            if t == 9 {
                read_fields!(
                    p0,
                    args = FD_OPEXPR_ARGS,
                    on = FD_OPEXPR_OPNO,
                    fnid = FD_OPEXPR_OPFUNCID,
                    coll = FD_OPEXPR_INPUTCOLLID
                );
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(args)])
                    .with_u(&[on, fnid, coll]);
            } else if t == 10 {
                read_fields!(
                    p0,
                    args = FD_FUNCEXPR_ARGS,
                    rt = FD_FUNCEXPR_FUNCRESULTTYPE,
                    fid = FD_FUNCEXPR_FUNCID
                );
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(args)])
                    .with_u(&[rt, fid]);
            } else {
                read_fields!(
                    p0,
                    args = FD_SCALARARRAYOPEXPR_ARGS,
                    on = FD_SCALARARRAYOPEXPR_OPNO,
                    fnid = FD_SCALARARRAYOPEXPR_OPFUNCID,
                    coll = FD_SCALARARRAYOPEXPR_INPUTCOLLID,
                    uo = FD_SCALARARRAYOPEXPR_USEOR
                );
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(args)])
                    .with_u(&[on, fnid, coll, uo]);
            }
            0
        }
        34 => {
            let [args, ao, ad, af, aat, ada, fnid, ak] = fd_batch(p0, AGG_INPUTS_FIELDS);
            let [al, at, ast, av, ap_, loc] = fd_batch(p0, BRIDGE_AGG_PROPERTIES_FIELDS);
            *a = SiftPbLeafArgs::default()
                .with_p(&[args, ao, ad, af, aat, ada].map(u2p))
                .with_u(&[fnid, ak & 0xFF, al, at, ast | (av << 1) | (ap_ << 2)])
                .with_i(&[loc as i64]);
            0
        }
        35 => {
            fd_set(p0, FD_AGGREF_LOCATION, i0 as u64);
            0
        }
        36 => {
            read_fields!(
                p0,
                re = FD_SUBSCRIPTINGREF_REFEXPR,
                ra = FD_SUBSCRIPTINGREF_REFASSGNEXPR,
                ru = FD_SUBSCRIPTINGREF_REFUPPERINDEXPR,
                rl = FD_SUBSCRIPTINGREF_REFLOWERINDEXPR
            );
            *a = SiftPbLeafArgs::default().with_p(&[re, ra, ru, rl].map(u2p));
            0
        }
        37 => {
            read_fields!(
                p0,
                ex = FD_TARGETENTRY_EXPR,
                sgr = FD_TARGETENTRY_RESSORTGROUPREF,
                rj = FD_TARGETENTRY_RESJUNK,
                rno = FD_TARGETENTRY_RESNO
            );
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(ex)])
                .with_u(&[sgr, rj])
                .with_i(&[rno as i64]);
            0
        }
        38 => {
            read_fields!(
                p0,
                sgr = FD_SORTGROUPCLAUSE_TLESORTGROUPREF,
                eo = FD_SORTGROUPCLAUSE_EQOP,
                so = FD_SORTGROUPCLAUSE_SORTOP
            );
            *a = SiftPbLeafArgs::default().with_u(&[sgr, eo, so]);
            0
        }
        39 => {
            read_fields!(
                p0,
                par = FD_PATH_PARENT,
                pi = FD_PATH_PARAM_INFO,
                pt = FD_PATH_PATHTYPE,
                pa = FD_PATH_PARALLEL_AWARE,
                pw = FD_PATH_PARALLEL_WORKERS,
                rw = FD_PATH_ROWS,
                sc = FD_PATH_STARTUP_COST,
                tc = FD_PATH_TOTAL_COST
            );
            // Note: `pt` is a NodeTag enum value; decode via node_tags on a dummy Node { type: pt }? No — map_pb_tag on stack NodeTag!
            let fake_tag: u32 = pt as u32;
            let mapped = map_pb_tag((&fake_tag as *const u32).cast());
            *a = SiftPbLeafArgs {
                p: [
                    u2p(par),
                    u2p(pi),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [mapped, pa, 0, 0, 0, 0, 0, 0],
                i: [pw as i64, 0, 0, 0],
                d: [
                    f64::from_bits(rw),
                    f64::from_bits(sc),
                    f64::from_bits(tc),
                    0.0,
                    0.0,
                    0.0,
                ],
            };
            0
        }
        40 => {
            let pt = node_tags(p0, false).3;
            a.p[0] = u2p(match pt {
                22 => fd_get(p0, FD_PROJECTIONPATH_SUBPATH),
                20 => fd_get(p0, FD_GATHERPATH_SUBPATH),
                21 => fd_get(p0, FD_GATHERMERGEPATH_SUBPATH),
                36 => fd_get(p0, FD_LIMITPATH_SUBPATH),
                8 => fd_get(p0, FD_SUBQUERYSCANPATH_SUBPATH),
                24 => fd_get(p0, FD_SORTPATH_SUBPATH),
                25 => fd_get(p0, FD_INCREMENTALSORTPATH_SPATH_SUBPATH),
                18 => fd_get(p0, FD_MEMOIZEPATH_SUBPATH),
                28 => fd_get(p0, FD_AGGPATH_SUBPATH),
                19 => fd_get(p0, FD_UNIQUEPATH_SUBPATH),
                17 => fd_get(p0, FD_MATERIALPATH_SUBPATH),
                3 => fd_get(p0, FD_BITMAPHEAPPATH_BITMAPQUAL),
                2 => fd_get(p0, FD_INDEXPATH_INDEXINFO),
                10 => fd_get(p0, FD_CUSTOMPATH_CUSTOM_PATHS),
                11..=13 => fd_get(p0, FD_JOINPATH_OUTERJOINPATH),
                _ => 0,
            });
            a.p[1] = u2p(if pt == 2 {
                fd_get(p0, FD_INDEXPATH_INDEXCLAUSES)
            } else if (11..=13).contains(&pt) {
                fd_get(p0, FD_JOINPATH_INNERJOINPATH)
            } else {
                0
            });
            0
        }
        41 => {
            read_fields!(
                p0,
                lt = FD_PLAN_LEFTTREE,
                rt = FD_PLAN_RIGHTTREE,
                tl = FD_PLAN_TARGETLIST,
                q = FD_PLAN_QUAL,
                ip = FD_PLAN_INITPLAN,
                ep = FD_PLAN_EXTPARAM,
                pa = FD_PLAN_PARALLEL_AWARE,
                pr = FD_PLAN_PLAN_ROWS
            );
            let tc = fd_get(p0, FD_PLAN_TOTAL_COST);
            *a = SiftPbLeafArgs::default()
                .with_p(&[lt, rt, tl, q, ip, ep].map(u2p))
                .with_u(&[pa])
                .with_d(&[f64::from_bits(pr), f64::from_bits(tc)]);
            0
        }
        42 => {
            let pt = node_tags(p0, false).2;
            match pt {
                18 | 19 => {
                    let iq = fd_get(
                        p0,
                        if pt == 18 {
                            FD_INDEXSCAN_INDEXQUAL
                        } else {
                            FD_INDEXONLYSCAN_INDEXQUAL
                        },
                    );
                    let id = fd_get(
                        p0,
                        if pt == 18 {
                            FD_INDEXSCAN_INDEXID
                        } else {
                            FD_INDEXONLYSCAN_INDEXID
                        },
                    );
                    let sr = fd_get(p0, FD_SCAN_SCANRELID);
                    *a = SiftPbLeafArgs::default()
                        .with_p(&[u2p(iq)])
                        .with_u(&[id, sr]);
                }
                1 | 2 => {
                    let cl = fd_get(
                        p0,
                        if pt == 1 {
                            FD_HASHJOIN_HASHCLAUSES
                        } else {
                            FD_MERGEJOIN_MERGECLAUSES
                        },
                    );
                    let [jq, jt] = fd_batch(p0, [FD_JOIN_JOINQUAL, FD_JOIN_JOINTYPE]);
                    *a = SiftPbLeafArgs::default()
                        .with_p(&[u2p(cl), u2p(jq)])
                        .with_u(&[jt]);
                }
                28 => {
                    *a = SiftPbLeafArgs::default()
                        .with_p(&[u2p(fd_get(p0, FD_FUNCTIONSCAN_FUNCTIONS))])
                        .with_u(&[0, fd_get(p0, FD_SCAN_SCANRELID)])
                }
                9 => a.i[0] = fd_get(p0, FD_CTESCAN_CTEPLANID) as i64,
                33 => a.u[0] = fd_get(p0, FD_BITMAPINDEXSCAN_INDEXID),
                25 => a.u[1] = fd_get(p0, FD_SCAN_SCANRELID),
                _ => {
                    a.p[0] = u2p(match pt {
                        20 => fd_get(p0, FD_CUSTOMSCAN_CUSTOM_PLANS),
                        7 => fd_get(p0, FD_SUBQUERYSCAN_SUBPLAN),
                        21 => fd_get(p0, FD_APPEND_APPENDPLANS),
                        22 => fd_get(p0, FD_MERGEAPPEND_MERGEPLANS),
                        23 => fd_get(p0, FD_BITMAPAND_BITMAPPLANS),
                        24 => fd_get(p0, FD_BITMAPOR_BITMAPPLANS),
                        3 => fd_get(p0, FD_NESTLOOP_NESTPARAMS),
                        _ => 0,
                    });
                }
            }
            0
        }
        43 => {
            let [pt, sp, rt, ct] = fd_batch(p0, PLANNED_STMT_FIELDS);
            *a = SiftPbLeafArgs::default()
                .with_p(&[u2p(pt), u2p(sp), u2p(rt)])
                .with_u(&[ct]);
            0
        }
        _ => return super::node_fields::dispatch_part(op, a),
    }
}

const AGG_INPUTS_FIELDS: [u16; 8] = [
    FD_AGGREF_ARGS,
    FD_AGGREF_AGGORDER,
    FD_AGGREF_AGGDISTINCT,
    FD_AGGREF_AGGFILTER,
    FD_AGGREF_AGGARGTYPES,
    FD_AGGREF_AGGDIRECTARGS,
    FD_AGGREF_AGGFNOID,
    FD_AGGREF_AGGKIND,
];
const BRIDGE_AGG_PROPERTIES_FIELDS: [u16; 6] = [
    FD_AGGREF_AGGLEVELSUP,
    FD_AGGREF_AGGTYPE,
    FD_AGGREF_AGGSTAR,
    FD_AGGREF_AGGVARIADIC,
    FD_AGGREF_AGGPRESORTED,
    FD_AGGREF_LOCATION,
];
const PLANNED_STMT_FIELDS: [u16; 4] = [
    FD_PLANNEDSTMT_PLANTREE,
    FD_PLANNEDSTMT_SUBPLANS,
    FD_PLANNEDSTMT_RTABLE,
    FD_PLANNEDSTMT_COMMANDTYPE,
];
