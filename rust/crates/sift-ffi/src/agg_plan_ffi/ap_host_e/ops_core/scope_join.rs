#![cfg(feature = "host-pg")]
#![allow(unused_imports)]
use super::*;

pub(super) fn op_405(a: &mut SiftApArgs) -> Result<bool, SiftError> {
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
                tfn(
                    34,
                    sift_agg_scope_show as *mut c_void,
                    &[p2u((&sh as *const ScopeShow).cast()), in_u(5), in_u(6), p0],
                )?;
            } else {
                tfn(
                    312,
                    sift_agg_scope_show_scan as *mut c_void,
                    &[in_u(0), in_u(1), in_u(2), u64::from(in_u(3) != 0), p0],
                )?;
            }
        }
        1 => {
            let nk = in_u(0) as i64;
            if nk == 0 {
                if in_u(7) == 1 {
                    a.u[0] = tfn(261, index_getnext_slot as *mut c_void, &[p0, 1, p1])?;
                } else {
                    tfn(31, ExecDropSingleTupleTableSlot as *mut c_void, &[p1])?;
                    tfn(31, index_endscan as *mut c_void, &[p0])?;
                    a.u[0] = 0;
                }
                return Ok(true);
            }
            let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
            let mut sk = [0u64; 32];
            tfn(
                314,
                ScanKeyInit as *mut c_void,
                &[p2u(sk.as_mut_ptr().cast()), in_u(1), 3, in_u(2), in_u(3)],
            )?;
            if nk == 2 {
                tfn(
                    314,
                    ScanKeyInit as *mut c_void,
                    &[
                        p2u(unsafe { sk.as_mut_ptr().cast::<u8>().add(sk_sz).cast() }),
                        in_u(4),
                        3,
                        in_u(5),
                        in_u(6),
                    ],
                )?;
            }
            let sc = p2u(crate::agg_plan_ffi::ap_inlines::sift_index_beginscan(
                a.p[0],
                a.p[1],
                u2p(in_u(7)),
                nk,
            )?);
            tfn(
                316,
                index_rescan as *mut c_void,
                &[sc, p2u(sk.as_ptr().cast()), nk as u64, 0, 0],
            )?;
            let sl = tfn(22, table_slot_create as *mut c_void, &[p0, 0])?;
            if nk == 2 {
                a.u[0] = tfn(261, index_getnext_slot as *mut c_void, &[sc, 1, sl])?;
                tfn(31, ExecDropSingleTupleTableSlot as *mut c_void, &[sl])?;
                tfn(31, index_endscan as *mut c_void, &[sc])?;
            } else {
                a.p[0] = u2p(sc);
                a.p[1] = u2p(sl);
            }
        }
        2 if b == 2 || b == 3 => {
            if b == 2 {
                let mut n: u32 = 0;
                a.p[0] = u2p(tfn(
                    318,
                    sift_scope_members as *mut c_void,
                    &[
                        p0,
                        in_u(0),
                        in_u(1),
                        0,
                        in_u(2),
                        in_u(3),
                        1,
                        p2u((&mut n as *mut u32).cast()),
                    ],
                )?);
                a.u[0] = u64::from(n);
            } else {
                a.u[0] = u64::from(
                    tfn(
                        319,
                        sift_scope_take as *mut c_void,
                        &[p0, in_u(0), in_u(1), in_u(2)],
                    )? == 0,
                );
            }
        }
        3 if b != 8 && b != 14 => {
            if b == 4 {
                a.u[0] = fd_get(a.p[0], FD_SIFTAGGGROUP_SPEC);
                a.u[1] = tfn(0, sift_agg_group_takes_cells as *mut c_void, &[p0])?;
            } else {
                a.u[0] = match b {
                    0 => tfn(
                        25,
                        sift_agg_group_new as *mut c_void,
                        &[p0, in_u(0), in_u(1)],
                    )?,
                    1 => {
                        tfn(31, sift_agg_group_finish as *mut c_void, &[p0])?;
                        0
                    }
                    2 => {
                        tfn(31, sift_agg_group_free as *mut c_void, &[p0])?;
                        0
                    }
                    3 => tfn(
                        3,
                        sift_agg_group_next as *mut c_void,
                        &[p0, in_u(0), in_u(1)],
                    )?,
                    5 => {
                        tfn(
                            34,
                            sift_agg_group_update as *mut c_void,
                            &[p0, in_u(0), in_u(1), in_u(2)],
                        )?;
                        0
                    }
                    6 => {
                        tfn(
                            35,
                            sift_agg_group_update_cells as *mut c_void,
                            &[p0, in_u(0), in_u(1), in_u(2), in_u(3)],
                        )?;
                        0
                    }
                    7 => {
                        tfn(31, group_filter_invalidate as *mut c_void, &[p0])?;
                        0
                    }
                    9 => {
                        tfn(32, sift_agg_exec_begin as *mut c_void, &[p0, in_u(0)])?;
                        0
                    }
                    10 => {
                        tfn(31, sift_agg_exec_reset as *mut c_void, &[p0])?;
                        0
                    }
                    11 => {
                        let [jq, iq] = fd_batch(
                            u2p(in_u(0)),
                            [FD_SIFTAGGSPEC_JSONQUAL, FD_SIFTAGGSPEC_INDEXQUAL],
                        );
                        tfn(
                            320,
                            sift_agg_qual_scankeys as *mut c_void,
                            &[p0, jq, in_u(1), iq, 1, in_u(2), in_u(3), in_u(4), in_u(5)],
                        )?;
                        0
                    }
                    _ => {
                        tfn(34, a.p[0], &[in_u(0), in_u(1), in_u(2), in_u(3)])?;
                        0
                    }
                };
            }
        }
        4 if in_u(2) == 8 => {
            let mut nl = false;
            a.u[0] = tfn(
                184,
                sift_agg_vec_datum as *mut c_void,
                &[p0, b, in_u(0), 0, p2u((&mut nl as *mut bool).cast())],
            )?;
            a.u[1] = u64::from(nl);
        }
        5 => {
            let ops = u2p(in_u(1));
            let src = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                struct_size(SZ_SIFTAGGSCANSRC),
                0,
                0,
            )?;
            let m = in_u(2);
            let nk = in_u(4) as i64;
            let nkeys = nk + i64::from(m != 0);
            crate::agg_plan_ffi::ap_host::fd_set_batch(
                src,
                [
                    (FD_SIFTAGGSCANSRC_SPEC, p0),
                    (FD_SIFTAGGSCANSRC_HEAP, p1),
                    (FD_SIFTAGGSCANSRC_INDEX, in_u(0)),
                    (FD_SIFTAGGSCANSRC_OPS, in_u(1)),
                ],
            );
            crate::agg_plan_ffi::ap_host::fd_set_batch(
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
                tfn(
                    377,
                    sift_agg_scope_member_key as *mut c_void,
                    &[sk_n, in_u(8), m],
                )?;
            }
            if in_u(12) != 0 {
                let jb = u2p(fd_get(ops, FD_SIFTSTOREOPS_JSONB));
                tfn(
                    329,
                    u2p(fd_get(jb, FD_SIFTJSONBOPS_UNNEST_RUN)),
                    &[
                        p0,
                        in_u(9),
                        p1,
                        in_u(0),
                        in_u(5),
                        nkeys as u64,
                        in_u(10),
                        in_u(3),
                        in_u(13),
                        0,
                    ],
                )?;
                a.u[0] = 0;
                return Ok(true);
            }
            let mut sb = u2p(in_u(11)).cast::<core::ffi::c_char>().cast_const();
            let w = if in_u(14) == 0 {
                tfn(
                    378,
                    sift_agg_par_run as *mut c_void,
                    &[
                        p2u(src),
                        in_u(9),
                        m,
                        in_u(8),
                        in_u(10),
                        in_u(13),
                        p2u((&mut sb as *mut *const core::ffi::c_char).cast()),
                    ],
                )? as i64
            } else {
                0
            };
            if w == 0 {
                let zn = u2p(fd_get(ops, FD_SIFTSTOREOPS_ZONE));
                tfn(
                    338,
                    u2p(fd_get(zn, FD_SIFTZONEOPS_SCAN_RUN)),
                    &[
                        p0,
                        in_u(9),
                        p1,
                        in_u(0),
                        in_u(5),
                        nkeys as u64,
                        in_u(10),
                        0,
                        0,
                        in_u(3),
                        in_u(13),
                        0,
                        0,
                        0,
                    ],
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
                    let [br, bmr, rc, ri, re, rk, rm, kr] = fd_batch(
                        s,
                        [
                            FD_SIFTSCOPEOPS_BUILD_ROUTER,
                            FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER,
                            FD_SIFTSCOPEOPS_ROUTER_COUNTS,
                            FD_SIFTSCOPEOPS_ROUTER_INTERSECT,
                            FD_SIFTSCOPEOPS_ROUTER_EQUAL,
                            FD_SIFTSCOPEOPS_ROUTE_KEY,
                            FD_SIFTSCOPEOPS_ROUTE_MEMBER,
                            FD_SIFTSCOPEOPS_KEY_ROWS,
                        ],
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
                    let [ev, ic, kl] = fd_batch(
                        u2p(jb),
                        [
                            FD_SIFTJSONBOPS_EXACT_VALUES,
                            FD_SIFTJSONBOPS_INT_CASTS,
                            FD_SIFTJSONBOPS_KEY_LEAF,
                        ],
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
                a.u[0] = tfn(
                    321,
                    u2p(fp),
                    &[
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3),
                        in_u(4),
                        in_u(5),
                        in_u(6),
                    ],
                )?;
            } else if b == 2 {
                a.u[0] = tfn(
                    25,
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_INTERSECT)),
                    &[in_u(0), in_u(1), in_u(2)],
                )?;
            } else if b == 3 {
                let (mut kp, mut tot) = (0i64, 0i64);
                tfn(
                    33,
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_COUNTS)),
                    &[
                        in_u(0),
                        p2u((&mut kp as *mut i64).cast()),
                        p2u((&mut tot as *mut i64).cast()),
                    ],
                )?;
                let rn = fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_NPARTS);
                a.u[0] = kp as u64;
                a.u[1] = tot as u64;
                a.u[2] = if rn != 0 {
                    tfn(41, u2p(rn), &[in_u(0)])?
                } else {
                    0
                };
            } else if b == 4 {
                a.u[0] = tfn(
                    1,
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_EQUAL)),
                    &[in_u(0), in_u(1)],
                )?;
            } else if b == 5 {
                let scp = if in_u(5) != 0 { in_u(5) } else { sc };
                let kr = fd_get(u2p(scp), FD_SIFTSCOPEOPS_KEY_ROWS);
                let mut rw = 0u64;
                a.u[0] = if kr != 0 {
                    tfn(
                        322,
                        u2p(kr),
                        &[
                            in_u(0),
                            in_u(1),
                            in_u(2),
                            in_u(3),
                            in_u(4),
                            p2u((&mut rw as *mut u64).cast()),
                        ],
                    )?
                } else {
                    0
                };
                a.u[1] = rw;
            } else if b == 6 {
                let rse = fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_SHARE_EST);
                let mut ex = 1.0f64;
                a.u[0] = if rse != 0 {
                    tfn(
                        323,
                        u2p(rse),
                        &[
                            in_u(0),
                            in_u(1),
                            in_u(2),
                            in_u(3),
                            p2u((&mut ex as *mut f64).cast()),
                        ],
                    )?
                } else {
                    0
                };
                a.u[1] = ex.to_bits();
            } else {
                let (mut ord_v, mut ks, mut sm): (c_int, *mut c_void, u32) =
                    (0, ptr::null_mut(), 0);
                a.u[0] = tfn(
                    324,
                    u2p(fd_get(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_KEY)),
                    &[
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3),
                        in_u(4),
                        in_u(5),
                        p2u((&mut ord_v as *mut c_int).cast()),
                        p2u((&mut ks as *mut *mut c_void).cast()),
                        p2u((&mut sm as *mut u32).cast()),
                    ],
                )?;
                a.u[1] = i64::from(ord_v) as u64;
                a.u[2] = p2u(ks);
                a.u[3] = u64::from(sm);
            }
        }
        7 => {
            if b == 2 {
                let fp = fd_get(a.p[0], FD_SIFTSCOPEOPS_KEY_SUMMARY_STATE);
                let (mut pub_v, mut dm, mut dlp) = (false, 0 as c_int, 0.0f64);
                a.u[0] = if fp != 0 {
                    tfn(
                        327,
                        u2p(fp),
                        &[
                            in_u(0),
                            in_u(1),
                            in_u(2),
                            in_u(3),
                            in_u(4),
                            p2u((&mut pub_v as *mut bool).cast()),
                            p2u((&mut dm as *mut c_int).cast()),
                            p2u((&mut dlp as *mut f64).cast()),
                        ],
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
                            tfn(
                                325,
                                u2p(fp),
                                &[in_u(0), in_u(1), in_u(2), in_u(3), in_u(4), in_u(5)],
                            )?
                        } else {
                            0
                        }
                    }
                    1 => {
                        let fp = fd_get(a.p[0], FD_SIFTSCOPEOPS_TOPK_WINDOW_IN_REACH);
                        if fp != 0 {
                            tfn(
                                326,
                                u2p(fp),
                                &[
                                    in_u(0),
                                    in_u(1),
                                    in_u(2),
                                    in_u(3),
                                    in_u(4),
                                    in_u(5),
                                    in_u(6),
                                ],
                            )?
                        } else {
                            2
                        }
                    }
                    3 => {
                        let fp = fd_get(a.p[0], FD_SIFTSCOPEOPS_RING_COL);
                        if fp != 0 {
                            tfn(262, u2p(fp), &[in_u(0), in_u(1)])?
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
                    10 => tfn(
                        274,
                        u2p(fd_get(o, FD_SIFTSTOREOPS_LEAF_HOLDS)),
                        &[in_u(0), u64::from(in_u(1) != 0), in_u(2), in_u(3)],
                    )?,
                    11 => {
                        let fp = fd_get(o, FD_SIFTSTOREOPS_CACHED_OPEN);
                        if fp != 0 {
                            tfn(5, u2p(fp), &[in_u(0)])?
                        } else {
                            0
                        }
                    }
                    12 => {
                        let ord = fd_get(o, FD_SIFTSTOREOPS_ORDER);
                        if ord != 0 {
                            tfn(
                                71,
                                u2p(fd_get(u2p(ord), FD_SIFTORDEROPS_LEAD_ATT)),
                                &[in_u(0), u64::from(in_u(1) != 0)],
                            )?
                        } else {
                            0
                        }
                    }
                    13 => tfn(
                        236,
                        u2p(fd_get(
                            u2p(fd_get(o, FD_SIFTSTOREOPS_JSONB)),
                            FD_SIFTJSONBOPS_KEY_LEAF,
                        )),
                        &[in_u(0), u64::from(in_u(1) != 0), in_u(2), in_u(3)],
                    )?,
                    14 => tfn(
                        29,
                        u2p(fd_get(
                            u2p(fd_get(o, FD_SIFTSTOREOPS_ZONE)),
                            FD_SIFTZONEOPS_COMPILE_QUALS,
                        )),
                        &[in_u(0), in_u(1), in_u(2), in_u(3)],
                    )?,
                    15 => {
                        tfn(
                            33,
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_ZONE)),
                                FD_SIFTZONEOPS_BIND_QUALS,
                            )),
                            &[in_u(0), in_u(1), in_u(2)],
                        )?;
                        0
                    }
                    16 => {
                        tfn(
                            328,
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_ZONE)),
                                FD_SIFTZONEOPS_SCAN_TABLE,
                            )),
                            &[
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
                            ],
                        )?;
                        0
                    }
                    17 => {
                        tfn(
                            329,
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_JSONB)),
                                FD_SIFTJSONBOPS_UNNEST_RUN,
                            )),
                            &[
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
                            ],
                        )?;
                        0
                    }
                    _ => {
                        tfn(
                            330,
                            u2p(fd_get(
                                u2p(fd_get(o, FD_SIFTSTOREOPS_SCOPE)),
                                FD_SIFTSCOPEOPS_KEY_MEMBERS,
                            )),
                            &[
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
                            ],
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

pub(super) fn op_406(a: &mut SiftApArgs) -> Result<bool, SiftError> {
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
            let mut g0 = SiftApArgs::default();
            ap_q(10, &mut g0);
            a.p[0] = u2p(tfn(
                331,
                tuplesort_begin_heap as *mut c_void,
                &[
                    p0,
                    2,
                    p2u(cols.as_ptr().cast()),
                    p2u(ops.as_ptr().cast()),
                    p2u(colls.as_ptr().cast()),
                    p2u(nf.as_ptr().cast()),
                    g0.i[0] as u64,
                    0,
                    0,
                ],
            )?);
        }
        1 => {
            tfn(32, tuplesort_puttupleslot as *mut c_void, &[p0, p1])?;
        }
        2 => {
            tfn(31, tuplesort_performsort as *mut c_void, &[p0])?;
        }
        3 => {
            a.u[0] = tfn(
                332,
                tuplesort_gettupleslot as *mut c_void,
                &[p0, 1, 0, p1, 0],
            )?
        }
        4 => {
            tfn(31, tuplesort_end as *mut c_void, &[p0])?;
        }
        5 => {
            tfn(31, InstrEndLoop as *mut c_void, &[p0])?;
            let [nt, nf1, nf2, nl] = fd_batch(
                a.p[0],
                [
                    FD_INSTRUMENTATION_NTUPLES,
                    FD_INSTRUMENTATION_NFILTERED1,
                    FD_INSTRUMENTATION_NFILTERED2,
                    FD_INSTRUMENTATION_NLOOPS,
                ],
            );
            *a = SiftApArgs {
                d: [
                    f64::from_bits(nt),
                    f64::from_bits(nf1),
                    f64::from_bits(nf2),
                    f64::from_bits(nl),
                    0.0,
                    0.0,
                ],
                ..Default::default()
            };
        }
        6 => {
            a.u[0] = tfn(
                3,
                planstate_tree_walker_impl as *mut c_void,
                &[p0, p1, p2u(a.p[2])],
            )?
        }
        7 => match a.i[0] {
            1 => {
                tfn(
                    146,
                    ExplainPropertyBool as *mut c_void,
                    &[p1, u64::from(in_u(0) != 0), p0],
                )?;
            }
            2 => {
                tfn(
                    334,
                    ExplainPropertyInteger as *mut c_void,
                    &[p1, in_u(0), in_u(1), p0],
                )?;
            }
            _ => {
                tfn(
                    335,
                    ExplainPropertyUInteger as *mut c_void,
                    &[p1, in_u(0), in_u(1), p0],
                )?;
            }
        },
        8 => {
            a.p[0] = u2p(tfn(
                22,
                sift_mem_allocset_exact_create as *mut c_void,
                &[p0, p1],
            )?)
        }
        9 => {
            let rt = u2p(fd_get(a.p[0], FD_ESTATE_ES_RANGE_TABLE));
            let rte = u2p(list_q(1, rt, a.u[1] as i64 - 1, ptr::null_mut(), 0));
            a.u[0] = fd_get(rte, FD_RANGETBLENTRY_RELID);
        }
        12 => {
            let ops = a.p[0];
            if a.i[0] == 0 {
                let mut pidx: u32 = 0;
                let fp = fd_get(u2p(fd_get(ops, FD_SIFTSTOREOPS_CONN)), FD_SIFTCONNOPS_CONN);
                a.i[0] = tfn(
                    336,
                    u2p(fp),
                    &[
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3),
                        in_u(4),
                        p2u((&mut pidx as *mut u32).cast()),
                    ],
                )? as i64;
                a.u[0] = u64::from(pidx);
            } else if a.i[0] == 1 {
                let mut bf = false;
                let fp = fd_get(u2p(fd_get(ops, FD_SIFTSTOREOPS_CONN)), FD_SIFTCONNOPS_PROOF);
                a.p[0] = u2p(tfn(
                    142,
                    u2p(fp),
                    &[
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        p2u((&mut bf as *mut bool).cast()),
                    ],
                )?);
                a.u[0] = u64::from(bf);
            } else if a.i[0] == 2 {
                let zn = u2p(fd_get(ops, FD_SIFTSTOREOPS_ZONE));
                let [iq, jq] = fd_batch(
                    u2p(in_u(0)),
                    [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_JSONQUAL],
                );
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let sq = tfn(
                    29,
                    u2p(fd_get(zn, FD_SIFTZONEOPS_COMPILE_QUALS)),
                    &[in_u(1), iq, jq, p2u(g0.p[0])],
                )?;
                tfn(
                    33,
                    u2p(fd_get(zn, FD_SIFTZONEOPS_BIND_QUALS)),
                    &[in_u(1), sq, in_u(2)],
                )?;
                tfn(
                    328,
                    u2p(fd_get(zn, FD_SIFTZONEOPS_SCAN_TABLE)),
                    &[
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
                    ],
                )?;
            } else {
                let zn = u2p(fd_get(ops, FD_SIFTSTOREOPS_ZONE));
                let [iq, jq] = fd_batch(
                    u2p(in_u(0)),
                    [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_JSONQUAL],
                );
                let (mut keys, mut rtkeys) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
                let (mut nkeys, mut nrt): (c_int, c_int) = (0, 0);
                tfn(
                    320,
                    sift_agg_qual_scankeys as *mut c_void,
                    &[
                        in_u(1),
                        jq,
                        in_u(3),
                        iq,
                        0,
                        p2u((&mut keys as *mut *mut c_void).cast()),
                        p2u((&mut nkeys as *mut c_int).cast()),
                        p2u((&mut rtkeys as *mut *mut c_void).cast()),
                        p2u((&mut nrt as *mut c_int).cast()),
                    ],
                )?;
                if nrt > 0 {
                    tfn(
                        309,
                        ExecIndexEvalRuntimeKeys as *mut c_void,
                        &[in_u(2), p2u(rtkeys), nrt as u64],
                    )?;
                }
                let rtr = tfn(21, sift_agg_scope_router as *mut c_void, &[in_u(0)])?;
                tfn(
                    338,
                    u2p(fd_get(zn, FD_SIFTZONEOPS_SCAN_RUN)),
                    &[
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
                    ],
                )?;
            }
        }
        13 => a.u[0] = u64::from(crate::agg_plan_ffi::ap_inlines::is_parallel_worker()?),
        14 => a.u[0] = tfn(1, u2p(fd_get(a.p[0], FD_SIFTAGGSOURCE_NEXT)), &[p0, p1])?,
        15 => {
            if a.i[0] == 1 {
                tfn(
                    339,
                    u2p(fd_get(a.p[0], FD_SIFTAGGSOURCE_RAISE)),
                    &[p0, a.u[1], a.u[2]],
                )?;
            } else {
                tfn(31, u2p(fd_get(a.p[0], FD_SIFTAGGSOURCE_CLOSE)), &[p0])?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
