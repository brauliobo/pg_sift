//! Live C-ABI cutover for tombstone log sync, merge, spill, and lookup (`tomb.c`).

use crate::f1::tomb::tomb::CSiftTomb;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::pg::INVALID_XID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_maint::tomb_alg::{
    drop_spent_locks, find_tomb_run, merge_tombs_in_place, tomb_gallop, tomb_radix_sort,
    tomb_run_in_range,
};
use sift_maint::tomb_ops::{
    SIFT_TOMB_CAP, chain_step_is_cycle, compute_sync_budget, grow_cap, mark_hot_offsets,
    plan_tomb_merge, scan_tomb_batch, tomb_followed_dup,
};

use crate::f1::common::corrupt_other_err;
use crate::f1::common::invariant_err;
use crate::f1::common::pg_alloc_u8 as pg_alloc;
use crate::f1::common::pg_free;
use crate::f1::store::types::CSiftSegEntry;
pub use crate::f1::tomb::abi::*;
use crate::f1::tomb::tomb::sift_tomb_is_seg;
use crate::f1::tomb::tomb::{TombEntry, as_tomb_slice, as_tomb_slice_mut};
use crate::f1::tomb::write::CSiftTombChan;
use crate::ffi_guard;
use crate::guard::{host_try, opt_slice, opt_slice_mut};

use crate::bm25::consts::SIFT_SEG_WBUF_OPEN;

pub(crate) fn tomb_corrupt(rel: *mut c_void, detail: &str) -> SiftError {
    let mut cbuf = Vec::with_capacity(detail.len() + 1);
    cbuf.extend_from_slice(detail.as_bytes());
    cbuf.push(0);
    if let Err(e) = host_try(|eb| {
        // SAFETY: `cbuf` is NUL-terminated; C helper raises SIFT_DAMAGE_DATA caught into `eb`.
        unsafe { sift_f1lt_tomb_corrupt_try(rel, cbuf.as_ptr().cast(), eb) }
    }) {
        return e;
    }
    let mut name_buf = [0u8; 128];
    // SAFETY: reads relation name when non-null.
    if !rel.is_null() {
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        unsafe { sift_f1c_rel_name(rel, name_buf.as_mut_ptr(), name_buf.len()) };
    }
    corrupt_other_err(detail)
}

/// Direct C export: `sift_tomb_find_seg`.
///
/// # Safety
/// `dir` must point to a valid `SiftDirSnapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_find_seg(dir: *const c_void) -> *const CSiftSegEntry {
    if dir.is_null() {
        return ptr::null();
    }
    let mut segs: *const CSiftSegEntry = ptr::null();
    // SAFETY: `dir` is a valid `SiftDirSnapshot`.
    let n = unsafe { sift_f1lt_dir_segs(dir, &mut segs) };
    if n <= 0 || segs.is_null() {
        return ptr::null();
    }
    // SAFETY: `segs` holds `n` entries.
    let sl = unsafe { opt_slice(segs, n as usize) };
    for (i, s) in sl.iter().enumerate() {
        // SAFETY: pointer to `s` is valid.
        if unsafe { sift_tomb_is_seg(s) } {
            // SAFETY: `i < n`.
            return unsafe { segs.add(i) };
        }
    }
    ptr::null()
}

/// Direct C export: `sift_tomb_empty`.
///
/// # Safety
/// `t` must point to a valid `CSiftTombLog`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_empty(t: *const CSiftTombLog) -> bool {
    // SAFETY: `t` is valid.
    unsafe { t.as_ref() }
        .is_none_or(|log| log.nents.saturating_add(log.nrecent) == 0 && log.spilled.nruns == 0)
}

/// Direct C export: `sift_tomb_has_hot`.
///
/// # Safety
/// `t` must point to a valid `CSiftTombLog`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_has_hot(t: *const CSiftTombLog) -> bool {
    // SAFETY: `t` is valid.
    unsafe { t.as_ref() }.is_some_and(|log| !log.hotm.is_null() || log.hotspilled.nruns > 0)
}

