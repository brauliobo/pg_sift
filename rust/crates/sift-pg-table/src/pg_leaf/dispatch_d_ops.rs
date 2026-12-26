use super::*;

pub fn d_op_dispatch(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    match op {
        1 => {
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(101, io, eb) })?;
            let s = io.p1.cast::<u8>();
            unsafe {
                io.p2 = *s.add(pg_layout().slot_values).cast::<*mut c_void>();
                io.p3 = *s.add(pg_layout().slot_isnull).cast::<*mut c_void>();
            }
            Ok(())
        }
        2 => {
            unsafe {
                slot_unpack_tid(io.p1, io.u0);
                *io.p1
                    .cast::<u8>()
                    .add(pg_layout().slot_table_oid)
                    .cast::<u32>() = io.a;
            }
            Ok(())
        }
        3 => {
            let mut xio = CSiftF2PgIo {
                a: 0,
                ..Default::default()
            };
            lock_op(8, &mut xio)?;
            io.a = xio.u0 as u32;
            io.b = unsafe { sift_r3_host_current_subxid() };
            if !io.p0.is_null() {
                host_try(|eb| unsafe { sift_f2_pg_c_op_try(103, io, eb) })?;
            }
            Ok(())
        }
        5 => {
            let mut ctx = VbChunkCtx {
                rel: io.p0,
                exhausted: false,
                err: None,
            };
            let mut sub = CSiftF2PgIo {
                p0: io.p0,
                p1: dml_vb_chunk_cb as *mut c_void,
                p2: ptr::from_mut(&mut ctx).cast(),
                u0: io.u0,
                u1: io.u1,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(105, &mut sub, eb) })?;
            if let Some(e) = ctx.err {
                return Err(e);
            }
            io.u2 = sub.u2;
            io.u1 = sub.u1;
            io.b0 = ctx.exhausted;
            Ok(())
        }
        8 => {
            if io.b0 {
                io.b1 = io.cp0.is_null();
            } else {
                io.i0 = i64::from(unsafe {
                    sift_pg_base::pg::externs::bms_next_member(io.cp0, io.i0 as c_int)
                });
            }
            Ok(())
        }
        11 => {
            let blk = (io.u0 >> 16) as u32;
            let dst = io.p1.cast::<u16>();
            unsafe {
                *dst = (blk >> 16) as u16;
                *dst.add(1) = blk as u16;
                *dst.add(2) = io.u0 as u16;
            }
            Ok(())
        }
        12 => {
            io.b0 = unsafe { sift_r3_host_snap_is_mvcc(io.p1) };
            Ok(())
        }
        13 => {
            let mut eb = SiftErrBuf::zeroed();
            let raw = unsafe {
                sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    pg_layout().size_siftscanshell,
                    8,
                    true,
                    &mut eb,
                )
            };
            if raw.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let mut sub = CSiftF2PgIo {
                p0: io.p0,
                p1: io.p1,
                a: io.a,
                ..Default::default()
            };
            host_try(|eb2| unsafe { sift_f2_pg_c_op_try(113, &mut sub, eb2) })?;
            let sn = sub.p2;
            let p = raw.cast::<u8>();
            unsafe {
                *p.add(pg_layout().scan_rel).cast::<*mut c_void>() = io.p0;
                *p.add(pg_layout().scan_snapshot).cast::<*mut c_void>() = sn;
                *p.add(pg_layout().scan_nkeys).cast::<c_int>() = io.b as c_int;
                *p.add(pg_layout().scan_key).cast::<*mut c_void>() = io.p2;
                *p.add(pg_layout().scan_rs_flags).cast::<u32>() = io.a;
                *p.add(pg_layout().scan_rs_parallel).cast::<*mut c_void>() = io.p3;
                *p.add(pg_layout().f2_scan_ops).cast::<*const c_void>() =
                    ptr::addr_of!(sift_tbl_v2_ops);
                *p.add(pg_layout().f2_scan_rs).cast::<*mut c_void>() = io.p4;
            }
            io.p1 = raw;
            io.p2 = sn;
            Ok(())
        }
        14 if io.a == 0 => {
            io.p2 = unsafe {
                *io.p1
                    .cast::<u8>()
                    .add(pg_layout().f2_scan_rs)
                    .cast::<*mut c_void>()
            };
            Ok(())
        }
        14 if io.a == 1 => {
            unsafe {
                *io.p1
                    .cast::<u8>()
                    .add(pg_layout().scan_snapshot)
                    .cast::<*mut c_void>() = io.p2
            };
            Ok(())
        }
        14 if io.a >= 4 => {
            let p = io.p1.cast::<u8>();
            unsafe {
                io.p2 = *p.add(pg_layout().scan_rel).cast::<*mut c_void>();
                io.p3 = *p.add(pg_layout().scan_snapshot).cast::<*mut c_void>();
                io.a = *p.add(pg_layout().scan_rs_flags).cast::<u32>();
                io.p4 = *p.add(pg_layout().scan_rs_parallel).cast::<*mut c_void>();
            }
            Ok(())
        }
        15 if io.a == 0 => {
            let par = unsafe { &mut *io.p1.cast::<CSiftTblF2Parallel>() };
            par.nfrozen = 0;
            par.work = Default::default();
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(115, io, eb) })
        }
        15 if io.a == 1 => {
            let lk = unsafe {
                (*io.p1.cast::<CSiftTblF2Parallel>())
                    .lock
                    .as_mut_ptr()
                    .cast()
            };
            unsafe { sift_shm_host_lwlock_acq(lk, true) };
            Ok(())
        }
        15 if io.a == 2 => {
            let lk = unsafe {
                (*io.p1.cast::<CSiftTblF2Parallel>())
                    .lock
                    .as_mut_ptr()
                    .cast()
            };
            unsafe { sift_shm_host_lwlock_rel(lk) };
            Ok(())
        }
        15 if io.a == 3 => {
            io.u0 = offset_of!(CSiftTblF2Parallel, frozen) as u64;
            Ok(())
        }
        17 => {
            io.i0 = unsafe { sift_r3_host_now_us() };
            Ok(())
        }
        18 => {
            #[repr(C)]
            struct CColMapPrefix {
                _cur: u16,
                has_missing: bool,
                _pad: u8,
                _phys_n: c_int,
                _leaf_of_phys: *mut i16,
                phys_col: *mut i16,
            }
            if io.cp1.is_null() || !unsafe { (*io.cp1.cast::<CColMapPrefix>()).has_missing } {
                return Ok(());
            }
            let mut chk = CSiftF2PgIo {
                p0: io.p0,
                p1: io.p1,
                a: 0,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(118, &mut chk, eb) })?;
            if !chk.b0 {
                return Ok(());
            }
            let s = unsafe { &*io.cp0.cast::<CSiftF2Store>() };
            let map = unsafe { &*io.cp1.cast::<CColMapPrefix>() };
            let lim = (chk.b as c_int).min(s.natts);
            let row = io.a as u16;
            for a in 1..=lim {
                let lf = unsafe { *s.att_first.add(a as usize) };
                if lf >= 0
                    && unsafe { *map.phys_col.add(lf as usize) } < 0
                    && unsafe { sift_col_delta_find_row(io.p2.cast(), a as i16, row) }.is_null()
                {
                    let mut mio = CSiftF2PgIo {
                        p1: io.p1,
                        a: 1,
                        b: a as u32,
                        ..Default::default()
                    };
                    host_try(|eb| unsafe { sift_f2_pg_c_op_try(118, &mut mio, eb) })?;
                    if mio.b0 {
                        let mut isn = false;
                        let _ = unsafe { sift_f2_slot_getattr_single(io.p1, a, &mut isn) };
                        let mut gio = CSiftF2PgIo {
                            p1: io.p1,
                            a: 2,
                            b: a as u32,
                            ..Default::default()
                        };
                        host_try(|eb| unsafe { sift_f2_pg_c_op_try(118, &mut gio, eb) })?;
                    }
                }
            }
            Ok(())
        }
        19 => {
            let mut out = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_r3_host_alloc_exact_cx(io.p2, io.cp0.cast(), &mut out, eb)
            })?;
            io.p1 = out;
            Ok(())
        }
        21 => {
            if io.a == 0 {
                unsafe {
                    sift_pacer_fg_ops = sift_pacer_fg_ops.wrapping_add(1);
                    if (sift_pacer_fg_ops & 15) != 0 {
                        io.b0 = false;
                    } else {
                        *io.p1.cast::<i64>() = sift_r3_host_now_us();
                        io.b0 = true;
                    }
                }
            } else {
                sift_pacer_record_foreground(io.i0);
            }
            Ok(())
        }
        22 => {
            io.b0 = unsafe { sift_struct_epoch_hold(io.p0, io.p1) };
            Ok(())
        }
        23 if io.a == 1 => {
            let view = unsafe { io.cp0.cast::<u8>().add(112).cast() };
            let _ = unsafe { sift_granule_tags(view, io.b as c_int, io.p1.cast()) };
            Ok(())
        }
        23 if io.a == 4 => {
            io.b = unsafe { sift_r3_pg_pred_nleaves(io.cp0, io.cp1) } as u32;
            Ok(())
        }
        _ => host_try(|eb| unsafe { sift_f2_pg_c_op_try(100 + op, io, eb) }),
    }
}

