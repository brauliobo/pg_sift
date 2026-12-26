//! `PBO_JOIN_STAR_PG` (1023) and `PBO_QUAL_FUSE_PG` (1024) over `ap_host`.

#[cfg(feature = "host-pg")]
pub(crate) mod fuse;
#[cfg(feature = "host-pg")]
pub(crate) mod jstar_b;

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{op_e, p2u, pb_cb, tfn, u2p};
use crate::abi::consts::PVC_RECURSE_PLACEHOLDERS;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, ap_q, arr_rw, ast_op, bms_op, bms_q, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_op, list_q, make_node_op, mem_op, node_tags, pull_vars,
};
use crate::agg::plan::host::fields::*;
use crate::agg::plan::pb::SiftPbLeafArgs;

use crate::agg::plan::node::datum::sift_agg_type_native;
use crate::agg::plan::pb::exports::part3::sift_agg_resolve_tz;
use crate::agg::plan::qual::filter::sift_agg_index_qual;
use crate::agg::plan::rewrites::plan_core::sift_agg_scan_paths;
use crate::agg::plan::unnest::exists::plan::sift_agg_unnest_test_qual;
use crate::agg::plan::unnest::path::sift_agg_unnest_path_doc;
use crate::agg::plan::unnest::path::sift_agg_unnest_path_members;
use crate::flip7_core_root::zoneoff::zone_is_utc;
use crate::ile::call_raises::agg_rte_raises_itself;
use crate::ile::call_raises_ops::agg_btree_pair_user_proc;
use crate::ile::call_raises_ops::agg_type_user_compared;
use crate::ile::host_spec::sift_agg_ext_new;
use crate::ile::safety::agg_planned_qual_may_raise;
use crate::ile::safety::agg_planned_rinfos_may_raise;
use crate::ile::safety::agg_rinfos_may_raise;
use crate::ile::safety_pred::agg_node_may_raise;
use crate::ile::safety_pred::agg_planned_dim_may_raise;
use crate::ile::safety_pred::agg_planned_expr_may_raise;
use crate::ile::safety_pred::agg_planned_expr_may_raise_after;
use crate::ile::safety_pred::agg_planned_query_may_raise;
use crate::sys::crt::host::store_host::sift_store_ops_for_oid;
use crate::sys::shm::agg_join::exports::sift_agg_join_is_sip_path;
use crate::sys::shm::agg_join::exports::sift_agg_join_need_block;
use crate::sys::shm::agg_join::exports::sift_agg_join_own_paths;
use crate::sys::shm::agg_join::exports::sift_agg_join_path_raises;
use crate::sys::shm::agg_join::exports::sift_agg_join_scan_path;
use crate::sys::shm::agg_join::exports::sift_agg_join_subquery_blocking;
use crate::sys::shm::agg_join::exports::sift_agg_join_whole_input;
use crate::sys::shm::agg_join::exports::sift_agg_join_whole_input_block;
use crate::sys::shm::agg_join::exports::sift_agg_pair_expr;
use crate::sys::shm::agg_join::exports::sift_agg_rels_have_index;

unsafe extern "C" {}

use crate::agg::plan::pb::backend::jstar_fuse::fuse::op_qual_fuse;

pub(crate) fn make_null_test(arg: *mut c_void, ntt: u64) -> Result<*mut c_void, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.u[1] = 9; // NullTest
    let nt = make_node_op(&mut ap)?;
    fd_set_batch(
        nt,
        [
            (FD_NULLTEST_ARG, p2u(arg)),
            (FD_NULLTEST_NULLTESTTYPE, ntt),
            (FD_NULLTEST_LOCATION, (-1i64) as u64),
        ],
    );
    Ok(nt)
}

