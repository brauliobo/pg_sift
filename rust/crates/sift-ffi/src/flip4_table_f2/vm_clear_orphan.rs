//! Live C-ABI VM clear, orphan count, and metapage orchestration, backed by
//! `#![forbid(unsafe_code)]` `sift_table_f2::vm::state`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_shm::RelFileLocator;
use sift_table_f2::vm::state::{VmClearTracker, vm_counts_stored, vm_merge_ranges, vm_orphan_hash};

use super::vm_recycle::CSiftVmClearRange;
use crate::guard::{host_try, opt_slice_mut};
use crate::r3_core_ffi::CFullTransactionId;
use crate::r3_tbl2_ffi::tbl_cache_util::{sift_rs_f2_vm_clear_pages, sift_rs_f2_vm_clear_stripes};
use crate::r3_tbl2_ffi::tbl_dml::sift_tbl_tid_written;
use crate::r3_tbl2_ffi::{R3_ERR_OBJ_NOT_PREREQ, cstr_str, raise_pg_err, tbl_pg_val, tbl_pg_void};
use crate::tbc_rest_ffi::shm_tid::sift_shm_tid_vm_changes;

const SIFT_VM_LOCK_SLOTS: u32 = 32;
const SIFT_META_FLAG_VM_ORPHANS: u32 = 1 << 4;
const SIFT_ROCOMPAT_TABLE_VM: u64 = 1 << 5;

thread_local! {
    static VM_CLEAR: RefCell<VmClearTracker> = RefCell::new(VmClearTracker::default());
}

