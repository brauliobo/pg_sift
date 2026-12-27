#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{host_op, new_node, pack, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn op_jstar_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        10 => {
            let [rt, p, dr] = [a.p[0], a.p[1], a.p[2]];
            let nb = a.u[1] != 0;
            let pt = node_tags(p, false).3;
            let wi = u2p(invoke::call!(sift_agg_join_whole_input, ptr_ptr, p2u(p))?);
            if invoke::call!(sift_agg_join_is_sip_path, bool_ptr, p2u(p))? != 0 {
                a.u[0] = 0;
            } else if !wi.is_null() {
                let blk = invoke::call!(
                    sift_agg_join_whole_input_block,
                    bool_ptr_ptr_bool,
                    p2u(rt),
                    p2u(p),
                    u64::from(nb)
                )?;
                *a = SiftPbLeafArgs::default().with_p(&[wi]).with_u(&[2, blk]);
            } else if invoke::call!(sift_agg_join_scan_path, bool_ptr, p2u(p))? != 0 {
                let pr = crate::plan::host::inlines::sift_agg_join_rels_of(p);
                a.u[0] = u64::from(
                    crate::plan::host::client::bitmap(pr)
                        .equals(crate::plan::host::client::bitmap(dr))
                        && (!nb
                            || invoke::call!(
                                sift_agg_join_subquery_blocking,
                                bool_ptr_ptr,
                                p2u(rt),
                                p2u(p)
                            )? != 0),
                );
            } else if matches!(pt, 11 | 13) {
                read_fields!(
                    p,
                    ou = FD_JOINPATH_OUTERJOINPATH,
                    inn = FD_JOINPATH_INNERJOINPATH,
                    jri = FD_JOINPATH_JOINRESTRICTINFO,
                    jt = FD_JOINPATH_JOINTYPE
                );
                if pt == 13 && !crate::plan::host::inlines::sift_agg_join_hash_outer_first(p) {
                    *a = SiftPbLeafArgs::default().with_p(&[u2p(inn)]).with_u(&[2]);
                } else {
                    let blk = (pt == 13
                        && !crate::plan::host::inlines::sift_agg_join_keeps_side(jt, true))
                        || nb
                        || invoke::call!(
                            sift_agg_join_path_raises,
                            bool_ptr_ptr_ptr,
                            p2u(rt),
                            inn,
                            jri
                        )? != 0;
                    *a = SiftPbLeafArgs::default()
                        .with_p(&[u2p(ou)])
                        .with_u(&[2, u64::from(blk)]);
                }
            } else if pt == 12 {
                let ou = fd_get(p, FD_JOINPATH_OUTERJOINPATH);
                let blk = !crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(p)?;
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(ou)])
                    .with_u(&[2, u64::from(blk)]);
            } else {
                a.u[0] = 0;
            }
        }
        11 => {
            let ow = u2p(invoke::call!(
                sift_agg_join_own_paths,
                ptr_ptr_ptr,
                p2u(a.p[0]),
                p2u(a.p[1])
            )?);
            let nb = invoke::call!(sift_agg_join_need_block, bool_ptr, p2u(a.p[0]))?;
            *a = SiftPbLeafArgs::default().with_p(&[ow]).with_u(&[nb]);
        }
        12 => {
            let jt = u2p(fd_get(
                u2p(fd_get(a.p[0], FD_PLANNERINFO_PARSE)),
                FD_QUERY_JOINTREE,
            ));
            let jq = if !jt.is_null() {
                u2p(fd_get(jt, FD_FROMEXPR_QUALS))
            } else {
                ptr::null_mut()
            };
            let mut qs = if !jq.is_null() {
                pg_leaf::copy_list(pg_leaf::ast_ands_implicit(jq)?)?
            } else {
                ptr::null_mut()
            };
            let bri = u2p(fd_get(
                u2p(fd_get(a.p[1], FD_SIFTAGGJOINSHAPE_FACT)),
                FD_RELOPTINFO_BASERESTRICTINFO,
            ));
            if !bri.is_null() {
                let ac = pg_leaf::ast_actual_clauses(bri, 0)?;
                qs = pg_leaf::concat(qs, ac)?;
            }
            a.p[0] = if !qs.is_null() {
                pg_leaf::ast_ands_explicit(qs)?
            } else {
                ptr::null_mut()
            };
        }
        13 => {
            let [rt, d, pq] = [a.p[0], a.p[1], a.p[2]];
            let [on, nk] = fd_batch(d, [FD_SIFTAGGJOINDIM_ON, FD_SIFTAGGJOINDIM_NKEYS]);
            let mut rz = invoke::call!(agg_rinfos_may_raise, bool_ptr, on)? != 0
                && invoke::call!(agg_planned_rinfos_may_raise, bool_ptr_ptr, p2u(rt), on)? != 0;
            let probes = fd_addr(d, FD_SIFTAGGJOINDIM_PROBE);
            for k in 0..nk as i64 {
                let pr = arr_rw(probes, 8, k as u64, false, 0);
                rz |= crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                    rt,
                    pr as *mut _,
                    pq,
                )?;
            }
            a.u[0] = u64::from(rz);
        }
        14 => {
            read_fields!(
                a.p[0],
                el = FD_SIFTAGGJOINSHAPE_ELEM_LEFT,
                elem = FD_SIFTAGGJOINSHAPE_ELEM,
                resid = FD_SIFTAGGJOINSHAPE_RESID
            );
            let bri = fd_get(u2p(elem), FD_RELOPTINFO_BASERESTRICTINFO);
            let ok = !(el != 0 && bri != 0);
            a.u[0] = u64::from(ok);
            if ok {
                let nw = pg_leaf::concat_unique(u2p(resid), u2p(bri))?;
                fd_set(a.p[0], FD_SIFTAGGJOINSHAPE_RESID, p2u(nw));
            }
        }
        15 => {
            let n = a.p[0];
            if node_tags(n, false).1 == 13 {
                let [arg, bt] = fd_batch(n, [FD_BOOLEANTEST_ARG, FD_BOOLEANTEST_BOOLTESTTYPE]);
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(arg)])
                    .with_u(&[1, bt]);
            } else if pg_leaf::ast_is_not(n) != 0 {
                let arg = pg_leaf::ast_not_arg(n);
                *a = SiftPbLeafArgs::default().with_p(&[arg]);
            } else {
                *a = SiftPbLeafArgs::default();
            }
        }
        16 => {
            let [p, c, rs] = [a.p[0], a.p[1], a.p[2]];
            let ps = a.u[1] as u32;
            let fl = member_flags(p, c, rs.cast())?;
            if ps == 1 || fl.is_null() {
                a.p[0] = fl;
                return Ok(());
            }
            if unsafe { !(*rs.cast::<*mut c_void>()).is_null() } {
                unsafe { *rs.cast::<*mut c_void>() = ptr::null_mut() };
                a.p[0] = ptr::null_mut();
                return Ok(());
            }
            let dc = u2p(invoke::call!(sift_agg_unnest_path_doc, ptr_ptr, p2u(c))?);
            let rel_nn = fd_get(u2p(fd_get(p, FD_AGGPLAN_REL)), FD_RELOPTINFO_NOTNULLATTNUMS);
            let nb = node_tags(dc, false).1 != 6
                || !crate::plan::host::client::bitmap(u2p(rel_nn))
                    .member((read::var_attno(dc as u64) as i64) as i32);
            let mut ar = ptr::null_mut();
            for i in 0..list_length(fl) as i64 {
                let f = u2p(list_ptr(fl, i));
                let [opno, fargs] = fd_batch(f, [FD_OPEXPR_OPNO, FD_OPEXPR_ARGS]);
                let fa0 = u2p(list_ptr(u2p(fargs), 0));
                let bf = pg_leaf::bool_const(0, 0)?;
                let eqf = pg_leaf::make_op(opno, 16, 0, fa0, bf, 0, 0, 0)?;
                let nt = make_null_test(pg_leaf::ast_copy(fa0)?, 0)?;
                let l2 = pg_leaf::list2(eqf, nt)?;
                ar = pg_leaf::append(ar, pg_leaf::bool_expr(1, l2, -1)?)?;
            }
            a.p[0] = if ps == 6 {
                pg_leaf::list1(pg_leaf::ast_make_or(ar)?)?
            } else if ps == 2 {
                let orc = pg_leaf::ast_make_or(ar)?;
                if !nb {
                    pg_leaf::list1(orc)?
                } else {
                    let nt = make_null_test(pg_leaf::ast_copy(dc)?, 1)?;
                    let q = u2p(invoke::call!(
                        sift_agg_index_qual,
                        ptr_ptr_ptr,
                        p2u(p),
                        p2u(nt)
                    )?);
                    if !q.is_null() {
                        pg_leaf::list2(orc, q)?
                    } else {
                        ptr::null_mut()
                    }
                }
            } else if ps == 5 {
                let ws = fd_get(p, FD_AGGPLAN_IN_FILTER);
                fd_set(p, FD_AGGPLAN_IN_FILTER, 1);
                let q = if nb {
                    let nt = make_null_test(pg_leaf::ast_copy(dc)?, 0)?;
                    u2p(invoke::call!(
                        sift_agg_index_qual,
                        ptr_ptr_ptr,
                        p2u(p),
                        p2u(nt)
                    )?)
                } else {
                    ptr::null_mut()
                };
                fd_set(p, FD_AGGPLAN_IN_FILTER, ws);
                if !nb {
                    fl
                } else if !q.is_null() {
                    let l2 = pg_leaf::list2(pg_leaf::ast_ands_explicit(fl)?, q)?;
                    pg_leaf::list1(pg_leaf::ast_make_or(l2)?)?
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            };
        }
        17 => {
            let [p, c] = [a.p[0], a.p[1]];
            let mut rs = ptr::null_mut();
            let pt0 = member_flags(p, c, &mut rs)?;
            if pt0.is_null() {
                a.u[0] = 0;
                return Ok(());
            }
            let pt = u2p(invoke::call!(
                sift_agg_unnest_path_members,
                ptr_ptr_ptr,
                p2u(c),
                p2u((&mut rs as *mut *mut c_void).cast())
            )?);
            let op0 = u2p(list_ptr(pt, 0));
            let op1 = u2p(crate::plan::host::client::list_ptr(
                u2p(read::op_args(op0 as u64)),
                0,
            ));
            let dc = u2p(crate::plan::host::client::list_ptr(
                u2p(read::op_args(op1 as u64)),
                0,
            ));
            let lst = if !rs.is_null() {
                pg_leaf::append(pt, rs)?
            } else {
                pt
            };
            let hd = new_node(
                10,
                [
                    (FD_BOOLEANTEST_ARG, p2u(pg_leaf::ast_ands_explicit(lst)?)),
                    (FD_BOOLEANTEST_BOOLTESTTYPE, 0),
                    (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
                ],
            )?;
            let rel_nn = fd_get(u2p(fd_get(p, FD_AGGPLAN_REL)), FD_RELOPTINFO_NOTNULLATTNUMS);
            let res = if node_tags(dc, false).1 == 6
                && crate::plan::host::client::bitmap(u2p(rel_nn))
                    .member((read::var_attno(dc as u64) as i64) as i32)
            {
                hd
            } else {
                let nd = pg_leaf::make_or_copy(12, core::ptr::null_mut())?;
                let nc = pg_leaf::null_const(16, -1, 0)?;
                let nt = make_null_test(pg_leaf::ast_copy(dc)?, 0)?;
                fd_set_batch(
                    nd,
                    [
                        (FD_CASEWHEN_EXPR, p2u(nt)),
                        (FD_CASEWHEN_RESULT, p2u(nc)),
                        (FD_CASEWHEN_LOCATION, (-1i64) as u64),
                    ],
                );
                let vl = pg_leaf::make_or_copy(11, core::ptr::null_mut())?;
                fd_set_batch(
                    vl,
                    [
                        (FD_CASEEXPR_CASETYPE, 16),
                        (FD_CASEEXPR_ARGS, p2u(pg_leaf::list1(nd)?)),
                        (FD_CASEEXPR_DEFRESULT, p2u(hd)),
                        (FD_CASEEXPR_LOCATION, (-1i64) as u64),
                    ],
                );
                vl
            };
            *a = SiftPbLeafArgs::default().with_p(&[res]).with_u(&[1]);
        }
        18 => {
            host_op!(ap, star_exec, u = [2], p = [a.p[0]], i = [2])?;
            let idx = a.i[0] as u64;
            *a = SiftPbLeafArgs::default()
                .with_u(&[
                    arr_rw(ap.p[3], 4, idx, false, 0),
                    arr_rw(ap.p[2], 4, idx, false, 0),
                ])
                .with_i(&[arr_rw(ap.p[0], 2, idx, false, 1) as i64]);
        }
        19 => {
            read_fields!(
                a.p[1],
                cv = FD_CONST_CONSTVALUE,
                bv = FD_CONST_CONSTBYVAL,
                cl = FD_CONST_CONSTLEN
            );
            let dc = pg_leaf::copy_datum(cv, bv as i64, cl as i64)?;
            pack!(
                ap,
                p = [a.p[0]],
                u[2] = [0],
                i = [a.i[0], 3],
                u[3] = [0, a.u[2], a.u[1], dc]
            );
            let _ = op_e(0, 9, ap)?;
        }
        20 => {
            let [ps, v] = [a.p[0], a.p[1]];
            let pl = u2p(fd_get(ps, FD_PLANSTATE_PLAN));
            let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
            if !v.is_null() && node_tags(pl, false).2 == 19 && read::var_no(v as u64) == idx_var {
                let te = pg_leaf::ast_tle_by_resno(
                    u2p(fd_get(pl, FD_INDEXONLYSCAN_INDEXTLIST)),
                    read::var_attno(v as u64) as i64,
                );
                if !te.is_null() {
                    let (_, tg, _, _, e) = node_tags(u2p(read::tle_expr(te as u64)), true);
                    a.p[0] = if tg == 6 { e } else { ptr::null_mut() };
                } else {
                    a.p[0] = ptr::null_mut();
                }
            } else {
                a.p[0] = v;
            }
        }
        21 => {
            host_op!(ap, star_exec, u = [2], p = [a.p[0]], i = [2])?;
            *a = SiftPbLeafArgs::default()
                .with_p(&[ap.p[0], ap.p[2], pb_cb(12)])
                .with_i(&[(ap.u[0] & 0xFFFF_FFFF) as i32 as i64]);
        }
        23 => {
            let [lz, ix, ic, ep, cs] = [a.p[0], a.p[1], a.p[2], a.p[3], a.p[4]];
            let [ci, oix] = fd_batch(lz, [FD_SIFTSTARLAZY_CLOSE_INDEX, FD_SIFTSTARLAZY_INDEX]);
            if ci != 0 && oix != 0 {
                pg_leaf::index_close(u2p(oix), 1)?;
            }
            let nk = fd_get(fd_addr(lz, FD_SIFTSTARLAZY_SPEC), FD_SIFTAGGSPEC_NKEYS) as usize; // wait: SiftStarLazy.spec.nkeys!
            let _ = nk;
            // Forward to existing `sift_star_lazy_set_index`? No, this IS `sift_star_lazy_set_index`!
            // Read `lz->spec.nkeys` via FD_SIFTSTARLAZY_SPEC_NKEYS and copy!
            let nkeys = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NKEYS) as usize;
            let nc = a.i[0] as usize;
            // SAFETY: caller provides valid buffers of lengths `nkeys` and `nc`.
            unsafe {
                ptr::copy_nonoverlapping(
                    ic.cast::<u8>(),
                    fd_addr(lz, FD_SIFTSTARLAZY_IDX_COL).cast::<u8>(),
                    nkeys * 2,
                );
                ptr::copy_nonoverlapping(
                    ep.cast::<u8>(),
                    fd_addr(lz, FD_SIFTSTARLAZY_KEY_EQ_PROC).cast::<u8>(),
                    nkeys * 4,
                );
                if nc > 0 {
                    ptr::copy_nonoverlapping(
                        cs.cast::<u8>(),
                        fd_addr(lz, FD_SIFTSTARLAZY_CONST_SKEY).cast::<u8>(),
                        nc * 72,
                    ); // sizeof(ScanKeyData) = 72
                }
            }
            fd_set_batch(
                lz,
                [
                    (FD_SIFTSTARLAZY_SPEC_NCONST, nc as u64),
                    (FD_SIFTSTARLAZY_INDEX, p2u(ix)),
                    (FD_SIFTSTARLAZY_CLOSE_INDEX, 1),
                    (FD_SIFTSTARLAZY_SPEC_DIR, a.i[1] as u64),
                ],
            );
        }
        24 => {
            a.u[0] = u64::from(crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                a.p[0],
                a.p[1],
                core::ptr::null_mut(),
            )?)
        }
        25 => {
            read_fields!(
                a.p[0],
                rs = FD_SIFTAGGJOINSHAPE_RESID,
                fc = FD_SIFTAGGJOINSHAPE_FACT,
                sr = FD_SIFTAGGJOINSHAPE_SERIES,
                el = FD_SIFTAGGJOINSHAPE_ELEM,
                nd = FD_SIFTAGGJOINSHAPE_ND
            );
            let ji = fd_get(u2p(fc), FD_RELOPTINFO_JOININFO);
            let sa = if sr != 0 { read::func_args(sr) } else { 0 };
            *a = SiftPbLeafArgs::default()
                .with_p(&[rs, ji, sa, el].map(u2p))
                .with_i(&[nd as i64]);
        }
        26 => {
            a.u[0] = u64::from(crate::ile::safety_pred::planned_expr_may_raise_impl(
                a.p[0], a.p[1],
            )?)
        }
        27 | 28 => {
            // Access `sh->dim[a.i[0]]` using `FD_SIFTAGGJOINSHAPE_DIM` and `sizeof(SiftAggJoinDim)`
            let dim_base = p2u(fd_addr(
                a.p[if a.u[0] == 27 { 0 } else { 1 }],
                FD_SIFTAGGJOINSHAPE_DIM,
            ));
            let d = (dim_base + (a.i[0] as u64) * 384) as usize as *mut c_void;
            if a.u[0] == 27 {
                read_fields!(
                    d,
                    on = FD_SIFTAGGJOINDIM_ON,
                    rel = FD_SIFTAGGJOINDIM_REL,
                    nk = FD_SIFTAGGJOINDIM_NKEYS
                );
                let ji = fd_get(u2p(rel), FD_RELOPTINFO_JOININFO);
                *a = SiftPbLeafArgs::default()
                    .with_p(&[u2p(on), u2p(ji)])
                    .with_i(&[nk as i64]);
            } else {
                let pr = arr_rw(
                    fd_addr(d, FD_SIFTAGGJOINDIM_PROBE),
                    8,
                    a.i[1] as u64,
                    false,
                    0,
                );
                a.u[0] = u64::from(crate::ile::safety_pred::planned_expr_may_raise_after_impl(
                    a.p[0],
                    pr as *mut _,
                    a.p[2],
                )?);
            }
        }
        29 => a.u[0] = u64::from(fd_get(a.p[0], FD_AGGPLAN_TESTS) != 0),
        _ => {}
    }
    Ok(())
}