pub(crate) unsafe fn tomb_unread_inner(t: &mut CSiftTombLog, generation: u64, hdr: u32) {
    t.generation = generation;
    t.hdr = hdr;
    t.dir_head = INVALID_BLOCK_NUMBER;
    t.dir_tail = INVALID_BLOCK_NUMBER;
    t.synced = 0;
    t.last = INVALID_BLOCK_NUMBER;
    t.lastcnt = 0;
    t.seqbase = 0;
    t.followed = false;
    t.chan = CSiftTombChan::default();
    t.keys = CSiftTombKeys::default();
    t.keys_cover = false;
    t.nents = 0;
    t.nrecent = 0;
    t.dvecs = 0;
    t.dv_oldest = INVALID_XID;
    // SAFETY: resets sort run sets owned by `t`.
    unsafe {
        sift_srun_reset(&mut t.spilled);
        sift_srun_reset(&mut t.hotspilled);
        if !t.hotm.is_null() {
            sift_f1lt_hotm_destroy(t.hotm);
            t.hotm = ptr::null_mut();
        }
    }
}

/// Direct C export: `tomb_reset`.
///
/// # Safety
/// `t` must be valid; `e` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tomb_reset(t: *mut CSiftTombLog, e: *const CSiftSegEntry) {
    // SAFETY: `t` is valid; `e` is null or valid.
    let Some(log) = (unsafe { t.as_mut() }) else {
        return;
    };
    // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
    let (generation, hdr) = unsafe { e.as_ref() }.map_or((0, INVALID_BLOCK_NUMBER), |seg| {
        (seg.generation, seg.header_blk)
    });
    // SAFETY: resets `log` fields.
    unsafe { tomb_unread_inner(log, generation, hdr) };
    log.foldable = 0;
    log.foldable_dv = 0;
    log.fold_due = false;
}

/// Direct C export: `sift_tomb_forget`.
///
/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_forget(t: *mut CSiftTombLog) {
    // SAFETY: forwards to `tomb_reset`.
    unsafe { tomb_reset(t, ptr::null()) };
}

/// Direct C export: `sift_tomb_xact_end`.
///
/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_xact_end(t: *mut CSiftTombLog) {
    // SAFETY: `t` is valid.
    let Some(log) = (unsafe { t.as_mut() }) else {
        return;
    };
    log.written = 0;
    // SAFETY: checks whether sort run sets have active temp files.
    let active =
        unsafe { sift_f1lt_srun_active(&log.spilled) || sift_f1lt_srun_active(&log.hotspilled) };
    if active {
        let (g, h) = (log.generation, log.hdr);
        // SAFETY: resets spilled state.
        unsafe { tomb_unread_inner(log, g, h) };
    }
}

unsafe fn merge_into_arr(
    cxt: *mut c_void,
    arr: &mut *mut CSiftTomb,
    na: &mut u32,
    cap: &mut u32,
    b: &[CSiftTomb],
) -> Result<(), SiftError> {
    let k = na.saturating_add(b.len() as u32);
    if k > *cap {
        let new_cap = grow_cap(*cap, k, 64);
        let mut p = (*arr).cast::<c_void>();
        host_try(|eb| {
            // SAFETY: regrows `*arr` in `cxt`.
            unsafe {
                sift_f1lt_regrow_huge_try(
                    cxt,
                    &mut p,
                    (new_cap as usize) * size_of::<CSiftTomb>(),
                    eb,
                )
            }
        })?;
        *arr = p.cast::<CSiftTomb>();
        *cap = new_cap;
    }
    if !b.is_empty() && !(*arr).is_null() {
        // SAFETY: `*arr` now has capacity >= `*na + b.len()`.
        let dst = unsafe { opt_slice_mut(*arr, k as usize) };
        merge_tombs_in_place(as_tomb_slice_mut(dst), *na as usize, as_tomb_slice(b));
    }
    *na = k;
    Ok(())
}

