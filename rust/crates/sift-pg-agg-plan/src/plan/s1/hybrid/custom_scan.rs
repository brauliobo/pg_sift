#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::list_length;
use crate::plan::host::inlines::{
    alloc_bytes, guc_args, host_op, new_node, pack, read_fields, scalar_op, unary_ast,
};

pub fn hyb_plan_leaf_part(io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [k, sub, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match k {
        14 => match sub {
            0 => {
                let g0 = guc_args(0);
                let g6 = guc_args(6);
                let mut ra = SiftApArgs::default();
                host_op!(ra, 201, u = [3, read::relopt_relid(a1)], p = [u2p(a0)])?;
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
                    host_op!(p, 201, u = [10], p = [u2p(a0), u2p(n)])?;
                    Ok(p.u[0] != 0)
                };
                let oex = fd_get(
                    u2p(fd_get(u2p(a2), FD_RELOPTINFO_RELTARGET)),
                    FD_PATHTARGET_EXPRS,
                );
                let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
                let cd = tfn(199, sift_agg_par_count_distinct as *mut c_void, &[p2u(sp)])?;
                read_fields!(
                    sp,
                    nk = FD_SIFTAGGSPEC_NKEYS,
                    ns = FD_SIFTAGGSPEC_NSETS,
                    lk = FD_SIFTAGGSPEC_LOCK_K,
                    ext = FD_SIFTAGGSPEC_EXT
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
                io.out[1..3].copy_from_slice(&[
                    g0.i[3] as u64,
                    cd | ((nk as u32 as u64) << 16) | ((ns as u32 as u64) << 32),
                ]);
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
                    u64::from(crate::plan::host::inlines::sift_agg_par_two_stage_cap(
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
                let ps_buf =
                    alloc_bytes(0, crate::plan::host::client::struct_size(SZ_SIFTAGGSPEC))?;
                // SAFETY: `sp` is valid `*const SiftAggSpec` copied into `ps_buf`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        sp.cast::<u8>(),
                        ps_buf.cast::<u8>(),
                        crate::plan::host::client::struct_size(SZ_SIFTAGGSPEC) as usize,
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
                let l = |i| u2p(list_ptr(ls, i));
                let mut mi = SiftApArgs::default();
                pack!(mi, u = [13], i = [(a5 >> 32) as i32 as i64]);
                let ni = make_node_op(&mut mi)?;
                let l5 = list_op(6, l(3), ni, 0, 0)?.p[0];
                let pk = crate::ile::host_spec::spec_pack_impl(ps_buf.cast())?;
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
                host_op!(ap, 200, u = [0], p = [u2p(a2), g])?;
                Ok(0)
            }
        },
        15 => {
            let ls = u2p(a2);
            let ints = u2p(list_ptr(ls, 0));
            pack!(ap, u = [0, 22]);
            let cs = make_node_op(&mut ap)?;
            read_fields!(
                u2p(a1),
                fl = FD_CUSTOMPATH_FLAGS,
                pa = FD_PATH_PARALLEL_AWARE,
                ps = FD_PATH_PARALLEL_SAFE
            );
            // SAFETY: `sift_ap_s1_cb(2/3)` return static `&sift_hybrid_*_plan_methods`.
            let meth = unsafe { sift_ap_s1_cb(if sub != 0 { 3 } else { 2 }) };
            fd_set_batch(
                cs,
                [
                    (FD_PLAN_TARGETLIST, list_ptr(ls, 1)),
                    (FD_PLAN_QUAL, list_ptr(ls, 2)),
                    (FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, list_ptr(ls, 3)),
                    (FD_CUSTOMSCAN_CUSTOM_EXPRS, list_ptr(ls, 4)),
                ],
            );
            fd_set_batch(
                cs,
                [
                    (FD_CUSTOMSCAN_CUSTOM_PRIVATE, list_ptr(ls, 5)),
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
                let g6 = guc_args(6);
                let g7 = guc_args(7);
                io.out[1..3].copy_from_slice(&[g7.u[4] | (((g6.u[6] >> 5) & 1) << 32), g7.u[6]]);
                Ok(g7.u[2] | (g7.u[3] << 32))
            }
            1 => {
                let s = unary_ast(20, u2p(a0), 0)?.p[0];
                let [opno, coll] = fd_batch(u2p(a1), [FD_OPEXPR_OPNO, FD_OPEXPR_INPUTCOLLID]);
                let oa = scalar_op(102, &[4, opno])?;
                let mut sl_a = SiftApArgs::default();
                pack!(sl_a, u[1] = [19]);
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
                let cv = unary_ast(20, u2p(a3), 0)?.p[0];
                fd_set(cv, FD_VAR_VARLEVELSUP, 0);
                let args = list_op(6, cv, arr, 0, 0)?.p[0];
                let sa = new_node(
                    18,
                    [
                        (FD_SCALARARRAYOPEXPR_OPNO, opno),
                        (FD_SCALARARRAYOPEXPR_OPFUNCID, oa.u[0]),
                        (FD_SCALARARRAYOPEXPR_USEOR, 1),
                        (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
                    ],
                )?;
                fd_set_batch(
                    sa,
                    [
                        (FD_SCALARARRAYOPEXPR_ARGS, p2u(args)),
                        (FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64),
                    ],
                );
                let tl1 = list_op(5, u2p(a2), ptr::null_mut(), 0, 0)?.p[0];
                let mq = unary_ast(24, u2p(a4), 0)?.p[0];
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
                read_fields!(
                    u2p(a0),
                    lt = FD_PLAN_LEFTTREE,
                    rt = FD_PLAN_RIGHTTREE,
                    tc = FD_PLAN_TOTAL_COST
                );
                io.out[1..3].copy_from_slice(&[lt, rt]);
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
                io.out[1] = u64::from(crate::ile::safety_pred::query_has_extern_param_impl(
                    a0 as *mut _,
                )?);
                let g6 = guc_args(6);
                read_fields!(
                    u2p(a0),
                    ct = FD_QUERY_COMMANDTYPE,
                    hsl = FD_QUERY_HASSUBLINKS,
                    rm = FD_QUERY_ROWMARKS
                );
                Ok(u64::from(
                    ((g6.u[6] >> 5) & 1) != 0 && ct == 1 && hsl != 0 && rm == 0,
                ))
            }
            4 => {
                let mut l = u2p(a0);
                let cp = unary_ast(20, u2p(a1), 0)?.p[0];
                let _ = crate::plan::host::inlines::sift_agg_tlist_add(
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
            6 => crate::ile::unique_key::att_not_null_impl(a0 as u32, a1 as i32).map(u64::from),
            7 => {
                let mq = unary_ast(24, u2p(a1), 0)?.p[0];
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
                    host_op!(ap, 201, u = [15], p = [u2p(a1), u2p(a0)])?;
                    Ok(u64::from(!ap.p[0].is_null()))
                }
                1 => Ok(list_op(30, u2p(a0), u2p(a1), 0, 0)?.u[0]),
                _ => Ok(p2u(list_op(33, u2p(a0), u2p(a1), 0, 0)?.p[0])),
            },
            12 => {
                Ok(crate::plan::host::inlines::sift_hyb_acl_push_max(a0 as i64, a1 as i64) as u64)
            }
            13 => {
                host_op!(ap, 103, u = [19, a0], i = [1])?;
                Ok(p2u(ap.p[0]))
            }
            14 => {
                host_op!(ap, 103, u = [11], p = [u2p(a0)], i = [1])?;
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
            let st_len = list_length(stl);
            if sub != 0 {
                let ls = u2p(a2);
                let l = |i| u2p(list_ptr(ls, i));
                let mut mi = SiftApArgs::default();
                pack!(mi, u = [13], i = [st_len as i64]);
                let ni = make_node_op(&mut mi)?;
                let l5 = list_op(6, l(3), ni, 0, 0)?.p[0];
                let pk = crate::ile::host_spec::spec_pack_impl(sp.cast())?;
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
