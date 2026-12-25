use super::*;

pub(crate) unsafe fn am_rewrite_rows_try(
    o: *mut c_void,
    n: *mut c_void,
    ox: u32,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let r = rw_run(o, n, ox, false)?;
        unsafe { *out = r.live + r.recently_dead };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn am_copy_for_cluster_try(
    o: *mut c_void,
    n: *mut c_void,
    ox: u32,
    xc: *mut u32,
    mc: *mut u32,
    nt: *mut f64,
    tv: *mut f64,
    td: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut info = CSiftF2PgIo {
            p0: o,
            ..Default::default()
        };
        c_op(9, &mut info)?;
        let r = rw_run(o, n, ox, info.c == SIFT_FORMAT2_MAJOR)?;
        c_op(9, &mut info)?;
        unsafe {
            *xc = ox;
            *mc = info.b;
            *nt = r.live + r.recently_dead;
            *tv = r.vacuumed;
            *td = r.recently_dead;
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn am_index_build_try(
    tr: *mut c_void,
    ir: *mut c_void,
    ii: *mut c_void,
    allow_sync: bool,
    progress: bool,
    sb: u32,
    nb: u32,
    cb_p: *const c_void,
    cs: *mut c_void,
    mut sc: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut setup = CSiftF2PgIo {
            p0: tr,
            p1: ii,
            p2: ir,
            ..Default::default()
        };
        c_op(17, &mut setup)?;
        let (es, sl, pred, conc, ja, report_ok) = (
            setup.p3,
            setup.p4,
            setup.p2,
            setup.b0,
            !setup.b0 && setup.b1,
            setup.b2,
        );
        let own = sc.is_null();
        let mut reg_snap = ptr::null_mut();
        let mut owned_any = ptr::null_mut();
        let mut rt = 0i64;
        let mut rep = 0i64;
        let mut saw_cd = false;
        let res = (|| -> Result<(), SiftError> {
            if own {
                if conc {
                    let mut rs = CSiftF2PgIo::default();
                    c_op(20, &mut rs)?;
                    reg_snap = rs.p1;
                }
                unsafe { sift_f2_pg_point(c"sift-tbl-index-build-snapshot".as_ptr()) };
                let mut sc_io = CSiftF2PgIo {
                    p0: tr,
                    p1: reg_snap,
                    a: if conc { 0 } else { 2 },
                    b0: true,
                    b1: allow_sync,
                    ..Default::default()
                };
                c_op(12, &mut sc_io)?;
                sc = sc_io.p2;
                owned_any = sc_io.p3;
                if sb != 0 || nb != INVALID_BLOCK_NUMBER {
                    let lo_u64 = (u64::from(sb) << 16) | 1;
                    let hi_b = if nb == INVALID_BLOCK_NUMBER {
                        INVALID_BLOCK_NUMBER - 1
                    } else {
                        sb + nb - 1
                    };
                    let hi_u64 = (u64::from(hi_b) << 16) | 0xFFFF;
                    host_try(|eb| unsafe {
                        sift_rs_tbl_f2_scan_set_tidrange(sc, lo_u64, hi_u64, eb)
                    })?;
                }
            } else {
                let mut si = CSiftF2PgIo {
                    p1: sc,
                    ..Default::default()
                };
                c_op(45, &mut si)?;
                if si.a as c_int == SNAPSHOT_ANY {
                    let mut sc_io = CSiftF2PgIo {
                        p0: tr,
                        a: 2,
                        ..Default::default()
                    };
                    c_op(12, &mut sc_io)?;
                    owned_any = sc_io.p3;
                    let _ = c_op(
                        14,
                        &mut CSiftF2PgIo {
                            p1: sc_io.p2,
                            ..Default::default()
                        },
                    );
                    host_try(|eb| unsafe { sift_rs_tbl_f2_scan_set_snapshot(sc, owned_any, eb) })?;
                }
            }
            if ja {
                let mut ss_io = CSiftF2PgIo {
                    a: 5,
                    ..Default::default()
                };
                crate::r3_tbl2_ffi::pg_leaf::d2_op(7, &mut ss_io)?;
                unsafe { sift_tbl_f2_scan_judge_alive(sc, ss_io.p1) };
            }
            let mut si = CSiftF2PgIo {
                p1: sc,
                ..Default::default()
            };
            c_op(45, &mut si)?;
            let pr = (progress || si.b0) && report_ok;
            while scan_next_slot(sc, sl)? {
                rt += 1;
                if pr && rt - rep == SIFT_TBL_PROGRESS_ROWS {
                    c_op(
                        22,
                        &mut CSiftF2PgIo {
                            i0: rt - rep,
                            ..Default::default()
                        },
                    )?;
                    rep = rt;
                }
                let alive = !ja || unsafe { sift_tbl_f2_scan_row_alive(sc) };
                let mut ins_io = CSiftF2PgIo {
                    p0: tr,
                    p1: es,
                    p2: pred,
                    p3: ii,
                    p4: sl,
                    cp0: cb_p,
                    cp1: ir,
                    u0: cs as usize as u64,
                    a: 0,
                    b1: alive,
                    ..Default::default()
                };
                c_op(19, &mut ins_io)?;
            }
            if pr && rt > rep {
                c_op(
                    22,
                    &mut CSiftF2PgIo {
                        i0: rt - rep,
                        ..Default::default()
                    },
                )?;
            }
            saw_cd = !conc && unsafe { sift_tbl_f2_scan_saw_col_delta(sc) };
            Ok(())
        })();
        if !sc.is_null() {
            let _ = c_op(
                14,
                &mut CSiftF2PgIo {
                    p1: sc,
                    ..Default::default()
                },
            );
        }
        if !reg_snap.is_null() {
            let _ = c_op(
                21,
                &mut CSiftF2PgIo {
                    p1: reg_snap,
                    ..Default::default()
                },
            );
        }
        if !owned_any.is_null() {
            unsafe { sift_host_free(owned_any) };
        }
        let _ = c_op(
            18,
            &mut CSiftF2PgIo {
                p1: ii,
                p2: es,
                p3: sl,
                b0: saw_cd,
                ..Default::default()
            },
        );
        res?;
        unsafe { *out = rt as f64 };
        Ok(())
    })
}

pub(crate) unsafe fn am_index_validate_try(
    tr: *mut c_void,
    ir: *mut c_void,
    ii: *mut c_void,
    sn: *mut c_void,
    st_in: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut setup = CSiftF2PgIo {
            p0: tr,
            p1: ii,
            p2: ir,
            ..Default::default()
        };
        c_op(17, &mut setup)?;
        let (es, sl, pred, is_derived) = (setup.p3, setup.p4, setup.p2, setup.a != 0);
        if is_derived {
            let _ = c_op(
                18,
                &mut CSiftF2PgIo {
                    p1: ii,
                    p2: es,
                    p3: sl,
                    ..Default::default()
                },
            );
            return Ok(());
        }
        let mut sc_io = CSiftF2PgIo {
            p0: tr,
            p1: sn,
            a: 0,
            ..Default::default()
        };
        c_op(12, &mut sc_io)?;
        let sc = sc_io.p2;
        let mut nb = 0u64;
        host_try(|eb| unsafe { sift_rs_tbl_f2_nvblocks(tr, &mut nb, eb) })?;
        let bd = ((unsafe { sift_mem_maint_kb() } as u64) * 1024 / 3).min(MAX_ALLOC_SIZE as u64)
            as usize;
        let mut step = 1u64;
        let bmp = unsafe { sift_rs_f2_val_bmp_new(nb, bd, &mut step) };
        let res = (|| -> Result<(), SiftError> {
            let mut ts = CSiftF2PgIo {
                p1: st_in,
                a: 0,
                ..Default::default()
            };
            c_op(23, &mut ts)?;
            let mut hi_v = ts.b0;
            let mut iv = ts.u0;
            let mut fr = 0u64;
            let mut htups = 0u64;
            let mut inserted = 0u64;
            while fr < nb {
                let f1 = if hi_v { iv >> 16 } else { nb };
                let to = if f1 > fr { f1 } else { (fr + step).min(nb) };
                let mut lo = CItemPointerData {
                    bi_hi: (fr >> 16) as u16,
                    bi_lo: fr as u16,
                    ip_posid: 1,
                };
                let hi_b = to - 1;
                let mut hi = CItemPointerData {
                    bi_hi: (hi_b >> 16) as u16,
                    bi_lo: hi_b as u16,
                    ip_posid: SIFT_TBL_ROWS_PER_VBLOCK as u16,
                };
                if f1 == fr {
                    unsafe { sift_rs_f2_val_bmp_clear(bmp) };
                }
                while hi_v && iv < (to << 16) {
                    let mut dec = CSiftF2PgIo {
                        p1: st_in,
                        a: 1,
                        u0: iv,
                        ..Default::default()
                    };
                    c_op(23, &mut dec)?;
                    let blk = (dec.u1 >> 16) as u32;
                    let off = (dec.u1 & 0xFFFF) as u16;
                    unsafe { sift_rs_f2_val_bmp_mark(bmp, blk, off, fr) };
                    let mut nx = CSiftF2PgIo {
                        p1: st_in,
                        a: 0,
                        ..Default::default()
                    };
                    c_op(23, &mut nx)?;
                    hi_v = nx.b0;
                    iv = nx.u0;
                }
                host_try(|eb| unsafe {
                    sift_rs_tbl_f2_validate_window(
                        sc,
                        ptr::from_mut(&mut lo).cast(),
                        ptr::from_mut(&mut hi).cast(),
                        eb,
                    )
                })?;
                while scan_next_slot(sc, sl)? {
                    htups += 1;
                    let tid = unsafe { sift_f2_pg_slot_tid(sl) };
                    if f1 == fr
                        && unsafe {
                            sift_rs_f2_val_bmp_test(
                                bmp,
                                (tid >> 16) as u32,
                                (tid & 0xFFFF) as u16,
                                fr,
                            )
                        }
                    {
                        continue;
                    }
                    let mut ins_io = CSiftF2PgIo {
                        p0: tr,
                        p1: es,
                        p2: pred,
                        p3: ii,
                        p4: sl,
                        cp1: ir,
                        a: 1,
                        ..Default::default()
                    };
                    c_op(19, &mut ins_io)?;
                    if ins_io.b0 {
                        inserted += 1;
                    }
                }
                fr = to;
            }
            c_op(
                23,
                &mut CSiftF2PgIo {
                    p1: st_in,
                    a: 2,
                    u0: htups,
                    u1: inserted,
                    ..Default::default()
                },
            )?;
            Ok(())
        })();
        unsafe { sift_rs_f2_val_bmp_free(bmp) };
        let _ = c_op(
            14,
            &mut CSiftF2PgIo {
                p1: sc,
                ..Default::default()
            },
        );
        let _ = c_op(
            18,
            &mut CSiftF2PgIo {
                p1: ii,
                p2: es,
                p3: sl,
                ..Default::default()
            },
        );
        res
    })
}

