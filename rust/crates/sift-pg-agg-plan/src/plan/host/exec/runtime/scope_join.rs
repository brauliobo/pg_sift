#![cfg(feature = "host-pg")]
use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::read;
use crate::plan::host::inlines;
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
use sift_abi::PgNode;
pub fn scope_exec(a: &mut crate::plan::host::operations::ApScopeExec) -> Result<bool, SiftError> {
    let (sub, b) = (a.action, a.mode);
    let [p0, p1] = [a.scope, a.state];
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
                invoke::void_ptr_ptr_ptr_ptr(
                    sift_agg_scope_show as *mut PgNode,
                    (&raw const sh).cast_mut().cast(),
                    in_u(5) as usize as *mut PgNode,
                    in_u(6) as usize as *mut PgNode,
                    p0.cast(),
                )?;
            } else {
                invoke::void_ptr_int_ptr_bool_ptr(
                    sift_agg_scope_show_scan as *mut PgNode,
                    in_u(0) as usize as *mut PgNode,
                    in_u(1),
                    in_u(2) as usize as *mut PgNode,
                    u64::from(in_u(3) != 0),
                    p0.cast(),
                )?;
            }
        }
        1 => {
            let nk = in_u(0) as i64;
            if nk == 0 {
                if in_u(7) == 1 {
                    a.action = invoke::bool_ptr_int_ptr(
                        index_getnext_slot as *mut PgNode,
                        p0.cast(),
                        1,
                        p1.cast(),
                    )?;
                } else {
                    invoke::void_ptr(ExecDropSingleTupleTableSlot as *mut PgNode, p1.cast())?;
                    invoke::void_ptr(index_endscan as *mut PgNode, p0.cast())?;
                    a.action = 0;
                }
                return Ok(true);
            }
            let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
            let mut sk = [0u64; 32];
            invoke::void_ptr_i16_u16_u32_u64(
                ScanKeyInit as *mut PgNode,
                sk.as_mut_ptr().cast(),
                in_u(1),
                3,
                in_u(2),
                in_u(3),
            )?;
            if nk == 2 {
                invoke::void_ptr_i16_u16_u32_u64(
                    ScanKeyInit as *mut PgNode,
                    (unsafe { sk.as_mut_ptr().byte_add(sk_sz) }).cast(),
                    in_u(4),
                    3,
                    in_u(5),
                    in_u(6),
                )?;
            }
            let sc = inlines::sift_index_beginscan(
                a.scope.cast(),
                a.state.cast(),
                u2p(in_u(7)).cast(),
                nk,
            )?;
            invoke::void_ptr_ptr_int_ptr_int(
                index_rescan as *mut PgNode,
                sc,
                sk.as_ptr().cast_mut().cast(),
                nk as u64,
                core::ptr::null_mut(),
                0,
            )?;
            let sl = invoke::ptr_ptr_ptr(
                table_slot_create as *mut PgNode,
                p0.cast(),
                core::ptr::null_mut(),
            )?;
            if nk == 2 {
                a.action = invoke::bool_ptr_int_ptr(index_getnext_slot as *mut PgNode, sc, 1, sl)?;
                invoke::void_ptr(ExecDropSingleTupleTableSlot as *mut PgNode, sl)?;
                invoke::void_ptr(index_endscan as *mut PgNode, sc)?;
            } else {
                a.scope = sc.cast();
                a.state = sl.cast();
            }
        }
        2 if b == 2 || b == 3 => {
            if b == 2 {
                let mut n: u32 = 0;
                a.scope = (invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr(
                    sift_scope_members as *mut PgNode,
                    p0.cast(),
                    in_u(0) as usize as *mut PgNode,
                    in_u(1) as usize as *mut PgNode,
                    core::ptr::null_mut(),
                    in_u(2) as usize as *mut PgNode,
                    in_u(3) as usize as *mut PgNode,
                    1,
                    (&raw mut n).cast(),
                )?)
                .cast();
                a.action = u64::from(n);
            } else {
                a.action = u64::from(
                    invoke::u32_ptr_int_ptr_ptr(
                        sift_scope_take as *mut PgNode,
                        p0.cast(),
                        in_u(0),
                        in_u(1) as usize as *mut PgNode,
                        in_u(2) as usize as *mut PgNode,
                    )? == 0,
                );
            }
        }
        3 => {
            if b == 4 {
                a.action = fd_get(a.scope.cast_const().cast(), FD_SIFTAGGGROUP_SPEC);
                a.mode = invoke::bool_ptr(sift_agg_group_takes_cells as *mut PgNode, p0.cast())?;
            } else {
                a.action = match b {
                    0 => {
                        (invoke::ptr_ptr_ptr_ptr(
                            sift_agg_group_new as *mut PgNode,
                            p0.cast(),
                            in_u(0) as usize as *mut PgNode,
                            in_u(1) as usize as *mut PgNode,
                        )?) as usize as u64
                    }
                    1 => {
                        invoke::void_ptr(sift_agg_group_finish as *mut PgNode, p0.cast())?;
                        0
                    }
                    2 => {
                        invoke::void_ptr(sift_agg_group_free as *mut PgNode, p0.cast())?;
                        0
                    }
                    3 => invoke::bool_ptr_ptr_ptr(
                        sift_agg_group_next as *mut PgNode,
                        p0.cast(),
                        in_u(0) as usize as *mut PgNode,
                        in_u(1) as usize as *mut PgNode,
                    )?,
                    5 => {
                        let in_p = |k| in_u(k) as usize as *mut PgNode;
                        invoke::void_ptr_ptr_ptr_ptr(
                            sift_agg_group_update as *mut PgNode,
                            p0.cast(),
                            in_p(0),
                            in_p(1),
                            in_p(2),
                        )?;
                        0
                    }
                    6 => {
                        let in_p = |k| in_u(k) as usize as *mut PgNode;
                        invoke::void_ptr_ptr_ptr_ptr_ptr(
                            sift_agg_group_update_cells as *mut PgNode,
                            p0.cast(),
                            in_p(0),
                            in_p(1),
                            in_p(2),
                            in_p(3),
                        )?;
                        0
                    }
                    7 => {
                        invoke::void_ptr(group_filter_invalidate as *mut PgNode, p0.cast())?;
                        0
                    }
                    9 => {
                        invoke::void_ptr_ptr(
                            sift_agg_exec_begin as *mut PgNode,
                            p0.cast(),
                            in_u(0) as usize as *mut PgNode,
                        )?;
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
                        invoke::void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                            sift_agg_qual_scankeys as *mut PgNode,
                            p0.cast(),
                            jq,
                            in_u(1) as usize as *mut PgNode,
                            iq,
                            1,
                            in_u(2) as usize as *mut PgNode,
                            in_u(3) as usize as *mut PgNode,
                            in_u(4) as usize as *mut PgNode,
                            in_u(5) as usize as *mut PgNode,
                        )?;
                        0
                    }
                    13 => {
                        invoke::void_ptr_ptr_ptr_ptr(
                            a.scope.cast(),
                            in_u(0) as usize as *mut PgNode,
                            in_u(1) as usize as *mut PgNode,
                            in_u(2) as usize as *mut PgNode,
                            in_u(3) as usize as *mut PgNode,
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
        5 => {
            let ops = u2p(in_u(1));
            let src = pg::alloc_zero(struct_size(SZ_SIFTAGGSCANSRC))?;
            let m = in_u(2) as usize as *mut PgNode;
            let nk = in_u(4) as i64;
            let nkeys = nk + i64::from(!m.is_null());
            crate::plan::host::client::fd_set_ptr(src, FD_SIFTAGGSCANSRC_SPEC, p0);
            crate::plan::host::client::fd_set_ptr(src, FD_SIFTAGGSCANSRC_HEAP, p1);
            crate::plan::host::client::fd_set_ptr(
                src,
                FD_SIFTAGGSCANSRC_INDEX,
                in_u(0) as usize as *mut PgNode,
            );
            crate::plan::host::client::fd_set_ptr(
                src,
                FD_SIFTAGGSCANSRC_OPS,
                in_u(1) as usize as *mut PgNode,
            );
            crate::plan::host::client::fd_set(src, FD_SIFTAGGSCANSRC_ROUTER, in_u(3));
            crate::plan::host::client::fd_set_ptr(
                src,
                FD_SIFTAGGSCANSRC_KEYS,
                in_u(5) as usize as *mut PgNode,
            );
            crate::plan::host::client::fd_set(src, FD_SIFTAGGSCANSRC_NKEYS, nkeys as u64);
            crate::plan::host::client::fd_set(src, FD_SIFTAGGSCANSRC_RTKEYS, in_u(6));
            fd_set(src, FD_SIFTAGGSCANSRC_NRT, in_u(7));
            if !m.is_null() {
                let sk_n = in_u(5) + (nk as u64) * struct_size(SZ_SCANKEYDATA);
                invoke::void_ptr_i16_ptr(
                    sift_agg_scope_member_key as *mut PgNode,
                    sk_n as usize as *mut PgNode,
                    in_u(8),
                    m,
                )?;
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
                    core::ptr::null_mut(),
                )?;
                a.action = 0;
                return Ok(true);
            }
            let mut sb = u2p(in_u(11)).cast::<core::ffi::c_char>().cast_const();
            let w = if in_u(14) == 0 {
                invoke::int_ptr_ptr_ptr_i16_ptr_ptr_ptr(
                    sift_agg_par_run as *mut PgNode,
                    src,
                    in_p(9),
                    m,
                    in_u(8),
                    in_p(10),
                    in_p(13),
                    (&raw mut sb).cast(),
                )? as i64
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
                    core::ptr::null_mut(),
                    0,
                    in_p(3),
                    in_p(13),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )?;
            }
            a.action = w as u64;
            a.mode = (sb.cast_mut().cast::<c_void>()) as usize as u64;
        }
        6 => {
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
                    let br = fd_get(s, FD_SIFTSCOPEOPS_BUILD_ROUTER);
                    let bmr = fd_get(s, FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER);
                    let rc = fd_get(s, FD_SIFTSCOPEOPS_ROUTER_COUNTS);
                    let ri = fd_get(s, FD_SIFTSCOPEOPS_ROUTER_INTERSECT);
                    let re = fd_get(s, FD_SIFTSCOPEOPS_ROUTER_EQUAL);
                    let rk = fd_get(s, FD_SIFTSCOPEOPS_ROUTE_KEY);
                    let rm = fd_get(s, FD_SIFTSCOPEOPS_ROUTE_MEMBER);
                    let kr = fd_ptr(s, FD_SIFTSCOPEOPS_KEY_ROWS);
                    let rse = fd_ptr(s, FD_SIFTSCOPEOPS_ROUTE_SHARE_EST);
                    m |= 1
                        | (u64::from(br != 0) << 1)
                        | (u64::from(bmr != 0) << 2)
                        | (u64::from(rc != 0) << 3)
                        | (u64::from(ri != 0) << 4)
                        | (u64::from(re != 0) << 5)
                        | (u64::from(rk != 0) << 6)
                        | (u64::from(rm != 0) << 7)
                        | (u64::from(!kr.is_null()) << 8)
                        | (u64::from(!rse.is_null()) << 9);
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
                    in_u(0) as usize as *mut PgNode,
                    in_u(1) as usize as *mut PgNode,
                    in_u(2) as usize as *mut PgNode,
                )?) as usize as u64;
            } else if b == 3 {
                let (mut kp, mut tot) = (0i64, 0i64);
                invoke::void_ptr_ptr_ptr(
                    field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_COUNTS),
                    in_u(0) as usize as *mut PgNode,
                    (&raw mut kp).cast(),
                    (&raw mut tot).cast(),
                )?;
                let rn = fd_ptr(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_NPARTS);
                a.action = kp as u64;
                a.mode = tot as u64;
                a.flags = if !rn.is_null() {
                    invoke::u32_ptr(rn, in_u(0) as usize as *mut PgNode)?
                } else {
                    0
                };
            } else if b == 4 {
                a.action = invoke::bool_ptr_ptr(
                    field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_EQUAL),
                    in_u(0) as usize as *mut PgNode,
                    in_u(1) as usize as *mut PgNode,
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
                        in_u(2) as usize as *mut PgNode,
                        in_u(3),
                        (&raw mut ex).cast(),
                    )?
                } else {
                    0
                };
                a.mode = ex.to_bits();
            } else {
                let (mut ord_v, mut ks, mut sm): (c_int, *mut PgNode, u32) =
                    (0, ptr::null_mut(), 0);
                a.action = invoke::bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr(
                    field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_KEY),
                    in_u(0) as usize as *mut PgNode,
                    in_u(1) as usize as *mut PgNode,
                    in_u(2) as usize as *mut PgNode,
                    in_u(3) as usize as *mut PgNode,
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
        }
        7 => {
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
                        in_u(3) as usize as *mut PgNode,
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
                        let fp =
                            fd_ptr(a.scope.cast_const().cast(), FD_SIFTSCOPEOPS_MEMBERS_COVERED);
                        if !fp.is_null() {
                            invoke::bool_u32_u32_int_i64_ptr_int(
                                fp,
                                in_u(0),
                                in_u(1),
                                in_u(2),
                                in_u(3),
                                in_u(4) as usize as *mut PgNode,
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
                            invoke::bool_ptr_int(fp, in_u(0) as usize as *mut PgNode, in_u(1))?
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
                let none = core::ptr::null_mut();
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
                        in_u(3) as usize as *mut PgNode,
                    )?,
                    14 => {
                        (invoke::ptr_ptr_ptr_ptr_ptr(
                            field_pointer(
                                field_pointer(o, FD_SIFTSTOREOPS_ZONE).cast_const().cast(),
                                FD_SIFTZONEOPS_COMPILE_QUALS,
                            ),
                            in_u(0) as usize as *mut PgNode,
                            in_u(1) as usize as *mut PgNode,
                            in_u(2) as usize as *mut PgNode,
                            in_u(3) as usize as *mut PgNode,
                        )?) as usize as u64
                    }
                    15 => {
                        invoke::void_ptr_ptr_ptr(
                            field_pointer(
                                field_pointer(o, FD_SIFTSTOREOPS_ZONE).cast_const().cast(),
                                FD_SIFTZONEOPS_BIND_QUALS,
                            ),
                            in_u(0) as usize as *mut PgNode,
                            in_u(1) as usize as *mut PgNode,
                            in_u(2) as usize as *mut PgNode,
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
                            in_u(0) as usize as *mut PgNode,
                            in_u(1) as usize as *mut PgNode,
                            in_u(2),
                            in_u(3) as usize as *mut PgNode,
                            in_u(4),
                            in_u(5) as usize as *mut PgNode,
                            in_u(6),
                            in_u(7),
                            in_u(8) as usize as *mut PgNode,
                            in_u(9),
                            in_u(10) as usize as *mut PgNode,
                            u64::from(in_u(11) != 0),
                            in_u(12) as usize as *mut PgNode,
                            in_u(13) as usize as *mut PgNode,
                        )?;
                        0
                    }
                };
            }
        }
        _ => return Ok(false),
    }
    let _ = (
        sift_cache_tick as *const PgNode,
        sift_scope_changed as *const PgNode,
    );
    Ok(true)
}
pub fn join_exec(a: &mut crate::plan::host::operations::ApJoinExec) -> Result<bool, SiftError> {
    let [p0, p1] = [a.join, a.context.cast()];
    let in_u = |i: usize| -> u64 {
        if a.input.is_null() {
            0
        } else {
            unsafe { *a.input.cast::<u64>().add(i) }
        }
    };
    match a.action {
        0 => {
            let cols = [in_u(0) as i16, in_u(1) as i16];
            let ops = [in_u(2) as u32, in_u(3) as u32];
            let colls = [0u32, 0u32];
            let nf = [false, false];
            let g0 = snapshot::planner_settings();
            a.join = (invoke::ptr_ptr_int_ptr_ptr_ptr_ptr_int_ptr_int(
                tuplesort_begin_heap as *mut PgNode,
                p0.cast(),
                2,
                cols.as_ptr().cast_mut().cast(),
                ops.as_ptr().cast_mut().cast(),
                colls.as_ptr().cast_mut().cast(),
                nf.as_ptr().cast_mut().cast(),
                g0.work_mem as u64,
                core::ptr::null_mut(),
                0,
            )?)
            .cast();
        }
        1 => {
            invoke::void_ptr_ptr(tuplesort_puttupleslot as *mut PgNode, p0.cast(), p1.cast())?;
        }
        2 => {
            invoke::void_ptr(tuplesort_performsort as *mut PgNode, p0.cast())?;
        }
        3 => {
            a.action = invoke::bool_ptr_bool_bool_ptr_ptr(
                tuplesort_gettupleslot as *mut PgNode,
                p0.cast(),
                1,
                0,
                p1.cast(),
                core::ptr::null_mut(),
            )?
        }
        4 => {
            invoke::void_ptr(tuplesort_end as *mut PgNode, p0.cast())?;
        }
        5 => {
            invoke::void_ptr(InstrEndLoop as *mut PgNode, p0.cast())?;
            let base = a.join;
            let nt = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NTUPLES);
            let nf1 = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NFILTERED1);
            let nf2 = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NFILTERED2);
            let nl = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NLOOPS);
            *a = crate::plan::host::operations::ApJoinExec::default().with_d(&[
                f64::from_bits(nt),
                f64::from_bits(nf1),
                f64::from_bits(nf2),
                f64::from_bits(nl),
            ]);
        }
        6 => {
            a.action = invoke::bool_ptr_ptr_ptr(
                planstate_tree_walker_impl as *mut PgNode,
                p0.cast(),
                p1.cast(),
                a.input.cast(),
            )?
        }
        7 => match a.kind {
            1 => {
                invoke::void_ptr_bool_ptr(
                    ExplainPropertyBool as *mut PgNode,
                    p1.cast(),
                    u64::from(in_u(0) != 0),
                    p0.cast(),
                )?;
            }
            2 => {
                invoke::void_ptr_ptr_i64_ptr(
                    ExplainPropertyInteger as *mut PgNode,
                    p1.cast(),
                    in_u(0) as usize as *mut PgNode,
                    in_u(1),
                    p0.cast(),
                )?;
            }
            _ => {
                invoke::void_ptr_ptr_u64_ptr(
                    ExplainPropertyUInteger as *mut PgNode,
                    p1.cast(),
                    in_u(0) as usize as *mut PgNode,
                    in_u(1),
                    p0.cast(),
                )?;
            }
        },
        8 => {
            a.join = (invoke::ptr_ptr_ptr(
                sift_mem_allocset_exact_create as *mut PgNode,
                p0.cast(),
                p1.cast(),
            )?)
            .cast()
        }
        9 => {
            let rt = field_pointer(a.join, FD_ESTATE_ES_RANGE_TABLE);
            let rte = list_node(rt.cast(), a.tag as i64 - 1);
            a.action = read::rte_relid(rte);
        }
        12 => {
            let ops = a.join;
            if a.kind == 0 {
                let mut pidx = 0u32;
                let fp = fd_ptr(
                    field_pointer(ops, FD_SIFTSTOREOPS_CONN).cast_const().cast(),
                    FD_SIFTCONNOPS_CONN,
                );
                let [a0, a1, a2, a3, a4] = core::array::from_fn(in_u);
                a.kind = invoke::int_ptr_ptr_i16_u32_i16_ptr(
                    fp,
                    a0 as usize as *mut PgNode,
                    a1 as usize as *mut PgNode,
                    a2,
                    a3,
                    a4,
                    (&raw mut pidx).cast(),
                )? as i64;
                a.action = u64::from(pidx);
            } else if a.kind == 1 {
                let mut bf = false;
                let fp = fd_ptr(
                    field_pointer(ops, FD_SIFTSTOREOPS_CONN).cast_const().cast(),
                    FD_SIFTCONNOPS_PROOF,
                );
                a.join = (invoke::ptr_ptr_int_ptr_ptr(
                    fp,
                    in_u(0) as usize as *mut PgNode,
                    in_u(1),
                    in_u(2) as usize as *mut PgNode,
                    (&raw mut bf).cast(),
                )?)
                .cast();
                a.action = u64::from(bf);
            } else if a.kind == 2 {
                let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
                let base = u2p(in_u(0));
                let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                let g0 = snapshot::planner_settings();
                let sq = invoke::ptr_ptr_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_COMPILE_QUALS),
                    in_u(1) as usize as *mut PgNode,
                    iq,
                    jq,
                    g0.current_context.cast(),
                )?;
                invoke::void_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_BIND_QUALS),
                    in_u(1) as usize as *mut PgNode,
                    sq,
                    in_u(2) as usize as *mut PgNode,
                )?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_SCAN_TABLE),
                    in_u(0) as usize as *mut PgNode,
                    in_u(3) as usize as *mut PgNode,
                    in_u(1) as usize as *mut PgNode,
                    sq,
                    in_u(4) as usize as *mut PgNode,
                    core::ptr::null_mut(),
                    0,
                    in_u(5) as usize as *mut PgNode,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )?;
            } else {
                let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
                let base = u2p(in_u(0));
                let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                let (mut keys, mut rtkeys) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                let (mut nkeys, mut nrt): (c_int, c_int) = (0, 0);
                invoke::void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    sift_agg_qual_scankeys as *mut PgNode,
                    in_u(1) as usize as *mut PgNode,
                    jq,
                    in_u(3) as usize as *mut PgNode,
                    iq,
                    0,
                    (&raw mut keys).cast(),
                    (&raw mut nkeys).cast(),
                    (&raw mut rtkeys).cast(),
                    (&raw mut nrt).cast(),
                )?;
                if nrt > 0 {
                    invoke::void_ptr_ptr_int(
                        ExecIndexEvalRuntimeKeys as *mut PgNode,
                        in_u(2) as usize as *mut PgNode,
                        rtkeys.cast(),
                        nrt as u64,
                    )?;
                }
                let rtr = invoke::ptr_ptr(
                    sift_agg_scope_router as *mut PgNode,
                    in_u(0) as usize as *mut PgNode,
                )?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_SCAN_RUN),
                    in_u(0) as usize as *mut PgNode,
                    in_u(4) as usize as *mut PgNode,
                    in_u(5) as usize as *mut PgNode,
                    in_u(3) as usize as *mut PgNode,
                    keys.cast(),
                    nkeys as u64,
                    in_u(6) as usize as *mut PgNode,
                    core::ptr::null_mut(),
                    0,
                    rtr,
                    in_u(7) as usize as *mut PgNode,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )?;
            }
        }
        13 => a.action = u64::from(inlines::is_parallel_worker()?),
        14 => {
            a.action = invoke::bool_ptr_ptr(
                field_pointer(a.join.cast_const().cast(), FD_SIFTAGGSOURCE_NEXT),
                p0.cast(),
                p1.cast(),
            )?
        }
        15 => {
            if a.kind == 1 {
                invoke::void_ptr_int_u64(
                    field_pointer(a.join.cast_const().cast(), FD_SIFTAGGSOURCE_RAISE),
                    p0.cast(),
                    a.tag,
                    a.timestamp,
                )?;
            } else {
                invoke::void_ptr(
                    field_pointer(a.join.cast_const().cast(), FD_SIFTAGGSOURCE_CLOSE),
                    p0.cast(),
                )?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
