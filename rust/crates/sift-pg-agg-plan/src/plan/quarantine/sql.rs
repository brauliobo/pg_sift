//! Live C-ABI cutover for `src/core/quarantine/sql.c` collection, active-count audit,
//! and relfile-matching helpers, delegating to `sift-quarantine::shm_ops`.

use crate::ffi_guard;
use crate::guard::host_try;
use crate::plan::quarantine::orch::{
    shm_view_zero, sift_quar_publish, sift_quar_reap, with_shm_lock,
};
use crate::plan::quarantine::pg_entry::{
    quar_host_db_exists_try as sift_quar_host_db_exists_try,
    quar_host_file_current_try as sift_quar_host_file_current_try,
    quar_host_has_top_xid as sift_quar_host_has_top_xid,
    quar_host_spill_live_try as sift_quar_host_spill_live_try,
    quar_host_view as sift_quar_host_view, sift_quar_local, sift_quar_table,
};
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_quarantine::orch::should_retry_rows_after_reap;

use sift_quarantine::r3_sql::rel_file_matches;
use sift_quarantine::shm_ops::{audit_active_slice, collect_rows_slices};
use sift_quarantine::{QUAR_ENTRIES, QUAR_LOCAL, QUAR_SPILL};

use crate::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, CQuarKey, CQuarShmView};