pub(crate) unsafe fn tomb_flatten_inner(t: &mut CSiftTombLog) -> Result<(), SiftError> {
    if t.nrecent == 0 {
        return Ok(());
    }
    // SAFETY: `t.recent` holds `t.nrecent` entries.
    let rec = unsafe { opt_slice(t.recent, t.nrecent as usize) };
    let mut ents = t.ents;
    let mut nents = t.nents;
    let mut capents = t.capents;
    // SAFETY: merges `rec` into `ents`.
    unsafe { merge_into_arr(t.cxt, &mut ents, &mut nents, &mut capents, rec)? };
    t.ents = ents;
    t.nents = nents;
    t.capents = capents;
    t.nrecent = 0;
    Ok(())
}

/// FFI entrypoint for `tomb_flatten`.
///
/// # Safety
/// `t` must be valid; `err` null or valid.
pub(crate) unsafe fn sift_rs_f1_tomb_flatten(
    t: *mut CSiftTombLog,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: flattens `recent` into `ents`.
        unsafe { tomb_flatten_inner(log) }
    })
}

unsafe fn tomb_spill_inner(t: &mut CSiftTombLog) -> Result<(), SiftError> {
    // SAFETY: flattens `recent` into `ents`.
    unsafe { tomb_flatten_inner(t)? };
    host_try(|eb| {
        // SAFETY: spills `t.ents[..t.nents]` into `t.spilled`.
        unsafe { sift_f1lt_srun_add_try(&mut t.spilled, t.ents.cast(), u64::from(t.nents), eb) }
    })?;
    // SAFETY: frees `t.ents`.
    unsafe { pg_free(t.ents.cast()) };
    t.ents = ptr::null_mut();
    t.nents = 0;
    t.capents = 0;
    if !t.hotm.is_null() {
        host_try(|eb| {
            // SAFETY: spills `t.hotm` into `t.hotspilled` and destroys HTAB.
            unsafe { sift_f1lt_hotm_spill_try(&mut t.hotm, &mut t.hotspilled, eb) }
        })?;
    }
    Ok(())
}

unsafe fn tomb_add_inner(
    t: &mut CSiftTombLog,
    batch: &mut [CSiftTomb],
    limit: u64,
) -> Result<(), SiftError> {
    let mut hot_err: Option<SiftError> = None;
    let (dvecs, dv_oldest) = scan_tomb_batch(as_tomb_slice(batch), t.dv_oldest, |succ, pred| {
        if hot_err.is_none()
            && let Err(e) = host_try(|eb| {
                // SAFETY: enters `(succ, pred)` into `t.hotm` in `t.cxt`.
                unsafe { sift_f1lt_hotm_enter_try(&mut t.hotm, t.cxt, succ, pred, eb) }
            })
        {
            hot_err = Some(e);
        }
    });
    if let Some(e) = hot_err {
        return Err(e);
    }
    t.dvecs = t.dvecs.saturating_add(dvecs);
    t.dv_oldest = dv_oldest;

    tomb_radix_sort(as_tomb_slice_mut(batch));
    let n = drop_spent_locks(as_tomb_slice_mut(batch));
    let kept = &batch[..n];
    let plan = plan_tomb_merge(t.nents, t.nrecent, n as u32, t.spill, limit);
    if plan.into_main {
        let (mut ents, mut nents, mut capents) = (t.ents, t.nents, t.capents);
        // SAFETY: merges into `ents`.
        unsafe { merge_into_arr(t.cxt, &mut ents, &mut nents, &mut capents, kept)? };
        t.ents = ents;
        t.nents = nents;
        t.capents = capents;
    } else {
        let (mut rec, mut nrec, mut caprec) = (t.recent, t.nrecent, t.caprecent);
        // SAFETY: merges into `recent`.
        unsafe { merge_into_arr(t.cxt, &mut rec, &mut nrec, &mut caprec, kept)? };
        t.recent = rec;
        t.nrecent = nrec;
        t.caprecent = caprec;
        if plan.flatten_after {
            // SAFETY: flattens `recent` into `ents`.
            unsafe { tomb_flatten_inner(t)? };
        }
    }
    if plan.spill_after {
        // SAFETY: spills in-memory runs to temp files.
        unsafe { tomb_spill_inner(t)? };
    }
    Ok(())
}

