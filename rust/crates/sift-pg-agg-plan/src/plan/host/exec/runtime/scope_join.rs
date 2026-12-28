#![cfg(feature = "host-pg")]
use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{SiftApArgs, read};
use crate::plan::host::inlines;
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
pub fn scope_exec(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let (sub, b) = (a.u[0], a.u[1]);
    let [p0, p1] = [a.p[0], a.p[1]];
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
                invoke::void_ptr_ptr_ptr_ptr(
                    sift_agg_scope_show as *mut c_void,
                    (&raw const sh).cast_mut().cast(),
                    in_u(5) as usize as *mut c_void,
                    in_u(6) as usize as *mut c_void,
                    p0,
                )?;
            } else {
                invoke::void_ptr_int_ptr_bool_ptr(
                    sift_agg_scope_show_scan as *mut c_void,
                    in_u(0) as usize as *mut c_void,
                    in_u(1),
                    in_u(2) as usize as *mut c_void,
                    u64::from(in_u(3) != 0),
                    p0,
                )?;
            }
        }
        1 => {
            let nk = in_u(0) as i64;
            if nk == 0 {
                if in_u(7) == 1 {
                    a.u[0] =
                        invoke::bool_ptr_int_ptr(index_getnext_slot as *mut c_void, p0, 1, p1)?;
                } else {
                    invoke::void_ptr(ExecDropSingleTupleTableSlot as *mut c_void, p1)?;
                    invoke::void_ptr(index_endscan as *mut c_void, p0)?;
                    a.u[0] = 0;
                }
                return Ok(true);
            }
            let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
            let mut sk = [0u64; 32];
            invoke::void_ptr_i16_u16_u32_u64(
                ScanKeyInit as *mut c_void,
                sk.as_mut_ptr().cast(),
                in_u(1),
                3,
                in_u(2),
                in_u(3),
            )?;
            if nk == 2 {
                invoke::void_ptr_i16_u16_u32_u64(
                    ScanKeyInit as *mut c_void,
                    (unsafe { sk.as_mut_ptr().byte_add(sk_sz) }).cast(),
                    in_u(4),
                    3,
                    in_u(5),
                    in_u(6),
                )?;
            }
            let sc = inlines::sift_index_beginscan(a.p[0], a.p[1], u2p(in_u(7)).cast(), nk)?;
            invoke::void_ptr_ptr_int_ptr_int(
                index_rescan as *mut c_void,
                sc,
                sk.as_ptr().cast_mut().cast(),
                nk as u64,
                core::ptr::null_mut(),
                0,
            )?;
            let sl =
                invoke::ptr_ptr_ptr(table_slot_create as *mut c_void, p0, core::ptr::null_mut())?;
            if nk == 2 {
                a.u[0] = invoke::bool_ptr_int_ptr(index_getnext_slot as *mut c_void, sc, 1, sl)?;
                invoke::void_ptr(ExecDropSingleTupleTableSlot as *mut c_void, sl)?;
                invoke::void_ptr(index_endscan as *mut c_void, sc)?;
            } else {
                a.p[0] = sc;
                a.p[1] = sl;
            }
        }
        2 if b == 2 || b == 3 => {
            if b == 2 {
                let mut n: u32 = 0;
                a.p[0] = invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr(
                    sift_scope_members as *mut c_void,
                    p0,
                    in_u(0) as usize as *mut c_void,
                    in_u(1) as usize as *mut c_void,
                    core::ptr::null_mut(),
                    in_u(2) as usize as *mut c_void,
                    in_u(3) as usize as *mut c_void,
                    1,
                    (&raw mut n).cast(),
                )?;
                a.u[0] = u64::from(n);
            } else {
                a.u[0] = u64::from(
                    invoke::u32_ptr_int_ptr_ptr(
                        sift_scope_take as *mut c_void,
                        p0,
                        in_u(0),
                        in_u(1) as usize as *mut c_void,
                        in_u(2) as usize as *mut c_void,
                    )? == 0,
                );
            }
        }
        3 => {
            if b == 4 {
                a.u[0] = fd_get(a.p[0], FD_SIFTAGGGROUP_SPEC);
                a.u[1] = invoke::bool_ptr(sift_agg_group_takes_cells as *mut c_void, p0)?;
            } else {
                a.u[0] = match b {
                    0 => {
                        (invoke::ptr_ptr_ptr_ptr(
                            sift_agg_group_new as *mut c_void,
                            p0,
                            in_u(0) as usize as *mut c_void,
                            in_u(1) as usize as *mut c_void,
                        )?) as usize as u64
                    }
                    1 => {
                        invoke::void_ptr(sift_agg_group_finish as *mut c_void, p0)?;
                        0
                    }
                    2 => {
                        invoke::void_ptr(sift_agg_group_free as *mut c_void, p0)?;
                        0
                    }
                    3 => invoke::bool_ptr_ptr_ptr(
                        sift_agg_group_next as *mut c_void,
                        p0,
                        in_u(0) as usize as *mut c_void,
                        in_u(1) as usize as *mut c_void,
                    )?,
                    5 => {
                        invoke::void_ptr_ptr_ptr_ptr(
                            sift_agg_group_update as *mut c_void,
                            p0,
                            in_u(0) as usize as *mut c_void,
                            in_u(1) as usize as *mut c_void,
                            in_u(2) as usize as *mut c_void,
                        )?;
                        0
                    }
                    6 => {
                        invoke::void_ptr_ptr_ptr_ptr_ptr(
                            sift_agg_group_update_cells as *mut c_void,
                            p0,
                            in_u(0) as usize as *mut c_void,
                            in_u(1) as usize as *mut c_void,
                            in_u(2) as usize as *mut c_void,
                            in_u(3) as usize as *mut c_void,
                        )?;
                        0
                    }
                    7 => {
                        invoke::void_ptr(group_filter_invalidate as *mut c_void, p0)?;
                        0
                    }
                    9 => {
                        invoke::void_ptr_ptr(
                            sift_agg_exec_begin as *mut c_void,
                            p0,
                            in_u(0) as usize as *mut c_void,
                        )?;
                        0
                    }
                    10 => {
                        invoke::void_ptr(sift_agg_exec_reset as *mut c_void, p0)?;
                        0
                    }
                    11 => {
                        let base = u2p(in_u(0));
                        let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                        let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                        invoke::void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                            sift_agg_qual_scankeys as *mut c_void,
                            p0,
                            jq,
                            in_u(1) as usize as *mut c_void,
                            iq,
                            1,
                            in_u(2) as usize as *mut c_void,
                            in_u(3) as usize as *mut c_void,
                            in_u(4) as usize as *mut c_void,
                            in_u(5) as usize as *mut c_void,
                        )?;
                        0
                    }
                    13 => {
                        invoke::void_ptr_ptr_ptr_ptr(
                            a.p[0],
                            in_u(0) as usize as *mut c_void,
                            in_u(1) as usize as *mut c_void,
                            in_u(2) as usize as *mut c_void,
                            in_u(3) as usize as *mut c_void,
                        )?;
                        0
                    }
                    _ => return Ok(false),
                };
            }
        }
        4 if in_u(2) == 8 => {
            let (value, nl) = vec_datum_res(unsafe { &*p0.cast() }, b as u16, in_u(0) as u32, 0)?;
            a.u[0] = value;
            a.u[1] = u64::from(nl);
        }
        5 => {
            let ops = u2p(in_u(1));
            let src = pg::alloc_zero(struct_size(SZ_SIFTAGGSCANSRC))?;
            let m = in_u(2) as usize as *mut c_void;
            let nk = in_u(4) as i64;
            let nkeys = nk + i64::from(!m.is_null());
            crate::plan::host::client::fd_set_ptr(src, FD_SIFTAGGSCANSRC_SPEC, p0);
            crate::plan::host::client::fd_set_ptr(src, FD_SIFTAGGSCANSRC_HEAP, p1);
            crate::plan::host::client::fd_set_ptr(
                src,
                FD_SIFTAGGSCANSRC_INDEX,
                in_u(0) as usize as *mut c_void,
            );
            crate::plan::host::client::fd_set_ptr(
                src,
                FD_SIFTAGGSCANSRC_OPS,
                in_u(1) as usize as *mut c_void,
            );
            crate::plan::host::client::fd_set(src, FD_SIFTAGGSCANSRC_ROUTER, in_u(3));
            crate::plan::host::client::fd_set_ptr(
                src,
                FD_SIFTAGGSCANSRC_KEYS,
                in_u(5) as usize as *mut c_void,
            );
            crate::plan::host::client::fd_set(src, FD_SIFTAGGSCANSRC_NKEYS, nkeys as u64);
            crate::plan::host::client::fd_set(src, FD_SIFTAGGSCANSRC_RTKEYS, in_u(6));
            fd_set(src, FD_SIFTAGGSCANSRC_NRT, in_u(7));
            if !m.is_null() {
                let sk_n = in_u(5) + (nk as u64) * struct_size(SZ_SCANKEYDATA);
                invoke::void_ptr_i16_ptr(
                    sift_agg_scope_member_key as *mut c_void,
                    sk_n as usize as *mut c_void,
                    in_u(8),
                    m,
                )?;
            }
            let scan_callback = |group, method| field_pointer(field_pointer(ops, group), method);
            if in_u(12) != 0 {
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    scan_callback(FD_SIFTSTOREOPS_JSONB, FD_SIFTJSONBOPS_UNNEST_RUN),
                    p0,
                    in_u(9) as usize as *mut c_void,
                    p1,
                    in_u(0) as usize as *mut c_void,
                    in_u(5) as usize as *mut c_void,
                    nkeys as u64,
                    in_u(10) as usize as *mut c_void,
                    in_u(3) as usize as *mut c_void,
                    in_u(13) as usize as *mut c_void,
                    core::ptr::null_mut(),
                )?;
                a.u[0] = 0;
                return Ok(true);
            }
            let mut sb = u2p(in_u(11)).cast::<core::ffi::c_char>().cast_const();
            let w = if in_u(14) == 0 {
                invoke::int_ptr_ptr_ptr_i16_ptr_ptr_ptr(
                    sift_agg_par_run as *mut c_void,
                    src,
                    in_u(9) as usize as *mut c_void,
                    m,
                    in_u(8),
                    in_u(10) as usize as *mut c_void,
                    in_u(13) as usize as *mut c_void,
                    (&raw mut sb).cast(),
                )? as i64
            } else {
                0
            };
            if w == 0 {
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
                    scan_callback(FD_SIFTSTOREOPS_ZONE, FD_SIFTZONEOPS_SCAN_RUN),
                    p0,
                    in_u(9) as usize as *mut c_void,
                    p1,
                    in_u(0) as usize as *mut c_void,
                    in_u(5) as usize as *mut c_void,
                    nkeys as u64,
                    in_u(10) as usize as *mut c_void,
                    core::ptr::null_mut(),
                    0,
                    in_u(3) as usize as *mut c_void,
                    in_u(13) as usize as *mut c_void,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )?;
            }
            a.u[0] = w as u64;
            a.u[1] = (sb.cast_mut().cast::<c_void>()) as usize as u64;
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
                a.u[0] = m;
            } else if b <= 1 {
                let fp = fd_get(
                    u2p(sc),
                    if b != 0 {
                        FD_SIFTSCOPEOPS_BUILD_MEMBER_ROUTER
                    } else {
                        FD_SIFTSCOPEOPS_BUILD_ROUTER
                    },
                ) as usize as *mut c_void;
                let [a0, a1, a2, a3, a4, a5, a6] = core::array::from_fn(in_u);
                a.u[0] = (invoke::ptr_ptr_ptr_int_ptr_ptr_int_ptr(
                    fp,
                    a0 as usize as *mut c_void,
                    a1 as usize as *mut c_void,
                    a2,
                    a3 as usize as *mut c_void,
                    a4 as usize as *mut c_void,
                    a5,
                    a6 as usize as *mut c_void,
                )?) as usize as u64;
            } else if b == 2 {
                a.u[0] = (invoke::ptr_ptr_ptr_ptr(
                    field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_INTERSECT),
                    in_u(0) as usize as *mut c_void,
                    in_u(1) as usize as *mut c_void,
                    in_u(2) as usize as *mut c_void,
                )?) as usize as u64;
            } else if b == 3 {
                let (mut kp, mut tot) = (0i64, 0i64);
                invoke::void_ptr_ptr_ptr(
                    field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_COUNTS),
                    in_u(0) as usize as *mut c_void,
                    (&raw mut kp).cast(),
                    (&raw mut tot).cast(),
                )?;
                let rn = fd_ptr(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_NPARTS);
                a.u[0] = kp as u64;
                a.u[1] = tot as u64;
                a.u[2] = if !rn.is_null() {
                    invoke::u32_ptr(rn, in_u(0) as usize as *mut c_void)?
                } else {
                    0
                };
            } else if b == 4 {
                a.u[0] = invoke::bool_ptr_ptr(
                    field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTER_EQUAL),
                    in_u(0) as usize as *mut c_void,
                    in_u(1) as usize as *mut c_void,
                )?;
            } else if b == 5 {
                let scp = if in_u(5) != 0 { in_u(5) } else { sc };
                let kr = fd_ptr(u2p(scp), FD_SIFTSCOPEOPS_KEY_ROWS);
                let mut rw = 0u64;
                a.u[0] = if !kr.is_null() {
                    let [a0, a1, a2, a3, a4] = core::array::from_fn(in_u);
                    invoke::bool_u32_u32_int_ptr_int_ptr(
                        kr,
                        a0,
                        a1,
                        a2,
                        a3 as usize as *mut c_void,
                        a4,
                        (&raw mut rw).cast(),
                    )?
                } else {
                    0
                };
                a.u[1] = rw;
            } else if b == 6 {
                let rse = fd_ptr(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_SHARE_EST);
                let mut ex = 1.0f64;
                a.u[0] = if !rse.is_null() {
                    invoke::bool_u32_int_ptr_int_ptr(
                        rse,
                        in_u(0),
                        in_u(1),
                        in_u(2) as usize as *mut c_void,
                        in_u(3),
                        (&raw mut ex).cast(),
                    )?
                } else {
                    0
                };
                a.u[1] = ex.to_bits();
            } else {
                let (mut ord_v, mut ks, mut sm): (c_int, *mut c_void, u32) =
                    (0, ptr::null_mut(), 0);
                a.u[0] = invoke::bool_ptr_ptr_ptr_ptr_i16_i16_ptr_ptr_ptr(
                    field_pointer(u2p(sc), FD_SIFTSCOPEOPS_ROUTE_KEY),
                    in_u(0) as usize as *mut c_void,
                    in_u(1) as usize as *mut c_void,
                    in_u(2) as usize as *mut c_void,
                    in_u(3) as usize as *mut c_void,
                    in_u(4),
                    in_u(5),
                    (&raw mut ord_v).cast(),
                    (&raw mut ks).cast(),
                    (&raw mut sm).cast(),
                )?;
                a.u[1] = i64::from(ord_v) as u64;
                a.u[2] = (ks) as usize as u64;
                a.u[3] = u64::from(sm);
            }
        }
        7 => {
            if b == 2 {
                let fp = fd_ptr(a.p[0], FD_SIFTSCOPEOPS_KEY_SUMMARY_STATE);
                let (mut pub_v, mut dm, mut dlp) = (false, 0, 0.0f64);
                a.u[0] = if !fp.is_null() {
                    invoke::bool_u32_u32_int_ptr_int_ptr_ptr_ptr(
                        fp,
                        in_u(0),
                        in_u(1),
                        in_u(2),
                        in_u(3) as usize as *mut c_void,
                        in_u(4),
                        (&raw mut pub_v).cast(),
                        (&raw mut dm).cast(),
                        (&raw mut dlp).cast(),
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
                        let fp = fd_ptr(a.p[0], FD_SIFTSCOPEOPS_MEMBERS_COVERED);
                        if !fp.is_null() {
                            invoke::bool_u32_u32_int_i64_ptr_int(
                                fp,
                                in_u(0),
                                in_u(1),
                                in_u(2),
                                in_u(3),
                                in_u(4) as usize as *mut c_void,
                                in_u(5),
                            )?
                        } else {
                            0
                        }
                    }
                    1 => {
                        let fp = fd_ptr(a.p[0], FD_SIFTSCOPEOPS_TOPK_WINDOW_IN_REACH);
                        if !fp.is_null() {
                            let [a0, a1, a2, a3, a4, a5, a6] = core::array::from_fn(in_u);
                            invoke::bool_u32_u32_int_ptr_int_i64_int(
                                fp,
                                a0,
                                a1,
                                a2,
                                a3 as usize as *mut c_void,
                                a4,
                                a5,
                                a6,
                            )?
                        } else {
                            2
                        }
                    }
                    3 => {
                        let fp = fd_ptr(a.p[0], FD_SIFTSCOPEOPS_RING_COL);
                        if !fp.is_null() {
                            invoke::bool_ptr_int(fp, in_u(0) as usize as *mut c_void, in_u(1))?
                        } else {
                            0
                        }
                    }
                    4 => fd_get(a.p[0], FD_SIFTSCOPEOPS_EXEC),
                    5 => fd_get(
                        field_pointer(a.p[0], FD_SIFTSTOREOPS_SCOPE),
                        FD_SIFTSCOPEOPS_EXEC,
                    ),
                    _ => fd_get(a.p[0], FD_SIFTSTOREOPS_SCOPE),
                };
            } else {
                let arg = |i| in_u(i) as usize as *mut c_void;
                let none = core::ptr::null_mut();
                let o = a.p[0];
                a.u[0] = match b {
                    10 => invoke::bool_u32_bool_int_int(
                        field_pointer(o, FD_SIFTSTOREOPS_LEAF_HOLDS),
                        in_u(0),
                        u64::from(in_u(1) != 0),
                        in_u(2),
                        in_u(3),
                    )?,
                    11 => {
                        let fp = fd_ptr(o, FD_SIFTSTOREOPS_CACHED_OPEN);
                        if !fp.is_null() {
                            invoke::bool_u32(fp, in_u(0))?
                        } else {
                            0
                        }
                    }
                    12 => {
                        let ord = fd_ptr(o, FD_SIFTSTOREOPS_ORDER);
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
                            field_pointer(o, FD_SIFTSTOREOPS_JSONB),
                            FD_SIFTJSONBOPS_KEY_LEAF,
                        ),
                        in_u(0),
                        u64::from(in_u(1) != 0),
                        in_u(2),
                        in_u(3) as usize as *mut c_void,
                    )?,
                    14 => {
                        (invoke::ptr_ptr_ptr_ptr_ptr(
                            field_pointer(
                                field_pointer(o, FD_SIFTSTOREOPS_ZONE),
                                FD_SIFTZONEOPS_COMPILE_QUALS,
                            ),
                            in_u(0) as usize as *mut c_void,
                            in_u(1) as usize as *mut c_void,
                            in_u(2) as usize as *mut c_void,
                            in_u(3) as usize as *mut c_void,
                        )?) as usize as u64
                    }
                    15 => {
                        invoke::void_ptr_ptr_ptr(
                            field_pointer(
                                field_pointer(o, FD_SIFTSTOREOPS_ZONE),
                                FD_SIFTZONEOPS_BIND_QUALS,
                            ),
                            in_u(0) as usize as *mut c_void,
                            in_u(1) as usize as *mut c_void,
                            in_u(2) as usize as *mut c_void,
                        )?;
                        0
                    }
                    16 => {
                        invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                            field_pointer(
                                field_pointer(o, FD_SIFTSTOREOPS_ZONE),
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
                                field_pointer(o, FD_SIFTSTOREOPS_JSONB),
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
                                field_pointer(o, FD_SIFTSTOREOPS_SCOPE),
                                FD_SIFTSCOPEOPS_KEY_MEMBERS,
                            ),
                            in_u(0) as usize as *mut c_void,
                            in_u(1) as usize as *mut c_void,
                            in_u(2),
                            in_u(3) as usize as *mut c_void,
                            in_u(4),
                            in_u(5) as usize as *mut c_void,
                            in_u(6),
                            in_u(7),
                            in_u(8) as usize as *mut c_void,
                            in_u(9),
                            in_u(10) as usize as *mut c_void,
                            u64::from(in_u(11) != 0),
                            in_u(12) as usize as *mut c_void,
                            in_u(13) as usize as *mut c_void,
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
    let [p0, p1] = [a.p[0], a.p[1]];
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
            let g0 = snapshot::planner_settings();
            a.p[0] = invoke::ptr_ptr_int_ptr_ptr_ptr_ptr_int_ptr_int(
                tuplesort_begin_heap as *mut c_void,
                p0,
                2,
                cols.as_ptr().cast_mut().cast(),
                ops.as_ptr().cast_mut().cast(),
                colls.as_ptr().cast_mut().cast(),
                nf.as_ptr().cast_mut().cast(),
                g0.work_mem as u64,
                core::ptr::null_mut(),
                0,
            )?;
        }
        1 => {
            invoke::void_ptr_ptr(tuplesort_puttupleslot as *mut c_void, p0, p1)?;
        }
        2 => {
            invoke::void_ptr(tuplesort_performsort as *mut c_void, p0)?;
        }
        3 => {
            a.u[0] = invoke::bool_ptr_bool_bool_ptr_ptr(
                tuplesort_gettupleslot as *mut c_void,
                p0,
                1,
                0,
                p1,
                core::ptr::null_mut(),
            )?
        }
        4 => {
            invoke::void_ptr(tuplesort_end as *mut c_void, p0)?;
        }
        5 => {
            invoke::void_ptr(InstrEndLoop as *mut c_void, p0)?;
            let base = a.p[0];
            let nt = fd_get(base, FD_INSTRUMENTATION_NTUPLES);
            let nf1 = fd_get(base, FD_INSTRUMENTATION_NFILTERED1);
            let nf2 = fd_get(base, FD_INSTRUMENTATION_NFILTERED2);
            let nl = fd_get(base, FD_INSTRUMENTATION_NLOOPS);
            *a = SiftApArgs::default().with_d(&[
                f64::from_bits(nt),
                f64::from_bits(nf1),
                f64::from_bits(nf2),
                f64::from_bits(nl),
            ]);
        }
        6 => {
            a.u[0] =
                invoke::bool_ptr_ptr_ptr(planstate_tree_walker_impl as *mut c_void, p0, p1, a.p[2])?
        }
        7 => match a.i[0] {
            1 => {
                invoke::void_ptr_bool_ptr(
                    ExplainPropertyBool as *mut c_void,
                    p1,
                    u64::from(in_u(0) != 0),
                    p0,
                )?;
            }
            2 => {
                invoke::void_ptr_ptr_i64_ptr(
                    ExplainPropertyInteger as *mut c_void,
                    p1,
                    in_u(0) as usize as *mut c_void,
                    in_u(1),
                    p0,
                )?;
            }
            _ => {
                invoke::void_ptr_ptr_u64_ptr(
                    ExplainPropertyUInteger as *mut c_void,
                    p1,
                    in_u(0) as usize as *mut c_void,
                    in_u(1),
                    p0,
                )?;
            }
        },
        8 => a.p[0] = invoke::ptr_ptr_ptr(sift_mem_allocset_exact_create as *mut c_void, p0, p1)?,
        9 => {
            let rt = field_pointer(a.p[0], FD_ESTATE_ES_RANGE_TABLE);
            let rte = list_node(rt.cast(), a.u[1] as i64 - 1);
            a.u[0] = read::rte_relid(rte);
        }
        12 => {
            let ops = a.p[0];
            if a.i[0] == 0 {
                let mut pidx = 0u32;
                let fp = fd_ptr(
                    field_pointer(ops, FD_SIFTSTOREOPS_CONN),
                    FD_SIFTCONNOPS_CONN,
                );
                let [a0, a1, a2, a3, a4] = core::array::from_fn(in_u);
                a.i[0] = invoke::int_ptr_ptr_i16_u32_i16_ptr(
                    fp,
                    a0 as usize as *mut c_void,
                    a1 as usize as *mut c_void,
                    a2,
                    a3,
                    a4,
                    (&raw mut pidx).cast(),
                )? as i64;
                a.u[0] = u64::from(pidx);
            } else if a.i[0] == 1 {
                let mut bf = false;
                let fp = fd_ptr(
                    field_pointer(ops, FD_SIFTSTOREOPS_CONN),
                    FD_SIFTCONNOPS_PROOF,
                );
                a.p[0] = invoke::ptr_ptr_int_ptr_ptr(
                    fp,
                    in_u(0) as usize as *mut c_void,
                    in_u(1),
                    in_u(2) as usize as *mut c_void,
                    (&raw mut bf).cast(),
                )?;
                a.u[0] = u64::from(bf);
            } else if a.i[0] == 2 {
                let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
                let base = u2p(in_u(0));
                let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                let g0 = snapshot::planner_settings();
                let sq = invoke::ptr_ptr_ptr_ptr_ptr(
                    field_pointer(zn, FD_SIFTZONEOPS_COMPILE_QUALS),
                    in_u(1) as usize as *mut c_void,
                    iq,
                    jq,
                    g0.current_context,
                )?;
                invoke::void_ptr_ptr_ptr(
                    field_pointer(zn, FD_SIFTZONEOPS_BIND_QUALS),
                    in_u(1) as usize as *mut c_void,
                    sq,
                    in_u(2) as usize as *mut c_void,
                )?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    field_pointer(zn, FD_SIFTZONEOPS_SCAN_TABLE),
                    in_u(0) as usize as *mut c_void,
                    in_u(3) as usize as *mut c_void,
                    in_u(1) as usize as *mut c_void,
                    sq,
                    in_u(4) as usize as *mut c_void,
                    core::ptr::null_mut(),
                    0,
                    in_u(5) as usize as *mut c_void,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )?;
            } else {
                let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
                let base = u2p(in_u(0));
                let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                let (mut keys, mut rtkeys) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
                let (mut nkeys, mut nrt): (c_int, c_int) = (0, 0);
                invoke::void_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    sift_agg_qual_scankeys as *mut c_void,
                    in_u(1) as usize as *mut c_void,
                    jq,
                    in_u(3) as usize as *mut c_void,
                    iq,
                    0,
                    (&raw mut keys).cast(),
                    (&raw mut nkeys).cast(),
                    (&raw mut rtkeys).cast(),
                    (&raw mut nrt).cast(),
                )?;
                if nrt > 0 {
                    invoke::void_ptr_ptr_int(
                        ExecIndexEvalRuntimeKeys as *mut c_void,
                        in_u(2) as usize as *mut c_void,
                        rtkeys,
                        nrt as u64,
                    )?;
                }
                let rtr = invoke::ptr_ptr(
                    sift_agg_scope_router as *mut c_void,
                    in_u(0) as usize as *mut c_void,
                )?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
                    field_pointer(zn, FD_SIFTZONEOPS_SCAN_RUN),
                    in_u(0) as usize as *mut c_void,
                    in_u(4) as usize as *mut c_void,
                    in_u(5) as usize as *mut c_void,
                    in_u(3) as usize as *mut c_void,
                    keys,
                    nkeys as u64,
                    in_u(6) as usize as *mut c_void,
                    core::ptr::null_mut(),
                    0,
                    rtr,
                    in_u(7) as usize as *mut c_void,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )?;
            }
        }
        13 => a.u[0] = u64::from(inlines::is_parallel_worker()?),
        14 => a.u[0] = invoke::bool_ptr_ptr(field_pointer(a.p[0], FD_SIFTAGGSOURCE_NEXT), p0, p1)?,
        15 => {
            if a.i[0] == 1 {
                invoke::void_ptr_int_u64(
                    field_pointer(a.p[0], FD_SIFTAGGSOURCE_RAISE),
                    p0,
                    a.u[1],
                    a.u[2],
                )?;
            } else {
                invoke::void_ptr(field_pointer(a.p[0], FD_SIFTAGGSOURCE_CLOSE), p0)?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