#[repr(C)]
#[derive(Debug)]
pub struct COrphanCount {
    pub orphans: AtomicU32,
    pub swept: AtomicU32,
    pub made: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVmOrphanSeen {
    pub orphans: u32,
    pub swept: bool,
    pub made: u64,
}

use crate::r3_tbl2_ffi::pg_leaf::vm::{
    vm_cd_newest_try as sift_pg_vm_cd_newest_try, vm_store_try as sift_pg_vm_store_try,
    vmc_can_clear_try as sift_pg_vmc_can_clear_try, vmc_clear_one_try as sift_pg_vmc_clear_one_try,
    vmc_clear_page_cb as sift_pg_vmc_clear_page_cb,
    vmc_clear_ranges_begin_try as sift_pg_vmc_clear_ranges_begin_try,
    vmc_clear_ranges_end as sift_pg_vmc_clear_ranges_end,
    vmc_lock_stripe_try as sift_pg_vmc_lock_stripe_try, vmo_ensure as sift_pg_vmo_ensure,
    vmo_my_db as sift_pg_vmo_my_db, vmo_relid as sift_pg_vmo_relid, vmo_visit as sift_pg_vmo_visit,
};

unsafe extern "C" {
    fn sift_pg_tbl_rel_name(rel: *mut c_void) -> *const c_char;
}

/* ---- Plain Rust helpers (also used by `tests/flip4_table_f2_ffi.rs`) ---- */

/// # Safety
/// `ranges` must point to `n` writable `CSiftVmClearRange` entries.
pub unsafe fn sift_rs_vm_merge_ranges(ranges: *mut CSiftVmClearRange, n: c_int) -> c_int {
    if n <= 0 {
        return 0;
    }
    // SAFETY: caller guarantees `ranges` has `n` writable entries when non-null.
    let slice = unsafe { opt_slice_mut(ranges, n as usize) };
    vm_merge_ranges(slice) as c_int
}

/// # Safety
/// `locator` must be a valid `RelFileLocator` pointer.
pub unsafe fn sift_rs_vm_record_locked(locator: *const RelFileLocator, stripe: u32) -> bool {
    // SAFETY: caller guarantees `locator` is valid when non-null.
    let Some(&loc) = (unsafe { locator.as_ref() }) else {
        return false;
    };
    VM_CLEAR.with(|cell| cell.borrow_mut().record_locked(loc, stripe))
}

pub fn sift_rs_vm_clear_batch_invalidate() {
    VM_CLEAR.with(|cell| cell.borrow_mut().invalidate_batch());
}

/// # Safety
/// `locator` must be a valid `RelFileLocator` pointer.
pub unsafe fn sift_rs_vm_clear_batch_hit(
    locator: *const RelFileLocator,
    xid: u64,
    vblock: u32,
) -> bool {
    // SAFETY: caller guarantees `locator` is valid when non-null.
    let Some(&loc) = (unsafe { locator.as_ref() }) else {
        return false;
    };
    VM_CLEAR.with(|cell| cell.borrow_mut().batch_hit(loc, xid, vblock))
}

pub fn sift_rs_vm_clear_batch_mark(vblock: u32) {
    VM_CLEAR.with(|cell| cell.borrow_mut().batch_mark(vblock));
}

/// # Safety
/// `notify` must not longjmp across Rust frames.
pub unsafe fn sift_rs_vm_clear_release(
    is_top_level: bool,
    notify: unsafe extern "C" fn(loc: *const RelFileLocator, stripe: u32),
) {
    let snapshot = VM_CLEAR.with(|cell| cell.borrow_mut().take_release_snapshot(is_top_level));
    for (loc, mut mask) in snapshot {
        let mut s = 0u32;
        while mask != 0 {
            if (mask & 1) != 0 {
                // SAFETY: `notify` calls non-throwing `sift_shm_tid_vm_changes`.
                unsafe { notify(&loc, s) };
            }
            s += 1;
            mask >>= 1;
        }
    }
}

pub fn sift_rs_vm_orphan_hash(db: u32, rel: u32) -> u64 {
    vm_orphan_hash(db, rel)
}

/// # Safety
/// `c` and `seen` must be valid pointers.
pub unsafe fn sift_rs_vm_orphan_read_val(c: *const COrphanCount, seen: *mut CSiftVmOrphanSeen) {
    // SAFETY: caller holds SHM dhash visit lock over `c` and owns `seen`.
    if let (Some(cnt), Some(out)) = unsafe { (c.as_ref(), seen.as_mut()) } {
        out.orphans = cnt.orphans.load(Ordering::Relaxed);
        out.swept = cnt.swept.load(Ordering::Relaxed) != 0;
        out.made = cnt.made;
    }
}

/// # Safety
/// `c` must point to a valid `COrphanCount` in SHM.
pub unsafe fn sift_rs_vm_orphan_add_val(c: *const COrphanCount) {
    // SAFETY: caller holds SHM dhash visit lock over `c`.
    if let Some(cnt) = unsafe { c.as_ref() } {
        cnt.orphans.fetch_add(1, Ordering::Relaxed);
    }
}

/// # Safety
/// `c` and `seen` must be valid pointers.
pub unsafe fn sift_rs_vm_orphan_clear_val(
    c: *const COrphanCount,
    seen: *const CSiftVmOrphanSeen,
) -> bool {
    // SAFETY: caller holds SHM dhash visit lock over `c` and owns `seen`.
    let (Some(cnt), Some(s)) = (unsafe { (c.as_ref(), seen.as_ref()) }) else {
        return false;
    };
    if cnt.made != s.made {
        return false;
    }
    cnt.swept.store(1, Ordering::Relaxed);
    cnt.orphans
        .compare_exchange(s.orphans, 0, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_vm_counts_stored(
    ro_compat_flags: u64,
    rocompat_table_vm: u64,
    state_flags: u32,
    cur_all_vis: u32,
    cur_all_frz: u32,
    cur_total: u64,
    enable_vm: bool,
    counts: bool,
    all_visible: u32,
    all_frozen: u32,
    total: u64,
    set_flags: u32,
    clear_flags: u32,
) -> bool {
    vm_counts_stored(
        ro_compat_flags,
        rocompat_table_vm,
        state_flags,
        cur_all_vis,
        cur_all_frz,
        cur_total,
        enable_vm,
        counts,
        all_visible,
        all_frozen,
        total,
        set_flags,
        clear_flags,
    )
}

/* ---- Direct C-ABI VM clear, orphan, and metapage exports ---- */

fn vm_can_clear(rel: *mut c_void) -> Result<bool, SiftError> {
    let mut status = 0;
    // SAFETY: host callback runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_pg_vmc_can_clear_try(rel, &mut status, eb) })?;
    if status == 2 {
        // SAFETY: reads relation name.
        let name = unsafe { cstr_str(sift_pg_tbl_rel_name(rel)) };
        return Err(raise_pg_err(
            R3_ERR_OBJ_NOT_PREREQ,
            &format!("sift_table \"{name}\" has a visibility map that this server cannot log"),
            None,
            Some("Add pg_sift to shared_preload_libraries to delete or update rows of this table."),
        ));
    }
    Ok(status == 1)
}

fn vm_lock_writer(rel: *mut c_void, stripe: u32) -> Result<(), SiftError> {
    let mut loc = RelFileLocator::default();
    let mut newly_locked = false;
    // SAFETY: acquires ShareLock on VM stripe page inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        sift_pg_vmc_lock_stripe_try(rel, stripe, &mut loc, &mut newly_locked, eb)
    })?;
    if newly_locked {
        // SAFETY: bumps VM change counter in SHM.
        let _ = unsafe { sift_shm_tid_vm_changes(&loc, stripe, true) };
        let _ = VM_CLEAR.with(|c| c.borrow_mut().record_locked(loc, stripe));
        sift_rs_vm_clear_batch_invalidate();
    } else if VM_CLEAR.with(|c| c.borrow_mut().record_locked(loc, stripe)) {
        // SAFETY: bumps VM change counter in SHM.
        let _ = unsafe { sift_shm_tid_vm_changes(&loc, stripe, true) };
    }
    Ok(())
}

/// ResourceReleaseCallback entrypoint for VM clear locks.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_clear_release_cb(is_top_level: bool) {
    let snapshot = VM_CLEAR.with(|cell| cell.borrow_mut().take_release_snapshot(is_top_level));
    for (loc, mut mask) in snapshot {
        let mut s = 0u32;
        while mask != 0 {
            if (mask & 1) != 0 {
                // SAFETY: bumps VM change counter in SHM.
                let _ = unsafe { sift_shm_tid_vm_changes(&loc, s, true) };
            }
            s += 1;
            mask >>= 1;
        }
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_clear`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_clear(rel: *mut c_void, vblock: u32) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            if !vm_can_clear(rel)? {
                return Ok(());
            }
            let mut xid = 0u64;
            let mut loc = RelFileLocator::default();
            host_try(|eb| sift_pg_vmc_clear_one_try(rel, vblock, &mut xid, &mut loc, 0, eb))?;
            let stripe = (vblock >> 11) & (SIFT_VM_LOCK_SLOTS - 1);
            vm_lock_writer(rel, stripe)?;
            if sift_rs_vm_clear_batch_hit(&loc, xid, vblock) {
                return Ok(());
            }
            host_try(|eb| sift_pg_vmc_clear_one_try(rel, vblock, &mut xid, &mut loc, 1, eb))?;
            sift_rs_vm_clear_batch_mark(vblock);
            Ok(())
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_clear_ranges`.
///
/// # Safety
/// `rel` must be valid; `ranges` writable for `n` items when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_clear_ranges(
    rel: *mut c_void,
    ranges: *mut CSiftVmClearRange,
    n: c_int,
) {
    if n <= 0 {
        return;
    }
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            if !vm_can_clear(rel)? {
                return Ok(());
            }
            let merged = sift_rs_vm_merge_ranges(ranges, n);
            let smask = sift_rs_f2_vm_clear_stripes(ranges.cast(), merged);
            for s in 0..SIFT_VM_LOCK_SLOTS {
                if (smask & (1u32 << s)) != 0 {
                    vm_lock_writer(rel, s)?;
                }
            }
            let mut ctx = ptr::null_mut();
            host_try(|eb| sift_pg_vmc_clear_ranges_begin_try(rel, &mut ctx, eb))?;
            sift_rs_f2_vm_clear_pages(ranges.cast(), merged, Some(sift_pg_vmc_clear_page_cb), ctx);
            sift_pg_vmc_clear_ranges_end(ctx);
            Ok(())
        });
    }
}