unsafe fn tomb_sync_hdr_inner(
    rel: *mut c_void,
    t: &mut CSiftTombLog,
    dir: *const c_void,
) -> Result<Option<(*const CSiftSegEntry, u64, u32, bool)>, SiftError> {
    // SAFETY: `dir` is valid.
    let e_ptr = unsafe { sift_tomb_find_seg(dir) };
    // SAFETY: `e_ptr` is null or valid.
    let Some(e) = (unsafe { e_ptr.as_ref() }) else {
        // SAFETY: resets `t`.
        unsafe { tomb_reset(t, ptr::null()) };
        return Ok(None);
    };
    if e.generation != t.generation {
        if t.generation == 0 {
            // SAFETY: resets `t` to `e`.
            unsafe { tomb_reset(t, e_ptr) };
        } else {
            t.seqbase = t.seqbase.wrapping_add(t.synced as u32);
            t.generation = e.generation;
            t.hdr = e.header_blk;
            t.dir_head = INVALID_BLOCK_NUMBER;
            t.dir_tail = INVALID_BLOCK_NUMBER;
            t.synced = 0;
            t.last = INVALID_BLOCK_NUMBER;
            t.lastcnt = 0;
            t.followed = true;
        }
    } else {
        let mut n = 0u64;
        let mut pub_ok = false;
        host_try(|eb| {
            // SAFETY: reads published count atomically when possible.
            unsafe { sift_f1lt_tomb_table_count_try(rel, e_ptr, t, &mut n, &mut pub_ok, eb) }
        })?;
        if pub_ok {
            return Ok(Some((e_ptr, n, t.last, true)));
        }
    }
    let mut info = CTombHdrInfo::default();
    host_try(|eb| {
        // SAFETY: reads tombstone header page.
        unsafe { sift_f1lt_read_tomb_hdr_try(rel, e_ptr, &mut info, eb) }
    })?;
    t.published = info.nentries;
    t.head = info.head;
    t.dir_head = info.dir_head;
    t.dir_tail = info.dir_tail;
    t.chan = if info.has_chan {
        info.chan
    } else {
        CSiftTombChan::default()
    };
    t.keys_cover = info.keys_cover;
    t.keys = if info.keys_cover {
        info.keys
    } else {
        CSiftTombKeys::default()
    };
    t.append_gen = e.generation;
    t.append_tail = info.tail;
    let start_blk = if t.last != INVALID_BLOCK_NUMBER {
        t.last
    } else {
        info.head
    };
    Ok(Some((e_ptr, info.nentries, start_blk, false)))
}

pub(crate) unsafe fn spilled_range_inner(
    t: &mut CSiftTombLog,
    lo: u64,
    hi: u64,
) -> Result<(*const CSiftTomb, u32), SiftError> {
    t.nfound = 0;
    if t.spilled.nruns > 0 {
        let mut found_p = t.found.cast::<c_void>();
        host_try(|eb| {
            // SAFETY: queries spilled sort runs.
            unsafe {
                sift_f1lt_srun_range_try(
                    &t.spilled,
                    lo,
                    hi,
                    &mut found_p,
                    &mut t.nfound,
                    &mut t.capfound,
                    eb,
                )
            }
        })?;
        t.found = found_p.cast::<CSiftTomb>();
    }
    if t.nfound > 1 && !t.found.is_null() {
        // SAFETY: `t.found` holds `t.nfound` writable entries.
        tomb_radix_sort(as_tomb_slice_mut(unsafe {
            opt_slice_mut(t.found, t.nfound as usize)
        }));
    }
    Ok((t.found, t.nfound))
}

