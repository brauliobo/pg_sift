use super::*;

pub fn cd_op_dispatch(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    match op {
        1 => {
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(231, io, eb) })?;
            io.u0 = unsafe { sift_r3_host_guc_work_mem() } as u64;
            io.b = unsafe { sift_r3_host_current_subxid() };
            io.i1 =
                unsafe { crate::c_host::sift_host_limit_get(c"col_delta_max_pages".as_ptr(), 16) };
            Ok(())
        }
        #[cfg(feature = "testing")]
        2 if io.a == 0 => {
            unsafe { sift_test_cddir_v2_neg_hits += 1 };
            Ok(())
        }
        #[cfg(feature = "testing")]
        2 if io.a == 1 => {
            unsafe { sift_test_cddir_dsm_hits += 1 };
            Ok(())
        }
        3 if io.a == 8 => {
            io.cp1 = unsafe { sift_cd_pg_delta_changes(io.p1, io.b) }.cast();
            Ok(())
        }
        3 => {
            let st = unsafe { &*io.cp0.cast::<CSiftF2Store>() };
            let host = unsafe { &*st.host.cast::<CSiftF2HostOps>() };
            io.p2 = unsafe { (host.build_col_remap)(io.cp0, io.p0, io.p1, io.p3) }.cast_mut();
            Ok(())
        }
        4 if io.a == 1 && io.b > 0 => {
            let x = unsafe { &*io.p1.cast::<CSiftTblF2ExtraPrefix>() };
            let m = (io.b as c_int) + 7;
            io.b1 = unsafe { sift_pg_base::pg::externs::bms_is_member(m, x.hot_blocking_attrs) };
            io.b2 = unsafe { sift_pg_base::pg::externs::bms_is_member(m, x.summarized_attrs) };
            io.u0 = u64::from(unsafe {
                sift_pg_base::pg::externs::bms_is_member(m, x.protected_attrs)
            });
            Ok(())
        }
        4 if io.a == 2 => {
            let mut d = 0u64;
            host_try(|eb| unsafe { sift_r3_rs_num64_datum(io.i0, io.b as u8, &mut d, eb) })?;
            let p = d as usize as *const u8;
            io.cp1 = p.cast();
            io.c = unsafe { varlena_size_any(p) };
            Ok(())
        }
        4 if io.a == 3 => {
            let mut a_io = CSiftF2PgIo {
                p0: io.p0,
                a: io.b,
                b: 8,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(203, &mut a_io, eb) })?;
            let mut out = 0usize;
            host_try(|eb| unsafe {
                sift_rs_f2_slot_patch_datum(
                    io.cp0,
                    a_io.p1,
                    (io.c >> 8) as c_int,
                    (io.c & 0xFF) as u8,
                    io.p2,
                    io.p3,
                    &mut out,
                    eb,
                )
            })?;
            io.u0 = out as u64;
            Ok(())
        }
        5 => {
            let mut bio = CSiftF2PgIo {
                p0: io.p0,
                cp1: io.cp1,
                a: 6,
                b: io.a,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(33, &mut bio, eb) })?;
            let mut s = bio.p1;
            if io.b0 {
                for oid in rel_index_oids(io.p0)? {
                    let mut sio = CSiftF2PgIo {
                        p0: io.p0,
                        p1: s,
                        cp0: io.cp0,
                        a: 5,
                        b: oid,
                        ..Default::default()
                    };
                    host_try(|eb| unsafe { sift_f2_pg_c_op_try(33, &mut sio, eb) })?;
                    s = sio.p1;
                }
            }
            io.p1 = s;
            Ok(())
        }
        6 if io.a == 0 => {
            let mut fs_io = CSiftF2PgIo {
                p0: io.p0,
                b0: true,
                ..Default::default()
            };
            let mut vs_io = CSiftF2PgIo {
                p0: io.p0,
                b0: false,
                ..Default::default()
            };
            d_op_dispatch(7, &mut fs_io)?;
            d_op_dispatch(7, &mut vs_io)?;
            let mut sub = CSiftF2PgIo {
                a: 0,
                p0: io.p0,
                p2: fs_io.p1,
                p3: vs_io.p1,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(236, &mut sub, eb) })?;
            let mut vi = CSiftF2PgIo {
                p1: vs_io.p1,
                ..Default::default()
            };
            d2_op_dispatch(1, &mut vi)?;
            io.p1 = sub.p1;
            io.p2 = fs_io.p1;
            io.p3 = vs_io.p1;
            io.b = vi.a;
            Ok(())
        }
        6 if io.a == 1 => {
            let (fs, vs) = (io.p2, io.p3);
            let mut fi = CSiftF2PgIo {
                p1: fs,
                ..Default::default()
            };
            let mut vi = CSiftF2PgIo {
                p1: vs,
                ..Default::default()
            };
            d2_op_dispatch(1, &mut fi)?;
            d2_op_dispatch(1, &mut vi)?;
            c_op_dispatch(
                28,
                &mut CSiftF2PgIo {
                    p1: vs,
                    ..Default::default()
                },
            )?;
            let n = fi.a as usize;
            if n > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(fi.p4.cast::<usize>(), vi.p4.cast::<usize>(), n);
                    ptr::copy_nonoverlapping(
                        fi.cp0.cast::<bool>(),
                        vi.cp0.cast_mut().cast::<bool>(),
                        n,
                    );
                }
            }
            d2_op_dispatch(
                2,
                &mut CSiftF2PgIo {
                    p1: vs,
                    a: 5,
                    ..Default::default()
                },
            )
        }
        6 if io.a == 3 => {
            c_op_dispatch(
                28,
                &mut CSiftF2PgIo {
                    p1: io.p2,
                    ..Default::default()
                },
            )?;
            c_op_dispatch(
                28,
                &mut CSiftF2PgIo {
                    p1: io.p3,
                    ..Default::default()
                },
            )
        }
        6 if io.a == 4 => {
            let mut info = CSiftF2PgIo {
                a: 4,
                p1: io.p1,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(236, &mut info, eb) })?;
            let idxs = info.p2.cast::<*mut c_void>();
            for i in 0..info.b as usize {
                let idx = unsafe { *idxs.add(i) };
                if unsafe { sift_stage_has_pending(idx) } {
                    host_try(|eb| unsafe { sift_r3_stage_flush_with_deletes(idx, eb) })?;
                }
            }
            Ok(())
        }
        6 if io.a == 5 => {
            let mut sub = CSiftF2PgIo {
                a: 5,
                p1: io.p1,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(236, &mut sub, eb) })?;
            let _ = c_op_dispatch(
                11,
                &mut CSiftF2PgIo {
                    p1: sub.p2,
                    ..Default::default()
                },
            );
            let _ = c_op_dispatch(
                11,
                &mut CSiftF2PgIo {
                    p1: sub.p3,
                    ..Default::default()
                },
            );
            unsafe { sift_host_free(io.p1) };
            Ok(())
        }
        7 => match io.a {
            0 => {
                let x = io.p1.cast::<CSiftXlog>();
                host_try(|eb| unsafe { sift_f2_pg_xlog_start_try(io.p0, x, eb) })?;
                let buf = if io.b0 {
                    blk_new_inner(io.p0, io.b)?
                } else {
                    io.b as i32
                };
                let flags = if io.b0 { GENERIC_XLOG_FULL_IMAGE } else { 0 };
                let mut pg = ptr::null_mut();
                host_try(|eb| unsafe { sift_f2_pg_xlog_register_try(x, buf, flags, &mut pg, eb) })?;
                io.p2 = pg.cast();
                Ok(())
            }
            1 => xlog_done_inner(unsafe { &mut *io.p1.cast::<CSiftXlog>() }),
            2 => {
                let nl = unsafe { &mut *io.p1.cast::<CSiftNewPageLog>() };
                unsafe { sift_xlog_catch_release(&mut nl.x, io.b, 0) };
                Ok(())
            }
            3 => host_try(|eb| unsafe {
                sift_mf_pg_page_expect_snap_try(
                    io.p0,
                    io.p1.cast(),
                    io.b,
                    (io.c >> 16) as u16,
                    0,
                    io.u0 as u32,
                    io.u1,
                    eb,
                )
            }),
            4 => {
                let pg = io.cp0.cast::<u8>();
                let lok = unsafe { page_layout_ok(pg) };
                let (pt, fl, _, _) = unsafe { page_opaque(pg) };
                let used = unsafe { *pg.add(12).cast::<u16>() }
                    .saturating_sub(SIFT_PAGE_DATA_OFFSET as u16);
                io.b0 = lok;
                io.b = u32::from(pt) | (u32::from(fl) << 8);
                io.c = u32::from(used);
                io.b1 = lok && unsafe { sift_page_sum_ok(pg) };
                Ok(())
            }
            5 => {
                unsafe { sift_page_init_part(io.p1.cast(), io.b, io.u0, io.c) };
                Ok(())
            }
            6 => {
                let pg = io.p1.cast::<u8>();
                unsafe {
                    *pg.add(12).cast::<u16>() = SIFT_PAGE_DATA_OFFSET as u16 + (io.b as u16);
                    sift_page_seal(pg);
                }
                Ok(())
            }
            7 => {
                unsafe { sift_page_seal(io.p1.cast()) };
                Ok(())
            }
            8 => {
                io.i0 = i64::from(blk_new_inner(io.p0, io.b)?);
                Ok(())
            }
            9 => {
                let mut loc = CRelFileLocator::default();
                unsafe {
                    sift_f2_pg_rel_info(
                        io.p0,
                        &mut loc,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    let c1 = sift_part_append_counter(&loc, io.b);
                    let c2 = sift_part_cd_append_counter(&loc, io.b);
                    if !c1.is_null() {
                        (*c1).fetch_add(1, Ordering::SeqCst);
                        (*c2).fetch_add(1, Ordering::SeqCst);
                    }
                }
                Ok(())
            }
            10 => {
                let nl = unsafe { &mut *io.p1.cast::<CSiftNewPageLog>() };
                io.p2 = newlog_page_inner(nl, io.b)?.cast();
                Ok(())
            }
            11 => newlog_end_inner(unsafe { &mut *io.p1.cast::<CSiftNewPageLog>() }),
            12 => {
                let nl = unsafe { &mut *io.p1.cast::<CSiftNewPageLog>() };
                *nl = CSiftNewPageLog {
                    index: io.p0,
                    x: CSiftXlog::default(),
                };
                Ok(())
            }
            13 => {
                let pg = io.cp0.cast::<u8>();
                let (_, _, pid, pgen) = unsafe { page_opaque(pg) };
                io.u0 = pgen;
                io.b = pid;
                io.u1 = unsafe { page_lsn(pg) };
                Ok(())
            }
            14 => {
                let pm = io.cp0.cast::<u8>();
                unsafe {
                    io.u0 = *pm.add(8).cast::<u64>();
                    io.b = *pm.add(32).cast::<u32>();
                    io.u1 = *pm.add(128).cast::<usize>() as u64;
                }
                Ok(())
            }
            15 => {
                io.p2 = unsafe { *io.p1.cast::<u8>().add(544).cast::<*mut c_void>() };
                Ok(())
            }
            16 => {
                let ts = io.p1.cast::<u8>();
                unsafe {
                    *ts.add(544).cast::<*mut c_void>() = io.p2;
                    if !io.b0 {
                        *ts.add(552).cast::<*mut c_void>() = io.p3;
                        *ts.add(560).cast::<*const c_void>() = io.cp0;
                    }
                }
                Ok(())
            }
            17 => {
                let p = unsafe { io.p1.cast::<u8>().add(584).cast::<c_int>() };
                unsafe {
                    *p = if io.b == 1 {
                        *p + 1
                    } else if io.b == 2 {
                        io.c as c_int
                    } else {
                        0
                    };
                }
                Ok(())
            }
            _ => host_try(|eb| unsafe { sift_f2_pg_c_op_try(230 + op, io, eb) }),
        },
        8 => match io.a {
            0 => {
                let mut sio = CSiftF2PgIo {
                    p1: io.p1,
                    b1: true,
                    ..Default::default()
                };
                d2_op_dispatch(6, &mut sio)?;
                io.u0 = sio.u2;
                io.b0 = sio.b0;
                io.b = sio.u1 as u32;
                io.c = sio.i0 as u32;
                io.p2 = sio.p2;
                io.p3 = sio.p3;
                Ok(())
            }
            1 | 2 => host_try(|eb| unsafe { sift_f2_pg_c_op_try(220, io, eb) }),
            4 => {
                io.u0 = unsafe { sift_r3_host_mcxt_allocated(io.p1, true) } as u64;
                Ok(())
            }
            5 => {
                unsafe { sift_mem_delete_release(io.p1) };
                Ok(())
            }
            6 => {
                unsafe { sift_f2_pg_epq_arm_xact() };
                Ok(())
            }
            7 => {
                io.u0 = unsafe { sift_host_hash_bytes_ext(io.cp0.cast(), io.b as usize, 0) };
                Ok(())
            }
            _ => host_try(|eb| unsafe { sift_f2_pg_c_op_try(230 + op, io, eb) }),
        },
        _ => host_try(|eb| unsafe { sift_f2_pg_c_op_try(230 + op, io, eb) }),
    }
}