/* ---- Vacuum runs merge & spool I/O ---- */

#[repr(C)]
struct CSiftVacKey {
    xid: u64,
    gen_id: u64,
    part_xid: u64,
    part_gen: u64,
    lo: [u8; SIFT_BOUND_BYTES],
}

#[repr(C)]
pub struct CSiftVacRuns {
    pub(crate) pool: *mut c_void,
    pub(crate) file: [*mut c_void; 2],
    last: CSiftVacKey,
    pub(crate) runs: u32,
    by_key: bool,
    hosts: bool,
    strays: bool,
    maintenance: bool,
}

#[repr(C)]
struct CSiftVacItem {
    part: CSiftPartDesc,
    xid: u64,
    gen_id: u64,
}

enum StrayTreeBuf {
    Mem(Vec<CStrayRange>),
    Disk(*mut c_void),
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_runs_add(
    runs_p: *mut CSiftVacRuns,
    page_p: *mut CSiftSourcePage,
) {
    let runs = unsafe { &mut *runs_p };
    let page = unsafe { &mut *page_p };
    let slice = if page.n > 0 {
        unsafe {
            core::slice::from_raw_parts_mut(
                page.parts.as_mut_ptr().cast::<CSiftPartDesc>(),
                page.n as usize,
            )
        }
    } else {
        &mut []
    };
    slice.sort_by(|a, b| {
        a.min_xid
            .cmp(&b.min_xid)
            .then_with(|| a.part_gen.cmp(&b.part_gen))
    });
    for d in slice.iter() {
        let xid = d.min_xid;
        let pgen = d.part_gen;
        let key = CSiftVacKey {
            xid,
            gen_id: pgen,
            part_xid: xid,
            part_gen: pgen,
            lo: d.key_lo,
        };
        runs.hosts |= d.nbytes >= SIFT_COMPACT_STRAY_BYTES;
        runs.strays |= d.nbytes < SIFT_COMPACT_STRAY_BYTES;
        if runs.runs == 0
            || unsafe {
                sift_rs_vac_key_cmp(
                    runs.by_key,
                    ptr::from_ref(&runs.last).cast(),
                    ptr::from_ref(&key).cast(),
                )
            } > 0
        {
            runs.runs += 1;
        }
        let slot = ((runs.runs - 1) % 2) as usize;
        if runs.file[slot].is_null() {
            runs.file[slot] = unsafe { sift_spool_pool(runs.pool) };
        }
        unsafe {
            sift_spool_write(
                runs.file[slot],
                ptr::from_ref(d).cast(),
                size_of::<CSiftPartDesc>(),
            );
            sift_spool_write(runs.file[slot], ptr::from_ref(&xid).cast(), 8);
            sift_spool_write(runs.file[slot], ptr::from_ref(&pgen).cast(), 8);
        }
        runs.last = key;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vac_runs_finish(runs_p: *mut CSiftVacRuns) -> *mut c_void {
    let runs = unsafe { &mut *runs_p };
    let out = unsafe {
        sift_vac_runs_finish_rs(
            runs.pool,
            runs.file[0],
            runs.file[1],
            runs.runs,
            runs.by_key,
            runs.hosts && runs.strays,
            size_of::<CSiftVacItem>(),
        )
    };
    runs.file[0] = out;
    runs.file[1] = ptr::null_mut();
    runs.runs = u32::from(!out.is_null());
    out
}

pub(crate) unsafe fn vac_spool_io_try(
    pool: *mut c_void,
    op: c_int,
    io_p: *mut CVacSpoolIo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let io = unsafe { &mut *io_p };
        match op {
            1 => io.p0 = unsafe { sift_spool_pool(pool) },
            2 => unsafe { sift_spool_close(io.p0) },
            3 => unsafe { sift_spool_rewind(io.p0) },
            4 => io.a = unsafe { sift_spool_len(io.p0) } / (size_of::<CSiftVacItem>() as u64),
            5 => unsafe { sift_spool_seek(io.p0, io.a * (size_of::<CSiftVacItem>() as u64)) },
            6 => {
                let it = unsafe { &mut *io.p1.cast::<CSiftVacItem>() };
                unsafe { sift_spool_read(io.p0, io.p1, size_of::<CSiftVacItem>()) };
                io.meta = CVacItemMeta {
                    nbytes: it.part.nbytes,
                    xid: it.xid,
                    gen_id: it.gen_id,
                    part_xid: it.part.min_xid,
                    part_gen: it.part.part_gen,
                    lo: it.part.key_lo,
                    hi: it.part.key_hi,
                };
            }
            7 => {
                let it = unsafe { &*io.p1.cast::<CSiftVacItem>() };
                unsafe {
                    sift_spool_write(
                        io.p0,
                        ptr::from_ref(&it.part).cast(),
                        size_of::<CSiftPartDesc>(),
                    );
                    sift_spool_write(io.p0, ptr::from_ref(&io.a).cast(), 8);
                    sift_spool_write(io.p0, ptr::from_ref(&io.b).cast(), 8);
                }
            }
            8 => host_try(|eb| unsafe { sift_f2_pg_check_interrupts_try(eb) })?,
            9..=11 => c_op(
                27,
                &mut CSiftF2PgIo {
                    a: op as u32,
                    u0: io.a,
                    u1: io.b,
                    ..Default::default()
                },
            )?,
            12 => {
                let tb = if io.a as usize <= 16 * 1024 / size_of::<CStrayRange>() {
                    StrayTreeBuf::Mem(vec![
                        CStrayRange {
                            lo: [0; SIFT_BOUND_BYTES],
                            hi: [0; SIFT_BOUND_BYTES],
                            live: false
                        };
                        io.a as usize
                    ])
                } else {
                    let mut f = CSiftF2PgIo::default();
                    c_op(24, &mut f)?;
                    StrayTreeBuf::Disk(f.p1)
                };
                io.p0 = Box::into_raw(Box::new(tb)).cast();
            }
            13 => {
                let tb = unsafe { Box::from_raw(io.p0.cast::<StrayTreeBuf>()) };
                if let StrayTreeBuf::Disk(f) = *tb {
                    c_op(
                        25,
                        &mut CSiftF2PgIo {
                            p1: f,
                            ..Default::default()
                        },
                    )?;
                }
            }
            14 | 15 => {
                let tb = unsafe { &mut *io.p0.cast::<StrayTreeBuf>() };
                match tb {
                    StrayTreeBuf::Mem(v) => {
                        if op == 15 {
                            v[io.a as usize] = io.range;
                        } else {
                            io.range = v[io.a as usize];
                        }
                    }
                    StrayTreeBuf::Disk(f) => {
                        let sz = size_of::<CStrayRange>() as u64;
                        c_op(
                            26,
                            &mut CSiftF2PgIo {
                                p1: *f,
                                cp0: ptr::from_ref(&io.range).cast(),
                                p2: ptr::from_mut(&mut io.range).cast(),
                                u0: io.a * sz,
                                u1: sz,
                                b0: op == 15,
                                ..Default::default()
                            },
                        )?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    })
}