unsafe fn tomb_find_inner(
    t: &mut CSiftTombLog,
    key: u64,
) -> Result<(*const CSiftTomb, c_int), SiftError> {
    // SAFETY: `t.ents` / `t.recent` hold `t.nents` / `t.nrecent` entries.
    let (m_sl, r_sl) = unsafe {
        (
            opt_slice(t.ents, t.nents as usize),
            opt_slice(t.recent, t.nrecent as usize),
        )
    };
    let (m_lo, nm) = find_tomb_run(as_tomb_slice(m_sl), key);
    let (r_lo, nr) = find_tomb_run(as_tomb_slice(r_sl), key);
    if t.spilled.nruns > 0 {
        // SAFETY: reads matching range from spilled runs into `t.found`.
        let (_, ns) = unsafe { spilled_range_inner(t, key, key)? };
        let total = (ns as usize) + nm + nr;
        if (total as u32) > t.capfound {
            let new_cap = grow_cap(0, (total as u32).saturating_mul(2), 16);
            let mut fp = t.found.cast::<c_void>();
            host_try(|eb| {
                // SAFETY: grows `t.found` in `t.cxt`.
                unsafe {
                    sift_f1lt_regrow_huge_try(
                        t.cxt,
                        &mut fp,
                        (new_cap as usize) * size_of::<CSiftTomb>(),
                        eb,
                    )
                }
            })?;
            t.found = fp.cast::<CSiftTomb>();
            t.capfound = new_cap;
        }
        if total > 0 && !t.found.is_null() {
            // SAFETY: `t.found` has capacity >= `total`.
            let dst = unsafe { opt_slice_mut(t.found, total) };
            let ns_u = ns as usize;
            if nm > 0 {
                dst[ns_u..ns_u + nm].copy_from_slice(&m_sl[m_lo..m_lo + nm]);
            }
            if nr > 0 {
                dst[ns_u + nm..ns_u + nm + nr].copy_from_slice(&r_sl[r_lo..r_lo + nr]);
            }
        }
        return Ok((
            if total > 0 { t.found } else { ptr::null() },
            total as c_int,
        ));
    }
    let total = nm + nr;
    if nr == 0 {
        let ptr_m = if nm > 0 {
            // SAFETY: `m_lo < t.nents`.
            unsafe { t.ents.add(m_lo) }
        } else {
            ptr::null()
        };
        return Ok((ptr_m, total as c_int));
    }
    if nm == 0 {
        // SAFETY: `r_lo < t.nrecent`.
        return Ok((unsafe { t.recent.add(r_lo) }, total as c_int));
    }
    if (total as u32) > t.caprun {
        let new_cap = grow_cap(0, (total as u32).saturating_mul(2), 8);
        // SAFETY: allocates scratch run array in `t.cxt`.
        let nb = unsafe {
            pg_alloc(
                t.cxt.cast::<HostMemCtx>(),
                (new_cap as usize) * size_of::<CSiftTomb>(),
                false,
            )?
        }
        .cast::<CSiftTomb>();
        // SAFETY: frees previous scratch array.
        unsafe { pg_free(t.run.cast()) };
        t.run = nb;
        t.caprun = new_cap;
    }
    // SAFETY: `t.run` has capacity >= `total`.
    let dst = unsafe { opt_slice_mut(t.run, total) };
    dst[..nm].copy_from_slice(&m_sl[m_lo..m_lo + nm]);
    dst[nm..total].copy_from_slice(&r_sl[r_lo..r_lo + nr]);
    Ok((t.run, total as c_int))
}

/// FFI entrypoint for `sift_tomb_sync_header`.
///
/// # Safety
/// `rel`, `t`, `dir` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_sync_hdr(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    dir: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: syncs tombstone header fields.
        let _ = unsafe { tomb_sync_hdr_inner(rel, log, dir)? };
        Ok(())
    })
}

