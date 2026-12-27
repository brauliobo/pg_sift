//! Split submodule of `shard_dir`.

use super::*;

pub(crate) fn l0_scan_impl(
    io: *const CL0PageIO,
    anchor: u32,
    v: &CL0ScanVisitor,
    follow_draining: bool,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut walked = 0u32;
        let mut blk = anchor;
        let mut eb = SiftErrBuf::zeroed();
        while blk != INVALID_BLOCK_NUMBER {
            let mut pg = ptr::null();
            let rc = sift_r3_l0h_io_rdlock_try(io, blk, SIFT_PT_L0_SLAB, &mut pg, &mut eb);
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            if !sift_l0_page_is_dir(pg) {
                if v.slab.is_some() {
                    sift_r3_l0h_io_rdunlock(io, blk);
                    let rc = sift_r3_l0s_visit_slab_try(v, blk, &mut eb);
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                } else {
                    let _ = scan_slab_chain(io, blk, v, pg)?;
                }
                return Ok(());
            }
            let sl = sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>();
            let d = ptr::read_unaligned(
                sl.add(SIZEOF_L0_SLAB_HDR as usize)
                    .cast::<CL0ShardDirData>(),
            );
            if v.page.is_some() {
                let rc = sift_r3_l0s_visit_page_try(v, blk, pg, &mut eb);
                if rc != SiftStatus::Ok {
                    sift_r3_l0h_io_rdunlock(io, blk);
                    return Err(err_from_buf(rc, &eb));
                }
            }
            scan_unlock(io, v, blk)?;
            if (d.nshards as u32) > SIFT_L0_SHARD_ABS_MAX as u32 {
                return Err(corrupt_err(format!(
                    "sift: the L0 directory at block {blk} names {} shards, past the {SIFT_L0_SHARD_ABS_MAX} a directory holds",
                    d.nshards
                )));
            }
            let dp = (&raw const d).cast::<u8>();
            for s in 0..d.nshards as usize {
                if v.slab.is_some() {
                    let mut spg = ptr::null();
                    let rc = sift_r3_l0h_io_rdlock_try(
                        io,
                        d.slab_tail[s],
                        SIFT_PT_L0_SLAB,
                        &mut spg,
                        &mut eb,
                    );
                    if rc != SiftStatus::Ok {
                        return Err(err_from_buf(rc, &eb));
                    }
                    let has_rows = *sift_r3_pf_page_data(spg.cast_mut())
                        .byte_add(20)
                        .cast::<u32>()
                        != 0;
                    sift_r3_l0h_io_rdunlock(io, d.slab_tail[s]);
                    if has_rows {
                        let rc = sift_r3_l0s_visit_slab_try(v, d.slab_tail[s], &mut eb);
                        if rc != SiftStatus::Ok {
                            return Err(err_from_buf(rc, &eb));
                        }
                    }
                } else {
                    if !scan_slab_chain(io, d.slab_tail[s], v, ptr::null())? || visit_stop(v)? {
                        return Ok(());
                    }
                    let pd_tail = *dp.add(104 + s * 4).cast::<u32>();
                    scan_pd_chain(io, pd_tail, v)?;
                }
            }
            blk = if follow_draining && !visit_stop(v)? {
                d.draining_slab_blk
            } else {
                INVALID_BLOCK_NUMBER
            };
            if blk != INVALID_BLOCK_NUMBER {
                chain_step(&mut walked, blk)?;
            }
        }
        Ok(())
    }
}

