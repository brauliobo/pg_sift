use crate::leaf::lock::*;
/* ---- Fast-intent host hooks ---- */
fn fi_gucs() -> CSiftF2PgIo {
    let mut io = CSiftF2PgIo {
        a: 14,
        ..Default::default()
    };
    let _ = lock_op(12, &mut io);
    io
}
pub fn fi_esc_buckets_default() -> u32 {
    fi_gucs().u0 as u32
}
pub fn fi_test_esc_buckets() -> i32 {
    (fi_gucs().u0 >> 32) as i32
}
pub fn fi_nprocs() -> i32 {
    fi_gucs().u1 as i32
}
pub fn fi_layout_size() -> usize {
    size_of::<CSiftRowLockShmLayout>()
}
pub unsafe fn fi_layout_buckets(s: *const c_void) -> u32 {
    unsafe { (*s.cast::<CSiftRowLockShmLayout>()).esc_buckets }
}
pub fn fi_get_top_xid() -> Result<u32, sift_host::SiftError> {
    let mut io = CSiftF2PgIo {
        a: 1,
        ..Default::default()
    };
    lock_op(8, &mut io)?;
    Ok(io.u0 as u32)
}
pub unsafe fn fi_view(s_raw: *mut c_void, out_p: *mut CFastLayoutView) {
    unsafe {
        let s = &mut *s_raw.cast::<CSiftRowLockShmLayout>();
        let g = fi_gucs();
        let np = g.u1 as i32;
        let procs = (s_raw.cast::<CSiftRowLockShmLayout>().add(1)).cast::<CFastProc>();
        let active = (procs.add(np.max(0) as usize)).cast::<CFastBitmap>();
        let active_words = (np + 64 * (SIFT_FAST_SHARDS as i32) - 1)
            / (64 * (SIFT_FAST_SHARDS as i32))
            * (SIFT_FAST_SHARDS as i32);
        let mut fast_active = [ptr::null_mut(); SIFT_FAST_SHARDS];
        for sh in 0..SIFT_FAST_SHARDS {
            fast_active[sh] = s.fast[sh].active.as_mut_ptr();
        }
        let mut esc_lock = [ptr::null_mut(); SIFT_ESC_STRIPES];
        let mut esc_coarse_active = [ptr::null_mut(); SIFT_ESC_STRIPES];
        let mut esc_n = [ptr::null_mut(); SIFT_ESC_STRIPES];
        let mut esc_entries = [ptr::null_mut::<CPartEscEntry>(); SIFT_ESC_STRIPES];
        for i in 0..SIFT_ESC_STRIPES {
            esc_lock[i] = s.esc[i].lock.as_mut_ptr().cast();
            esc_coarse_active[i] = ptr::from_mut(&mut s.esc[i].coarse_active);
            esc_n[i] = ptr::from_mut(&mut s.esc[i].n);
            esc_entries[i] = sift_esc_entries(s_raw, i as u32);
        }
        *out_p = CFastLayoutView {
            procs,
            active,
            nprocs: np,
            active_words,
            my_procno: g.c as i32,
            esc_buckets: crate::host::sift_esc_buckets(s_raw),
            prepared_epoch: ptr::from_mut(&mut s.prepared_epoch),
            fast_active,
            esc_lock,
            esc_coarse_active,
            esc_n,
            esc_entries,
        };
    }
}
pub unsafe fn fi_stripe_of(loc: *const RelFileLocator, key: u64) -> u32 {
    unsafe { sift_esc_stripe_of(loc, key) }
}
pub fn fi_xid_is_current(xid: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(xid) } & 1) != 0
}
pub fn fi_xid_in_progress(xid: u32) -> bool {
    (unsafe { sift_f2_pg_xid_flags(xid) } & 2) != 0
}
pub fn fi_intent_conflicts(want: CEscModes, held_mode: u32) -> bool {
    let (hr, hk) = match held_mode {
        0 => (1, 0),
        1 => (2, 0),
        2 => (3, 0),
        _ => (3, 3),
    };
    lock_modes_conflict(want.row, hr) || lock_modes_conflict(want.key, hk)
}
pub fn fi_coarse_conflicts(want: CEscModes, held_mode: u32) -> bool {
    let (hr, hk) = match held_mode {
        0 => (1, 5),
        1 => (5, 0),
        2 => (7, 0),
        _ => (8, 0),
    };
    lock_modes_conflict(want.row, hr) || lock_modes_conflict(want.key, hk)
}
/* ---- Lock-row helpers ---- */
pub unsafe fn lrow_tmfd_zero(tmfd: *mut c_void) {
    unsafe { ptr::write_bytes(tmfd.cast::<u8>(), 0, size_of::<CTmFailureData>()) };
}
pub unsafe fn lrow_tmfd_set_upd_del(tmfd: *mut c_void, tid: u64, xmax: u32) {
    let t = unsafe { &mut *tmfd.cast::<CTmFailureData>() };
    t.ctid = tid_to_citem(tid);
    t.xmax = xmax;
}
pub unsafe fn lrow_tmfd_set_mod(tmfd: *mut c_void, xmax: u32, cmax: u32) {
    let t = unsafe { &mut *tmfd.cast::<CTmFailureData>() };
    t.xmax = xmax;
    t.cmax = cmax;
}
pub unsafe fn lrow_tmfd_xmax(tmfd: *const c_void) -> u32 {
    unsafe { (*tmfd.cast::<CTmFailureData>()).xmax }
}
pub unsafe fn lrow_tmfd_ctid(tmfd: *const c_void) -> CItemPointer {
    unsafe { (*tmfd.cast::<CTmFailureData>()).ctid }
}
pub unsafe fn lrow_tmfd_set_ctid(tmfd: *mut c_void, ctid: CItemPointer) {
    unsafe { (*tmfd.cast::<CTmFailureData>()).ctid = ctid };
}
pub unsafe fn lrow_tmfd_set_traversed(tmfd: *mut c_void, tr: bool) {
    unsafe { (*tmfd.cast::<CTmFailureData>()).traversed = tr };
}
pub fn lrow_ctid_moved_parts(ctid: CItemPointer) -> bool {
    ctid.blkid_hi == 0xFFFF && ctid.blkid_lo == 0xFFFF && ctid.posid == 0xFFFD
}
pub fn lrow_isolation_xact_snap() -> bool {
    let mut io = CSiftF2PgIo {
        a: 4,
        ..Default::default()
    };
    let _ = lock_op(8, &mut io);
    io.b0
}
pub fn lrow_cur_xid_try(out: &mut u32) -> Result<(), sift_host::SiftError> {
    let mut io = CSiftF2PgIo {
        a: 0,
        ..Default::default()
    };
    lock_op(8, &mut io)?;
    *out = io.u0 as u32;
    Ok(())
}
pub fn lrow_latest_snap_try(out: &mut *mut c_void) -> Result<(), sift_host::SiftError> {
    let mut io = CSiftF2PgIo {
        a: 5,
        ..Default::default()
    };
    lock_op(8, &mut io)?;
    *out = io.p1;
    Ok(())
}
pub unsafe fn lrow_stage_flush_try(
    rel: *mut sift_abi::HostRel,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_r3_stage_flush(rel)) }
}
pub unsafe fn lrow_state_and_res_try(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    initial: *const c_void,
    cid: u32,
    tmfd: *mut c_void,
    part_id: &mut u64,
    res: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rs = row_state_at_inner(rel, tid, initial)?;
        *part_id = rs.part_id;
        *res = sift_row_state_result(&rs, cid, tmfd, tid);
        sift_f2_pg_point(c"sift-lock-row-read".as_ptr());
        Ok(())
    }
}
pub unsafe fn lrow_part_count_try(
    rel: *mut sift_abi::HostRel,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let n = unsafe { row_part_count_inner(rel)? };
    *out = n;
    Ok(())
}
pub unsafe fn lrow_2pc_probe_try(
    rel: *mut sift_abi::HostRel,
    dbid: u32,
    relid: u32,
    tid: u64,
    mode: c_int,
    tmfd: *mut c_void,
    res: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let r = if sift_esc_prepared_locks_possible(rel) {
            lock_2pc_probe(dbid, relid, tid, mode, tmfd)?
        } else {
            TM_OK
        };
        *res = r;
        Ok(())
    }
}
#[derive(Debug)]
pub struct LrowLockedResultTryArgs<'a0> {
    pub rel: *mut sift_abi::HostRel,
    pub tid: u64,
    pub cid: u32,
    pub raised: bool,
    pub delta_snap: *mut c_void,
    pub tmfd: *mut c_void,
    pub locked: *mut c_void,
    pub res: &'a0 mut c_int,
}
pub unsafe fn lrow_locked_result_try(
    LrowLockedResultTryArgs {
        rel,
        tid,
        cid,
        raised,
        delta_snap,
        tmfd,
        locked,
        res,
    }: LrowLockedResultTryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let r = unsafe { row_locked_result_inner(rel, tid, cid, raised, delta_snap, tmfd, locked)? };
    *res = r;
    Ok(())
}
pub unsafe fn lrow_drop_overflow_try(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    keep_mode: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let loc = t1_rel_loc(rel);
        let k = RowLockKey {
            locator: loc,
            pad: 0,
            tid: tid & SIFT_PD_TID_MASK,
        };
        let mut si = t1_stripe_of(&k);
        let grow = t1_grow_lock(sift_tbl_rowlock_map(), si);
        let mut members = CSiftMxMembers::default();
        sift_shm_host_lwlock_acq(grow, true);
        let run = (|| -> Result<(), SiftError> {
            let mut mx = 0u32;
            let e = sift_tbl_rowlock_find_locked(rel, tid, LW_SHARED, &mut si, ptr::null_mut());
            if !e.is_null() {
                mx = (*e).overflow_mxid;
                sift_tbl_rowlock_unlock(si);
            }
            if mx != 0 {
                (mx_read_try(&mut members, mx))?;
            }
            let mut cur = 0u32;
            lrow_cur_xid_try(&mut cur)?;
            let lowered = sift_mx_lowered(&members, cur, keep_mode);
            if lowered != mx {
                let e2 =
                    sift_tbl_rowlock_find_locked(rel, tid, LW_EXCLUSIVE, &mut si, ptr::null_mut());
                if !e2.is_null() {
                    if (*e2).overflow_mxid == mx {
                        (*e2).overflow_mxid = lowered;
                    }
                    sift_tbl_rowlock_unlock(si);
                }
            }
            Ok(())
        })();
        mx_free(&mut members);
        sift_shm_host_lwlock_rel(grow);
        run
    }
}
pub unsafe fn lrow_xact_wait_try(
    xmax: u32,
    rel: *mut sift_abi::HostRel,
    wf: CItemPointer,
) -> Result<(), sift_host::SiftError> {
    lock_op(
        11,
        &mut CSiftF2PgIo {
            a: xmax,
            p0: rel.cast(),
            u0: citem_to_tid(wf),
            b0: true,
            ..Default::default()
        },
    )
}
pub unsafe fn lrow_fetch_and_ack_try(
    rel: *mut sift_abi::HostRel,
    cur: CItemPointer,
    snap: *mut sift_abi::HostSnap,
    slot: *mut sift_abi::HostSlot,
    cid: u32,
    at_latest: bool,
    flags: u8,
) -> Result<(), sift_host::SiftError> {
    let pk = citem_to_tid(cur);
    let mut snap_any = CSiftF2PgIo {
        a: 4,
        ..Default::default()
    };
    d2_op(7, &mut snap_any)?;
    let mut found = false;
    unsafe {
        sift_rs_tbl_f2_tuple_fetch_row_version(rel, pk, snap_any.p1.cast(), slot, &mut found)
    }?;
    if !found {
        return Err(SiftError::invariant("a locked row of table is gone"));
    }
    unsafe { crate::leaf::serializable_check(rel, snap.cast(), pk, 3) }?;
    if at_latest
        && (flags & TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS) == 0
        && unsafe { row_delta_ack_inner(rel, pk, cid)? }
        && sift_epq_ack_scope_id() == 0
    {
        let loc = t1_rel_loc(rel);
        unsafe { sift_f2_slot_note_epq_ack(slot.cast(), ptr::from_ref(&loc), pk, cid) };
    }
    let mut info = CSiftF2PgIo {
        p1: slot.cast(),
        ..Default::default()
    };
    d2_op(1, &mut info)?;
    d_op(
        2,
        &mut CSiftF2PgIo {
            p1: slot.cast(),
            u0: pk,
            a: info.c,
            ..Default::default()
        },
    )
}
/* ---- Overflow stripe helpers (direct Rust struct/atomic access) ---- */
pub unsafe fn ovf_area_of(t: *mut c_void, create: bool) -> *mut c_void {
    unsafe {
        let tbl = &mut *t.cast::<CSiftRowLockTable>();
        let mut a = ptr::null_mut();
        if create && tbl.area_handle.load(Ordering::SeqCst) == 0 {
            let lock = tbl.area_lock.as_mut_ptr().cast();
            sift_shm_host_lwlock_acq(lock, true);
            if tbl.area_handle.load(Ordering::SeqCst) == 0 {
                let mut io = CSiftF2PgIo {
                    p1: t,
                    b0: true,
                    b1: true,
                    ..Default::default()
                };
                let _ = lock_op(14, &mut io);
                a = io.p2;
            }
            sift_shm_host_lwlock_rel(lock);
        }
        if a.is_null() && tbl.area_handle.load(Ordering::SeqCst) != 0 {
            let mut io = CSiftF2PgIo {
                p1: t,
                b0: false,
                b1: create,
                ..Default::default()
            };
            let _ = lock_op(14, &mut io);
            a = io.p2;
        }
        a
    }
}
pub unsafe fn ovf_stripe_view(t: *mut c_void, si: c_int, out: *mut CStripeView) {
    unsafe {
        let tbl = &mut *t.cast::<CSiftRowLockTable>();
        let idx = si as usize;
        *out = CStripeView {
            entries: tbl.stripes[idx].as_mut_ptr(),
            tags: tbl.hdr[idx].tags.as_mut_ptr(),
            table_n: ptr::from_mut(&mut tbl.hdr[idx].table_n),
            overflow: ptr::from_mut(&mut tbl.hdr[idx].overflow),
        };
    }
}
pub unsafe fn ovf_total_n_add(t: *mut c_void, si: c_int, d: c_int) {
    let a = unsafe { &(*t.cast::<CSiftRowLockTable>()).hdr[si as usize].total_n };
    a.store(
        a.load(Ordering::Relaxed).wrapping_add(d as u32),
        Ordering::Relaxed,
    );
}
pub unsafe fn ovf_kept_read(t: *mut c_void, si: c_int) -> u64 {
    unsafe { (*t.cast::<CSiftRowLockTable>()).kept[si as usize].load(Ordering::Relaxed) }
}
pub unsafe fn ovf_kept_write(t: *mut c_void, si: c_int, v: u64) {
    unsafe { (*t.cast::<CSiftRowLockTable>()).kept[si as usize].store(v, Ordering::Relaxed) };
}
pub unsafe fn ovf_chunks_out_read(t: *mut c_void) -> u32 {
    unsafe {
        (*t.cast::<CSiftRowLockTable>())
            .chunks_out
            .load(Ordering::Relaxed)
    }
}
pub unsafe fn ovf_chunks_out_add(t: *mut c_void, d: c_int) {
    let a = unsafe { &(*t.cast::<CSiftRowLockTable>()).chunks_out };
    if d >= 0 {
        a.fetch_add(d as u32, Ordering::SeqCst);
    } else {
        a.fetch_sub((-d) as u32, Ordering::SeqCst);
    }
}
pub unsafe fn ovf_dsa_alloc_chunk(a: *mut c_void) -> u64 {
    unsafe { sift_shm_host_dsa_alloc_nooom(a.cast(), SIFT_ROWLOCK_CHUNK_BYTES) }
}
pub unsafe fn ovf_handle_of(t: *mut c_void) -> u32 {
    unsafe {
        (*t.cast::<CSiftRowLockTable>())
            .area_handle
            .load(Ordering::SeqCst)
    }
}
pub unsafe fn ovf_stripe_lwlock(t: *mut c_void, si: c_int, mode: c_int, acq: bool) {
    unsafe {
        let lock = (*t.cast::<CSiftRowLockTable>()).hdr[si as usize]
            .lock
            .as_mut_ptr()
            .cast();
        if acq {
            sift_shm_host_lwlock_acq(lock, mode == LW_EXCLUSIVE);
        } else {
            sift_shm_host_lwlock_rel(lock);
        }
    }
}
pub fn ovf_point_spare_taken() {
    unsafe { sift_f2_pg_point(c"sift-rowlock-spare-taken".as_ptr()) };
}
/* ---- Tier-1 settle helpers ---- */
pub unsafe fn t1_stripe_of(k: *const RowLockKey) -> c_int {
    (unsafe { sift_host_hash_bytes(k.cast::<u8>(), size_of::<RowLockKey>()) }
        % (SIFT_ROWLOCK_PARTITIONS as u32)) as i32
}
pub unsafe fn t1_stripe_empty(t: *mut c_void, si: c_int) -> bool {
    let empty = unsafe {
        (*t.cast::<CSiftRowLockTable>()).hdr[si as usize]
            .total_n
            .load(Ordering::Relaxed)
    } == 0;
    fence(Ordering::Acquire);
    empty
}
pub unsafe fn t1_stripe_entries(t: *mut c_void, si: c_int, n: &mut u16) -> *mut RowLockEntry {
    unsafe {
        let tbl = &mut *t.cast::<CSiftRowLockTable>();
        let idx = si as usize;
        *n = tbl.hdr[idx].table_n;
        tbl.stripes[idx].as_mut_ptr()
    }
}
pub unsafe fn t1_stripe_unlock(t: *mut c_void, si: c_int) {
    unsafe { ovf_stripe_lwlock(t, si, 0, false) };
}
pub unsafe fn t1_stripe_cond_acquire(t: *mut c_void, si: c_int) -> bool {
    unsafe {
        let lock = (*t.cast::<CSiftRowLockTable>()).hdr[si as usize]
            .lock
            .as_mut_ptr()
            .cast();
        sift_shm_host_lwlock_try(lock)
    }
}
pub unsafe fn t1_grow_lock(t: *mut c_void, si: c_int) -> *mut c_void {
    unsafe {
        (*t.cast::<CSiftRowLockTable>()).grow_lock[si as usize]
            .as_mut_ptr()
            .cast()
    }
}
pub fn t1_rel_loc(rel: *mut sift_abi::HostRel) -> RelFileLocator {
    let loc = crate::leaf::file_locator(rel);
    RelFileLocator {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
    }
}
pub fn t1_cur_fxid() -> u64 {
    let mut io = CSiftF2PgIo {
        a: 0,
        ..Default::default()
    };
    let _ = lock_op(8, &mut io);
    io.u0
}
pub fn t1_top_fxid_at(xid: u32) -> u64 {
    let mut io = CSiftF2PgIo {
        a: 1,
        ..Default::default()
    };
    let _ = lock_op(8, &mut io);
    xid_fxid_at(io.u0, xid)
}
pub fn t1_xact_xmin() -> u32 {
    let mut io = CSiftF2PgIo {
        a: 3,
        ..Default::default()
    };
    let _ = lock_op(8, &mut io);
    io.b
}
pub fn t1_oldest_needed() -> u64 {
    unsafe {
        let mut old = 0u64;
        let mut eb = SiftErrBuf::default();
        let a = SiftF2PgVmOpTryArgs {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            cp0: ptr::null(),
            cp1: ptr::null(),
            out_u64: &mut old,
            out_b: ptr::null_mut(),
            err: &mut eb,
        };
        let _ = sift_f2_pg_vm_op_try(ptr::null_mut(), 14, 0, 0, 0, 0, a);
        xid_fxid_at(sift_r3_host_read_next_fxid(), old as u32)
    }
}
pub unsafe fn t1_spin_backoff(spins: *mut u32) {
    unsafe {
        let n = *spins;
        let mut eb = SiftErrBuf::default();
        let _ = sift_f2_pg_check_interrupts_try(&mut eb);
        sift_shm_host_backoff_no_cfi(spins);
        if n >= 10 {
            std::thread::sleep(core::time::Duration::from_micros(10));
        }
    }
}
pub const fn t1_spec_range_key(lo: u64) -> u64 {
    lo | 0xFFFF
}
pub fn t1_point_prepare_rows() {
    unsafe { sift_f2_pg_point(c"sift-rowlock-prepare-rows".as_ptr()) };
}
/* ---- Escalation helpers ---- */
pub unsafe fn esc_attach_shm(create: bool, pglm_out: &mut bool) -> *mut c_void {
    unsafe {
        let mut raw = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let name = c"sift_rowlock".as_ptr();
        if create {
            let _ = sift_rs_dsm_try(
                name,
                esc_table_bytes(),
                esc_shm_init_cb,
                false,
                0,
                &mut raw,
                &mut eb,
            );
        } else {
            let build = sift_dsm_host_code_id();
            let _ = sift_rs_dsm_find_build(name, build, ptr::null_mut(), &mut raw, &mut eb);
        }
        *pglm_out = false;
        if !raw.is_null() {
            let aligned = (((raw as usize) + 127) & !127) as *mut c_void;
            let sl = &*aligned.cast::<CSiftRowLockShmLayout>();
            let rtr = c_int::from(u16::from_ne_bytes([
                sl.rows.area_lock[0],
                sl.rows.area_lock[1],
            ]));
            let etr = c_int::from(u16::from_ne_bytes([sl.esc[0].lock[0], sl.esc[0].lock[1]]));
            {
                let _ = sift_f2_pg_tranche(rtr, c"sift_rowlock".as_ptr());
                let _ = sift_f2_pg_tranche(etr, c"sift_lock_esc".as_ptr());
            }
            aligned
        } else {
            if create {
                *pglm_out = true;
                let why = sift_dsm_why();
                if sift_shm_first(name, why) {
                    let s = core::ffi::CStr::from_ptr(why).to_str().unwrap_or("");
                    if let Ok(msg) = std::ffi::CString::new(format!(
                        "sift_table row locks use the lock manager of the server: {s}"
                    )) {
                        sift_tbl_f2_pg_log(19, msg.as_ptr());
                    }
                }
            }
            ptr::null_mut()
        }
    }
}
pub fn esc_reset_txn_cx() {
    let cx = ESC_TXN_CX.replace(ptr::null_mut());
    if !cx.is_null() {
        unsafe { sift_shm_host_mcxt_delete(cx.cast()) };
    }
}
pub unsafe fn esc_dir_lock(s: *mut c_void, si: u32, acq: bool) {
    unsafe {
        let lock = (*s.cast::<CSiftRowLockShmLayout>()).esc[si as usize]
            .lock
            .as_mut_ptr()
            .cast();
        if acq {
            sift_shm_host_lwlock_acq(lock, true);
        } else {
            sift_shm_host_lwlock_rel(lock);
        }
    }
}
pub unsafe fn esc_dir_n_ptr(s: *mut c_void, si: u32) -> *mut u32 {
    unsafe { ptr::from_mut(&mut (*s.cast::<CSiftRowLockShmLayout>()).esc[si as usize].n) }
}
pub unsafe fn esc_dir_overflow_inc_and_log(s: *mut c_void, si: u32, cap: u32) {
    unsafe {
        (*s.cast::<CSiftRowLockShmLayout>())
            .dir_overflows
            .fetch_add(1, Ordering::SeqCst);
        if let Ok(msg) = std::ffi::CString::new(format!(
            "sift: row-lock directory stripe {si} is full ({cap} buckets); coarse lock held via lock manager fallback"
        )) {
            sift_tbl_f2_pg_log(15, msg.as_ptr());
        }
    }
}
pub unsafe fn esc_prepared_epoch_read(s: *mut c_void) -> u32 {
    let v = unsafe {
        (*s.cast::<CSiftRowLockShmLayout>())
            .prepared_epoch
            .load(Ordering::Relaxed)
    };
    fence(Ordering::Acquire);
    v
}
pub unsafe fn esc_prepared_epoch_inc(s: *mut c_void) {
    unsafe {
        (*s.cast::<CSiftRowLockShmLayout>())
            .prepared_epoch
            .fetch_add(1, Ordering::SeqCst)
    };
}
pub unsafe fn esc_rel_ids(
    rel: *mut sift_abi::HostRel,
    loc: *mut RelFileLocator,
    db: &mut u32,
    rid: &mut u32,
) {
    let cloc = crate::leaf::file_locator(rel);
    let lr = unsafe { sift_r3_host_rel_lock_id(rel) };
    unsafe {
        *loc = RelFileLocator {
            spc_oid: cloc.spc_oid,
            db_oid: cloc.db_oid,
            rel_number: cloc.rel_number,
        };
        *db = lr.db_id;
        *rid = lr.rel_id;
    }
}
pub fn esc_max_prepared() -> c_int {
    fi_gucs().u2 as i32
}
pub fn esc_max_locks_per_xact() -> c_int {
    (fi_gucs().u2 >> 32) as i32
}
pub fn esc_backend_cache_kb() -> c_int {
    fi_gucs().i0 as i32
}
pub fn esc_temp_file_limit() -> c_int {
    (fi_gucs().i0 >> 32) as i32
}
pub fn esc_page_lock_try(
    db: u32,
    r: u32,
    blk: u32,
    mode: c_int,
    dw: bool,
    acq: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut io = CSiftF2PgIo {
        a: 3,
        b: db,
        c: r,
        u0: u64::from(blk),
        i0: i64::from(mode),
        b0: dw,
        ..Default::default()
    };
    lock_op(9, &mut io)?;
    *acq = io.b1;
    Ok(())
}
pub fn esc_page_unlock(db: u32, r: u32, blk: u32, mode: c_int) {
    let _ = lock_op(
        9,
        &mut CSiftF2PgIo {
            a: 4,
            b: db,
            c: r,
            u0: u64::from(blk),
            i0: i64::from(mode),
            ..Default::default()
        },
    );
}
pub fn esc_xact_wait_try(xid: u32) -> Result<(), sift_host::SiftError> {
    lock_op(
        11,
        &mut CSiftF2PgIo {
            a: xid,
            b0: false,
            ..Default::default()
        },
    )
}
pub unsafe fn esc_tmfd_set_xmax(tmfd: *mut c_void, xmax: u32) {
    unsafe { (*tmfd.cast::<CTmFailureData>()).xmax = xmax };
}
pub unsafe fn esc_release_cb_try(
    cb: unsafe extern "C" fn(*const RelFileLocator, u64, u32),
    loc: *const RelFileLocator,
    pid: u64,
    sub: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { cb(loc, pid, sub) };
    Ok(())
}
