#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::list_length;
use crate::plan::host::inlines::{read_fields, scalar_array};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn hyb_plan_leaf_part(io: &mut S1Io) -> Result<u64, SiftError> {
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let [k, sub, _, _] = io.i;
    let mut ap = SiftApArgs::default();
    match k {
        14 => match sub {
            0 => {
                let g0 = crate::plan::host::snapshot::planner_settings();
                let g6 = crate::plan::host::snapshot::path_settings();
                let ra = pg_leaf::planner_rte(u2p(a0), read::relopt_relid(a1))?;
                let rte = ra;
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
                let spar = (g0.flags & (1 << 4)) != 0;
                let ps_ok = |n: u64| -> Result<bool, SiftError> {
                    let p = pg_leaf::parallel_safe(u2p(a0), u2p(n))?;
                    Ok(p != 0)
                };
                let oex = fd_get(
                    u2p(fd_get(u2p(a2), FD_RELOPTINFO_RELTARGET)),
                    FD_PATHTARGET_EXPRS,
                );
                let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
                let cd = invoke::call!(sift_agg_par_count_distinct, u32_ptr, p2u(sp))?;
                read_fields!(
                    sp,
                    nk = FD_SIFTAGGSPEC_NKEYS,
                    ns = FD_SIFTAGGSPEC_NSETS,
                    lk = FD_SIFTAGGSPEC_LOCK_K,
                    ext = FD_SIFTAGGSPEC_EXT
                );
                let ex_fl = (g0.flags & (1 << 3)) != 0;
                let par_sp = (lk as i64) <= 0
                    && ext == 0
                    && invoke::call!(sift_agg_spec_serial_why, ptr_ptr_ptr, a0, p2u(sp))? == 0
                    && !(ex_fl
                        && invoke::call!(sift_agg_has_float_sum_avg, bool_ptr, p2u(sp))? != 0)
                    && invoke::call!(sift_agg_par_distinct_why, ptr_ptr, p2u(sp))? == 0;
                let ok = g0.max_workers > 0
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
                    g0.min_rows as u64,
                    cd | ((nk as u32 as u64) << 16) | ((ns as u32 as u64) << 32),
                ]);
                io.f[0] = g0.setup_cost;
                io.f[1] = g0.tuple_cost;
                io.f[2] = g6.parallel_cost;
                let dbg_par = ((g6.flags >> 4) & 1) != 0;
                Ok(u64::from(ok)
                    | (u64::from(g0.setup_cost == 0.0 || dbg_par || g0.min_rows == 0) << 1)
                    | ((g0.max_workers as u32 as u64) << 32))
            }
            1 => {
                let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
                let cd = invoke::call!(sift_agg_par_count_distinct, u32_ptr, p2u(sp))? != 0;
                let nw = invoke::call!(
                    sift_agg_par_fit_workers,
                    int_int_bool_bool,
                    a4,
                    0,
                    u64::from(cd)
                )? as i64;
                io.out[1] = if nw > 0 {
                    u64::from(crate::plan::host::inlines::sift_agg_par_two_stage_cap(
                        nw as u32,
                    ))
                } else {
                    0
                };
                io.f[0] = if nw > 0 {
                    f64::from_bits(invoke::call!(
                        sift_agg_par_participants,
                        f64_int,
                        nw as u64
                    )?)
                } else {
                    1.0
                };
                Ok(nw as u32 as u64)
            }
            _ => {
                let [_, sp, _, _, _] = hyb_scratch_ptrs(a3)?;
                let ps_buf =
                    pg_leaf::alloc(crate::plan::host::client::struct_size(SZ_SIFTAGGSPEC))?;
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
                let l = |i| u2p(list_ptr(ls.cast(), i));
                let ni = pg_leaf::make_integer((a5 >> 32) as i32 as i64)?;
                let l5 = pg_leaf::list2(l(3), ni)?;
                let pk = crate::ile::host_spec::spec_pack_impl(ps_buf.cast())?;
                let mut priv_ = pg_leaf::list2(l(0), l(1))?;
                priv_ = pg_leaf::append(priv_, pk)?;
                priv_ = pg_leaf::append(priv_, l(2))?;
                priv_ = pg_leaf::append(priv_, l5)?;
                let meth = unsafe { sift_ap_s1_cb(1) };
                let mut gr = io.f[1];
                let cp = u2p(invoke::call!(
                    sift_agg_make_parallel_path,
                    ptr_ptr_ptr_f64_f64_f64_int_ptr_ptr_ptr,
                    a2,
                    p2u(meth),
                    io.f[0].to_bits(),
                    io.f[0].to_bits(),
                    (gr / io.f[2]).to_bits(),
                    a5 & 0xFFFF,
                    0,
                    p2u(priv_),
                    0
                )?);
                let tgt = fd_get(u2p(a2), FD_RELOPTINFO_RELTARGET);
                let g = u2p(invoke::call!(
                    create_gather_path,
                    ptr_ptr_ptr_ptr_ptr_ptr_ptr,
                    a0,
                    a2,
                    p2u(cp),
                    tgt,
                    0,
                    p2u((&raw mut gr).cast())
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
                pg_leaf::add_path(u2p(a2), g)?;
                Ok(0)
            }
        },
        15 => {
            let ls = u2p(a2);
            let ints = u2p(list_ptr(ls.cast(), 0));
            let cs = pg_leaf::make_or_copy(22, core::ptr::null_mut())?;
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
                    (FD_PLAN_TARGETLIST, list_ptr(ls.cast(), 1)),
                    (FD_PLAN_QUAL, list_ptr(ls.cast(), 2)),
                    (FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, list_ptr(ls.cast(), 3)),
                    (FD_CUSTOMSCAN_CUSTOM_EXPRS, list_ptr(ls.cast(), 4)),
                ],
            );
            fd_set_batch(
                cs,
                [
                    (FD_CUSTOMSCAN_CUSTOM_PRIVATE, list_ptr(ls.cast(), 5)),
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
            let r1 =
                pg_leaf::append_oid(roids, crate::plan::host::client::list_int(ints.cast(), 0))?;
            let r2 = pg_leaf::append_oid(r1, crate::plan::host::client::list_int(ints.cast(), 1))?;
            fd_set(glob, FD_PLANNERGLOBAL_RELATIONOIDS, p2u(r2));
            Ok(p2u(cs))
        }
        16 => match sub {
            0 => {
                let g6 = crate::plan::host::snapshot::path_settings();
                let g7 = crate::plan::host::snapshot::store_settings();
                io.out[1..3].copy_from_slice(&[
                    g7.match_index | (((g6.flags >> 5) & 1) << 32),
                    g7.semi_planning,
                ]);
                Ok(g7.match_op | (g7.match_func << 32))
            }
            1 => {
                let s = pg_leaf::ast_copy(u2p(a0))?;
                let [opno, coll] = fd_batch(u2p(a1), [FD_OPEXPR_OPNO, FD_OPEXPR_INPUTCOLLID]);
                let oa = pg_leaf::operator_info(opno)?;
                let arr = pg_leaf::make_or_copy(19, core::ptr::null_mut())?;
                // ARRAY_SUBLINK == 6
                fd_set_batch(
                    arr,
                    [
                        (FD_SUBLINK_SUBLINKTYPE, 6),
                        (FD_SUBLINK_SUBSELECT, p2u(s)),
                        (FD_SUBLINK_LOCATION, (-1i64) as u64),
                    ],
                );
                let cv = pg_leaf::ast_copy(u2p(a3))?;
                fd_set(cv, FD_VAR_VARLEVELSUP, 0);
                let sa = scalar_array(cv, arr, opno, oa.function, coll)?;
                fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
                let tl1 = pg_leaf::list1(u2p(a2))?;
                let mq = pg_leaf::ast_ands_explicit(u2p(a4))?;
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
                let g6 = crate::plan::host::snapshot::path_settings();
                read_fields!(
                    u2p(a0),
                    ct = FD_QUERY_COMMANDTYPE,
                    hsl = FD_QUERY_HASSUBLINKS,
                    rm = FD_QUERY_ROWMARKS
                );
                Ok(u64::from(
                    ((g6.flags >> 5) & 1) != 0 && ct == 1 && hsl != 0 && rm == 0,
                ))
            }
            4 => {
                let mut l = u2p(a0);
                let cp = pg_leaf::ast_copy(u2p(a1))?;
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
                let ok = invoke::call!(
                    sift_is_score_expr,
                    bool_ptr_u32_ptr,
                    a0,
                    a1,
                    p2u((&raw mut im).cast())
                )?;
                Ok(ok | (u64::from(im) << 1))
            }
            6 => crate::ile::unique_key::att_not_null_impl(a0 as u32, a1 as i32).map(u64::from),
            7 => {
                let mq = pg_leaf::ast_ands_explicit(u2p(a1))?;
                fd_set(
                    u2p(fd_get(u2p(a0), FD_QUERY_JOINTREE)),
                    FD_FROMEXPR_QUALS,
                    p2u(mq),
                );
                Ok(0)
            }
            8 => invoke::call!(score_outputs, ptr_ptr_ptr_ptr, a0, a1, a2),
            9 => Ok(fd_get(u2p(a0), FD_CUSTOMPATH_CUSTOM_PRIVATE)),
            10 => Ok(fd_get(u2p(a0), FD_RESTRICTINFO_CLAUSE)),
            11 => match a2 {
                0 => {
                    let ap = pg_leaf::target_member(u2p(a1), u2p(a0))?;
                    Ok(u64::from(!ap.is_null()))
                }
                1 => Ok(pg_leaf::list_member(u2p(a0), u2p(a1))?),
                _ => Ok(p2u(pg_leaf::append_unique(u2p(a0), u2p(a1))?)),
            },
            12 => {
                Ok(crate::plan::host::inlines::sift_hyb_acl_push_max(a0 as i64, a1 as i64) as u64)
            }
            13 => {
                let ap = pg_leaf::relation_open(a0, 1, 0)?;
                Ok(p2u(ap))
            }
            14 => {
                pg_leaf::relation_close(u2p(a0), 1)?;
                Ok(0)
            }
            15 => {
                let t = node_tags(u2p(a0), false).1;
                if t == 27 {
                    io.out[1] = fd_get(u2p(a0), FD_SUBPLAN_SUBLINKTYPE);
                    Ok(2)
                } else if t == 28 {
                    io.out[1] = crate::plan::host::client::list_ptr(
                        u2p(fd_get(u2p(a0), FD_ALTERNATIVESUBPLAN_SUBPLANS)).cast(),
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
            let st_len = list_length(stl.cast());
            if sub != 0 {
                let ls = u2p(a2);
                let l = |i| u2p(list_ptr(ls.cast(), i));
                let ni = pg_leaf::make_integer(st_len as i64)?;
                let l5 = pg_leaf::list2(l(3), ni)?;
                let pk = crate::ile::host_spec::spec_pack_impl(sp.cast())?;
                let mut priv_ = pg_leaf::list2(l(0), l(1))?;
                priv_ = pg_leaf::append(priv_, pk)?;
                priv_ = pg_leaf::append(priv_, l(2))?;
                priv_ = pg_leaf::append(priv_, l5)?;
                let meth = unsafe { sift_ap_s1_cb(1) };
                invoke::call!(
                    sift_agg_add_path,
                    void_ptr_ptr_f64_f64_f64_ptr_ptr_ptr,
                    a0,
                    p2u(meth),
                    io.f[0].to_bits(),
                    io.f[0].to_bits(),
                    io.f[1].to_bits(),
                    0,
                    p2u(priv_),
                    0
                )?;
            }
            Ok(st_len)
        }
    }
}