/// Collects local-database, foreign-database, and spill entries from `QuarShm` (under shared lock)
/// or from backend-local `sift_quar_local` when `v` is null.
///
/// # Safety
/// When `v` is non-null, caller must hold `q->lock` in shared mode. `copy` must hold up to
/// `QUAR_ENTRIES`, `foreign` (when non-null) up to `QUAR_ENTRIES`, `spill` (when non-null)
/// up to `QUAR_SPILL`, and `local` (when `v` is null) up to `QUAR_LOCAL`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_quar_collect_rows(
    v: *const CQuarShmView,
    local: *const CQuarEntry,
    my_db: u32,
    copy: *mut CQuarEntry,
    foreign: *mut CQuarEntry,
    nforeign_out: *mut c_int,
    spill: *mut CQuarKey,
    nspill_out: *mut c_int,
) -> c_int {
    // SAFETY: caller upholds `copy` / `foreign` / `spill` / `v` / `local` bounds under lock.
    let (copy_sl, foreign_sl, shared_entries, shared_spill_vec, local_sl) = unsafe {
        let copy_sl = opt_slice_mut(copy, QUAR_ENTRIES);
        let foreign_sl = if foreign.is_null() {
            None
        } else {
            Some(opt_slice_mut(foreign, QUAR_ENTRIES))
        };
        if let Some(view) = v.as_ref() {
            let limit = usize::from(*view.nused)
                .min(view.max_entries.clamp(0, QUAR_ENTRIES as i32) as usize);
            let entries = opt_slice(view.entry, limit);
            let spill_vec = if !spill.is_null() && !nspill_out.is_null() {
                let ns = ((*view.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed) as usize)
                    .min(QUAR_SPILL);
                Some(
                    opt_slice(view.spill, ns)
                        .iter()
                        .map(|k| k.to_rs())
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            };
            (copy_sl, foreign_sl, Some(entries), spill_vec, None)
        } else if !local.is_null() {
            (
                copy_sl,
                foreign_sl,
                None,
                None,
                Some(opt_slice(local, QUAR_LOCAL)),
            )
        } else {
            (copy_sl, foreign_sl, None, None, None)
        }
    };

    let mut spill_tmp = [sift_quarantine::QuarKey::default(); QUAR_SPILL];
    let (n, nforeign, nspill) = collect_rows_slices(
        shared_entries,
        shared_spill_vec.as_deref(),
        local_sl,
        my_db,
        copy_sl,
        foreign_sl,
        if !spill.is_null() && !nspill_out.is_null() {
            Some(&mut spill_tmp)
        } else {
            None
        },
    );

    if nspill > 0 && !spill.is_null() {
        // SAFETY: `spill` holds up to `QUAR_SPILL` writable keys.
        let spill_out = unsafe { opt_slice_mut(spill, nspill) };
        for (dst, &src) in spill_out.iter_mut().zip(spill_tmp[..nspill].iter()) {
            *dst = CQuarKey::from_rs(src);
        }
    }
    // SAFETY: non-null out pointers are writable.
    unsafe {
        if !nforeign_out.is_null() {
            *nforeign_out = nforeign as c_int;
        }
        if !nspill_out.is_null() {
            *nspill_out = nspill as c_int;
        }
    }
    n as c_int
}

/// Counts confirmed active entries in `QuarShm` under shared lock and checks parity with `active_count`.
///
/// # Safety
/// When `v` is non-null, caller must hold `q->lock` in shared mode. Out pointers must be valid.
pub unsafe fn sift_rs_quar_active_audit(
    v: *const CQuarShmView,
    my_db: u32,
    here_out: *mut c_int,
    matches_out: *mut bool,
) {
    // SAFETY: `v` is null or valid under caller's shared lock.
    let Some(view) = (unsafe { v.as_ref() }) else {
        // SAFETY: out pointers are writable when non-null.
        unsafe {
            if !here_out.is_null() {
                *here_out = 0;
            }
            if !matches_out.is_null() {
                *matches_out = true;
            }
        }
        return;
    };
    // SAFETY: `nused`, `entry`, and `active_count` are valid under caller's shared lock.
    let (entries, atomic_active) = unsafe {
        let limit =
            usize::from(*view.nused).min(view.max_entries.clamp(0, QUAR_ENTRIES as i32) as usize);
        (
            opt_slice(view.entry, limit),
            (*view.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
        )
    };
    let summary = audit_active_slice(entries, my_db, atomic_active);
    // SAFETY: out pointers are writable when non-null.
    unsafe {
        if !here_out.is_null() {
            *here_out = summary.here;
        }
        if !matches_out.is_null() {
            *matches_out = summary.matches_atomic;
        }
    }
}

/// Checks whether a `pg_class` tuple's `(relfilenode, reltablespace)` matches a `QuarKey`.
pub fn sift_rs_quar_rel_file_matches(
    tup_relfilenode: u32,
    tup_reltablespace: u32,
    my_db_tablespace: u32,
    key_rel: u32,
    key_spc: u32,
) -> bool {
    rel_file_matches(
        tup_relfilenode,
        tup_reltablespace,
        my_db_tablespace,
        key_rel,
        key_spc,
    )
}

/// Collects and reaps stale quarantine rows for `sift_quarantine_rows` in `qset_host.c`.
///
/// # Safety
/// `copy_out` must hold `QUAR_ENTRIES` writable slots; `live_out` and `err` must be valid.
pub unsafe fn sift_rs_quar_collect_and_reap(
    my_db: u32,
    copy_out: *mut CQuarEntry,
    live_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: publishes pending local entries before reading.
        unsafe { sift_quar_publish(sift_quar_table()) };
        // SAFETY: fetches shared table.
        let q = unsafe { sift_quar_table() };
        let mut foreign = vec![CQuarEntry::default(); QUAR_ENTRIES];
        let mut spill = [CQuarKey::default(); QUAR_SPILL];
        let collect_once = |copy_p: *mut CQuarEntry,
                            foreign_v: &mut [CQuarEntry],
                            spill_a: &mut [CQuarKey; QUAR_SPILL]|
         -> (usize, usize, usize) {
            let (mut nf, mut ns) = (0i32, 0i32);
            let n = if !q.is_null() {
                // SAFETY: collects rows under shared LWLock.
                unsafe {
                    with_shm_lock(q, false, |v| {
                        sift_rs_quar_collect_rows(
                            v,
                            ptr::null(),
                            my_db,
                            copy_p,
                            foreign_v.as_mut_ptr(),
                            &mut nf,
                            spill_a.as_mut_ptr(),
                            &mut ns,
                        )
                    })
                }
            } else {
                // SAFETY: collects from backend-local table.
                unsafe {
                    sift_rs_quar_collect_rows(
                        ptr::null(),
                        ptr::addr_of!(sift_quar_local).cast(),
                        my_db,
                        copy_p,
                        foreign_v.as_mut_ptr(),
                        &mut nf,
                        spill_a.as_mut_ptr(),
                        &mut ns,
                    )
                }
            };
            (n.max(0) as usize, nf.max(0) as usize, ns.max(0) as usize)
        };
        let reap_once = |copy_p: *mut CQuarEntry,
                         n: usize,
                         nf: usize,
                         foreign_v: &[CQuarEntry],
                         ns: usize,
                         spill_a: &[CQuarKey; QUAR_SPILL]|
         -> Result<(usize, bool), sift_host::SiftError> {
            // SAFETY: `copy_p` holds `n` entries.
            let copy_sl = unsafe { opt_slice_mut(copy_p, n) };
            let mut gone = Vec::new();
            let mut live = 0usize;
            for i in 0..n {
                let ent = copy_sl[i];
                let mut cur = false;
                host_try(|eb| {
                    // SAFETY: checks whether entry file still matches catalog.
                    unsafe { sift_quar_host_file_current_try(&ent, &mut cur, eb) }
                })?;
                if cur {
                    copy_sl[live] = ent;
                    live += 1;
                } else {
                    gone.push(ent);
                }
            }
            for f in foreign_v.iter().take(nf) {
                let mut exists = false;
                host_try(|eb| {
                    // SAFETY: checks whether foreign database still exists.
                    unsafe { sift_quar_host_db_exists_try(f.file.db, &mut exists, eb) }
                })?;
                if !exists {
                    gone.push(*f);
                }
            }
            for k in spill_a.iter().take(ns) {
                let mut is_live = false;
                host_try(|eb| {
                    // SAFETY: checks whether spilled relfile still exists.
                    unsafe { sift_quar_host_spill_live_try(k, &mut is_live, eb) }
                })?;
                if !is_live {
                    gone.push(CQuarEntry {
                        file: *k,
                        indexoid: 0,
                        ..CQuarEntry::default()
                    });
                }
            }
            let mut reaped = false;
            // SAFETY: checks if inside write transaction.
            let has_xid = unsafe { sift_quar_host_has_top_xid() };
            if !gone.is_empty() && !has_xid {
                // SAFETY: reaps stale entries from `q` and local table.
                unsafe { sift_quar_reap(q, gone.as_ptr(), gone.len() as c_int) };
                reaped = true;
            }
            Ok((live, reaped))
        };

        let (n, nf, ns) = collect_once(copy_out, &mut foreign, &mut spill);
        let (mut live, reaped) = reap_once(copy_out, n, nf, &foreign, ns, &spill)?;
        let overflowed = if !q.is_null() {
            // SAFETY: reads atomic overflowed counter.
            let mut v = unsafe { shm_view_zero() };
            // SAFETY: fills view pointers.
            unsafe { sift_quar_host_view(q, &mut v) };
            // SAFETY: reads atomic overflow counter.
            unsafe { (*v.overflowed.cast::<AtomicU32>()).load(Ordering::Relaxed) }
        } else {
            0
        };
        // SAFETY: checks if backend has top XID.
        let has_xid = unsafe { sift_quar_host_has_top_xid() };
        if should_retry_rows_after_reap(!q.is_null(), reaped, has_xid, overflowed) {
            // SAFETY: re-publishes overflowed entries.
            unsafe { sift_quar_publish(q) };
            let (n2, nf2, ns2) = collect_once(copy_out, &mut foreign, &mut spill);
            let (live2, _) = reap_once(copy_out, n2, nf2, &foreign, ns2, &spill)?;
            live = live2;
        }
        // SAFETY: `live_out` is writable.
        if let Some(o) = unsafe { live_out.as_mut() } {
            *o = live as c_int;
        }
        Ok(())
    })
}