unsafe extern "C" fn orphan_add_cb(val: *mut c_void, _arg: *mut c_void) {
    // SAFETY: SHM dhash visit lock held over `val`.
    unsafe { sift_rs_vm_orphan_add_val(val.cast()) };
}

unsafe extern "C" fn orphan_read_cb(val: *mut c_void, arg: *mut c_void) {
    // SAFETY: SHM dhash visit lock held over `val`; `arg` is writable `CSiftVmOrphanSeen`.
    unsafe { sift_rs_vm_orphan_read_val(val.cast(), arg.cast()) };
}

struct OrphanClearArg {
    seen: CSiftVmOrphanSeen,
    cleared: bool,
}

unsafe extern "C" fn orphan_clear_cb(val: *mut c_void, arg: *mut c_void) {
    // SAFETY: SHM dhash visit lock held over `val`; `arg` is `&mut OrphanClearArg`.
    unsafe {
        let a = &mut *arg.cast::<OrphanClearArg>();
        a.cleared = sift_rs_vm_orphan_clear_val(val.cast(), &a.seen);
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_ensure`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_orphan_ensure(relid: u32) {
    // SAFETY: reads `MyDatabaseId` and ensures SHM dhash entry.
    unsafe {
        let db = sift_pg_vmo_my_db();
        let _ = sift_pg_vmo_ensure(db, relid, vm_orphan_hash(db, relid));
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_note`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_orphan_note(relid: u32) {
    // SAFETY: reads `MyDatabaseId`, ensures entry, and increments counter.
    unsafe {
        let db = sift_pg_vmo_my_db();
        let h = vm_orphan_hash(db, relid);
        if sift_pg_vmo_ensure(db, relid, h) {
            let _ = sift_pg_vmo_visit(db, relid, h, false, orphan_add_cb, ptr::null_mut());
        }
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_note_ensured`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_orphan_note_ensured(relid: u32) {
    // SAFETY: visits already-attached SHM dhash without allocating.
    unsafe {
        let db = sift_pg_vmo_my_db();
        let _ = sift_pg_vmo_visit(
            db,
            relid,
            vm_orphan_hash(db, relid),
            true,
            orphan_add_cb,
            ptr::null_mut(),
        );
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_dropping`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_vm_orphan_dropping(relid: u32) {
    if sift_tbl_tid_written(relid) {
        sift_tbl_vm_orphan_note(relid);
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_read`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_orphan_read(rel: *mut c_void) -> CSiftVmOrphanSeen {
    let mut seen = CSiftVmOrphanSeen::default();
    // SAFETY: reads orphan count for `(MyDatabaseId, RelationGetRelid(rel))`.
    unsafe {
        let db = sift_pg_vmo_my_db();
        let relid = sift_pg_vmo_relid(rel);
        let h = vm_orphan_hash(db, relid);
        if sift_pg_vmo_ensure(db, relid, h) {
            let _ = sift_pg_vmo_visit(db, relid, h, false, orphan_read_cb, (&raw mut seen).cast());
        }
    }
    seen
}

/// Direct C-ABI entrypoint `sift_tbl_vm_orphan_clear`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_orphan_clear(
    rel: *mut c_void,
    seen: CSiftVmOrphanSeen,
) -> bool {
    if seen.made == 0 {
        return false;
    }
    let mut a = OrphanClearArg {
        seen,
        cleared: false,
    };
    // SAFETY: clears orphan counter under SHM dhash visit lock.
    unsafe {
        let db = sift_pg_vmo_my_db();
        let relid = sift_pg_vmo_relid(rel);
        let _ = sift_pg_vmo_visit(
            db,
            relid,
            vm_orphan_hash(db, relid),
            false,
            orphan_clear_cb,
            (&raw mut a).cast(),
        );
    }
    a.cleared
}

/// Direct C-ABI entrypoint `sift_vm_col_delta_newest`.
///
/// # Safety
/// `rel`, `e`, and `newest` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_col_delta_newest(
    rel: *mut c_void,
    e: *const c_void,
    newest: *mut CFullTransactionId,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_val(rel, || {
            let mut nw = 0u64;
            let mut ok = false;
            host_try(|eb| sift_pg_vm_cd_newest_try(rel, e, &mut nw, &mut ok, eb))?;
            *newest = CFullTransactionId { value: nw };
            Ok(ok)
        })
    }
}

/// Direct C-ABI entrypoint `sift_vm_store_counts`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_vm_store_counts(
    rel: *mut c_void,
    counts: bool,
    all_visible: u32,
    all_frozen: u32,
    total: u64,
    set_flags: u32,
    clear_flags: u32,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            host_try(|eb| {
                sift_pg_vm_store_try(
                    rel,
                    true,
                    counts,
                    all_visible,
                    all_frozen,
                    total,
                    set_flags,
                    clear_flags,
                    sift_rs_vm_counts_stored,
                    eb,
                )
            })
        });
    }
}

/// Direct C-ABI entrypoint `sift_vm_mark_orphans`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_mark_orphans(rel: *mut c_void) {
    let _ = SIFT_ROCOMPAT_TABLE_VM;
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        tbl_pg_void(rel, || {
            host_try(|eb| {
                sift_pg_vm_store_try(
                    rel,
                    false,
                    false,
                    0,
                    0,
                    0,
                    SIFT_META_FLAG_VM_ORPHANS,
                    0,
                    sift_rs_vm_counts_stored,
                    eb,
                )
            })
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_vm_note_orphans`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_vm_note_orphans(rel: *mut c_void) {
    // SAFETY: notes orphan in SHM and marks metapage flag.
    unsafe {
        sift_tbl_vm_orphan_note(sift_pg_vmo_relid(rel));
        sift_vm_mark_orphans(rel);
    }
}