// ---- Direct non-throwing C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_page_is_dir(pg: *const c_char) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sl = unsafe { sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    (unsafe { *sl.add(4).cast::<u16>() } & SIFT_L0_SLAB_SHARD_DIR) != 0
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_l0_shm_unload(shm: *mut CL0ShardShm) {
    fence(Ordering::SeqCst);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*shm).dir_blk.store(INVALID_BLOCK_NUMBER, Ordering::SeqCst) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_hot_init(t: *mut c_void, tranche: c_int) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_l0s_shm_lock_init(t, tranche) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let shms = unsafe { t.cast::<u8>().add(128).cast::<CL0ShardShm>() };
    for e in unsafe { sift_pg_base::guard::opt_slice(shms, SIFT_L0_HOT_SLOTS) } {
        e.write_epoch.store(0, Ordering::Relaxed);
        e.dir_blk.store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
        e.nshards.store(0, Ordering::Relaxed);
        e.flush_wanted.store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
        e.claimed.store(0, Ordering::Relaxed);
        for s in 0..8 {
            e.tail[s].store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
            e.pd_tail[s].store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
        }
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_l0_hot_unpin(e: *mut CL0ShardShm) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*e).active.fetch_sub(1, Ordering::SeqCst) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_l0_hot_find(
    t: *mut c_void,
    l: &CRelFileLocator,
    part_id: u64,
) -> *mut CL0ShardShm {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = key_hash(l, part_id) as usize;
        let shms = t.byte_add(128).cast::<CL0ShardShm>();
        for i in 0..SIFT_L0_HOT_PROBES {
            let e = shms.add((h + i) % SIFT_L0_HOT_SLOTS);
            let g = (*e).claimed.load(Ordering::Acquire);
            if g == 0 {
                return ptr::null_mut();
            }
            fence(Ordering::Acquire);
            if (g & 1) == 0 && (*e).part_id == part_id && (*e).locator == *l {
                return if pin_at(&*e, g) { e } else { ptr::null_mut() };
            }
        }
        ptr::null_mut()
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_l0_hot_claim(
    t: *mut c_void,
    l: &CRelFileLocator,
    part_id: u64,
) -> *mut CL0ShardShm {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let h = key_hash(l, part_id) as usize;
        let shms = t.byte_add(128).cast::<CL0ShardShm>();
        let mut found: *mut CL0ShardShm = ptr::null_mut();
        let mut cold: *mut CL0ShardShm = ptr::null_mut();
        let mut idle: *mut CL0ShardShm = ptr::null_mut();
        sift_r3_l0s_shm_lock(t);
        for i in 0..SIFT_L0_HOT_PROBES {
            let e = shms.add((h + i) % SIFT_L0_HOT_SLOTS);
            let cl = (*e).claimed.load(Ordering::Relaxed);
            if cl == 0 {
                if cold.is_null() {
                    cold = e;
                }
                break;
            }
            if (*e).part_id == part_id && (*e).locator == *l {
                found = e;
                break;
            }
            if (*e).active.load(Ordering::Relaxed) == 0 {
                if (*e).dir_blk.load(Ordering::Relaxed) == INVALID_BLOCK_NUMBER {
                    if cold.is_null() {
                        cold = e;
                    }
                } else if idle.is_null() {
                    idle = e;
                }
            }
        }
        if found.is_null() && !cold.is_null() && key_take(&mut *cold, l, part_id) {
            found = cold;
        }
        if found.is_null() && !idle.is_null() && key_take(&mut *idle, l, part_id) {
            found = idle;
        }
        if !found.is_null() {
            (*found).active.fetch_add(1, Ordering::SeqCst);
        }
        sift_r3_l0s_shm_unlock(t);
        found
    }
}