/// FFI entrypoint for `tomb_sync_impl`.
///
/// # Safety
/// `rel`, `t`, `dir` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_sync(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    dir: *const c_void,
    maint: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let (mut cache_lim, mut work_kb, mut maint_kb) = (0u64, 0u64, 0u64);
        // SAFETY: reads PG memory config globals.
        unsafe { sift_f1lt_sync_mem_params(&mut cache_lim, &mut work_kb, &mut maint_kb) };
        let budget =
            compute_sync_budget(cache_lim, work_kb, maint_kb, log.written, maint, log.spill);
        // SAFETY: reads tombstone header and starting block.
        let Some((e_ptr, n, mut blk, pub_mode)) = (unsafe { tomb_sync_hdr_inner(rel, log, dir)? })
        else {
            return Ok(());
        };
        // SAFETY: `e_ptr` came from `sift_tomb_find_seg`.
        let seg = unsafe { *e_ptr };
        if log.spill && u64::from(log.nents) + u64::from(log.nrecent) > budget.limit {
            // SAFETY: spills existing in-memory entries.
            unsafe { tomb_spill_inner(log)? };
        }
        if n < log.synced {
            return Err(tomb_corrupt(
                rel,
                &format!(
                    "The tombstone log header counts {} entries, {} were read before.",
                    n, log.synced
                ),
            ));
        }
        if n == log.synced {
            return Ok(());
        }
        struct SyncBatchGuard(*mut c_void);
        impl Drop for SyncBatchGuard {
            fn drop(&mut self) {
                // SAFETY: deletes the child AllocSetContext and tracker allocated by `begin_try`.
                unsafe { sift_f1lt_sync_batch_end(self.0) };
            }
        }
        let mut cap = ((n - log.synced).min(budget.chunk) as u32 + SIFT_TOMB_CAP as u32).max(64);
        let mut scope_ptr: *mut c_void = ptr::null_mut();
        let mut batch_ptr: *mut CSiftTomb = ptr::null_mut();
        host_try(|eb| {
            // SAFETY: creates `tomb_sync_batch` memory scope and allocates initial `SiftTomb` buffer.
            unsafe {
                sift_f1lt_sync_batch_begin_try(
                    budget.batch_budget,
                    cap,
                    &mut scope_ptr,
                    &mut batch_ptr,
                    eb,
                )
            }
        })?;
        let _batch_guard = SyncBatchGuard(scope_ptr);
        let mut nb = 0u32;
        let mut synced = log.synced;
        let mut last = log.last;
        let mut lc = log.lastcnt;
        let mut vis = 0u32;
        let mut rd = CSiftTombPageRead {
            next: INVALID_BLOCK_NUMBER,
            nent: 0,
            entries: [CSiftTomb::default(); SIFT_TOMB_CAP],
        };
        while blk != INVALID_BLOCK_NUMBER {
            let from = if blk == last { lc } else { 0 };
            host_try(|eb| {
                // SAFETY: reads tombstone page `blk` into `rd`.
                unsafe {
                    sift_f1lt_read_tomb_page_try(
                        rel,
                        seg.generation,
                        blk,
                        from,
                        pub_mode && !maint,
                        n - synced,
                        &mut rd,
                        eb,
                    )
                }
            })?;
            vis = vis.saturating_add(1);
            if vis > 4096 {
                let mut nblks = 0u32;
                host_try(|eb| {
                    // SAFETY: queries relation block count.
                    unsafe { sift_f1lt_rel_nblocks_try(rel, &mut nblks, eb) }
                })?;
                if chain_step_is_cycle(vis, nblks, 4096) {
                    return Err(tomb_corrupt(rel, "The tombstone pages form a loop."));
                }
            }
            let count = rd.nent.saturating_sub(from);
            if nb.saturating_add(count) > cap {
                cap = cap
                    .saturating_mul(2)
                    .max(nb.saturating_add(rd.nent))
                    .max(64);
                host_try(|eb| {
                    // SAFETY: regrows `batch_ptr` inside `tomb_sync_batch` context.
                    unsafe { sift_f1lt_sync_batch_grow_try(scope_ptr, &mut batch_ptr, cap, eb) }
                })?;
            }
            for i in 0..count as usize {
                let mut ent = rd.entries[i];
                ent.seq = log.seqbase.wrapping_add(synced as u32);
                synced += 1;
                if log.followed {
                    // SAFETY: checks if `ent` already exists in `log`.
                    let (h_ptr, hn) = unsafe { tomb_find_inner(log, ent.key)? };
                    // SAFETY: `h_ptr` holds `hn` entries when > 0.
                    let existing = unsafe { opt_slice(h_ptr, hn.max(0) as usize) };
                    if tomb_followed_dup(as_tomb_slice(existing), &TombEntry(ent)) {
                        continue;
                    }
                }
                // SAFETY: `nb < cap` ensured by grow check above.
                unsafe { batch_ptr.add(nb as usize).write(ent) };
                nb += 1;
            }
            last = blk;
            lc = rd.nent;
            blk = rd.next;
            if u64::from(nb) >= budget.chunk {
                host_try(|eb| {
                    // SAFETY: records and asserts `tomb_sync_batch` memory highwater.
                    unsafe { sift_f1lt_sync_batch_assert_try(scope_ptr, eb) }
                })?;
                // SAFETY: `batch_ptr` holds `nb` initialized entries.
                let batch_slice = unsafe { opt_slice_mut(batch_ptr, nb as usize) };
                // SAFETY: merges chunk into `log`.
                unsafe { tomb_add_inner(log, batch_slice, budget.limit)? };
                nb = 0;
                log.synced = synced;
                log.last = last;
                log.lastcnt = lc;
            }
        }
        if nb > 0 {
            host_try(|eb| {
                // SAFETY: records and asserts `tomb_sync_batch` memory highwater.
                unsafe { sift_f1lt_sync_batch_assert_try(scope_ptr, eb) }
            })?;
            // SAFETY: `batch_ptr` holds `nb` initialized entries.
            let batch_slice = unsafe { opt_slice_mut(batch_ptr, nb as usize) };
            // SAFETY: merges remaining batch into `log`.
            unsafe { tomb_add_inner(log, batch_slice, budget.limit)? };
        }
        log.synced = synced;
        log.last = last;
        log.lastcnt = lc;
        if seg.kind == SIFT_SEG_WBUF_OPEN && log.append_gen == seg.generation {
            log.append_tail = last;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_find`.
///
/// # Safety
/// `t`, `n_out`, `res_out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_find(
    t: *const CSiftTombLog,
    key: u64,
    n_out: *mut c_int,
    res_out: *mut *const CSiftTomb,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` points to `SiftTombLog` whose scratch fields are logically mutable.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: runs find over spilled + ents + recent.
        let (p, n) = unsafe { tomb_find_inner(log, key)? };
        // SAFETY: output pointers are valid.
        unsafe {
            if let Some(o) = n_out.as_mut() {
                *o = n;
            }
            if let Some(o) = res_out.as_mut() {
                *o = p;
            }
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_any`.
///
/// # Safety
/// `t`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f1_tomb_any(
    t: *const CSiftTombLog,
    lo: u64,
    hi: u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: `ents` and `recent` are valid slices.
        let hit = tomb_run_in_range(as_tomb_slice(unsafe { opt_slice(log.ents, log.nents as usize) }), lo, hi)
            // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
            || tomb_run_in_range(as_tomb_slice(unsafe { opt_slice(log.recent, log.nrecent as usize) }), lo, hi)
            || {
                // SAFETY: checks spilled runs.
                let (sp, ns) = unsafe { spilled_range_inner(log, lo, hi)? };
                // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
                tomb_run_in_range(as_tomb_slice(unsafe { opt_slice(sp, ns as usize) }), lo, hi)
            };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = hit;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_hot_pred`.
///
/// # Safety
/// `t`, `out` must be valid; `pred_out` may be null.
pub(crate) unsafe fn sift_rs_f1_tomb_hot_pred(
    t: *const CSiftTombLog,
    key: u64,
    pred_out: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `t` is valid.
        let log = unsafe { t.as_ref() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let mut pred = 0u64;
        // SAFETY: probes in-memory HTAB if present.
        if !log.hotm.is_null() && unsafe { sift_f1lt_hotm_find(log.hotm, key, &mut pred) } {
            // SAFETY: writes outputs when non-null.
            unsafe {
                if let Some(p) = pred_out.as_mut() {
                    *p = pred;
                }
                if let Some(o) = out.as_mut() {
                    *o = true;
                }
            }
            return Ok(());
        }
        if log.hotspilled.nruns == 0 {
            // SAFETY: `out` is writable.
            if let Some(o) = unsafe { out.as_mut() } {
                *o = false;
            }
            return Ok(());
        }
        let mut older: *mut c_void = ptr::null_mut();
        let (mut n, mut cap) = (0u32, 0u32);
        host_try(|eb| {
            // SAFETY: searches `hotspilled` runs.
            unsafe {
                sift_f1lt_srun_range_try(
                    &log.hotspilled,
                    key,
                    key,
                    &mut older,
                    &mut n,
                    &mut cap,
                    eb,
                )
            }
        })?;
        if n > 0 && !older.is_null() {
            // SAFETY: `older` holds `n` `CHotLink` entries.
            let links = unsafe { opt_slice(older.cast::<CHotLink>(), n as usize) };
            // SAFETY: `pred_out` is writable when non-null.
            if let Some(p) = unsafe { pred_out.as_mut() } {
                *p = links[links.len() - 1].pred;
            }
        }
        // SAFETY: frees temporary buffer.
        unsafe { pg_free(older) };
        // SAFETY: `out` is writable.
        if let Some(o) = unsafe { out.as_mut() } {
            *o = n > 0;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_tomb_hot_offsets`.
///
/// # Safety
/// `rel`, `t`, `mask` must be valid; `pos` may be null or point to 2 `u32`s.
pub(crate) unsafe fn sift_rs_f1_tomb_hot_offsets(
    rel: *mut c_void,
    t: *const CSiftTombLog,
    block: u32,
    pos: *mut u32,
    mask: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        #[cfg(feature = "testing")]
        if pos.is_null() {
            crate::f1::tomb::tomb::sift_tomb_hot_probes.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: `t` and `mask` are valid.
        let log = unsafe { t.cast_mut().as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        // SAFETY: `mask` holds `SIFT_OFFMASK_WORDS` words.
        let mask_sl = unsafe { opt_slice_mut(mask, SIFT_OFFMASK_WORDS) };
        let lo = u64::from(block) << 16;
        let hi = lo | 0xFFFF;
        // SAFETY: queries spilled runs.
        let (sp, ns) = unsafe { spilled_range_inner(log, lo, hi)? };
        // SAFETY: slices are valid.
        let sp_sl = unsafe { opt_slice(sp, ns as usize) };
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        let m_sl = unsafe { opt_slice(log.ents, log.nents as usize) };
        // SAFETY: caller upholds C-ABI pointer and lifetime contracts.
        let r_sl = unsafe { opt_slice(log.recent, log.nrecent as usize) };
        let mut scan_arr =
            |arr: &[CSiftTomb], pos_slot: Option<&mut u32>| -> Result<(), SiftError> {
                if arr.is_empty() {
                    return Ok(());
                }
                let from = if let Some(p) = pos_slot {
                    let g = tomb_gallop(as_tomb_slice(arr), *p as usize, lo);
                    *p = g as u32;
                    g
                } else {
                    find_tomb_run(as_tomb_slice(arr), lo).0
                };
                mark_hot_offsets(as_tomb_slice(arr), from, hi, mask_sl).map_err(|(off, blk)| {
                    tomb_corrupt(
                        rel,
                        &format!("The log names the heap offset {off} of block {blk}."),
                    )
                })
            };
        scan_arr(sp_sl, None)?;
        if pos.is_null() {
            scan_arr(m_sl, None)?;
            scan_arr(r_sl, None)?;
        } else {
            // SAFETY: `pos` points to 2 writable `u32` cursor indices.
            let pos_sl = unsafe { opt_slice_mut(pos, 2) };
            scan_arr(m_sl, Some(&mut pos_sl[0]))?;
            scan_arr(r_sl, Some(&mut pos_sl[1]))?;
        }
        Ok(())
    })
}
