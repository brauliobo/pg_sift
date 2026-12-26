#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(crate) fn hyb_plan_leaf_part(io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [k, sub, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match k {
        14 => match sub {
            0 => {
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let mut g6 = SiftApArgs::default();
                g6.u[0] = 6;
                ap_q(10, &mut g6);
                let mut ra = SiftApArgs::default();
                ra.u[0] = 3;
                ra.p[0] = u2p(a0);
                ra.u[1] = fd_get(u2p(a1), FD_RELOPTINFO_RELID);
                ap_op(201, &mut ra)?;
                let rte = ra.p[0];
                let [sq, sb] = fd_batch(
                    rte,
                    [
                        FD_RANGETBLENTRY_SECURITYQUALS,
                        FD_RANGETBLENTRY_SECURITY_BARRIER,
                    ],
                );
                let [parse, glob] = fd_batch(u2p(a0), [FD_PLANNERINFO_PARSE, FD_PLANNERINFO_GLOB]);
                let pmok = fd_get(u2p(glob), FD_PLANNERGLOBAL_PARALLELMODEOK) != 0;
                let hrs = fd_get(u2p(parse), FD_QUERY_HASROWSECURITY) != 0;
                let cpar = fd_get(u2p(a1), FD_RELOPTINFO_CONSIDER_PARALLEL) != 0;
                let spar = (g0.u[0] & (1 << 4)) != 0;
                let ps_ok = |n: u64| -> Result<bool, SiftError> {
                    let mut p = SiftApArgs::default();
                    p.u[0] = 10;
                    p.p[0] = u2p(a0);
                    p.p[1] = u2p(n);
                    ap_op(201, &mut p)?;
                    Ok(p.u[0] != 0)
                };
                let oex = fd_get(
                    u2p(fd_get(u2p(a2), FD_RELOPTINFO_RELTARGET)),
                    FD_PATHTARGET_EXPRS,
                );
                let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
                let cd = tfn(199, sift_agg_par_count_distinct as *mut c_void, &[p2u(sp)])?;
                let [nk, ns, lk, ext] = fd_batch(
                    sp,
                    [
                        FD_SIFTAGGSPEC_NKEYS,
                        FD_SIFTAGGSPEC_NSETS,
                        FD_SIFTAGGSPEC_LOCK_K,
                        FD_SIFTAGGSPEC_EXT,
                    ],
                );
                let ex_fl = (g0.u[0] & (1 << 3)) != 0;
                let par_sp = (lk as i64) <= 0
                    && ext == 0
                    && tfn(22, sift_agg_spec_serial_why as *mut c_void, &[a0, p2u(sp)])? == 0
                    && !(ex_fl
                        && tfn(0, sift_agg_has_float_sum_avg as *mut c_void, &[p2u(sp)])? != 0)
                    && tfn(21, sift_agg_par_distinct_why as *mut c_void, &[p2u(sp)])? == 0;
                let ok = g0.i[1] > 0
                    && spar
                    && cpar
                    && pmok
                    && !hrs
                    && sq == 0
                    && sb == 0
                    && par_sp
                    && ps_ok(a4)?
                    && ps_ok(oex)?
                    && ps_ok(a5)?;
                io.out[1] = g0.i[3] as u64;
                io.out[2] = cd | ((nk as u32 as u64) << 16) | ((ns as u32 as u64) << 32);
                io.f[0] = g0.d[5];
                io.f[1] = g0.d[1];
                io.f[2] = g6.d[1];
                let dbg_par = ((g6.u[6] >> 4) & 1) != 0;
                Ok(u64::from(ok)
                    | (u64::from(g0.d[5] == 0.0 || dbg_par || g0.i[3] == 0) << 1)
                    | ((g0.i[1] as u32 as u64) << 32))
            }
            1 => {
                let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
                let cd = tfn(199, sift_agg_par_count_distinct as *mut c_void, &[p2u(sp)])? != 0;
                let nw = tfn(
                    193,
                    sift_agg_par_fit_workers as *mut c_void,
                    &[a4, 0, u64::from(cd)],
                )? as i64;
                io.out[1] = if nw > 0 {
                    u64::from(crate::agg::plan::host::inlines::sift_agg_par_two_stage_cap(
                        nw as u32,
                    ))
                } else {
                    0
                };
                io.f[0] = if nw > 0 {
                    f64::from_bits(tfn(
                        194,
                        sift_agg_par_participants as *mut c_void,
                        &[nw as u64],
                    )?)
                } else {
                    1.0
                };
                Ok(nw as u32 as u64)
            }
            _ => {
                let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
                let ps_buf = mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    crate::agg::plan::host::client::struct_size(SZ_SIFTAGGSPEC),
                    0,
                    0,
                )?;
                // SAFETY: `sp` is valid `*const SiftAggSpec` copied into `ps_buf`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        sp.cast::<u8>(),
                        ps_buf.cast::<u8>(),
                        crate::agg::plan::host::client::struct_size(SZ_SIFTAGGSPEC) as usize,
                    )
                };
                fd_set_batch(
                    ps_buf,
                    [
                        (FD_SIFTAGGSPEC_PAR_STRATEGY, (a5 >> 16) & 0xFFFF),
                        (FD_SIFTAGGSPEC_PAR_WORKERS, a5 & 0xFFFF),
                        (FD_SIFTAGGSPEC_PART_FINISH, 0),
                        (FD_SIFTAGGSPEC_SERIAL_BECAUSE, 0),
                    ],
                );
                let ls = u2p(a4);
                let l = |i| u2p(list_q(1, ls, i, ptr::null_mut(), 0));
                let mut mi = SiftApArgs::default();
                mi.u[0] = 13;
                mi.i[0] = (a5 >> 32) as i32 as i64;
                let ni = make_node_op(&mut mi)?;
                let l5 = list_op(6, l(3), ni, 0, 0)?.p[0];
                let pk = u2p(tfn(21, sift_agg_spec_pack as *mut c_void, &[p2u(ps_buf)])?);
                let mut priv_ = list_op(6, l(0), l(1), 0, 0)?.p[0];
                priv_ = list_op(0, priv_, pk, 0, 0)?.p[0];
                priv_ = list_op(0, priv_, l(2), 0, 0)?.p[0];
                priv_ = list_op(0, priv_, l5, 0, 0)?.p[0];
                let meth = unsafe { sift_ap_s1_cb(1) };
                let mut gr = io.f[1];
                let cp = u2p(tfn(
                    242,
                    sift_agg_make_parallel_path as *mut c_void,
                    &[
                        a2,
                        p2u(meth),
                        io.f[0].to_bits(),
                        io.f[0].to_bits(),
                        (gr / io.f[2]).to_bits(),
                        a5 & 0xFFFF,
                        0,
                        p2u(priv_),
                        0,
                    ],
                )?);
                let tgt = fd_get(u2p(a2), FD_RELOPTINFO_RELTARGET);
                let g = u2p(tfn(
                    113,
                    create_gather_path as *mut c_void,
                    &[a0, a2, p2u(cp), tgt, 0, p2u((&mut gr as *mut f64).cast())],
                )?);
                fd_set_batch(
                    g,
                    [
                        (FD_PATH_STARTUP_COST, io.f[0].to_bits()),
                        (FD_PATH_TOTAL_COST, io.f[0].to_bits()),
                        (FD_PATH_TOTAL_COST, io.f[0].to_bits()),
                        (FD_PATH_TOTAL_COST, io.f[0].to_bits()),
                    ],
                );
                ap.u[0] = 0;
                ap.p[0] = u2p(a2);
                ap.p[1] = g;
                ap_op(200, &mut ap)?;
                Ok(0)
            }
        },
        15 => {
            let ls = u2p(a2);
            let ints = u2p(list_q(1, ls, 0, ptr::null_mut(), 0));
            ap.u[0] = 0;
            ap.u[1] = 22; // CustomScan
            let cs = make_node_op(&mut ap)?;
            let [fl, pa, ps] = fd_batch(
                u2p(a1),
                [
                    FD_CUSTOMPATH_FLAGS,
                    FD_PATH_PARALLEL_AWARE,
                    FD_PATH_PARALLEL_SAFE,
                ],
            );
            // SAFETY: `sift_ap_s1_cb(2/3)` return static `&sift_hybrid_*_plan_methods`.
            let meth = unsafe { sift_ap_s1_cb(if sub != 0 { 3 } else { 2 }) };
            fd_set_batch(
                cs,
                [
                    (FD_PLAN_TARGETLIST, list_q(1, ls, 1, ptr::null_mut(), 0)),
                    (FD_PLAN_QUAL, list_q(1, ls, 2, ptr::null_mut(), 0)),
                    (
                        FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST,
                        list_q(1, ls, 3, ptr::null_mut(), 0),
                    ),
                    (
                        FD_CUSTOMSCAN_CUSTOM_EXPRS,
                        list_q(1, ls, 4, ptr::null_mut(), 0),
                    ),
                ],
            );
            fd_set_batch(
                cs,
                [
                    (
                        FD_CUSTOMSCAN_CUSTOM_PRIVATE,
                        list_q(1, ls, 5, ptr::null_mut(), 0),
                    ),
                    (FD_CUSTOMSCAN_FLAGS, fl),
                    (FD_PLAN_PARALLEL_AWARE, if sub != 0 { pa } else { 0 }),
                    (FD_PLAN_PARALLEL_SAFE, if sub != 0 { ps } else { 0 }),
                ],
            );
            fd_set_batch(
                cs,
                [
                    (FD_SCAN_SCANRELID, if sub != 0 { 0 } else { a3 }),
                    (FD_CUSTOMSCAN_METHODS, p2u(meth)),
                ],
            );
            let glob = u2p(fd_get(u2p(a0), FD_PLANNERINFO_GLOB));
            let roids = u2p(fd_get(glob, FD_PLANNERGLOBAL_RELATIONOIDS));
            let r1 = list_op(
                2,
                roids,
                ptr::null_mut(),
                0,
                list_q(2, ints, 0, ptr::null_mut(), 0),
            )?
            .p[0];
            let r2 = list_op(
                2,
                r1,
                ptr::null_mut(),
                0,
                list_q(2, ints, 1, ptr::null_mut(), 0),
            )?
            .p[0];
            fd_set(glob, FD_PLANNERGLOBAL_RELATIONOIDS, p2u(r2));
            Ok(p2u(cs))
        }
        16 => match sub {
            0 => {
                let mut g6 = SiftApArgs::default();
                g6.u[0] = 6;
                ap_q(10, &mut g6);
                let mut g7 = SiftApArgs::default();
                g7.u[0] = 7;
                ap_q(10, &mut g7);
                io.out[1] = g7.u[4] | (((g6.u[6] >> 5) & 1) << 32);
                io.out[2] = g7.u[6];
                Ok(g7.u[2] | (g7.u[3] << 32))
            }
            1 => {
                let s = ast_op(20, u2p(a0), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                let [opno, coll] = fd_batch(u2p(a1), [FD_OPEXPR_OPNO, FD_OPEXPR_INPUTCOLLID]);
                let mut oa = SiftApArgs::default();
                oa.u[0] = 4;
                oa.u[1] = opno;
                ap_op(102, &mut oa)?;
                let mut sl_a = SiftApArgs::default();
                sl_a.u[1] = 19; // SubLink
                let arr = make_node_op(&mut sl_a)?;
                // ARRAY_SUBLINK == 6
                fd_set_batch(
                    arr,
                    [
                        (FD_SUBLINK_SUBLINKTYPE, 6),
                        (FD_SUBLINK_SUBSELECT, p2u(s)),
                        (FD_SUBLINK_LOCATION, (-1i64) as u64),
                    ],
                );
                let cv = ast_op(20, u2p(a3), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                fd_set(cv, FD_VAR_VARLEVELSUP, 0);
                let args = list_op(6, cv, arr, 0, 0)?.p[0];
                let mut sa_a = SiftApArgs::default();
                sa_a.u[1] = 18; // ScalarArrayOpExpr
                let sa = make_node_op(&mut sa_a)?;
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, opno),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, oa.u[0]),
                        (FD_SCALARARRAYOPEXPR_USEOR, 1),
                        (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
                    ],
                );
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_ARGS, p2u(args)),
                        (FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64),
                    ],
                );
                let tl1 = list_op(5, u2p(a2), ptr::null_mut(), 0, 0)?.p[0];
                let mq = ast_op(24, u2p(a4), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                fd_set_batch(
                    s,
                    [(FD_QUERY_TARGETLIST, p2u(tl1)), (FD_QUERY_LIMITCOUNT, a5)],
                );
                fd_set(
                    u2p(fd_get(s, FD_QUERY_JOINTREE)),
                    FD_FROMEXPR_QUALS,
                    p2u(mq),
                );
                Ok(p2u(sa))
            }
            2 => {
                if a0 == 0 {
                    io.f[0] = 0.0;
                    return Ok(0);
                }
                let [lt, rt, tc] = fd_batch(
                    u2p(a0),
                    [FD_PLAN_LEFTTREE, FD_PLAN_RIGHTTREE, FD_PLAN_TOTAL_COST],
                );
                io.out[1] = lt;
                io.out[2] = rt;
                io.f[0] = f64::from_bits(tc);
                if node_tags(u2p(a0), false).2 != 20 {
                    return Ok(0);
                }
                let m = fd_get(u2p(a0), FD_CUSTOMSCAN_METHODS);
                // SAFETY: `sift_ap_s1_cb(2/3)` return static `&sift_hybrid_*_plan_methods`.
                let (m1, m2) = unsafe { (p2u(sift_ap_s1_cb(2)), p2u(sift_ap_s1_cb(3))) };
                Ok(u64::from(m == m1 || m == m2))
            }
            3 => {
                io.out[1] = tfn(0, agg_query_has_extern_param as *mut c_void, &[a0])?;
                let mut g6 = SiftApArgs::default();
                g6.u[0] = 6;
                ap_q(10, &mut g6);
                let [ct, hsl, rm] = fd_batch(
                    u2p(a0),
                    [
                        FD_QUERY_COMMANDTYPE,
                        FD_QUERY_HASSUBLINKS,
                        FD_QUERY_ROWMARKS,
                    ],
                );
                Ok(u64::from(
                    ((g6.u[6] >> 5) & 1) != 0 && ct == 1 && hsl != 0 && rm == 0,
                ))
            }
            4 => {
                let mut l = u2p(a0);
                let cp = ast_op(20, u2p(a1), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                let _ = crate::agg::plan::host::inlines::sift_agg_tlist_add(
                    &mut l,
                    cp,
                    ptr::null_mut(),
                    false,
                )?;
                Ok(p2u(l))
            }
            5 => {
                let mut im = false;
                let ok = tfn(
                    15,
                    sift_is_score_expr as *mut c_void,
                    &[a0, a1, p2u((&mut im as *mut bool).cast())],
                )?;
                Ok(ok | (u64::from(im) << 1))
            }
            6 => tfn(8, sift_agg_att_not_null as *mut c_void, &[a0, a1]),
            7 => {
                let mq = ast_op(24, u2p(a1), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                fd_set(
                    u2p(fd_get(u2p(a0), FD_QUERY_JOINTREE)),
                    FD_FROMEXPR_QUALS,
                    p2u(mq),
                );
                Ok(0)
            }
            8 => tfn(25, score_outputs as *mut c_void, &[a0, a1, a2]),
            9 => Ok(fd_get(u2p(a0), FD_CUSTOMPATH_CUSTOM_PRIVATE)),
            10 => Ok(fd_get(u2p(a0), FD_RESTRICTINFO_CLAUSE)),
            11 => match a2 {
                0 => {
                    ap.u[0] = 15;
                    ap.p[0] = u2p(a1);
                    ap.p[1] = u2p(a0);
                    ap_op(201, &mut ap)?;
                    Ok(u64::from(!ap.p[0].is_null()))
                }
                1 => Ok(list_op(30, u2p(a0), u2p(a1), 0, 0)?.u[0]),
                _ => Ok(p2u(list_op(33, u2p(a0), u2p(a1), 0, 0)?.p[0])),
            },
            12 => Ok(
                crate::agg::plan::host::inlines::sift_hyb_acl_push_max(a0 as i64, a1 as i64) as u64,
            ),
            13 => {
                ap.u[0] = 19;
                ap.u[1] = a0;
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            14 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(a0);
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                Ok(0)
            }
            15 => {
                let t = node_tags(u2p(a0), false).1;
                if t == 27 {
                    io.out[1] = fd_get(u2p(a0), FD_SUBPLAN_SUBLINKTYPE);
                    Ok(2)
                } else if t == 28 {
                    io.out[1] = list_q(
                        1,
                        u2p(fd_get(u2p(a0), FD_ALTERNATIVESUBPLAN_SUBPLANS)),
                        0,
                        ptr::null_mut(),
                        0,
                    );
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
            _ => {
                let [loc, bt] = fd_batch(
                    u2p(a0),
                    [FD_BOOLEANTEST_LOCATION, FD_BOOLEANTEST_BOOLTESTTYPE],
                );
                io.out[1] = loc;
                Ok(bt)
            }
        },
        _ => {
            let [_, sp, _, st_ptr, _] = hyb_scratch_ptrs(a1)?;
            let stl = unsafe { *st_ptr.cast::<*mut c_void>() };
            let st_len = list_q(0, stl, 0, ptr::null_mut(), 0);
            if sub != 0 {
                let ls = u2p(a2);
                let l = |i| u2p(list_q(1, ls, i, ptr::null_mut(), 0));
                let mut mi = SiftApArgs::default();
                mi.u[0] = 13;
                mi.i[0] = st_len as i64;
                let ni = make_node_op(&mut mi)?;
                let l5 = list_op(6, l(3), ni, 0, 0)?.p[0];
                let pk = u2p(tfn(21, sift_agg_spec_pack as *mut c_void, &[p2u(sp)])?);
                let mut priv_ = list_op(6, l(0), l(1), 0, 0)?.p[0];
                priv_ = list_op(0, priv_, pk, 0, 0)?.p[0];
                priv_ = list_op(0, priv_, l(2), 0, 0)?.p[0];
                priv_ = list_op(0, priv_, l5, 0, 0)?.p[0];
                let meth = unsafe { sift_ap_s1_cb(1) };
                tfn(
                    241,
                    sift_agg_add_path as *mut c_void,
                    &[
                        a0,
                        p2u(meth),
                        io.f[0].to_bits(),
                        io.f[0].to_bits(),
                        io.f[1].to_bits(),
                        0,
                        p2u(priv_),
                        0,
                    ],
                )?;
            }
            Ok(st_len)
        }
    }
}
