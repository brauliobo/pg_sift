#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn op_sift_call_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        35 => {
            tfn(
                217,
                sift_agg_sip_rel_paths as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1]), a.u[1], p2u(a.p[2])],
            )?;
            tfn(
                217,
                sift_agg_col_scan_rel_paths as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1]), a.u[1], p2u(a.p[2])],
            )?;
        }
        36 | 39 => {
            a.i[0] = tfn(
                59,
                sift_agg_rel_card_leaf as *mut c_void,
                &[a.u[1], a.i[0] as u64],
            )? as i64
        }
        37 => {
            let mut g7 = SiftApArgs::default();
            g7.u[0] = 7;
            ap_q(10, &mut g7);
            let mut hm = SiftApArgs::default();
            hm.u[0] = 9;
            ap_op(201, &mut hm)?;
            let [rid, it, nk, na] = fd_batch(
                a.p[0],
                [
                    FD_SIFTAGGSPEC_RELID,
                    FD_SIFTAGGSPEC_IS_TABLE,
                    FD_SIFTAGGSPEC_NKEYS,
                    FD_SIFTAGGSPEC_NAGGS,
                ],
            );
            *a = SiftPbLeafArgs {
                u: [
                    g7.u[1] & 0xFFFF,
                    (g7.u[1] >> 16) & 0xFFFF,
                    rid,
                    it,
                    0,
                    0,
                    0,
                    0,
                ],
                i: [nk as i64, na as i64, 0, 0],
                d: [hm.u[0] as f64, 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
        }
        40 => {
            let [rt, rl, ix, sp] = [a.p[0], a.p[1], a.p[2], a.p[3]];
            let ops = if !ix.is_null() && fd_get(ix, FD_INDEXOPTINFO_HYPOTHETICAL) == 0 {
                u2p(tfn(
                    27,
                    sift_store_ops_for_oid as *mut c_void,
                    &[fd_get(ix, FD_INDEXOPTINFO_INDEXOID), 0],
                )?)
            } else {
                ptr::null_mut()
            };
            ap.p[0] = ops;
            ap.u[2] = 1;
            let r = op_e(1, 13, ap)?;
            let ext = fd_get(sp, FD_SIFTAGGSPEC_EXT);
            a.u[0] = u64::from(
                (r.u[0] & 1) != 0
                    && if ext != 0 {
                        fd_get(u2p(ext), FD_SIFTAGGEXT_UNNEST) != 0 && (r.u[0] & 2) != 0
                    } else {
                        let [rok, tpr, rids] = fd_batch(
                            rl,
                            [
                                FD_RELOPTINFO_RELOPTKIND,
                                FD_RELOPTINFO_TOP_PARENT_RELIDS,
                                FD_RELOPTINFO_RELIDS,
                            ],
                        );
                        // RELOPT_OTHER_MEMBER_REL == 2
                        bms_q(
                            6,
                            u2p(fd_get(rt, FD_PLANNERINFO_ALL_BASERELS)),
                            u2p(if rok == 2 { tpr } else { rids }),
                            0,
                        ) != 0
                    },
            );
        }
        41 => {
            let ioid = fd_get(a.p[0], FD_INDEXOPTINFO_INDEXOID);
            let ops = u2p(tfn(27, sift_store_ops_for_oid as *mut c_void, &[ioid, 0])?);
            ap.p[0] = ops;
            ap.p[1] = a.p[1];
            ap.p[2] = a.p[2];
            ap.u[2] = 2;
            ap.u[3] = ioid;
            a.d[0] = op_e(1, 13, ap)?.d[0];
        }
        42 => a.i[0] = tfn(189, sift_agg_table_lead as *mut c_void, &[a.u[1]])? as i64,
        43 => {
            let ops = u2p(tfn(
                27,
                sift_store_ops_for_oid as *mut c_void,
                &[a.u[1], 0],
            )?);
            ap.p[0] = ops;
            ap.p[1] = a.p[0];
            ap.u[2] = 0;
            ap.u[3] = a.u[1];
            a.d[0] = op_e(1, 13, ap)?.d[0];
        }
        45 => crate::agg_plan_ffi::ap_inlines::sift_stat_add(25, a.u[1] as i64)?, // SIFT_STAT_QUAL_ESTIMATED == 25
        47 => a.u[0] = tfn(7, sift_store_ops_may_own as *mut c_void, &[a.u[1], 0])?,
        48 => {
            let [rt, sp] = [a.p[0], a.p[1]];
            let [np, mk, ti, iq, vq, r_, ext] = fd_batch(
                sp,
                [
                    FD_SIFTAGGSPEC_NPARTS,
                    FD_SIFTAGGSPEC_MARKER,
                    FD_SIFTAGGSPEC_TEXT_INDEXOID,
                    FD_SIFTAGGSPEC_INDEXQUAL,
                    FD_SIFTAGGSPEC_VQUAL,
                    FD_SIFTAGGSPEC_ROUTE,
                    FD_SIFTAGGSPEC_EXT,
                ],
            );
            let ok = np == 0
                && mk == 0
                && ti == 0
                && tfn(0, agg_node_has_exec_param as *mut c_void, &[iq])? == 0
                && tfn(0, agg_node_has_exec_param as *mut c_void, &[vq])? == 0;
            let sb = fd_get(
                u2p(fd_get(rt, FD_PLANNERINFO_GLOB)),
                FD_PLANNERGLOBAL_BOUNDPARAMS,
            ) == 0
                && fd_get(rt, FD_PLANNERINFO_INIT_PLANS) == 0;
            let (un, each) = if ext != 0 {
                let [u, ef, gl] = fd_batch(
                    u2p(ext),
                    [
                        FD_SIFTAGGEXT_UNNEST,
                        FD_SIFTAGGEXT_ELEM_FN,
                        FD_SIFTAGGEXT_ELEM_GROUP_LEAF,
                    ],
                );
                // SAGG_E_EACH == 7
                (u != 0, u != 0 && ef == 7 && (gl as i64) >= 0)
            } else {
                (false, false)
            };
            let hr = r_ != 0 && fd_get(u2p(r_), FD_SIFTAGGSCOPEROUTE_SUMMARY_OID) != 0;
            *a = SiftPbLeafArgs {
                p: [
                    u2p(vq),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [
                    u64::from(hr)
                        | (u64::from(un) << 1)
                        | (u64::from(ok) << 2)
                        | (u64::from(each) << 3)
                        | (u64::from(ext != 0) << 4)
                        | (u64::from(sb) << 5),
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
                ..Default::default()
            };
        }
        49 => {
            let ops = u2p(tfn(
                27,
                sift_store_ops_for_oid as *mut c_void,
                &[a.u[1], u64::from(a.u[2] != 0)],
            )?);
            let mut oa = SiftApArgs::default();
            oa.u[0] = 11;
            oa.p[0] = ops;
            ap_q(11, &mut oa);
            a.u[0] = if (oa.u[3] & 4) != 0 {
                let ins = [a.u[1]];
                let mut ca = SiftApArgs::default();
                ca.u[0] = 7;
                ca.u[1] = 11;
                ca.p[0] = ops;
                ca.p[2] = ins.as_ptr().cast_mut().cast();
                ap_op(405, &mut ca)?;
                ca.u[0]
            } else {
                0
            };
        }
        50 => {
            let cp = a.p[0];
            ap.u[0] = 16;
            ap.u[1] = 8;
            ap.p[0] = cp;
            let is_g = ap_q(11, &mut ap) != 0;
            let [cps, cpr] = fd_batch(
                cp,
                [FD_CUSTOMPATH_CUSTOM_PATHS, FD_CUSTOMPATH_CUSTOM_PRIVATE],
            );
            let sp = if is_g && cps != 0 && cpr != 0 {
                u2p(tfn(
                    22,
                    sift_agg_spec_unpack as *mut c_void,
                    &[list_q(1, u2p(cpr), 0, ptr::null_mut(), 0), 0],
                )?)
            } else {
                ptr::null_mut()
            };
            if sp.is_null()
                || fd_get(sp, FD_SIFTAGGSPEC_EXT) == 0
                || fd_get(sp, FD_SIFTAGGSPEC_DERIVED_LIST_PREAGG) != 0
            {
                if !sp.is_null() {
                    crate::agg_plan_ffi::ap_inlines::sift_agg_spec_free(sp)?;
                }
                *a = SiftPbLeafArgs::default();
            } else {
                let nd = fd_get(u2p(fd_get(sp, FD_SIFTAGGSPEC_EXT)), FD_SIFTAGGEXT_NDIMS) as i64;
                let n = nd.min(list_q(0, u2p(cps), 0, ptr::null_mut(), 0) as i64);
                *a = SiftPbLeafArgs {
                    p: [
                        sp,
                        u2p(cps),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    i: [n, 0, 0, 0],
                    ..Default::default()
                };
            }
        }
        51 => {
            let ext = u2p(fd_get(a.p[0], FD_SIFTAGGSPEC_EXT));
            let mut g3 = SiftApArgs::default();
            g3.u[0] = 3;
            ap_q(10, &mut g3);
            let xdim_sz = (g3.u[6] >> 16) & 0xFFFF;
            let xd = (p2u(fd_addr(ext, FD_SIFTAGGEXT_DIM)) + (a.i[0] as u64) * xdim_sz) as usize
                as *mut c_void;
            // Read probed + nkeys via op 304 sub 6? Wait: FD_SIFTAGGXDIM_PROBED exists, add FD_SIFTAGGXDIM_NKEYS!
            let [pr, nk] = fd_batch(xd, [FD_SIFTAGGXDIM_PROBED, FD_SIFTAGGXDIM_NKEYS]);
            if pr == 0 && (nk as i64) > 0 {
                *a = SiftPbLeafArgs {
                    p: [
                        u2p(list_q(1, a.p[1], a.i[0], ptr::null_mut(), 0)),
                        xd,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else {
                *a = SiftPbLeafArgs::default();
            }
        }
        52 => {
            ap.u[0] = 0;
            ap.p[0] = a.p[0];
            a.u[0] = ap_q(11, &mut ap) & 1;
        }
        53 => {
            crate::agg_plan_ffi::ap_inlines::sift_agg_spec_free(a.p[0])?;
            *a = SiftPbLeafArgs::default();
        }
        54 => {
            let [ix, lr] = fd_batch(a.p[0], [FD_AGGPLAN_INDEX, FD_AGGPLAN_LIFT_ROWS]);
            let lk = fd_get(fd_addr(a.p[0], FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_LOCK_K);
            *a = SiftPbLeafArgs {
                p: [
                    u2p(ix),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                i: [lk as i64, 0, 0, 0],
                d: [f64::from_bits(lr), 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
        }
        55 => {
            ap.u[0] = 18;
            ap.u[1] = a.u[1];
            ap.i[0] = 0;
            ap_op(103, &mut ap)?;
            let rel = ap.p[0];
            a.d[0] = tfn(199, sift_vis_nblocks as *mut c_void, &[p2u(rel)])? as f64;
            let mut cl = SiftApArgs::default();
            cl.u[0] = 10;
            cl.p[0] = rel;
            cl.i[0] = 0;
            ap_op(103, &mut cl)?;
        }
        56 => {
            let [ioid, nc, ik] = fd_batch(
                a.p[0],
                [
                    FD_INDEXOPTINFO_INDEXOID,
                    FD_INDEXOPTINFO_NCOLUMNS,
                    FD_INDEXOPTINFO_INDEXKEYS,
                ],
            );
            let ops = u2p(tfn(27, sift_store_ops_for_oid as *mut c_void, &[ioid, 0])?);
            let mut oa = SiftApArgs::default();
            oa.u[0] = 11;
            oa.p[0] = ops;
            ap_q(11, &mut oa);
            let mut res = 0i64;
            if (oa.u[1] & (1 << 10)) != 0 {
                let ins = [ioid, 0];
                let mut la = SiftApArgs::default();
                la.u[0] = 7;
                la.u[1] = 12;
                la.p[0] = ops;
                la.p[2] = ins.as_ptr().cast_mut().cast();
                ap_op(405, &mut la)?;
                let l = la.u[0] as i64;
                if l > 0 && l <= nc as i64 {
                    res = arr_rw(u2p(ik), 4, (l - 1) as u64, false, 1) as i64;
                }
            }
            a.i[0] = res;
        }
        57 => a.u[0] = tfn(0, agg_node_has_param as *mut c_void, &[p2u(a.p[0])])?,
        59 => {
            let ix = a.p[2];
            let col = a.i[0];
            let at = if a.u[2] != 0 {
                let [nc, ik] = fd_batch(ix, [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS]);
                if col > 0 && col <= nc as i64 {
                    arr_rw(u2p(ik), 4, (col - 1) as u64, false, 1) as i64
                } else {
                    0
                }
            } else if col > 0
                && (ix.is_null()
                    || tfn(215, agg_index_col as *mut c_void, &[p2u(ix), col as u64])? as i64 >= 0)
            {
                col
            } else {
                0
            };
            let ty = if at > 0 {
                ap.u[0] = 4;
                ap.u[1] = a.u[1];
                ap.i[0] = at;
                ap_op(103, &mut ap)?;
                ap.u[0]
            } else {
                0
            };
            if ty == 0 {
                *a = SiftPbLeafArgs::default();
                return Ok(());
            }
            let mut ti = SiftApArgs::default();
            ti.u[0] = 1;
            ti.u[1] = ty;
            ap_op(101, &mut ti)?;
            // Check type_is_range via TYPECACHE_RANGE_INFO (0x800)
            let mut rg = SiftApArgs::default();
            rg.u[0] = 1;
            rg.u[1] = ty;
            rg.i[0] = 0x800;
            ap_op(103, &mut rg)?;
            if rg.u[6] != 0 {
                *a = SiftPbLeafArgs {
                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else if ti.u[5] != 0 {
                let mut va = SiftApArgs::default();
                va.u[0] = 1;
                va.u[1] = fd_get(a.p[1], FD_RELOPTINFO_RELID);
                va.u[2] = ty;
                va.i[0] = at;
                va.i[1] = -1;
                let v = make_node_op(&mut va)?;
                let mut sa = SiftApArgs::default();
                sa.u[0] = 6;
                sa.p[0] = a.p[0];
                sa.p[1] = v;
                ap_op(105, &mut sa)?;
                let mut aw = SiftApArgs::default();
                aw.u[0] = 6;
                aw.u[1] = a.u[1];
                aw.u[2] = at as u64;
                aw.i[0] = 5;
                ap_op(104, &mut aw)?;
                *a = SiftPbLeafArgs {
                    u: [2, sa.u[1], 0, 0, 0, 0, 0, 0],
                    d: [sa.d[0], aw.i[0] as f64, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            } else {
                *a = SiftPbLeafArgs::default();
            }
        }
        60 => {
            let at = a.i[0] as i16;
            let js = crate::agg_plan_ffi::ap_inlines::sift_agg_vatt_is_json(at as i64);
            // SIFT_AGG_JTEXT_VATT etc. — call op_d(10, 14) for jleaf!
            let mut jl = 0i64;
            if js && !a.p[0].is_null() {
                let mut col = [0u64; 16];
                ap.p[0] = a.p[0];
                ap.p[1] = col.as_mut_ptr().cast();
                ap.u[1] = 701;
                ap.i[0] = 14;
                ap.i[1] = i64::from(at);
                let _ = crate::agg_plan_ffi::ap_host::ap_op(305, &mut {
                    ap.u[0] = 10;
                    ap
                });
                jl = fd_get(col.as_ptr().cast(), FD_SIFTAGGCOL_JLEAF) as i64;
            }
            // SIFT_AGG_JTEXT_VATT=0x6400, JF8=0x6800, JPRES=0x7000, JINT=0x7800, JMEMBER=0x7c00
            let two = at < 0x6400 || (at >= 0x6800 && at < 0x7000) || (at >= 0x7800 && at < 0x7c00);
            *a = SiftPbLeafArgs {
                u: [u64::from(js), 0, 0, 0, 0, 0, 0, 0],
                i: [jl, 0, 0, 0],
                d: [
                    if js { if two { 2.0 } else { 1.0 } } else { 0.0 },
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                ],
                ..Default::default()
            };
        }
        61 => a.d[0] = f64::from_bits(tfn(52, sift_agg_index_addr_frac as *mut c_void, &[a.u[1]])?),
        62 => {
            ap.p = a.p;
            ap.i = a.i;
            let r = op_d(4, 3, ap)?;
            *a = SiftPbLeafArgs {
                p: [
                    r.p[0],
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                d: [r.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                ..Default::default()
            };
        }
        63 => {
            a.d[0] = f64::from_bits(tfn(
                220,
                sift_agg_preagg_granule_cells as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), a.d[0].to_bits()],
            )?)
        }
        64 => {
            let rl = a.p[0];
            let mut g2 = SiftApArgs::default();
            g2.u[0] = 2;
            ap_q(10, &mut g2);
            let low = (g2.u[7] >> 32) as i32 as i64;
            let [rid, bri, rtg] = fd_batch(
                rl,
                [
                    FD_RELOPTINFO_RELID,
                    FD_RELOPTINFO_BASERESTRICTINFO,
                    FD_RELOPTINFO_RELTARGET,
                ],
            );
            let mut f = if a.i[0] > 0 {
                bms_op(0, ptr::null_mut(), ptr::null_mut(), a.i[0] - low, 0)?
            } else {
                ptr::null_mut()
            };
            for i in 0..list_q(0, u2p(bri), 0, ptr::null_mut(), 0) as i64 {
                let ri = u2p(list_q(1, u2p(bri), i, ptr::null_mut(), 0));
                let vs = ast_op(
                    34,
                    u2p(fd_get(ri, FD_RESTRICTINFO_CLAUSE)),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    rid,
                    0,
                    0,
                    0,
                )?
                .p[0];
                f = bms_op(5, f, vs, 0, 0)?;
            }
            let m = ast_op(
                34,
                u2p(fd_get(u2p(rtg), FD_PATHTARGET_EXPRS)),
                ptr::null_mut(),
                ptr::null_mut(),
                rid,
                0,
                0,
                0,
            )?
            .p[0];
            let m2 = if a.i[0] > 0 {
                let mc = bms_op(10, m, ptr::null_mut(), 0, 0)?;
                bms_op(1, mc, ptr::null_mut(), a.i[0] - low, 0)?
            } else {
                m
            };
            let bq = u2p(tfn(
                22,
                sift_agg_bq_pg_clauses as *mut c_void,
                &[p2u(a.p[1]), p2u(a.p[2])],
            )?);
            *a = SiftPbLeafArgs {
                p: [
                    f,
                    m,
                    m2,
                    bq,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
        }
        65 => {
            let mut t0 = SiftApArgs::default();
            t0.p[0] = a.p[0];
            ap_op(100, &mut t0)?;
            let mut t1 = SiftApArgs::default();
            t1.p[0] = a.p[1];
            ap_op(100, &mut t1)?;
            a.u[0] = u64::from(
                t0.u[0] == t1.u[0]
                    || crate::agg_plan_ffi::ap_inlines::sift_int_pair(t0.u[0], t1.u[0]),
            );
        }
        66 => a.u[0] = tfn(62, sift_node_hash as *mut c_void, &[p2u(a.p[0])])?,
        67 => {
            a.p[0] = u2p(tfn(
                22,
                sift_agg_bq_pg_clauses as *mut c_void,
                &[p2u(a.p[0]), p2u(a.p[1])],
            )?)
        }
        _ => {}
    }
    Ok(())
}