pub(crate) fn member_flags(
    p: *mut c_void,
    c: *mut c_void,
    rs: *mut *mut c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `rs` is valid writable `*mut *mut Expr`.
    unsafe { *rs = ptr::null_mut() };
    if fd_get(p, FD_AGGPLAN_TESTS) == 0 {
        return Ok(ptr::null_mut());
    }
    let ms = u2p(tfn(
        22,
        sift_agg_unnest_path_members as *mut c_void,
        &[p2u(c), p2u(rs.cast())],
    )?);
    let mut fl = ptr::null_mut();
    for i in 0..list_q(0, ms, 0, ptr::null_mut(), 0) as i64 {
        let q = u2p(tfn(
            22,
            sift_agg_unnest_test_qual as *mut c_void,
            &[p2u(p), list_q(1, ms, i, ptr::null_mut(), 0)],
        )?);
        if q.is_null() {
            return Ok(ptr::null_mut());
        }
        fl = list_op(0, fl, q, 0, 0)?.p[0];
    }
    Ok(fl)
}

pub(crate) fn rel_opf(rel: *mut c_void, tb: bool, att: i64, ty: u64) -> Result<u64, SiftError> {
    if !tb {
        let mut r2 = SiftApArgs::default();
        r2.u[0] = 2;
        r2.p[0] = rel;
        r2.i[0] = 2;
        ap_op(408, &mut r2)?;
        return Ok(arr_rw(r2.p[3], 4, (att - 1) as u64, false, 0));
    }
    let mut td = SiftApArgs::default();
    td.u[0] = 10;
    td.p[0] = rel;
    ap_q(11, &mut td);
    let rid = td.u[4];
    let ops = u2p(tfn(27, sift_store_ops_for_oid as *mut c_void, &[rid, 1])?);
    if !ops.is_null() {
        let sfn = u2p(fd_get(ops, FD_SIFTSTOREOPS_SCHEMA));
        let mut sch = [0u64; 32];
        if !sfn.is_null() && tfn(232, sfn, &[rid, 1, p2u(sch.as_mut_ptr().cast())])? != 0 {
            let [natts, opfs] = fd_batch(
                sch.as_ptr().cast(),
                [FD_SIFTSTORESCHEMA_NATTS, FD_SIFTSTORESCHEMA_ATT_OPFAMILY],
            );
            if opfs != 0 && att <= natts as i64 {
                let opf = arr_rw(u2p(opfs), 4, att as u64, false, 0);
                if opf != 0 {
                    return Ok(opf);
                }
            }
        }
    }
    let mut tc = SiftApArgs::default();
    tc.u[0] = 1;
    tc.u[1] = ty;
    tc.i[0] = 0x200;
    ap_op(103, &mut tc)?;
    Ok(tc.u[3])
}

