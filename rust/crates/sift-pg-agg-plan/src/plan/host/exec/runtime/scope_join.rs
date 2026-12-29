#![cfg(feature = "host-pg")]
use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::inlines;
use crate::plan::host::operations::ApScopeExec;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
pub(super) fn scope_in_p(ctx: *const sift_abi::HostMemCtx, i: usize) -> *mut PgNode {
    u2p(scope_in_u(ctx, i))
}
pub(super) fn scope_in_u(ctx: *const sift_abi::HostMemCtx, i: usize) -> u64 {
    if ctx.is_null() {
        0
    } else {
        unsafe { *ctx.cast::<u64>().add(i) }
    }
}
fn scope_exec_scan_src(a: &mut ApScopeExec, p0: *mut u8, p1: *mut u8) -> Result<(), SiftError> {
    let ctx = a.context.cast_const();
    let in_u = |i| scope_in_u(ctx, i);
    let ops = u2p(in_u(1));
    let src = pg::alloc_zero(struct_size(SZ_SIFTAGGSCANSRC))?;
    let m = scope_in_p(ctx, 2);
    let nk = in_u(4) as i64;
    let nkeys = nk + i64::from(!m.is_null());
    for (fd, v) in [
        (FD_SIFTAGGSCANSRC_SPEC, p0.cast()),
        (FD_SIFTAGGSCANSRC_HEAP, p1.cast()),
        (FD_SIFTAGGSCANSRC_INDEX, scope_in_p(ctx, 0)),
        (FD_SIFTAGGSCANSRC_OPS, ops),
        (FD_SIFTAGGSCANSRC_KEYS, scope_in_p(ctx, 5)),
    ] {
        fd_set_ptr(src, fd, v);
    }
    for (fd, v) in [
        (FD_SIFTAGGSCANSRC_ROUTER, in_u(3)),
        (FD_SIFTAGGSCANSRC_NKEYS, nkeys as u64),
        (FD_SIFTAGGSCANSRC_RTKEYS, in_u(6)),
        (FD_SIFTAGGSCANSRC_NRT, in_u(7)),
    ] {
        fd_set(src, fd, v);
    }
    if !m.is_null() {
        let sk_n = in_u(5) + (nk as u64) * struct_size(SZ_SCANKEYDATA);
        unsafe {
            pg_try_call(|| {
                sift_agg_scope_member_key(
                    (sk_n as usize as *mut PgNode).cast(),
                    (in_u(8)) as i16,
                    m.cast(),
                )
            })
        }?;
    }
    let in_p = |k| in_u(k) as usize as *mut PgNode;
    let scan_callback = |group, method| field_pointer(field_pointer(ops, group), method);
    if in_u(12) != 0 {
        invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
            scan_callback(FD_SIFTSTOREOPS_JSONB, FD_SIFTJSONBOPS_UNNEST_RUN),
            p0.cast(),
            in_p(9),
            p1.cast(),
            in_p(0),
            in_p(5),
            nkeys as u64,
            in_p(10),
            in_p(3),
            in_p(13),
            ptr::null_mut(),
        )?;
        a.action = 0;
        return Ok(());
    }
    let mut sb = u2p(in_u(11)).cast::<core::ffi::c_char>().cast_const();
    let w = if in_u(14) == 0 {
        unsafe {
            pg_try_call(|| {
                (sift_agg_par_run(
                    src.cast(),
                    (in_p(9)).cast(),
                    m.cast(),
                    (in_u(8)) as i16,
                    (in_p(10)).cast(),
                    (in_p(13)).cast(),
                    (&raw mut sb).cast(),
                )) as i64 as u64
            })
        }? as i64
    } else {
        0
    };
    if w == 0 {
        invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
            scan_callback(FD_SIFTSTOREOPS_ZONE, FD_SIFTZONEOPS_SCAN_RUN),
            p0.cast(),
            in_p(9),
            p1.cast(),
            in_p(0),
            in_p(5),
            nkeys as u64,
            in_p(10),
            ptr::null_mut(),
            0,
            in_p(3),
            in_p(13),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        )?;
    }
    a.action = w as u64;
    a.mode = (sb.cast_mut().cast::<c_void>()) as usize as u64;
    Ok(())
}
fn scope_exec_store_ops(
    a: &mut ApScopeExec,
    b: u64,
    p0: *mut u8,
    p1: *mut u8,
) -> Result<(), SiftError> {
    let _ = (b, p0, p1);
    let ctx = a.context.cast_const();
    let in_u = |i| scope_in_u(ctx, i);
    let o = a.scope;
    let [sc, jb, co, ord] = if !o.is_null() {
        fd_batch(
            o.cast_const().cast(),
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
            m |= 1;
            for (bit, fd) in [
                FD_SIFTSCOPEOPS_BUILD_ROUTER,
                FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER,
                FD_SIFTSCOPEOPS_ROUTER_COUNTS,
                FD_SIFTSCOPEOPS_ROUTER_INTERSECT,
                FD_SIFTSCOPEOPS_ROUTER_EQUAL,
                FD_SIFTSCOPEOPS_ROUTE_KEY,
                FD_SIFTSCOPEOPS_ROUTE_MEMBER,
                FD_SIFTSCOPEOPS_KEY_ROWS,
                FD_SIFTSCOPEOPS_ROUTE_SHARE_EST,
            ]
            .into_iter()
            .enumerate()
            {
                if fd_get(s, fd) != 0 {
                    m |= 1 << (bit + 1);
                }
            }
        }
        if jb != 0 {
            let ev = fd_get(u2p(jb), FD_SIFTJSONBOPS_EXACT_VALUES);
            let ic = fd_get(u2p(jb), FD_SIFTJSONBOPS_INT_CASTS);
            let kl = fd_ptr(u2p(jb), FD_SIFTJSONBOPS_KEY_LEAF);
            m |= (u64::from(ev != 0) << 10)
                | (u64::from(ic != 0) << 11)
                | (u64::from(!kl.is_null()) << 12);
        }
        m |= (u64::from(co != 0) << 13) | (u64::from(ord != 0) << 14);
        a.action = m;
    } else if b <= 1 {
        let fp = fd_get(
            u2p(sc),
            if b != 0 {
                FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER
            } else {
                FD_SIFTSCOPEOPS_BUILD_ROUTER
            },
        ) as usize as *mut PgNode;
        let [a0, a1, a2, a3, a4, a5, a6] = core::array::from_fn(in_u);
        a.action = (invoke::ptr_ptr_ptr_int_ptr_ptr_int_ptr(
            fp,
            a0 as usize as *mut PgNode,
            a1 as usize as *mut PgNode,
            a2,
            a3 as usize as *mut PgNode,
            a4 as usize as *mut PgNode,
            a5,
            a6 as usize as *mut PgNode,
        )?) as usize as u64;
    } else if b == 2 {
        a.action = (invoke::ptr_ptr_ptr_ptr(
            field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_INTERSECT),
            scope_in_p(ctx, 0),
            scope_in_p(ctx, 1),
            scope_in_p(ctx, 2),
        )?) as usize as u64;
    } else if b == 3 {
        let (mut kp, mut tot) = (0i64, 0i64);
        invoke::void_ptr_ptr_ptr(
            field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_COUNTS),
            scope_in_p(ctx, 0),
            (&raw mut kp).cast(),
            (&raw mut tot).cast(),
        )?;
        let rn = fd_ptr(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_NPARTS);
        a.action = kp as u64;
        a.mode = tot as u64;
        a.flags = if !rn.is_null() {
            invoke::u32_ptr(rn, scope_in_p(ctx, 0))?
        } else {
            0
        };
    } else if b == 4 {
        a.action = invoke::bool_ptr_ptr(
            field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_EQUAL),
            scope_in_p(ctx, 0),
            scope_in_p(ctx, 1),
        )?;
    } else if b == 5 {
        let scp = if in_u(5) != 0 { in_u(5) } else { sc };
        let kr = fd_ptr(u2p(scp), FD_SIFTSCOPEOPS_KEY_ROWS);
        let mut rw = 0u64;
        a.action = if !kr.is_null() {
            let [a0, a1, a2, a3, a4] = core::array::from_fn(in_u);
            invoke::bool_u32_u32_int_ptr_int_ptr(
                kr,
                a0,
                a1,
                a2,
                a3 as usize as *mut PgNode,
                a4,
                (&raw mut rw).cast(),
            )?
        } else {
            0
        };
        a.mode = rw;
    } else if b == 6 {
        let rse = fd_ptr(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_SHARE_EST);
        let mut ex = 1.0f64;
        a.action = if !rse.is_null() {
            invoke::bool_u32_int_ptr_int_ptr(
                rse,
                in_u(0),
                in_u(1),
                scope_in_p(ctx, 2),
                in_u(3),
                (&raw mut ex).cast(),
            )?
        } else {
            0
        };
        a.mode = ex.to_bits();
    } else {
        let (mut ord_v, mut ks, mut sm): (c_int, *mut PgNode, u32) = (0, ptr::null_mut(), 0);
        a.action = invoke::bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr(
            field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_KEY),
            scope_in_p(ctx, 0),
            scope_in_p(ctx, 1),
            scope_in_p(ctx, 2),
            scope_in_p(ctx, 3),
            in_u(4),
            in_u(5),
            (&raw mut ord_v).cast(),
            (&raw mut ks).cast(),
            (&raw mut sm).cast(),
        )?;
        a.mode = i64::from(ord_v) as u64;
        a.flags = (ks) as usize as u64;
        a.count = u64::from(sm);
    }
    Ok(())
}
fn scope_exec_summary(a: &mut ApScopeExec, b: u64) -> Result<(), SiftError> {
    let ctx = a.context.cast_const();
    let in_u = |i| scope_in_u(ctx, i);
    if b == 2 {
        let fp = fd_ptr(
            a.scope.cast_const().cast(),
            FD_SIFTSCOPEOPS_KEY_SUMMARY_STATE,
        );
        let (mut pub_v, mut dm, mut dlp) = (false, 0, 0.0f64);
        a.action = if !fp.is_null() {
            invoke::bool_u32_u32_int_ptr_int_ptr_ptr_ptr(
                fp,
                in_u(0),
                in_u(1),
                in_u(2),
                scope_in_p(ctx, 3),
                in_u(4),
                (&raw mut pub_v).cast(),
                (&raw mut dm).cast(),
                (&raw mut dlp).cast(),
            )?
        } else {
            0
        };
        a.mode = u64::from(pub_v);
        a.flags = i64::from(dm) as u64;
        a.count = dlp.to_bits();
    } else if b < 10 {
        a.action = match b {
            0 => {
                let fp = fd_ptr(a.scope.cast_const().cast(), FD_SIFTSCOPEOPS_MEMBERS_COVERED);
                if !fp.is_null() {
                    invoke::bool_u32_u32_int_i64_ptr_int(
                        fp,
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3),
                        scope_in_p(ctx, 4),
                        in_u(5),
                    )?
                } else {
                    0
                }
            }
            1 => {
                let fp = fd_ptr(
                    a.scope.cast_const().cast(),
                    FD_SIFTSCOPEOPS_TOPK_WINDOW_IN_REACH,
                );
                if !fp.is_null() {
                    let [a0, a1, a2, a3, a4, a5, a6] = core::array::from_fn(in_u);
                    invoke::bool_u32_u32_int_ptr_int_i64_int(
                        fp,
                        a0,
                        a1,
                        a2,
                        a3 as usize as *mut PgNode,
                        a4,
                        a5,
                        a6,
                    )?
                } else {
                    2
                }
            }
            3 => {
                let fp = fd_ptr(a.scope.cast_const().cast(), FD_SIFTSCOPEOPS_RING_COL);
                if !fp.is_null() {
                    invoke::bool_ptr_int(fp, scope_in_p(ctx, 0), in_u(1))?
                } else {
                    0
                }
            }
            4 => fd_get(a.scope.cast_const().cast(), FD_SIFTSCOPEOPS_EXEC),
            5 => fd_get(
                field_pointer(a.scope, FD_SIFTSTOREOPS_SCOPE)
                    .cast_const()
                    .cast(),
                FD_SIFTSCOPEOPS_EXEC,
            ),
            _ => fd_get(a.scope.cast_const().cast(), FD_SIFTSTOREOPS_SCOPE),
        };
    } else {
        let arg = |i| in_u(i) as usize as *mut PgNode;
        let none = ptr::null_mut();
        let o = a.scope;
        a.action = match b {
            10 => invoke::bool_u32_bool_int_int(
                field_pointer(o.cast_const().cast(), FD_SIFTSTOREOPS_LEAF_HOLDS),
                in_u(0),
                u64::from(in_u(1) != 0),
                in_u(2),
                in_u(3),
            )?,
            11 => {
                let fp = fd_ptr(o.cast_const().cast(), FD_SIFTSTOREOPS_CACHED_OPEN);
                if !fp.is_null() {
                    invoke::bool_u32(fp, in_u(0))?
                } else {
                    0
                }
            }
            12 => {
                let ord = fd_ptr(o.cast_const().cast(), FD_SIFTSTOREOPS_ORDER);
                if !ord.is_null() {
                    invoke::int_u32_bool(
                        field_pointer(ord, FD_SIFTORDEROPS_LEAD_ATT),
                        in_u(0),
                        u64::from(in_u(1) != 0),
                    )?
                } else {
                    0
                }
            }
            13 => invoke::int_u32_bool_int_ptr(
                field_pointer(
                    field_pointer(o, FD_SIFTSTOREOPS_JSONB).cast_const().cast(),
                    FD_SIFTJSONBOPS_KEY_LEAF,
                ),
                in_u(0),
                u64::from(in_u(1) != 0),
                in_u(2),
                scope_in_p(ctx, 3),
            )?,
            14 => {
                (invoke::ptr_ptr_ptr_ptr_ptr(
                    field_pointer(
                        field_pointer(o, FD_SIFTSTOREOPS_ZONE).cast_const().cast(),
                        FD_SIFTZONEOPS_COMPILE_QUALS,
                    ),
                    scope_in_p(ctx, 0),
                    scope_in_p(ctx, 1),
                    scope_in_p(ctx, 2),
                    scope_in_p(ctx, 3),
                )?) as usize as u64
            }
            15 => {
                invoke::void_ptr_ptr_ptr(
                    field_pointer(
                        field_pointer(o, FD_SIFTSTOREOPS_ZONE).cast_const().cast(),
                        FD_SIFTZONEOPS_BIND_QUALS,
                    ),
                    scope_in_p(ctx, 0),
                    scope_in_p(ctx, 1),
                    scope_in_p(ctx, 2),
                )?;
                0
            }
            16 => {
                invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    field_pointer(
                        field_pointer(o, FD_SIFTSTOREOPS_ZONE).cast_const().cast(),
                        FD_SIFTZONEOPS_SCAN_TABLE,
                    ),
                    arg(0),
                    arg(1),
                    arg(2),
                    arg(3),
                    arg(4),
                    none,
                    0,
                    arg(5),
                    none,
                    none,
                    none,
                )?;
                0
            }
            17 => {
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    field_pointer(
                        field_pointer(o, FD_SIFTSTOREOPS_JSONB).cast_const().cast(),
                        FD_SIFTJSONBOPS_UNNEST_RUN,
                    ),
                    arg(0),
                    arg(1),
                    arg(2),
                    none,
                    none,
                    0,
                    arg(3),
                    arg(4),
                    arg(5),
                    none,
                )?;
                0
            }
            _ => {
                invoke::void_ptr_ptr_int_ptr_u32_ptr_int_u32_ptr_int_ptr_bool_ptr_ptr(
                    field_pointer(
                        field_pointer(o, FD_SIFTSTOREOPS_SCOPE).cast_const().cast(),
                        FD_SIFTSCOPEOPS_KEY_MEMBERS,
                    ),
                    scope_in_p(ctx, 0),
                    scope_in_p(ctx, 1),
                    in_u(2),
                    scope_in_p(ctx, 3),
                    in_u(4),
                    scope_in_p(ctx, 5),
                    in_u(6),
                    in_u(7),
                    scope_in_p(ctx, 8),
                    in_u(9),
                    scope_in_p(ctx, 10),
                    u64::from(in_u(11) != 0),
                    scope_in_p(ctx, 12),
                    scope_in_p(ctx, 13),
                )?;
                0
            }
        };
    }
    Ok(())
}
pub fn scope_exec(a: &mut ApScopeExec) -> Result<bool, SiftError> {
    let (sub, b) = (a.action, a.mode);
    let [p0, p1] = [a.scope, a.state];
    let ctx = a.context.cast_const();
    let in_u = |i: usize| -> u64 {
        if a.context.is_null() {
            0
        } else {
            unsafe { *a.context.cast::<u64>().add(i) }
        }
    };
    match sub {
        0 => {
            if b == 0 {
                let sh = ScopeShow {
                    a: u2p(in_u(0)).cast_const().cast(),
                    b: u2p(in_u(1)).cast_const().cast(),
                    c: u2p(in_u(2)).cast_const().cast(),
                    d: in_u(3) as i64,
                    e: u2p(in_u(4)).cast_const().cast(),
                };
                unsafe {
                    pg_try_call(|| {
                        sift_agg_scope_show(
                            (&raw const sh).cast_mut().cast(),
                            scope_in_p(ctx, 5).cast(),
                            scope_in_p(ctx, 6).cast(),
                            p0.cast(),
                        )
                    })
                }?;
            } else {
                invoke::void_ptr_int_ptr_bool_ptr(
                    sift_agg_scope_show_scan as *mut PgNode,
                    scope_in_p(ctx, 0),
                    in_u(1),
                    scope_in_p(ctx, 2),
                    u64::from(in_u(3) != 0),
                    p0.cast(),
                )?;
            }
        }
        1 => {
            let nk = in_u(0) as i64;
            if nk == 0 {
                if in_u(7) == 1 {
                    a.action = unsafe {
                        pg_try_call(|| u64::from(index_getnext_slot(p0.cast(), 1, p1.cast())))
                    }?;
                } else {
                    unsafe {
                        pg_try_call(|| {
                            ExecDropSingleTupleTableSlot(p1.cast());
                            index_endscan(p0.cast());
                        })
                    }?;
                    a.action = 0;
                }
                return Ok(true);
            }
            let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
            let mut sk = [0u64; 32];
            unsafe {
                pg_try_call(|| {
                    ScanKeyInit(
                        sk.as_mut_ptr().cast(),
                        in_u(1) as i16,
                        3,
                        in_u(2) as u32,
                        in_u(3),
                    );
                    if nk == 2 {
                        ScanKeyInit(
                            sk.as_mut_ptr().byte_add(sk_sz).cast(),
                            in_u(4) as i16,
                            3,
                            in_u(5) as u32,
                            in_u(6),
                        );
                    }
                })
            }?;
            let sc = inlines::sift_index_beginscan(
                a.scope.cast(),
                a.state.cast(),
                u2p(in_u(7)).cast(),
                nk,
            )?;
            let sl: *mut PgNode = unsafe {
                pg_try_call(|| {
                    index_rescan(
                        sc.cast(),
                        sk.as_ptr().cast_mut().cast(),
                        nk as i32,
                        ptr::null_mut(),
                        0,
                    );
                    table_slot_create(p0.cast(), ptr::null_mut()).cast()
                })
            }?;
            if nk == 2 {
                a.action = unsafe {
                    pg_try_call(|| {
                        let ok = u64::from(index_getnext_slot(sc.cast(), 1, sl.cast()));
                        ExecDropSingleTupleTableSlot(sl.cast());
                        index_endscan(sc.cast());
                        ok
                    })
                }?;
            } else {
                a.scope = sc.cast();
                a.state = sl.cast();
            }
        }
        2 if b == 2 || b == 3 => {
            if b == 2 {
                let mut n: u32 = 0;
                a.scope = (unsafe {
                    pg_try_call(|| {
                        (sift_scope_members(
                            p0.cast(),
                            scope_in_p(ctx, 0).cast(),
                            scope_in_p(ctx, 1).cast(),
                            ptr::null_mut(),
                            scope_in_p(ctx, 2).cast(),
                            scope_in_p(ctx, 3).cast(),
                            1,
                            (&raw mut n).cast(),
                        ))
                        .cast::<PgNode>()
                    })
                }?)
                .cast();
                a.action = u64::from(n);
            } else {
                a.action = u64::from(
                    unsafe {
                        pg_try_call(|| {
                            (sift_scope_take(
                                p0.cast(),
                                (in_u(0)) as i32,
                                scope_in_p(ctx, 1).cast(),
                                scope_in_p(ctx, 2).cast(),
                            )) as u64
                        })
                    }? == 0,
                );
            }
        }
        3 => {
            if b == 4 {
                a.action = fd_get(a.scope.cast_const().cast(), FD_SIFTAGGGROUP_SPEC);
                a.mode =
                    unsafe { pg_try_call(|| u64::from(sift_agg_group_takes_cells(p0.cast()))) }?;
            } else {
                a.action = match b {
                    0 => {
                        (unsafe {
                            pg_try_call(|| {
                                (sift_agg_group_new(
                                    p0.cast(),
                                    scope_in_p(ctx, 0).cast(),
                                    scope_in_p(ctx, 1).cast(),
                                ))
                                .cast::<PgNode>()
                            })
                        }?) as usize as u64
                    }
                    1 => {
                        unsafe { pg_try_call(|| sift_agg_group_finish(p0.cast())) }?;
                        0
                    }
                    2 => {
                        unsafe { pg_try_call(|| sift_agg_group_free(p0.cast())) }?;
                        0
                    }
                    3 => unsafe {
                        pg_try_call(|| {
                            u64::from(sift_agg_group_next(
                                p0.cast(),
                                scope_in_p(ctx, 0).cast(),
                                scope_in_p(ctx, 1).cast(),
                            ))
                        })
                    }?,
                    5 => {
                        let in_p = |k| in_u(k) as usize as *mut PgNode;
                        unsafe {
                            pg_try_call(|| {
                                sift_agg_group_update(
                                    p0.cast(),
                                    (in_p(0)).cast(),
                                    (in_p(1)).cast(),
                                    (in_p(2)).cast(),
                                )
                            })
                        }?;
                        0
                    }
                    6 => {
                        let in_p = |k| in_u(k) as usize as *mut PgNode;
                        unsafe {
                            pg_try_call(|| {
                                sift_agg_group_update_cells(
                                    p0.cast(),
                                    (in_p(0)).cast(),
                                    (in_p(1)).cast(),
                                    (in_p(2)).cast(),
                                    (in_p(3)).cast(),
                                )
                            })
                        }?;
                        0
                    }
                    7 => {
                        invoke::void_ptr(group_filter_invalidate as *mut PgNode, p0.cast())?;
                        0
                    }
                    9 => {
                        unsafe {
                            pg_try_call(|| {
                                sift_agg_exec_begin(p0.cast(), scope_in_p(ctx, 0).cast())
                            })
                        }?;
                        0
                    }
                    10 => {
                        invoke::void_ptr(sift_agg_exec_reset as *mut PgNode, p0.cast())?;
                        0
                    }
                    11 => {
                        let base = u2p(in_u(0));
                        let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                        let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                        unsafe {
                            pg_try_call(|| {
                                sift_agg_qual_scankeys(
                                    p0.cast(),
                                    jq.cast(),
                                    scope_in_p(ctx, 1).cast(),
                                    iq.cast(),
                                    1,
                                    scope_in_p(ctx, 2).cast(),
                                    scope_in_p(ctx, 3).cast(),
                                    scope_in_p(ctx, 4).cast(),
                                    scope_in_p(ctx, 5).cast(),
                                )
                            })
                        }?;
                        0
                    }
                    13 => {
                        invoke::void_ptr_ptr_ptr_ptr(
                            a.scope.cast(),
                            scope_in_p(ctx, 0),
                            scope_in_p(ctx, 1),
                            scope_in_p(ctx, 2),
                            scope_in_p(ctx, 3),
                        )?;
                        0
                    }
                    _ => return Ok(false),
                };
            }
        }
        4 if in_u(2) == 8 => {
            let (value, nl) = vec_datum_res(unsafe { &*p0.cast() }, b as u16, in_u(0) as u32, 0)?;
            a.action = value;
            a.mode = u64::from(nl);
        }
        5 => scope_exec_scan_src(a, p0, p1)?,
        6 => scope_exec_store_ops(a, b, p0, p1)?,
        7 => scope_exec_summary(a, b)?,
        _ => return Ok(false),
    }
    let _ = (
        sift_cache_tick as *const PgNode,
        sift_scope_changed as *const PgNode,
    );
    Ok(true)
}
pub use super::join_exec::join_exec;