/// `rel`, then room for the rest of C's `SiftTblFetchHeader`, which the table dispatch fills.
#[repr(C)]
struct F2FetchShell {
    rel: *mut c_void,
    header_room: [usize; 2],
    rs: *mut c_void,
}

pub fn d2_op_dispatch(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    match op {
        1 => {
            let s = io.p1.cast::<u8>();
            unsafe {
                let is_f2 =
                    *s.add(pg_layout().slot_ops).cast::<*const c_void>() == sift_f2_slot_ops();
                let desc = *s.add(pg_layout().slot_desc).cast::<*const c_void>();
                let pos = *s.add(pg_layout().slot_pos).cast::<u16>();
                io.b0 = is_f2;
                io.p2 = if is_f2 {
                    *s.add(pg_layout().slot_f2_rs).cast::<*mut c_void>()
                } else {
                    ptr::null_mut()
                };
                io.p3 = *s.add(pg_layout().slot_mcxt).cast::<*mut c_void>();
                io.p4 = *s.add(pg_layout().slot_values).cast::<*mut c_void>();
                io.cp0 = *s.add(pg_layout().slot_isnull).cast::<*const c_void>();
                io.a = sift_pg_base::sys::pg_tupdesc_natts(desc.cast()) as u32;
                io.b = u32::from(*s.add(pg_layout().slot_nvalid).cast::<u16>());
                io.c = *s.add(pg_layout().slot_table_oid).cast::<u32>();
                io.b1 = pos != 0;
                io.u0 = if pos != 0 { slot_pack_tid(io.p1) } else { 0 };
            }
            Ok(())
        }
        2 if io.a == 0 => {
            unsafe {
                *io.p1
                    .cast::<u8>()
                    .add(pg_layout().slot_f2_rs)
                    .cast::<*mut c_void>() = io.p2;
            }
            Ok(())
        }
        2 if io.a == 3 => {
            unsafe {
                *io.p1
                    .cast::<u8>()
                    .add(pg_layout().slot_nvalid)
                    .cast::<i16>() = io.b as i16
            };
            Ok(())
        }
        2 if io.a == 4 => {
            let s = io.p1.cast::<u8>();
            unsafe {
                let fl = s.add(pg_layout().slot_flags).cast::<u16>();
                *fl &= !(pg_layout().tts_flag_empty as u16);
                *s.add(pg_layout().slot_nvalid).cast::<i16>() = 0;
            }
            Ok(())
        }
        3 if io.b == 0 => {
            let att = resolve_att(io)?;
            let attlen = unsafe { *att.cast::<u8>().add(pg_layout().att_len).cast::<i16>() };
            if attlen == -1 {
                let mut d = 0u64;
                host_try(|eb| unsafe { sift_r3_rs_num64_datum(io.i0, io.c as u8, &mut d, eb) })?;
                io.u0 = d;
            } else {
                io.u0 = match attlen {
                    8 => io.i0 as u64,
                    4 => (io.i0 as i32 as u32) as u64,
                    2 => (io.i0 as i16 as u16) as u64,
                    _ => (io.i0 as u8) as u64,
                };
            }
            Ok(())
        }
        3 if io.b == 1 => {
            let att = resolve_att(io)?;
            let attlen = unsafe { *att.cast::<u8>().add(pg_layout().att_len).cast::<i16>() };
            if attlen == 4 {
                let dv = f64::from_bits(io.u0);
                io.u0 = u64::from((dv as f32).to_bits());
            }
            Ok(())
        }
        3 if io.b == 2 => {
            let s = unsafe { &*io.cp0.cast::<CSiftF2Store>() };
            let att = if !io.p1.is_null() {
                io.p1
            } else {
                let mut a_io = CSiftF2PgIo {
                    p2: io.p2,
                    a: io.a,
                    b: 9,
                    ..Default::default()
                };
                host_try(|eb| unsafe { sift_f2_pg_c_op_try(203, &mut a_io, eb) })?;
                a_io.p1
            };
            if s.headerless {
                let mut b_io = CSiftF2PgIo {
                    p1: att,
                    cp1: io.cp1,
                    c: io.c,
                    p3: io.p3,
                    b: 2,
                    ..Default::default()
                };
                host_try(|eb| unsafe { sift_f2_pg_c_op_try(203, &mut b_io, eb) })?;
                if b_io.b0 {
                    io.u0 = b_io.u0;
                    return Ok(());
                }
            }
            let al = match unsafe { *att.cast::<u8>().add(pg_layout().att_align) } {
                b'd' => 8usize,
                b'i' => 4,
                b's' => 2,
                _ => 1,
            };
            if io.b0 && ((io.cp1 as usize) % al) == 0 {
                io.u0 = io.cp1 as usize as u64;
            } else {
                let dst = crate::pg_leaf::copy_bytes_in_cx(io.p3, io.cp1.cast(), io.c as usize)?;
                io.u0 = dst as usize as u64;
            }
            Ok(())
        }
        3 if io.b == 3 => {
            let view = unsafe { io.cp0.cast::<u8>().add(112).cast() };
            let mut l = 0u32;
            let mut pay: *const c_char = ptr::null();
            host_try(|eb| unsafe {
                sift_rs_granule_exc_payload_in(
                    view,
                    io.a as c_int,
                    io.c as c_int,
                    ptr::null_mut(),
                    &mut l,
                    &mut pay,
                    eb,
                )
            })?;
            io.cp1 = pay.cast();
            io.u0 = u64::from(l);
            if io.b0 {
                let mut d = 0u64;
                host_try(|eb| unsafe { sift_r3_rs_num64_exc_datum(pay, l, io.p3, &mut d, eb) })?;
                io.u1 = d;
            }
            Ok(())
        }
        5 => {
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(205, io, eb) })?;
            io.b = unsafe { sift_r3_host_current_subxid() };
            io.b0 = unsafe { sift_r3_host_has_own_xid() };
            Ok(())
        }
        6 => {
            let p = io.p1.cast::<u8>();
            unsafe {
                let ty = *p.add(pg_layout().snap_type).cast::<u32>();
                let mv = io.b1 || ty == pg_layout().snapshot_mvcc as u32;
                let subovf = *p.add(pg_layout().snap_overflow).cast::<bool>();
                let recov = *p.add(pg_layout().snap_recovery).cast::<bool>();
                let subxcnt = *p.add(pg_layout().snap_subxcnt).cast::<i32>();
                io.a = ty;
                io.b = if mv {
                    *p.add(pg_layout().snap_xmin).cast::<u32>()
                } else {
                    0
                };
                io.c = if mv {
                    *p.add(pg_layout().snap_xmax).cast::<u32>()
                } else {
                    0
                };
                io.u0 = if mv {
                    u64::from(*p.add(pg_layout().snap_cid).cast::<u32>())
                } else {
                    0
                };
                io.u1 = if mv {
                    u64::from(*p.add(pg_layout().snap_xcnt).cast::<u32>())
                } else {
                    0
                };
                io.u2 = *p.add(pg_layout().snap_xact_compl).cast::<u64>();
                io.i0 = if mv { i64::from(subxcnt) } else { 0 };
                io.i1 = if mv {
                    if subovf && !recov {
                        0
                    } else {
                        i64::from(subxcnt.max(0))
                    }
                } else {
                    0
                };
                io.b0 = mv && subovf;
                io.p2 = if mv {
                    *p.add(pg_layout().snap_xip).cast::<*mut c_void>()
                } else {
                    ptr::null_mut()
                };
                io.p3 = if mv {
                    *p.add(pg_layout().snap_subxip).cast::<*mut c_void>()
                } else {
                    ptr::null_mut()
                };
            }
            Ok(())
        }
        8 if io.a == 0 => {
            let mut eb = SiftErrBuf::zeroed();
            let size = size_of::<F2FetchShell>();
            let raw =
                unsafe { sift_host_alloc(io.p2.cast(), ptr::null_mut(), size, 8, true, &mut eb) };
            if raw.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let shell = raw.cast::<F2FetchShell>();
            unsafe {
                (*shell).rel = io.p0;
                (*shell).rs = io.p3;
            }
            io.p1 = raw.cast();
            Ok(())
        }
        8 if io.a != 0 => {
            io.p2 = unsafe { (*io.p1.cast::<F2FetchShell>()).rs };
            Ok(())
        }
        9 => {
            io.u0 = xid_fxid_at(io.u0, io.a);
            Ok(())
        }
        10 => {
            let mut ts_io = CSiftF2PgIo {
                a: 0,
                u0: io.u0,
                p4: io.p4,
                ..Default::default()
            };
            host_try(|eb| unsafe { sift_f2_pg_c_op_try(210, &mut ts_io, eb) })?;
            let ts = ts_io.p1;
            let n = io.a as c_int;
            let idxs = io.p1.cast::<*mut c_void>();
            let stats = io.p2.cast::<*mut c_void>();
            {
                sift_f2_vacuum_progress_phase(PROGRESS_VACUUM_PHASE_VACUUM_INDEX);
                sift_f2_vacuum_progress_indexes(n, 0);
            }
            let res = (|| -> Result<(), SiftError> {
                for i in 0..n.max(0) as usize {
                    let mut sub = CSiftF2PgIo {
                        a: 1,
                        p0: io.p0,
                        p1: unsafe { *idxs.add(i) },
                        p2: unsafe { stats.add(i) }.cast(),
                        p3: io.p3,
                        p4: ts,
                        cp0: io.cp0,
                        cp1: io.cp1,
                        ..Default::default()
                    };
                    host_try(|eb| unsafe { sift_f2_pg_c_op_try(210, &mut sub, eb) })?;
                    sift_f2_vacuum_progress_indexes(n, (i + 1) as c_int);
                }
                Ok(())
            })();
            let _ = host_try(|eb| unsafe {
                sift_f2_pg_c_op_try(
                    210,
                    &mut CSiftF2PgIo {
                        a: 2,
                        p1: ts,
                        ..Default::default()
                    },
                    eb,
                )
            });
            res
        }
        11 => {
            if !io.cp0.is_null() {
                host_try(|eb| unsafe { sift_f2_pg_c_op_try(211, io, eb) })?;
            }
            if unsafe { sift_r3_host_maint_is_autovacuum() } {
                io.u0 |= 1u64 << 2;
            }
            if unsafe { sift_r3_host_in_parallel_mode() } {
                io.u0 |= 1u64 << 3;
            }
            Ok(())
        }
        14 => {
            let n = io.a as c_int;
            let idxs = io.p1.cast::<*mut c_void>();
            let stats = io.p2.cast::<*mut c_void>();
            {
                sift_f2_vacuum_progress_phase(PROGRESS_VACUUM_PHASE_INDEX_CLEANUP);
                sift_f2_vacuum_progress_indexes(n, 0);
            }
            for i in 0..n.max(0) as usize {
                let mut sub = CSiftF2PgIo {
                    p0: io.p0,
                    p1: unsafe { *idxs.add(i) },
                    p2: unsafe { stats.add(i) }.cast(),
                    cp0: io.cp0,
                    u0: io.u0,
                    ..Default::default()
                };
                host_try(|eb| unsafe { sift_f2_pg_c_op_try(214, &mut sub, eb) })?;
                sift_f2_vacuum_progress_indexes(n, (i + 1) as c_int);
            }
            Ok(())
        }
        15 => {
            let kind = io.a;
            let val = io.u0;
            col_meta_update_raw(io.p0, |m| {
                if kind == 0 && m.oldest_active_xid == val {
                    return false;
                }
                if kind == 1 {
                    m.next_vblock = val;
                } else {
                    m.oldest_active_xid = val;
                }
                true
            })
        }
        18 => match io.a {
            0 => {
                unsafe { sift_f2_vacuum_progress_begin(io.p0) };
                Ok(())
            }
            2 => {
                sift_f2_vacuum_progress_phase(io.b as c_int);
                Ok(())
            }
            3 => {
                sift_f2_vacuum_progress_scanned(io.b as c_int, io.c as c_int);
                Ok(())
            }
            4 => {
                sift_f2_vacuum_progress_dead(io.u0, io.u1, io.u2, io.b);
                Ok(())
            }
            6 => {
                sift_f2_vacuum_progress_end();
                Ok(())
            }
            9 => {
                log_debug1(&format!(
                    "sift vacuum classification: parts={} window={} pages={} replay={} runs={}",
                    io.b, io.c, io.u0, io.u1, io.u2 as u32
                ));
                Ok(())
            }
            10 => {
                log_debug1(&format!(
                    "sift vacuum rewrites: allowance={} written={}",
                    io.u0, io.u1
                ));
                Ok(())
            }
            _ => host_try(|eb| unsafe { sift_f2_pg_c_op_try(200 + op, io, eb) }),
        },
        19 if io.a != 0 => {
            unsafe {
                sift_manifest_publish_unlock(CSiftManifestPublish {
                    lock: io.p1,
                    holdoff: 0,
                    _pad: 0,
                })
            };
            Ok(())
        }
        _ => host_try(|eb| unsafe { sift_f2_pg_c_op_try(200 + op, io, eb) }),
    }
}
