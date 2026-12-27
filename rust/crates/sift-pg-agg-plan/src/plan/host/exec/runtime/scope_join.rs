#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;
use crate::plan::host::client::{SiftApArgs, list_ptr, read};
use crate::plan::host::inlines::read_fields;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub fn scope_exec(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let (sub, b) = (a.u[0], a.u[1]);
    let [p0, p1] = [p2u(a.p[0]), p2u(a.p[1])];
    let in_u = |i: usize| -> u64 {
        if a.p[2].is_null() {
            0
        } else {
            unsafe { *a.p[2].cast::<u64>().add(i) }
        }
    };
    match sub {
        0 => {
            if b == 0 {
                let sh = ScopeShow {
                    a: u2p(in_u(0)),
                    b: u2p(in_u(1)),
                    c: u2p(in_u(2)),
                    d: in_u(3) as i64,
                    e: u2p(in_u(4)),
                };
                invoke::call!(
                    sift_agg_scope_show,
                    void_ptr_ptr_ptr_ptr,
                    p2u((&sh as *const ScopeShow).cast()),
                    in_u(5),
                    in_u(6),
                    p0
                )?;
            } else {
                invoke::call!(
                    sift_agg_scope_show_scan,
                    void_ptr_int_ptr_bool_ptr,
                    in_u(0),
                    in_u(1),
                    in_u(2),
                    u64::from(in_u(3) != 0),
                    p0
                )?;
            }
        }
        1 => {
            let nk = in_u(0) as i64;
            if nk == 0 {
                if in_u(7) == 1 {
                    a.u[0] = invoke::call!(index_getnext_slot, bool_ptr_int_ptr, p0, 1, p1)?;
                } else {
                    invoke::call!(ExecDropSingleTupleTableSlot, void_ptr, p1)?;
                    invoke::call!(index_endscan, void_ptr, p0)?;
                    a.u[0] = 0;
                }
                return Ok(true);
            }
            let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
            let mut sk = [0u64; 32];
            invoke::call!(
                ScanKeyInit,
                void_ptr_i16_u16_u32_u64,
                p2u(sk.as_mut_ptr().cast()),
                in_u(1),
                3,
                in_u(2),
                in_u(3)
            )?;
            if nk == 2 {
                invoke::call!(
                    ScanKeyInit,
                    void_ptr_i16_u16_u32_u64,
                    p2u(unsafe { sk.as_mut_ptr().cast::<u8>().add(sk_sz).cast() }),
                    in_u(4),
                    3,
                    in_u(5),
                    in_u(6)
                )?;
            }
            let sc = p2u(crate::plan::host::inlines::sift_index_beginscan(
                a.p[0],
                a.p[1],
                u2p(in_u(7)),
                nk,
            )?);
            invoke::call!(
                index_rescan,
                void_ptr_ptr_int_ptr_int,
                sc,
                p2u(sk.as_ptr().cast()),
                nk as u64,
                0,
                0
            )?;
            let sl = invoke::call!(table_slot_create, ptr_ptr_ptr, p0, 0)?;
            if nk == 2 {
                a.u[0] = invoke::call!(index_getnext_slot, bool_ptr_int_ptr, sc, 1, sl)?;
                invoke::call!(ExecDropSingleTupleTableSlot, void_ptr, sl)?;
                invoke::call!(index_endscan, void_ptr, sc)?;
            } else {
                a.p[0] = u2p(sc);
                a.p[1] = u2p(sl);
            }
        }
        2 if b == 2 || b == 3 => {
            if b == 2 {
                let mut n: u32 = 0;
                a.p[0] = u2p(invoke::call!(
                    sift_scope_members,
                    ptr_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr,
                    p0,
                    in_u(0),
                    in_u(1),
                    0,
                    in_u(2),
                    in_u(3),
                    1,
                    p2u((&raw mut n).cast())
                )?);
                a.u[0] = u64::from(n);
            } else {
                a.u[0] = u64::from(
                    invoke::call!(
                        sift_scope_take,
                        u32_ptr_int_ptr_ptr,
                        p0,
                        in_u(0),
                        in_u(1),
                        in_u(2)
                    )? == 0,
                );
            }
        }
        3 => {
            if b == 4 {
                a.u[0] = fd_get(a.p[0], FD_SIFTAGGGROUP_SPEC);
                a.u[1] = invoke::call!(sift_agg_group_takes_cells, bool_ptr, p0)?;
            } else {
                a.u[0] = match b {
                    0 => invoke::call!(sift_agg_group_new, ptr_ptr_ptr_ptr, p0, in_u(0), in_u(1))?,
                    1 => {
                        invoke::call!(sift_agg_group_finish, void_ptr, p0)?;
                        0
                    }
                    2 => {
                        invoke::call!(sift_agg_group_free, void_ptr, p0)?;
                        0
                    }
                    3 => {
                        invoke::call!(sift_agg_group_next, bool_ptr_ptr_ptr, p0, in_u(0), in_u(1))?
                    }
                    5 => {
                        invoke::call!(
                            sift_agg_group_update,
                            void_ptr_ptr_ptr_ptr,
                            p0,
                            in_u(0),
                            in_u(1),
                            in_u(2)
                        )?;
                        0
                    }
                    6 => {
                        invoke::call!(
                            sift_agg_group_update_cells,
                            void_ptr_ptr_ptr_ptr_ptr,
                            p0,
                            in_u(0),
                            in_u(1),
                            in_u(2),
                            in_u(3)
                        )?;
                        0
                    }
                    7 => {
                        invoke::call!(group_filter_invalidate, void_ptr, p0)?;
                        0
                    }
                    9 => {
                        invoke::call!(sift_agg_exec_begin, void_ptr_ptr, p0, in_u(0))?;
                        0
                    }
                    10 => {
                        invoke::call!(sift_agg_exec_reset, void_ptr, p0)?;
                        0
                    }
                    11 => {
                        let [jq, iq] = fd_batch(
                            u2p(in_u(0)),
                            [FD_SIFTAGGSPEC_JSONQUAL, FD_SIFTAGGSPEC_INDEXQUAL],
                        );
                        invoke::call!(
                            sift_agg_qual_scankeys,
                            void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
                            p0,
                            jq,
                            in_u(1),
                            iq,
                            1,
                            in_u(2),
                            in_u(3),
                            in_u(4),
                            in_u(5)
                        )?;
                        0
                    }
                    13 => {
                        invoke::void_ptr_ptr_ptr_ptr(a.p[0], in_u(0), in_u(1), in_u(2), in_u(3))?;
                        0
                    }
                    _ => return Ok(false),
                };
            }
        }
        4 if in_u(2) == 8 => {
            let mut nl = false;
            a.u[0] = invoke::call!(
                sift_agg_vec_datum,
                u64_ptr_u16_u32_int_ptr,
                p0,
                b,
                in_u(0),
                0,
                p2u((&raw mut nl).cast())
            )?;
            a.u[1] = u64::from(nl);
        }
        5 => {
            let ops = u2p(in_u(1));
            let src = pg_leaf::alloc_zero(struct_size(SZ_SIFTAGGSCANSRC))?;
            let m = in_u(2);
            let nk = in_u(4) as i64;
            let nkeys = nk + i64::from(m != 0);
            crate::plan::host::client::fd_set_batch(
                src,
                [
                    (FD_SIFTAGGSCANSRC_SPEC, p0),
                    (FD_SIFTAGGSCANSRC_HEAP, p1),
                    (FD_SIFTAGGSCANSRC_INDEX, in_u(0)),
                    (FD_SIFTAGGSCANSRC_OPS, in_u(1)),
                ],
            );
            crate::plan::host::client::fd_set_batch(
                src,
                [
                    (FD_SIFTAGGSCANSRC_ROUTER, in_u(3)),
                    (FD_SIFTAGGSCANSRC_KEYS, in_u(5)),
                    (FD_SIFTAGGSCANSRC_NKEYS, nkeys as u64),
                    (FD_SIFTAGGSCANSRC_RTKEYS, in_u(6)),
                ],
            );
            fd_set(src, FD_SIFTAGGSCANSRC_NRT, in_u(7));
            if m != 0 {
                let sk_n = in_u(5) + (nk as u64) * struct_size(SZ_SCANKEYDATA);
                invoke::call!(
                    sift_agg_scope_member_key,
                    void_ptr_i16_ptr,
                    sk_n,
                    in_u(8),
                    m
                )?;
            }
            let scan_args = || [p0, in_u(9), p1, in_u(0), in_u(5), nkeys as u64, in_u(10)];
            if in_u(12) != 0 {
                let jb = u2p(fd_get(ops, FD_SIFTSTOREOPS_JSONB));
                let [src, ix, plan, spec, rel, count, keys] = scan_args();
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    u2p(fd_get(jb, FD_SIFTJSONBOPS_UNNEST_RUN)),
                    src,
                    ix,
                    plan,
                    spec,
                    rel,
                    count,
                    keys,
                    in_u(3),
                    in_u(13),
                    0,
                )?;
                a.u[0] = 0;
                return Ok(true);
            }
            let mut sb = u2p(in_u(11)).cast::<core::ffi::c_char>().cast_const();
            let w = if in_u(14) == 0 {
                invoke::call!(
                    sift_agg_par_run,
                    int_ptr_ptr_ptr_i16_ptr_ptr_ptr,
                    p2u(src),
                    in_u(9),
                    m,
                    in_u(8),
                    in_u(10),
                    in_u(13),
                    p2u((&mut sb as *mut *const core::ffi::c_char).cast())
                )? as i64
            } else {
                0
            };
            if w == 0 {
                let zn = u2p(fd_get(ops, FD_SIFTSTOREOPS_ZONE));
                let [src, ix, plan, spec, rel, count, keys] = scan_args();
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
                    u2p(fd_get(zn, FD_SIFTZONEOPS_SCAN_RUN)),
                    src,
                    ix,
                    plan,
                    spec,
                    rel,
                    count,
                    keys,
                    0,
                    0,
                    in_u(3),
                    in_u(13),
                    0,
                    0,
                    0,
                )?;
            }
            a.u[0] = w as u64;
            a.u[1] = p2u(sb.cast());
        }
        6 => {
            let o = a.p[0];
            let [sc, jb, co, ord] = if !o.is_null() {
                fd_batch(
                    o,
                    [
                        FD_SIFTSTOREOPS_SCOPE,
                        FD_SIFTSTOREOPS_JSONB,
                        FD_SIFTSTOREOPS_CACHED_OPEN,
                        FD_SIFTSTOREOPS_ORDER,
                    ],
                )
            } else {
                [0; 4]
            };
            if b == 100 {
                let mut m = 0u64;
                if sc != 0 {
                    let s = u2p(sc);
                    read_fields!(
                        s,
                        br = FD_SIFTSCOPEOPS_BUILD_ROUTER,
                        bmr = FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER,
                        rc = FD_SIFTSCOPEOPS_ROUTER_COUNTS,
                        ri = FD_SIFTSCOPEOPS_ROUTER_INTERSECT,
                        re = FD_SIFTSCOPEOPS_ROUTER_EQUAL,
                        rk = FD_SIFTSCOPEOPS_ROUTE_KEY,
                        rm = FD_SIFTSCOPEOPS_ROUTE_MEMBER,
                        kr = FD_SIFTSCOPEOPS_KEY_ROWS
                    );
                    let rse = fd_get(s, FD_SIFTSCOPEOPS_ROUTE_SHARE_EST);
                    m |= 1
                        | (u64::from(br != 0) << 1)
                        | (u64::from(bmr != 0) << 2)
                        | (u64::from(rc != 0) << 3)
                        | (u64::from(ri != 0) << 4)
                        | (u64::from(re != 0) << 5)
                        | (u64::from(rk != 0) << 6)
                        | (u64::from(rm != 0) << 7)
                        | (u64::from(kr != 0) << 8)
                        | (u64::from(rse != 0) << 9);
                }
                if jb != 0 {
                    read_fields!(
                        u2p(jb),
                        ev = FD_SIFTJSONBOPS_EXACT_VALUES,
                        ic = FD_SIFTJSONBOPS_INT_CASTS,
                        kl = FD_SIFTJSONBOPS_KEY_LEAF
                    );
                    m |= (u64::from(ev != 0) << 10)
                        | (u64::from(ic != 0) << 11)
                        | (u64::from(kl != 0) << 12);
                }
                m |= (u64::from(co != 0) << 13) | (u64::from(ord != 0) << 14);
                a.u[0] = m;
            } else if b <= 1 {
                let fp = fd_get(
                    u2p(sc),
                    if b != 0 {
                        FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER
                    } else {
                        FD_SIFTSCOPEOPS_BUILD_ROUTER
                    },
                );
                let [a0, a1, a2, a3, a4, a5, a6] = core::array::from_fn(in_u);
                a.u[0] =
                    invoke::ptr_ptr_ptr_int_ptr_ptr_int_ptr(u2p(fp), a0, a1, a2, a3, a4, a5, a6)?;
            } else if b == 2 {
                a.u[0] = invoke::ptr_ptr_ptr_ptr(
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_INTERSECT)),
                    in_u(0),
                    in_u(1),
                    in_u(2),
                )?;
            } else if b == 3 {
                let (mut kp, mut tot) = (0i64, 0i64);
                invoke::void_ptr_ptr_ptr(
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_COUNTS)),
                    in_u(0),
                    p2u((&mut kp as *mut i64).cast()),
                    p2u((&mut tot as *mut i64).cast()),
                )?;
                let rn = fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_NPARTS);
                a.u[0] = kp as u64;
                a.u[1] = tot as u64;
                a.u[2] = if rn != 0 {
                    invoke::u32_ptr(u2p(rn), in_u(0))?
                } else {
                    0
                };
            } else if b == 4 {
                a.u[0] = invoke::bool_ptr_ptr(
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_EQUAL)),
                    in_u(0),
                    in_u(1),
                )?;
            } else if b == 5 {
                let scp = if in_u(5) != 0 { in_u(5) } else { sc };
                let kr = fd_get(u2p(scp), FD_SIFTSCOPEOPS_KEY_ROWS);
                let mut rw = 0u64;
                a.u[0] = if kr != 0 {
                    let [a0, a1, a2, a3, a4] = core::array::from_fn(in_u);
                    invoke::bool_u32_u32_int_ptr_int_ptr(
                        u2p(kr),
                        a0,
                        a1,
                        a2,
                        a3,
                        a4,
                        p2u((&raw mut rw).cast()),
                    )?
                } else {
                    0
                };
                a.u[1] = rw;
            } else if b == 6 {
                let rse = fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_SHARE_EST);
                let mut ex = 1.0f64;
                a.u[0] = if rse != 0 {
                    invoke::bool_u32_int_ptr_int_ptr(
                        u2p(rse),
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3),
                        p2u((&raw mut ex).cast()),
                    )?
                } else {
                    0
                };
                a.u[1] = ex.to_bits();
            } else {
                let (mut ord_v, mut ks, mut sm): (c_int, *mut c_void, u32) =
                    (0, ptr::null_mut(), 0);
                a.u[0] = invoke::bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr(
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_KEY)),
                    in_u(0),
                    in_u(1),
                    in_u(2),
                    in_u(3),
                    in_u(4),
                    in_u(5),
                    p2u((&raw mut ord_v).cast()),
                    p2u((&mut ks as *mut *mut c_void).cast()),
                    p2u((&raw mut sm).cast()),
                )?;
                a.u[1] = i64::from(ord_v) as u64;
                a.u[2] = p2u(ks);
                a.u[3] = u64::from(sm);
            }
        }
        7 => {
            if b == 2 {
                let fp = fd_get(a.p[0], FD_SIFTSCOPEOPS_KEY_SUMMARY_STATE);
                let (mut pub_v, mut dm, mut dlp) = (false, 0, 0.0f64);
                a.u[0] = if fp != 0 {
                    invoke::bool_u32_u32_int_ptr_int_ptr_ptr_ptr(
                        u2p(fp),
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3),
                        in_u(4),
                        p2u((&raw mut pub_v).cast()),
                        p2u((&raw mut dm).cast()),
                        p2u((&raw mut dlp).cast()),
                    )?
                } else {
                    0
                };
                a.u[1] = u64::from(pub_v);
                a.u[2] = i64::from(dm) as u64;
                a.u[3] = dlp.to_bits();
            } else if b < 10 {
                a.u[0] = match b {
                    0 => {
                        let fp = fd_get(a.p[0], FD_SIFTSCOPEOPS_MEMBERS_COVERED);
                        if fp != 0 {
                            invoke::bool_u32_u32_int_i64_ptr_int(
                                u2p(fp),
                                in_u(0),
                                in_u(1),
                                in_u(2),
                                in_u(3),
                                in_u(4),
                                in_u(5),
                            )?
                        } else {
                            0
                        }
                    }
                    1 => {
                        let fp = fd_get(a.p[0], FD_SIFTSCOPEOPS_TOPK_WINDOW_IN_REACH);
                        if fp != 0 {
                            let [a0, a1, a2, a3, a4, a5, a6] = core::array::from_fn(in_u);
                            invoke::bool_u32_u32_int_ptr_int_i64_int(
                                u2p(fp),
                                a0,
                                a1,
                                a2,
                                a3,
                                a4,
                                a5,
                                a6,
                            )?
                        } else {
                            2
                        }
                    }
                    3 => {
                        let fp = fd_get(a.p[0], FD_SIFTSCOPEOPS_RING_COL);
                        if fp != 0 {
                            invoke::bool_ptr_int(u2p(fp), in_u(0), in_u(1))?
                        } else {
                            0
                        }
                    }
                    4 => fd_get(a.p[0], FD_SIFTSCOPEOPS_EXEC),
                    5 => fd_get(
                        u2p(fd_get(a.p[0], FD_SIFTSTOREOPS_SCOPE)),
                        FD_SIFTSCOPEOPS_EXEC,
                    ),
                    _ => fd_get(a.p[0], FD_SIFTSTOREOPS_SCOPE),
                };
            } else {
                let o = a.p[0];
                a.u[0] = match b {
                    10 => invoke::bool_u32_bool_int_int(
                        u2p(fd_get(o, FD_SIFTSTOREOPS_LEAF_HOLDS)),
                        in_u(0),
                        u64::from(in_u(1) != 0),
                        in_u(2),
                        in_u(3),
                    )?,
                    11 => {
                        let fp = fd_get(o, FD_SIFTSTOREOPS_CACHED_OPEN);
                        if fp != 0 {
                            invoke::bool_u32(u2p(fp), in_u(0))?
                        } else {
                            0
                        }
                    }
                    12 => {
                        let ord = fd_get(o, FD_SIFTSTOREOPS_ORDER);
                        if ord != 0 {
                            invoke::int_u32_bool(
                                u2p(fd_get(u2p(ord), FD_SIFTORDEROPS_LEAD_ATT)),
                                in_u(0),
                                u64::from(in_u(1) != 0),
                            )?
                        } else {
                            0
                        }
                    }
                    13 => invoke::int_u32_bool_int_ptr(
                        u2p(fd_get(
                            u2p(fd_get(o, FD_SIFTSTOREOPS_JSONB)),
                            FD_SIFTJSONBOPS_KEY_LEAF,
                        )),
                        in_u(0),
                        u64::from(in_u(1) != 0),
                        in_u(2),
                        in_u(3),
                    )?,
                    14 => invoke::ptr_ptr_ptr_ptr_ptr(
                        u2p(fd_get(
                            u2p(fd_get(o, FD_SIFTSTOREOPS_ZONE)),
                            FD_SIFTZONEOPS_COMPILE_QUALS,
                        )),
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3),
                    )?,
                    15 => {
                        invoke::void_ptr_ptr_ptr(
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_ZONE)),
                                FD_SIFTZONEOPS_BIND_QUALS,
                            )),
                            in_u(0),
                            in_u(1),
                            in_u(2),
                        )?;
                        0
                    }
                    16 => {
                        invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_ZONE)),
                                FD_SIFTZONEOPS_SCAN_TABLE,
                            )),
                            in_u(0),
                            in_u(1),
                            in_u(2),
                            in_u(3),
                            in_u(4),
                            0,
                            0,
                            in_u(5),
                            0,
                            0,
                            0,
                        )?;
                        0
                    }
                    17 => {
                        invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_JSONB)),
                                FD_SIFTJSONBOPS_UNNEST_RUN,
                            )),
                            in_u(0),
                            in_u(1),
                            in_u(2),
                            0,
                            0,
                            0,
                            in_u(3),
                            in_u(4),
                            in_u(5),
                            0,
                        )?;
                        0
                    }
                    _ => {
                        invoke::void_ptr_ptr_int_ptr_u32_ptr_int_u32_ptr_int_ptr_bool_ptr_ptr(
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_SCOPE)),
                                FD_SIFTSCOPEOPS_KEY_MEMBERS,
                            )),
                            in_u(0),
                            in_u(1),
                            in_u(2),
                            in_u(3),
                            in_u(4),
                            in_u(5),
                            in_u(6),
                            in_u(7),
                            in_u(8),
                            in_u(9),
                            in_u(10),
                            u64::from(in_u(11) != 0),
                            in_u(12),
                            in_u(13),
                        )?;
                        0
                    }
                };
            }
        }
        _ => return Ok(false),
    }
    let _ = (
        sift_cache_tick as *const c_void,
        sift_scope_changed as *const c_void,
    );
    Ok(true)
}