unsafe fn with_locked_flush_shards<R>(
    f: *mut CL0Flush,
    op: impl FnOnce(&CL0Flush, &CL0ShardShm) -> R,
) -> R {
    // SAFETY: `f` and `(*f).shm` are valid per caller contract.
    unsafe {
        let fr = &*f;
        let shm = &*fr.shm;
        let mut held = [0u32; 8];
        let nheld = sift_r3_l0s_gc_lock_shards(
            fr.gc,
            &shm.locator,
            shm.part_id,
            shm.nshards.load(Ordering::Relaxed),
            held.as_mut_ptr(),
        );
        let res = op(fr, shm);
        sift_r3_l0s_gc_unlock_shards(fr.gc, held.as_ptr(), nheld);
        res
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_l0_flush_epoch(f: &mut CL0Flush) -> u64 {
    // SAFETY: locks all shards of `f` while reading `write_epoch`.
    unsafe { with_locked_flush_shards(f, |_, shm| shm.write_epoch.load(Ordering::Relaxed)) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_l0_flush_pause(f: *mut CL0Flush, _dir: u32, epoch: *const u64) -> bool {
    // SAFETY: locks all shards of `f` while checking epoch and optionally unloading.
    unsafe {
        with_locked_flush_shards(f, |fr, shm| {
            let matches = epoch.is_null() || *epoch == shm.write_epoch.load(Ordering::Relaxed);
            if matches {
                sift_l0_shm_unload(fr.shm);
            }
            matches
        })
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_l0_flush_resume(f: *mut CL0Flush, dir: u32) {
    fence(Ordering::SeqCst);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*(*f).shm).dir_blk.store(dir, Ordering::SeqCst) };
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_dir_create(
    io: *const CL0PageIO,
    nshards: u32,
    draining: u32,
    dir_gen: u64,
    dir_flags: u16,
    floor: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut d = dir_fresh(nshards, dir_gen, draining, dir_flags);
    let mut dir_blk = INVALID_BLOCK_NUMBER;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_l0h_io_alloc_try(io, &mut dir_blk, &mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    alloc_shards(
        io,
        &mut d,
        0,
        nshards as usize,
        (dir_flags & SIFT_L0_DIR_HEAPREF) != 0,
    )?;
    dir_write(io, dir_blk, &d, floor)?;
    *out = dir_blk;
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_dir_promote(
    io: &CL0PageIO,
    cold_tail: u32,
    nshards: u32,
    floor: u64,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut dir_blk = INVALID_BLOCK_NUMBER;
        let mut eb = SiftErrBuf::zeroed();
        let rc = sift_r3_l0h_io_alloc_try(io, &mut dir_blk, &mut eb);
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let mut d = CL0ShardDirData::default();
        let mut min_xid = floor;
        let mut href = false;
        let mut blk = cold_tail;
        let mut steps = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            if steps >= SIFT_L0_HEAPREF_HARD_PAGES {
                return Err(corrupt_err(format!(
                    "sift: the L0 chain through block {cold_tail} exceeds {SIFT_L0_HEAPREF_HARD_PAGES} pages"
                )));
            }
            let pg = sift_pg_base::guard::host_out(ptr::null(), |output, eb| {
                sift_r3_l0h_io_rdlock_try(io, blk, SIFT_PT_L0_SLAB, output, eb)
            })?;
            let (flags, prev, cpages, crows, smn) = {
                let sl = sift_r3_pf_page_data(pg.cast_mut()).cast::<u8>();
                (
                    *sl.add(4).cast::<u16>(),
                    *sl.add(12).cast::<u32>(),
                    *sl.add(18).cast::<u16>(),
                    *sl.add(20).cast::<u32>(),
                    *sl.add(24).cast::<u64>(),
                )
            };
            sift_r3_l0h_io_rdunlock(io, blk);
            if steps == 0 {
                href = (flags & SIFT_L0_SLAB_HEAPREF) != 0;
                d = dir_fresh(
                    nshards,
                    1,
                    INVALID_BLOCK_NUMBER,
                    if href { SIFT_L0_DIR_HEAPREF } else { 0 },
                );
                d.slab_tail[0] = cold_tail;
                *(&raw mut d).byte_add(56).cast::<u16>() = cpages;
                d.slab_rows[0] = crows as u64;
            }
            if smn != 0 && (min_xid == 0 || smn < min_xid) {
                min_xid = smn;
            }
            blk = prev;
            steps += 1;
        }
        alloc_shards(io, &mut d, 1, nshards as usize, href)?;
        dir_write(io, dir_blk, &d, min_xid)?;
        *out = dir_blk;
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_dir_read(
    io: *const CL0PageIO,
    blk: u32,
    out: *mut CL0ShardDirData,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *out = dir_read_impl(io, blk)? };
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_shm_load(
    io: *const CL0PageIO,
    shm: *mut CL0ShardShm,
    dir_blk: u32,
) -> Result<(), sift_host::SiftError> {
    let d = dir_read_impl(io, dir_blk)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    shm_install(unsafe { &*shm }, dir_blk, &d);
    Ok(())
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_shard_apply(
    ctx: *mut c_void,
    items: *const *mut c_void,
    n: u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds `CL0ShardCtx` and `items[..n]` C-ABI invariants.
    unsafe { shard_apply_impl(ctx, items, n) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_scan(
    io: *const CL0PageIO,
    anchor: u32,
    v: *const CL0ScanVisitor,
    follow_draining: bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    l0_scan_impl(io, anchor, unsafe { &*v }, follow_draining)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_flush_seal(
    f: *mut CL0Flush,
    commit_anchor: unsafe extern "C" fn(*mut c_void, u32, CL0Totals),
    cctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fr = &mut *f;
        fr.active_dir = INVALID_BLOCK_NUMBER;
        let old = dir_read_impl(fr.io, fr.old_dir)?;
        let old_flags = *(&raw const old).byte_add(6).cast::<u16>();
        let mut active = INVALID_BLOCK_NUMBER;

        sift_r3_l0_dir_create(
            fr.io,
            old.nshards as u32,
            fr.old_dir,
            old.dir_gen + 1,
            old_flags,
            fr.floor,
            &mut active,
        )?;
        let v1 = dir_read_impl(fr.io, active)?;
        if !fr.shm.is_null() && (*fr.shm).dir_blk.load(Ordering::Relaxed) != INVALID_BLOCK_NUMBER {
            sift_l0_flush_pause(f, fr.old_dir, ptr::null());
        }
        let mut totals = CL0Totals::default();

        sift_pg_base::host_result!(sift_r3_l0s_dir_totals_try(
            fr.io,
            active,
            v1,
            true,
            &mut totals
        ))?;

        sift_pg_base::host_result!(sift_r3_l0s_call_anchor_try(
            commit_anchor,
            cctx,
            active,
            totals
        ))?;
        fr.active_dir = active;
        if !fr.shm.is_null() {
            let shm = &*fr.shm;
            let mut held = [0u32; 8];
            let nheld = sift_r3_l0s_gc_lock_shards(
                fr.gc,
                &shm.locator,
                shm.part_id,
                shm.nshards.load(Ordering::Relaxed),
                held.as_mut_ptr(),
            );
            shm_install(shm, fr.active_dir, &v1);
            sift_r3_l0s_gc_unlock_shards(fr.gc, held.as_ptr(), nheld);
        }
        let old2 = dir_read_impl(fr.io, fr.old_dir)?;
        let op = (&raw const old2).cast::<u8>();
        let mut targets: Vec<(u32, bool)> = Vec::with_capacity(17);
        for s in 0..old2.nshards as usize {
            targets.push((old2.slab_tail[s], false));
            let pd_t = *op.add(104 + s * 4).cast::<u32>();
            if pd_t != INVALID_BLOCK_NUMBER {
                targets.push((pd_t, true));
            }
        }
        targets.push((fr.old_dir, false));
        let mut i = 0usize;
        while i < targets.len() {
            sift_pg_base::host_result!(sift_r3_l0h_io_rec_begin_try(fr.io))?;
            let end = (i + SIFT_L0_REC_PAGES).min(targets.len());
            for &(blk, is_pd) in &targets[i..end] {
                let ptype = if is_pd {
                    SIFT_PT_PEND_DEL
                } else {
                    SIFT_PT_L0_SLAB
                };
                let pg = sift_pg_base::guard::host_out(ptr::null_mut(), |pg, eb| {
                    sift_r3_l0h_io_rec_page_try(fr.io, blk, ptype, false, pg, eb)
                })?;
                if is_pd {
                    *sift_r3_pf_page_data(pg).byte_add(4).cast::<u16>() |= SIFT_PEND_DEL_SEALED;
                } else {
                    let sflags = *sift_r3_pf_page_data(pg).byte_add(4).cast::<u16>();
                    if (sflags & SIFT_L0_SLAB_HEAPREF) != 0 {
                        sift_l0_href_seal(pg);
                    } else {
                        slab_seal(pg);
                    }
                }
            }
            sift_pg_base::host_result!(sift_r3_l0h_io_rec_done_try(fr.io))?;
            i += SIFT_L0_REC_PAGES;
        }
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_l0_flush_publish(
    f: *mut CL0Flush,
    publish: unsafe extern "C" fn(*mut c_void, u32, CL0Totals),
    pctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let fr = &mut *f;
        fr.replacement = INVALID_BLOCK_NUMBER;
        if !fr.shm.is_null() {
            sift_l0_flush_pause(f, fr.active_dir, ptr::null());
        }
        let mut live = dir_read_impl(fr.io, fr.active_dir)?;
        let mut totals = CL0Totals::default();
        let mut eb = SiftErrBuf::zeroed();
        let rc =
            sift_r3_l0s_dir_totals_try(fr.io, fr.active_dir, live, false, &mut totals, &mut eb);
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        let cold = totals.rows == 0 && totals.pd_pages == 0; // _pad is pd_pages at offset 12
        let mut v2 = INVALID_BLOCK_NUMBER;
        if !cold {
            let rc = sift_r3_l0h_io_alloc_try(fr.io, &mut v2, &mut eb);
            if rc != SiftStatus::Ok {
                return Err(err_from_buf(rc, &eb));
            }
            fr.replacement = v2;
            live.draining_slab_blk = INVALID_BLOCK_NUMBER;
            live.dir_gen += 1;
            dir_write(fr.io, v2, &live, fr.floor)?;
        }
        let pub_tot = if cold { CL0Totals::default() } else { totals };
        let rc = sift_r3_l0s_call_anchor_try(publish, pctx, v2, pub_tot, &mut eb);
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        if !fr.shm.is_null() {
            let shm = &*fr.shm;
            shm.flush_wanted
                .store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
            if !cold {
                note_flush_dir_impl(&live, &*fr.shm, fr.flush_now_pages);
                shm_install(shm, v2, &live);
            }
        }
        Ok(())
    }
}