pub(crate) fn op_jstar(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            let mut ti = SiftApArgs::default();
            ti.u[0] = 1;
            ti.u[1] = a.u[1];
            ap_op(101, &mut ti)?;
            a.u[0] = u64::from(
                tfn(5, sift_agg_type_native as *mut c_void, &[a.u[1]])? != 0 || ti.i[0] > 0,
            );
        }
        3 => {
            ap.p = a.p;
            ap.u[2] = a.u[1];
            ap.i[0] = a.i[0];
            a.p[0] = op_e(1, 11, ap)?.p[0];
        }
        4 => {
            let [p, sr, fn_] = [a.p[0], a.p[1], a.p[2]];
            let [args, rt] = fd_batch(fn_, [FD_FUNCEXPR_ARGS, FD_FUNCEXPR_FUNCRESULTTYPE]);
            let sc = if list_q(0, u2p(args), 0, ptr::null_mut(), 0) == 3 {
                u2p(list_q(1, u2p(args), 2, ptr::null_mut(), 0))
            } else {
                ptr::null_mut()
            };
            let mut xs = u2p(fd_get(p, FD_AGGPLAN_XSEED));
            if xs.is_null() {
                xs = u2p(tfn(69, sift_agg_ext_new as *mut c_void, &[])?);
                fd_set(p, FD_AGGPLAN_XSEED, p2u(xs));
            }
            let step: i64 = if sc.is_null() {
                1
            } else if node_tags(sc, false).1 == 7 && fd_get(sc, FD_CONST_CONSTISNULL) == 0 {
                let [ct, cv] = fd_batch(sc, [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
                if ct == 23 {
                    cv as i32 as i64
                } else {
                    cv as i64
                }
            } else {
                0
            };
            fd_set_batch(
                xs,
                [
                    (FD_SIFTAGGEXT_SERIES_TYPE, rt),
                    (FD_SIFTAGGEXT_SERIES_LEFT, u64::from(a.u[1] != 0)),
                    (FD_SIFTAGGEXT_SERIES_STEP, step as u64),
                ],
            );
            fd_set(p, FD_AGGPLAN_SERIES_REL, p2u(sr));
            if step == 0 {
                a.u[0] = 0;
                return Ok(());
            }
            let root = fd_get(p, FD_AGGPLAN_ROOT);
            let rcol = fd_addr(xs, FD_SIFTAGGEXT_RCOL);
            let mut col_sz_a = SiftApArgs::default();
            col_sz_a.u[0] = 3;
            ap_q(10, &mut col_sz_a);
            for sd in 0..2 {
                let bd = u2p(list_q(1, u2p(args), sd, ptr::null_mut(), 0));
                let e = u2p(tfn(
                    22,
                    sift_agg_pair_expr as *mut c_void,
                    &[p2u(p), p2u(bd)],
                )?);
                if e.is_null() {
                    a.u[0] = 0;
                    return Ok(());
                }
                let vs = pull_vars(e, PVC_RECURSE_PLACEHOLDERS)?;
                for j in 0..list_q(0, vs, 0, ptr::null_mut(), 0) as i64 {
                    let v = u2p(list_q(1, vs, j, ptr::null_mut(), 0));
                    let att = fd_get(v, FD_VAR_VARATTNO) as i64;
                    // Read rcol[att - 1].typid via op_e or known SiftAggCol stride! Wait: use `sizeof(SiftAggCol)` from C or `FD_SIFTAGGCOL_TYPID`!
                    let col_ptr = (p2u(rcol) + ((att - 1) as u64) * 44) as usize as *mut c_void;
                    let ty = fd_get(col_ptr, FD_SIFTAGGCOL_TYPID);
                    if crate::agg::plan::host::inlines::sift_agg_class(ty) == 0 {
                        a.u[0] = 0;
                        return Ok(());
                    }
                }
                let kx = list_op(0, u2p(fd_get(xs, FD_SIFTAGGEXT_KEXPR)), e, 0, 0)?.p[0];
                fd_set(xs, FD_SIFTAGGEXT_KEXPR, p2u(kx));
                let rz = if root != 0 {
                    tfn(
                        1,
                        agg_planned_expr_may_raise as *mut c_void,
                        &[root, p2u(bd)],
                    )?
                } else {
                    tfn(0, agg_node_may_raise as *mut c_void, &[p2u(e)])?
                };
                if rz != 0 {
                    fd_set(p, FD_AGGPLAN_KEXPR_RAISES, 1);
                }
                let n = list_q(0, kx, 0, ptr::null_mut(), 0);
                fd_set(
                    xs,
                    if sd == 0 {
                        FD_SIFTAGGEXT_SERIES_LO
                    } else {
                        FD_SIFTAGGEXT_SERIES_HI
                    },
                    n,
                );
            }
            a.u[0] = 1;
        }
        5 => {
            let [p, v] = [a.p[0], a.p[1]];
            let srel = u2p(fd_get(p, FD_AGGPLAN_SERIES_REL));
            let ok = !srel.is_null()
                && fd_get(v, FD_VAR_VARNO) == fd_get(srel, FD_RELOPTINFO_RELID)
                && fd_get(v, FD_VAR_VARLEVELSUP) == 0
                && fd_get(v, FD_VAR_VARATTNO) == 1;
            a.u[0] = u64::from(ok);
            if ok {
                let vt = fd_get(v, FD_VAR_VARTYPE);
                fd_set_batch(
                    a.p[2],
                    [
                        (FD_SIFTAGGCOL_TYPID, vt),
                        (FD_SIFTAGGCOL_ATTNO, 0),
                        (FD_SIFTAGGCOL_SRC, 1),
                        (FD_SIFTAGGCOL_DIM, 17),
                    ],
                );
                fd_set_batch(
                    a.p[2],
                    [
                        (FD_SIFTAGGCOL_DERIVE, 0),
                        (FD_SIFTAGGCOL_JLEAF, 0),
                        (FD_SIFTAGGCOL_JMEMBER, 0),
                        (FD_SIFTAGGCOL_SCALE, 0),
                    ],
                );
            }
        }
        6 => {
            let [rt, ot, ex] = [a.p[0], a.p[1], a.p[2]];
            let ctp = u2p(fd_get(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH));
            let sj = u2p(fd_get(ex, FD_JOINPATHEXTRADATA_SJINFO));
            let [sre, sop, sr] = fd_batch(
                sj,
                [
                    FD_SPECIALJOININFO_SEMI_RHS_EXPRS,
                    FD_SPECIALJOININFO_SEMI_OPERATORS,
                    FD_SPECIALJOININFO_SYN_RIGHTHAND,
                ],
            );
            let mut sm = SiftApArgs::default();
            sm.u[0] = 5;
            sm.p[0] = u2p(sr);
            let is_sing = ap_q(9, &mut sm) != 0;
            let rid = sm.i[0];
            let [sras, srels] = fd_batch(
                rt,
                [
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY_SIZE,
                    FD_PLANNERINFO_SIMPLE_REL_ARRAY,
                ],
            );
            let srel = if is_sing && rid >= 0 && rid < sras as i64 {
                u2p(arr_rw(u2p(srels), 8, rid as u64, false, 0))
            } else {
                ptr::null_mut()
            };
            if ctp.is_null() || fd_get(ctp, FD_PATH_PARAM_INFO) != 0 || sre == 0 || srel.is_null() {
                a.u[0] = 0;
                return Ok(());
            }
            let mut g2 = SiftApArgs::default();
            g2.u[0] = 2;
            ap_q(10, &mut g2);
            let fno = g2.u[5];
            let n = list_q(0, u2p(sop), 0, ptr::null_mut(), 0).min(list_q(
                0,
                u2p(sre),
                0,
                ptr::null_mut(),
                0,
            )) as i64;
            for i in 0..n {
                let on = list_q(3, u2p(sop), i, ptr::null_mut(), 0);
                let e = u2p(list_q(1, u2p(sre), i, ptr::null_mut(), 0));
                let mut et = SiftApArgs::default();
                et.p[0] = e;
                ap_op(100, &mut et)?;
                let mut hc = SiftApArgs::default();
                hc.u[0] = 3;
                hc.u[1] = on;
                ap_op(102, &mut hc)?;
                let eq = hc.u[2];
                let mut tc = SiftApArgs::default();
                tc.u[0] = 1;
                tc.u[1] = et.u[0];
                tc.i[0] = 1;
                ap_op(103, &mut tc)?;
                let det = if et.u[1] != 0 {
                    let mut da = SiftApArgs::default();
                    da.u[0] = 5;
                    da.u[1] = et.u[1];
                    ap_op(101, &mut da)?;
                    da.u[0] != 0
                } else {
                    true
                };
                if on >= fno || hc.u[0] == 0 || eq >= fno || eq != tc.u[0] || !det {
                    a.u[0] = 0;
                    return Ok(());
                }
            }
            a.u[0] = 1;
            a.p[0] = srel;
        }
        7 => {
            let [rt, jr, ot, rl, ex] = [a.p[0], a.p[1], a.p[2], a.p[3], a.p[4]];
            let [rlist, sj] = fd_batch(
                ex,
                [
                    FD_JOINPATHEXTRADATA_RESTRICTLIST,
                    FD_JOINPATHEXTRADATA_SJINFO,
                ],
            );
            let sre = u2p(fd_get(u2p(sj), FD_SPECIALJOININFO_SEMI_RHS_EXPRS));
            let rtex = u2p(fd_get(
                u2p(fd_get(rl, FD_RELOPTINFO_RELTARGET)),
                FD_PATHTARGET_EXPRS,
            ));
            for i in 0..list_q(0, rtex, 0, ptr::null_mut(), 0) as i64 {
                if list_op(30, sre, u2p(list_q(1, rtex, i, ptr::null_mut(), 0)), 0, 0)?.u[0] == 0 {
                    return Ok(());
                }
            }
            let rids = u2p(fd_get(rl, FD_RELOPTINFO_RELIDS));
            if tfn(
                1,
                sift_agg_rels_have_index as *mut c_void,
                &[p2u(rt), p2u(rids)],
            )? == 0
            {
                return Ok(());
            }
            let mut mk = SiftApArgs::default();
            mk.u[1] = 26; // RelOptInfo
            let ks = make_node_op(&mut mk)?;
            let mut et = SiftApArgs::default();
            et.u[0] = 10;
            ap_op(200, &mut et)?;
            let krt = et.p[0];
            for i in 0..list_q(0, sre, 0, ptr::null_mut(), 0) as i64 {
                let mut ac = SiftApArgs::default();
                ac.u[0] = 12;
                ac.p[0] = krt;
                ac.p[1] = u2p(list_q(1, sre, i, ptr::null_mut(), 0));
                ap_op(200, &mut ac)?;
            }
            let mut sc = SiftApArgs::default();
            sc.u[0] = 13;
            sc.p[0] = rt;
            sc.p[1] = krt;
            ap_op(200, &mut sc)?;
            fd_set_batch(
                ks,
                [
                    (FD_RELOPTINFO_RELOPTKIND, 4),
                    (
                        FD_RELOPTINFO_RELIDS,
                        p2u(bms_op(10, rids, ptr::null_mut(), 0, 0)?),
                    ),
                    (FD_RELOPTINFO_RELTARGET, p2u(krt)),
                ],
            );
            let mut msb = SiftApArgs::default();
            msb.u[1] = 35;
            msb.p[0] = rt;
            let sb = make_node_op(&mut msb)?;
            let mut mq = SiftApArgs::default();
            mq.u[1] = 1;
            mq.p[0] = u2p(fd_get(rt, FD_PLANNERINFO_PARSE));
            let q = make_node_op(&mut mq)?;
            fd_set_batch(
                q,
                [
                    (FD_QUERY_GROUPCLAUSE, 0),
                    (FD_QUERY_GROUPINGSETS, 0),
                    (FD_QUERY_SORTCLAUSE, 0),
                    (FD_QUERY_DISTINCTCLAUSE, 0),
                ],
            );
            fd_set_batch(
                q,
                [
                    (FD_QUERY_WINDOWCLAUSE, 0),
                    (FD_QUERY_LIMITCOUNT, 0),
                    (FD_QUERY_LIMITOFFSET, 0),
                    (FD_QUERY_HAVINGQUAL, 0),
                ],
            );
            fd_set_batch(
                q,
                [
                    (FD_QUERY_HASAGGS, 0),
                    (FD_QUERY_HASWINDOWFUNCS, 0),
                    (FD_QUERY_HASDISTINCTON, 0),
                    (FD_QUERY_HASTARGETSRFS, 0),
                ],
            );
            fd_set_batch(
                sb,
                [
                    (FD_PLANNERINFO_PARSE, p2u(q)),
                    (FD_PLANNERINFO_PROCESSED_GROUPCLAUSE, 0),
                    (FD_PLANNERINFO_PROCESSED_DISTINCTCLAUSE, 0),
                ],
            );
            tfn(
                35,
                sift_agg_scan_paths as *mut c_void,
                &[p2u(sb), p2u(rl), p2u(ks), 0, p2u(sre)],
            )?;
            if fd_get(ks, FD_RELOPTINFO_PATHLIST) == 0 {
                return Ok(());
            }
            let mut ch = SiftApArgs::default();
            ch.u[0] = 2;
            ch.p[0] = ks;
            ap_op(200, &mut ch)?;
            let (ou, inn) = if a.u[1] == 9 {
                (
                    u2p(fd_get(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
                    u2p(fd_get(ks, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
                )
            } else {
                (
                    u2p(fd_get(ks, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
                    u2p(fd_get(ot, FD_RELOPTINFO_CHEAPEST_TOTAL_PATH)),
                )
            };
            let (ou_r, in_r) = (
                u2p(fd_get(
                    u2p(fd_get(ou, FD_PATH_PARENT)),
                    FD_RELOPTINFO_RELIDS,
                )),
                u2p(fd_get(
                    u2p(fd_get(inn, FD_PATH_PARENT)),
                    FD_RELOPTINFO_RELIDS,
                )),
            );
            let mut g2 = SiftApArgs::default();
            g2.u[0] = 2;
            ap_q(10, &mut g2);
            let fno = g2.u[5];
            let mut cl = ptr::null_mut();
            for i in 0..list_q(0, u2p(rlist), 0, ptr::null_mut(), 0) as i64 {
                let ri = u2p(list_q(1, u2p(rlist), i, ptr::null_mut(), 0));
                let [cj, ho, lr, rr] = fd_batch(
                    ri,
                    [
                        FD_RESTRICTINFO_CAN_JOIN,
                        FD_RESTRICTINFO_HASHJOINOPERATOR,
                        FD_RESTRICTINFO_LEFT_RELIDS,
                        FD_RESTRICTINFO_RIGHT_RELIDS,
                    ],
                );
                if cj == 0 || ho == 0 || ho >= fno {
                    continue;
                }
                if bms_q(7, u2p(lr), ou_r, 0) != 0 && bms_q(7, u2p(rr), in_r, 0) != 0 {
                    fd_set(ri, FD_RESTRICTINFO_OUTER_IS_LEFT, 1);
                } else if bms_q(7, u2p(lr), in_r, 0) != 0 && bms_q(7, u2p(rr), ou_r, 0) != 0 {
                    fd_set(ri, FD_RESTRICTINFO_OUTER_IS_LEFT, 0);
                } else {
                    continue;
                }
                cl = list_op(0, cl, ri, 0, 0)?.p[0];
            }
            if !cl.is_null() {
                let mut hj = SiftApArgs::default();
                hj.u[0] = 21;
                hj.p[0] = rt;
                hj.p[1] = jr;
                hj.p[2] = ou;
                hj.p[3] = inn;
                hj.p[4] = ex;
                hj.p[5] = cl;
                hj.p[6] = u2p(rlist);
                ap_op(200, &mut hj)?;
                let mut add = SiftApArgs::default();
                add.u[0] = 0;
                add.p[0] = jr;
                add.p[1] = hj.p[0];
                ap_op(200, &mut add)?;
            }
        }
        8 => {
            let rz = tfn(0, agg_rte_raises_itself as *mut c_void, &[p2u(a.p[1])])? != 0
                || tfn(
                    1,
                    agg_planned_dim_may_raise as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[2])],
                )? != 0
                || (a.u[1] != 0
                    && if !a.p[3].is_null() {
                        tfn(
                            0,
                            agg_planned_query_may_raise as *mut c_void,
                            &[p2u(a.p[3])],
                        )? != 0
                    } else {
                        tfn(
                            1,
                            agg_planned_dim_may_raise as *mut c_void,
                            &[p2u(a.p[0]), p2u(a.p[4])],
                        )? != 0
                    });
            a.u[0] = u64::from(rz);
        }
        9 => {
            let [rt, rl] = [a.p[0], a.p[1]];
            let ecs = u2p(fd_get(rt, FD_PLANNERINFO_EQ_CLASSES));
            let (mut cl, mut rz) = (ptr::null_mut(), false);
            for i in 0..list_q(0, ecs, 0, ptr::null_mut(), 0) as i64 {
                let ec = u2p(list_q(1, ecs, i, ptr::null_mut(), 0));
                let [srcs, hc, opfs] = fd_batch(
                    ec,
                    [
                        FD_EQUIVALENCECLASS_EC_SOURCES,
                        FD_EQUIVALENCECLASS_EC_HAS_CONST,
                        FD_EQUIVALENCECLASS_EC_OPFAMILIES,
                    ],
                );
                let ms = if srcs != 0 {
                    let mut ma = SiftApArgs::default();
                    ma.u[0] = 4;
                    ma.p[0] = ec;
                    u2p(ap_q(11, &mut ma))
                } else {
                    ptr::null_mut()
                };
                let nm = list_q(0, ms, 0, ptr::null_mut(), 0) as i64;
                let mut inn = 0i32;
                for j in 0..nm {
                    let em = u2p(list_q(1, ms, j, ptr::null_mut(), 0));
                    let [er, ex] = fd_batch(
                        em,
                        [FD_EQUIVALENCEMEMBER_EM_RELIDS, FD_EQUIVALENCEMEMBER_EM_EXPR],
                    );
                    if bms_q(0, u2p(er), ptr::null(), 0) == 0 && bms_q(7, u2p(er), rl, 0) != 0 {
                        cl = list_op(0, cl, u2p(ex), 0, 0)?.p[0];
                        inn += 1;
                    }
                }
                for j in 0..list_q(0, u2p(srcs), 0, ptr::null_mut(), 0) as i64 {
                    let ri = u2p(list_q(1, u2p(srcs), j, ptr::null_mut(), 0));
                    let [cr, pc, rr, r_cl] = fd_batch(
                        ri,
                        [
                            FD_RESTRICTINFO_CLAUSE_RELIDS,
                            FD_RESTRICTINFO_PSEUDOCONSTANT,
                            FD_RESTRICTINFO_REQUIRED_RELIDS,
                            FD_RESTRICTINFO_CLAUSE,
                        ],
                    );
                    if bms_q(7, u2p(cr), rl, 0) != 0 && (pc == 0 || bms_q(7, u2p(rr), rl, 0) != 0) {
                        cl = list_op(0, cl, u2p(r_cl), 0, 0)?.p[0];
                    }
                }
                if inn >= 2 || (inn > 0 && hc != 0) {
                    for oi in 0..list_q(0, u2p(opfs), 0, ptr::null_mut(), 0) as i64 {
                        let opf = list_q(3, u2p(opfs), oi, ptr::null_mut(), 0);
                        for ja in 0..nm {
                            let da = fd_get(
                                u2p(list_q(1, ms, ja, ptr::null_mut(), 0)),
                                FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                            );
                            for jb in 0..nm {
                                let db = fd_get(
                                    u2p(list_q(1, ms, jb, ptr::null_mut(), 0)),
                                    FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                                );
                                rz |= tfn(
                                    134,
                                    agg_btree_pair_user_proc as *mut c_void,
                                    &[opf, da, db],
                                )? != 0;
                            }
                        }
                    }
                    for j in 0..nm {
                        let dt = fd_get(
                            u2p(list_q(1, ms, j, ptr::null_mut(), 0)),
                            FD_EQUIVALENCEMEMBER_EM_DATATYPE,
                        );
                        rz |= tfn(5, agg_type_user_compared as *mut c_void, &[dt])? != 0;
                    }
                }
            }
            a.u[0] = u64::from(
                rz || tfn(
                    1,
                    agg_planned_dim_may_raise as *mut c_void,
                    &[p2u(rt), p2u(cl)],
                )? != 0,
            );
        }
        _ => return jstar_b::op_jstar_part(a),
    }
    Ok(())
}

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    if op == 1023 {
        op_jstar(a)
    } else {
        op_qual_fuse(a)
    }
}