pub fn join_exec(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let [p0, p1] = [p2u(a.p[0]), p2u(a.p[1])];
    let in_u = |i: usize| -> u64 {
        if a.p[2].is_null() {
            0
        } else {
            unsafe { *a.p[2].cast::<u64>().add(i) }
        }
    };
    match a.u[0] {
        0 => {
            let cols = [in_u(0) as i16, in_u(1) as i16];
            let ops = [in_u(2) as u32, in_u(3) as u32];
            let colls = [0u32, 0u32];
            let nf = [false, false];
            let g0 = crate::plan::host::snapshot::planner_settings();
            a.p[0] = u2p(invoke::call!(
                tuplesort_begin_heap,
                ptr_ptr_int_ptr_ptr_ptr_ptr_int_ptr_int,
                p0,
                2,
                p2u(cols.as_ptr().cast()),
                p2u(ops.as_ptr().cast()),
                p2u(colls.as_ptr().cast()),
                p2u(nf.as_ptr().cast()),
                g0.work_mem as u64,
                0,
                0
            )?);
        }
        1 => {
            invoke::call!(tuplesort_puttupleslot, void_ptr_ptr, p0, p1)?;
        }
        2 => {
            invoke::call!(tuplesort_performsort, void_ptr, p0)?;
        }
        3 => {
            a.u[0] = invoke::call!(
                tuplesort_gettupleslot,
                bool_ptr_bool_bool_ptr_ptr,
                p0,
                1,
                0,
                p1,
                0
            )?
        }
        4 => {
            invoke::call!(tuplesort_end, void_ptr, p0)?;
        }
        5 => {
            invoke::call!(InstrEndLoop, void_ptr, p0)?;
            read_fields!(
                a.p[0],
                nt = FD_INSTRUMENTATION_NTUPLES,
                nf1 = FD_INSTRUMENTATION_NFILTERED1,
                nf2 = FD_INSTRUMENTATION_NFILTERED2,
                nl = FD_INSTRUMENTATION_NLOOPS
            );
            *a = SiftApArgs::default().with_d(&[
                f64::from_bits(nt),
                f64::from_bits(nf1),
                f64::from_bits(nf2),
                f64::from_bits(nl),
            ]);
        }
        6 => {
            a.u[0] = invoke::call!(
                planstate_tree_walker_impl,
                bool_ptr_ptr_ptr,
                p0,
                p1,
                p2u(a.p[2])
            )?
        }
        7 => match a.i[0] {
            1 => {
                invoke::call!(
                    ExplainPropertyBool,
                    void_ptr_bool_ptr,
                    p1,
                    u64::from(in_u(0) != 0),
                    p0
                )?;
            }
            2 => {
                invoke::call!(
                    ExplainPropertyInteger,
                    void_ptr_ptr_i64_ptr,
                    p1,
                    in_u(0),
                    in_u(1),
                    p0
                )?;
            }
            _ => {
                invoke::call!(
                    ExplainPropertyUInteger,
                    void_ptr_ptr_u64_ptr,
                    p1,
                    in_u(0),
                    in_u(1),
                    p0
                )?;
            }
        },
        8 => {
            a.p[0] = u2p(invoke::call!(
                sift_mem_allocset_exact_create,
                ptr_ptr_ptr,
                p0,
                p1
            )?)
        }
        9 => {
            let rt = u2p(fd_get(a.p[0], FD_ESTATE_ES_RANGE_TABLE));
            let rte = u2p(list_ptr(rt, a.u[1] as i64 - 1));
            a.u[0] = read::rte_relid(rte as u64);
        }
        12 => {
            let ops = a.p[0];
            if a.i[0] == 0 {
                let mut pidx: u32 = 0;
                let fp = fd_get(u2p(fd_get(ops, FD_SIFTSTOREOPS_CONN)), FD_SIFTCONNOPS_CONN);
                let [a0, a1, a2, a3, a4] = core::array::from_fn(in_u);
                a.i[0] = invoke::int_ptr_ptr_i16_u32_i16_ptr(
                    u2p(fp),
                    a0,
                    a1,
                    a2,
                    a3,
                    a4,
                    p2u((&raw mut pidx).cast()),
                )? as i64;
                a.u[0] = u64::from(pidx);
            } else if a.i[0] == 1 {
                let mut bf = false;
                let fp = fd_get(u2p(fd_get(ops, FD_SIFTSTOREOPS_CONN)), FD_SIFTCONNOPS_PROOF);
                a.p[0] = u2p(invoke::ptr_ptr_int_ptr_ptr(
                    u2p(fp),
                    in_u(0),
                    in_u(1),
                    in_u(2),
                    p2u((&raw mut bf).cast()),
                )?);
                a.u[0] = u64::from(bf);
            } else if a.i[0] == 2 {
                let zn = u2p(fd_get(ops, FD_SIFTSTOREOPS_ZONE));
                let [iq, jq] = fd_batch(
                    u2p(in_u(0)),
                    [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_JSONQUAL],
                );
                let g0 = crate::plan::host::snapshot::planner_settings();
                let sq = invoke::ptr_ptr_ptr_ptr_ptr(
                    u2p(fd_get(zn, FD_SIFTZONEOPS_COMPILE_QUALS)),
                    in_u(1),
                    iq,
                    jq,
                    p2u(g0.current_context),
                )?;
                invoke::void_ptr_ptr_ptr(
                    u2p(fd_get(zn, FD_SIFTZONEOPS_BIND_QUALS)),
                    in_u(1),
                    sq,
                    in_u(2),
                )?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    u2p(fd_get(zn, FD_SIFTZONEOPS_SCAN_TABLE)),
                    in_u(0),
                    in_u(3),
                    in_u(1),
                    sq,
                    in_u(4),
                    0,
                    0,
                    in_u(5),
                    0,
                    0,
                    0,
                )?;
            } else {
                let zn = u2p(fd_get(ops, FD_SIFTSTOREOPS_ZONE));
                let [iq, jq] = fd_batch(
                    u2p(in_u(0)),
                    [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_JSONQUAL],
                );
                let (mut keys, mut rtkeys) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
                let (mut nkeys, mut nrt): (c_int, c_int) = (0, 0);
                invoke::call!(
                    sift_agg_qual_scankeys,
                    void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr,
                    in_u(1),
                    jq,
                    in_u(3),
                    iq,
                    0,
                    p2u((&mut keys as *mut *mut c_void).cast()),
                    p2u((&raw mut nkeys).cast()),
                    p2u((&mut rtkeys as *mut *mut c_void).cast()),
                    p2u((&raw mut nrt).cast())
                )?;
                if nrt > 0 {
                    invoke::call!(
                        ExecIndexEvalRuntimeKeys,
                        void_ptr_ptr_int,
                        in_u(2),
                        p2u(rtkeys),
                        nrt as u64
                    )?;
                }
                let rtr = invoke::call!(sift_agg_scope_router, ptr_ptr, in_u(0))?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
                    u2p(fd_get(zn, FD_SIFTZONEOPS_SCAN_RUN)),
                    in_u(0),
                    in_u(4),
                    in_u(5),
                    in_u(3),
                    p2u(keys),
                    nkeys as u64,
                    in_u(6),
                    0,
                    0,
                    rtr,
                    in_u(7),
                    0,
                    0,
                    0,
                )?;
            }
        }
        13 => a.u[0] = u64::from(crate::plan::host::inlines::is_parallel_worker()?),
        14 => a.u[0] = invoke::bool_ptr_ptr(u2p(fd_get(a.p[0], FD_SIFTAGGSOURCE_NEXT)), p0, p1)?,
        15 => {
            if a.i[0] == 1 {
                invoke::void_ptr_int_u64(
                    u2p(fd_get(a.p[0], FD_SIFTAGGSOURCE_RAISE)),
                    p0,
                    a.u[1],
                    a.u[2],
                )?;
            } else {
                invoke::void_ptr(u2p(fd_get(a.p[0], FD_SIFTAGGSOURCE_CLOSE)), p0)?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
