use crate::leaf::dispatch::*;
pub fn cd_op_dispatch(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    unsafe {
        match op {
            1 => {
                pg_call(231, io)?;
                io.u0 = sift_r3_host_guc_work_mem() as u64;
                io.b = sift_r3_host_current_subxid();
                io.i1 = crate::c::sift_host_limit_get(c"col_delta_max_pages".as_ptr(), 16);
                Ok(())
            }
            #[cfg(feature = "testing")]
            2 if io.a == 0 => {
                sift_test_cddir_v2_neg_hits += 1;
                Ok(())
            }
            #[cfg(feature = "testing")]
            2 if io.a == 1 => {
                sift_test_cddir_dsm_hits += 1;
                Ok(())
            }
            3 if io.a == 8 => {
                io.cp1 = sift_cd_pg_delta_changes(io.p1, io.b).cast();
                Ok(())
            }
            3 => {
                let st = &*io.cp0.cast::<CSiftF2Store>();
                let host = &*st.host;
                io.p2 = host
                    .build_col_remap
                    .expect("table host supplies column remapping")(
                    io.cp0.cast(),
                    io.p0.cast(),
                    io.p1.cast(),
                    io.p3.cast(),
                )
                .cast_mut()
                .cast();
                Ok(())
            }
            4 if io.a == 1 && io.b > 0 => {
                let x = &*io.p1.cast::<CSiftTblF2ExtraPrefix>();
                let m = (io.b as i32) + 7;
                io.b1 = sift_pg_base::pg::externs::bms_is_member(m, x.hot_blocking_attrs.cast());
                io.b2 = sift_pg_base::pg::externs::bms_is_member(m, x.summarized_attrs.cast());
                io.u0 = u64::from(sift_pg_base::pg::externs::bms_is_member(
                    m,
                    x.protected_attrs.cast(),
                ));
                Ok(())
            }
            4 if io.a == 2 => {
                let mut d = 0u64;
                sift_r3_rs_num64_datum(io.i0, io.b as u8, &mut d)?;
                let p = d as usize as *const u8;
                io.cp1 = p.cast();
                io.c = varlena_size_any(p);
                Ok(())
            }
            4 if io.a == 3 => {
                let mut a_io = CSiftF2PgIo {
                    p0: io.p0,
                    a: io.b,
                    b: 8,
                    ..Default::default()
                };
                pg_call(203, &mut a_io)?;
                let mut out = 0usize;
                sift_rs_f2_slot_patch_datum(
                    io.cp0.cast(),
                    a_io.p1,
                    (io.c >> 8) as i32,
                    (io.c & 0xFF) as u8,
                    io.p2,
                    io.p3.cast(),
                    &mut out,
                )?;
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
                pg_call(33, &mut bio)?;
                let mut s = bio.p1;
                if io.b0 {
                    for oid in rel_index_oids(io.p0.cast())? {
                        let mut sio = CSiftF2PgIo {
                            p0: io.p0,
                            p1: s,
                            cp0: io.cp0,
                            a: 5,
                            b: oid,
                            ..Default::default()
                        };
                        pg_call(33, &mut sio)?;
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
                pg_call(236, &mut sub)?;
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
                    sift_pg_base::guard::copy_opt(fi.p4.cast::<usize>(), vi.p4.cast::<usize>(), n);
                    sift_pg_base::guard::copy_opt(
                        fi.cp0.cast::<bool>(),
                        vi.cp0.cast_mut().cast::<bool>(),
                        n,
                    );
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
                pg_call(236, &mut info)?;
                let idxs = info.p2.cast::<*mut c_void>();
                for &idx in sift_pg_base::guard::opt_slice(idxs, info.b as usize) {
                    if sift_stage_has_pending(idx.cast()) {
                        sift_r3_stage_flush_with_deletes(idx.cast())?;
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
                pg_call(236, &mut sub)?;
                for p1 in [sub.p2, sub.p3] {
                    let _ = c_op_dispatch(
                        11,
                        &mut CSiftF2PgIo {
                            p1,
                            ..Default::default()
                        },
                    );
                }
                sift_host_free(io.p1);
                Ok(())
            }
            7 => match io.a {
                0 => {
                    let x = io.p1.cast::<CSiftXlog>();
                    sift_f2_pg_xlog_start_try(io.p0.cast(), x)?;
                    let buf = if io.b0 {
                        blk_new_inner(io.p0.cast(), io.b)?
                    } else {
                        io.b as i32
                    };
                    let flags = if io.b0 { GENERIC_XLOG_FULL_IMAGE } else { 0 };
                    let mut pg = ptr::null_mut();
                    sift_f2_pg_xlog_register_try(x, buf, flags, &mut pg)?;
                    io.p2 = pg.cast();
                    Ok(())
                }
                1 => xlog_done_inner(&mut *io.p1.cast::<CSiftXlog>()),
                2 => {
                    let nl = &mut *io.p1.cast::<CSiftNewPageLog>();
                    sift_xlog_catch_release(&mut nl.x, io.b, 0);
                    Ok(())
                }
                3 => sift_mf_pg_page_expect_snap_try(
                    io.p0.cast(),
                    io.p1.cast(),
                    io.b,
                    (io.c >> 16) as u16,
                    0,
                    io.u0 as u32,
                    io.u1,
                ),
                4 => {
                    let pg = io.cp0.cast::<u8>();
                    let lok = page_layout_ok(pg);
                    let (pt, fl, _, _) = page_opaque(pg);
                    let used = pg
                        .add(12)
                        .cast::<u16>()
                        .read_unaligned()
                        .saturating_sub(SIFT_PAGE_DATA_OFFSET as u16);
                    io.b0 = lok;
                    io.b = u32::from(pt) | (u32::from(fl) << 8);
                    io.c = u32::from(used);
                    io.b1 = lok && sift_page_sum_ok(pg);
                    Ok(())
                }
                5 => {
                    sift_page_init_part(io.p1.cast(), io.b, io.u0, io.c);
                    Ok(())
                }
                6 => {
                    let pg = io.p1.cast::<u8>();
                    pg.add(12)
                        .cast::<u16>()
                        .write_unaligned(SIFT_PAGE_DATA_OFFSET as u16 + (io.b as u16));
                    sift_page_seal(pg);
                    Ok(())
                }
                7 => {
                    sift_page_seal(io.p1.cast());
                    Ok(())
                }
                8 => {
                    io.i0 = i64::from(blk_new_inner(io.p0.cast(), io.b)?);
                    Ok(())
                }
                9 => {
                    let mut loc = CRelFileLocator::default();
                    sift_f2_pg_rel_info(
                        io.p0.cast(),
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
                    Ok(())
                }
                10 => {
                    let nl = &mut *io.p1.cast::<CSiftNewPageLog>();
                    io.p2 = newlog_page_inner(nl, io.b)?.cast();
                    Ok(())
                }
                11 => newlog_end_inner(&mut *io.p1.cast::<CSiftNewPageLog>()),
                12 => {
                    let nl = &mut *io.p1.cast::<CSiftNewPageLog>();
                    *nl = CSiftNewPageLog {
                        index: io.p0.cast(),
                        x: CSiftXlog::default(),
                    };
                    Ok(())
                }
                13 => {
                    let pg = io.cp0.cast::<u8>();
                    let (_, _, pid, pgen) = page_opaque(pg);
                    io.u0 = pgen;
                    io.b = pid;
                    io.u1 = page_lsn(pg);
                    Ok(())
                }
                14 => {
                    let pm = io.cp0.cast::<u8>();
                    io.u0 = pm.add(8).cast::<u64>().read_unaligned();
                    io.b = pm.add(32).cast::<u32>().read_unaligned();
                    io.u1 = pm.add(128).cast::<usize>().read_unaligned() as u64;
                    Ok(())
                }
                15 => {
                    io.p2 = (*io.p1.cast::<crate::types::CSiftTxnStageHostFields>())
                        .host_stage
                        .cast();
                    Ok(())
                }
                16 => {
                    let ts = &mut *io.p1.cast::<crate::types::CSiftTxnStageHostFields>();
                    ts.host_stage = io.p2.cast();
                    if !io.b0 {
                        ts.host_event = io.p3.cast();
                        ts.host_holds_in = io.cp0.cast();
                    }
                    Ok(())
                }
                17 => {
                    let p =
                        &mut (*io.p1.cast::<crate::types::CSiftTxnStageHostFields>()).host_pending;
                    *p = if io.b == 1 {
                        *p + 1
                    } else if io.b == 2 {
                        io.c
                    } else {
                        0
                    };
                    Ok(())
                }
                _ => pg_call(230 + op, io),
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
                1 | 2 => pg_call(220, io),
                4 => {
                    io.u0 = sift_r3_host_mcxt_allocated(io.p1.cast(), true) as u64;
                    Ok(())
                }
                5 => {
                    sift_mem_delete_release(io.p1.cast());
                    Ok(())
                }
                6 => {
                    sift_f2_pg_epq_arm_xact();
                    Ok(())
                }
                7 => {
                    io.u0 = sift_host_hash_bytes_ext(io.cp0.cast(), io.b as usize, 0);
                    Ok(())
                }
                _ => pg_call(230 + op, io),
            },
            _ => pg_call(230 + op, io),
        }
    }
}
