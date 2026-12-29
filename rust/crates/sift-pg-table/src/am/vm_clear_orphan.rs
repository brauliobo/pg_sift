use crate::am::vm_recycle::CSiftVmClearRange;
use crate::common::{TABLE_ERR_OBJ_NOT_PREREQ, cstr_str, raise_pg_err, tbl_pg_void};
use crate::f2::dml::sift_tbl_tid_written;
use crate::f2::pend_probe::{sift_rs_f2_vm_clear_pages, sift_rs_f2_vm_clear_stripes};
use crate::host::sift_shm_tid_vm_changes;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_f2_wire::caps::{SIFT_META_FLAG_VM_ORPHANS, SIFT_ROCOMPAT_TABLE_VM};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_shm::RelFileLocator;
use sift_table_f2::vm::state::{
    VmClearTracker, VmDesiredMeta, VmStoredMeta, vm_counts_stored, vm_merge_ranges, vm_orphan_hash,
};
const SIFT_VM_LOCK_SLOTS: u32 = 32;
sift_pg_base::pg_backend_local! {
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
use crate::leaf::vm::{
    VmStoreReq, vm_store_try, vmc_can_clear_try, vmc_clear_one_try, vmc_clear_page_cb,
    vmc_clear_ranges_begin_try, vmc_clear_ranges_end, vmc_lock_stripe_try, vmo_ensure, vmo_my_db,
    vmo_relid, vmo_visit,
};
use sift_pg_base::pg::externs::sift_pg_tbl_rel_name;
/* ---- Plain Rust helpers (also used by `tests/table_f2_ffi.rs`) ---- */
pub fn sift_rs_vm_merge_ranges(ranges: &mut [CSiftVmClearRange], n: c_int) -> c_int {
    if n <= 0 {
        return 0;
    }
    let slice = ranges;
    vm_merge_ranges(slice) as i32
}
pub unsafe fn sift_rs_vm_record_locked(locator: *const RelFileLocator, stripe: u32) -> bool {
    let Some(&loc) = (unsafe { locator.as_ref() }) else {
        return false;
    };
    VM_CLEAR.with(|cell| cell.borrow_mut().record_locked(loc, stripe))
}
pub fn sift_rs_vm_clear_batch_invalidate() {
    VM_CLEAR.with(|cell| cell.borrow_mut().invalidate_batch());
}
pub unsafe fn sift_rs_vm_clear_batch_hit(
    locator: *const RelFileLocator,
    xid: u64,
    vblock: u32,
) -> bool {
    let Some(&loc) = (unsafe { locator.as_ref() }) else {
        return false;
    };
    VM_CLEAR.with(|cell| cell.borrow_mut().batch_hit(loc, xid, vblock))
}
pub fn sift_rs_vm_clear_batch_mark(vblock: u32) {
    VM_CLEAR.with(|cell| cell.borrow_mut().batch_mark(vblock));
}
pub unsafe fn sift_rs_vm_clear_release(
    is_top_level: bool,
    notify: unsafe fn(loc: *const RelFileLocator, stripe: u32),
) {
    let snapshot = VM_CLEAR.with(|cell| cell.borrow_mut().take_release_snapshot(is_top_level));
    for (loc, mut mask) in snapshot {
        let mut s = 0u32;
        while mask != 0 {
            if (mask & 1) != 0 {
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
pub unsafe fn sift_rs_vm_orphan_read_val(c: *const COrphanCount, seen: *mut CSiftVmOrphanSeen) {
    if let (Some(cnt), Some(out)) = unsafe { (c.as_ref(), seen.as_mut()) } {
        out.orphans = cnt.orphans.load(Ordering::Relaxed);
        out.swept = cnt.swept.load(Ordering::Relaxed) != 0;
        out.made = cnt.made;
    }
}
pub unsafe fn sift_rs_vm_orphan_add_val(c: *const COrphanCount) {
    if let Some(cnt) = unsafe { c.as_ref() } {
        cnt.orphans.fetch_add(1, Ordering::Relaxed);
    }
}
pub unsafe fn sift_rs_vm_orphan_clear_val(
    c: *const COrphanCount,
    seen: *const CSiftVmOrphanSeen,
) -> bool {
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
        VmStoredMeta {
            ro_compat_flags,
            rocompat_table_vm,
            state_flags,
            all_vis: cur_all_vis,
            all_frz: cur_all_frz,
            total: cur_total,
        },
        VmDesiredMeta {
            enable_vm,
            counts,
            all_visible,
            all_frozen,
            total,
            set_flags,
            clear_flags,
        },
    )
}
/* ---- Direct C-ABI VM clear, orphan, and metapage exports ---- */
fn vm_can_clear(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    unsafe {
        let mut status = 0;
        (vmc_can_clear_try(rel, &mut status))?;
        if status == 2 {
            let name = cstr_str(sift_pg_tbl_rel_name(rel));
            return Err(raise_pg_err(
                TABLE_ERR_OBJ_NOT_PREREQ,
                &format!("sift_table \"{name}\" has a visibility map that this server cannot log"),
                None,
                Some(
                    "Add pg_sift to shared_preload_libraries to delete or update rows of this table.",
                ),
            ));
        }
        Ok(status == 1)
    }
}
fn vm_lock_writer(rel: *mut sift_abi::HostRel, stripe: u32) -> Result<(), SiftError> {
    unsafe {
        let (mut loc, mut newly_locked) = (RelFileLocator::default(), false);
        vmc_lock_stripe_try(rel, stripe, &mut loc, &mut newly_locked)?;
        if newly_locked {
            let _ = sift_shm_tid_vm_changes(&loc, stripe, true);
            let _ = VM_CLEAR.with(|c| c.borrow_mut().record_locked(loc, stripe));
            sift_rs_vm_clear_batch_invalidate();
        } else if VM_CLEAR.with(|c| c.borrow_mut().record_locked(loc, stripe)) {
            let _ = sift_shm_tid_vm_changes(&loc, stripe, true);
        }
        Ok(())
    }
}
pub extern "C" fn sift_tbl_vm_clear_release_cb(is_top_level: bool) {
    let snapshot = VM_CLEAR.with(|cell| cell.borrow_mut().take_release_snapshot(is_top_level));
    for (loc, mut mask) in snapshot {
        let mut s = 0u32;
        while mask != 0 {
            if (mask & 1) != 0 {
                let _ = unsafe { sift_shm_tid_vm_changes(&loc, s, true) };
            }
            s += 1;
            mask >>= 1;
        }
    }
}
pub unsafe fn sift_tbl_vm_clear(rel: *mut sift_abi::HostRel, vblock: u32) {
    unsafe {
        tbl_pg_void(rel, || {
            if !vm_can_clear(rel)? {
                return Ok(());
            }
            let (mut xid, mut loc) = (0u64, RelFileLocator::default());
            vmc_clear_one_try(rel, vblock, &mut xid, &mut loc, 0)?;
            let stripe = (vblock >> 11) & (SIFT_VM_LOCK_SLOTS - 1);
            vm_lock_writer(rel, stripe)?;
            if sift_rs_vm_clear_batch_hit(&loc, xid, vblock) {
                return Ok(());
            }
            vmc_clear_one_try(rel, vblock, &mut xid, &mut loc, 1)?;
            sift_rs_vm_clear_batch_mark(vblock);
            Ok(())
        });
    }
}
pub unsafe fn sift_tbl_vm_clear_ranges(
    rel: *mut sift_abi::HostRel,
    ranges: *mut CSiftVmClearRange,
    n: c_int,
) {
    if n <= 0 {
        return;
    }
    unsafe {
        tbl_pg_void(rel, || {
            if !vm_can_clear(rel)? {
                return Ok(());
            }
            let merged = sift_rs_vm_merge_ranges(opt_slice_mut(ranges, n as usize), n);
            let smask =
                sift_rs_f2_vm_clear_stripes(opt_slice(ranges.cast(), merged.max(0) as usize));
            for s in 0..SIFT_VM_LOCK_SLOTS {
                if (smask & (1u32 << s)) != 0 {
                    vm_lock_writer(rel, s)?;
                }
            }
            let mut ctx = ptr::null_mut();
            vmc_clear_ranges_begin_try(rel, &mut ctx)?;
            sift_rs_f2_vm_clear_pages(
                opt_slice(ranges.cast(), merged.max(0) as usize),
                Some(vmc_clear_page_cb),
                ctx,
            );
            vmc_clear_ranges_end(ctx.cast());
            Ok(())
        });
    }
}
unsafe extern "C" fn orphan_add_cb(val: *mut c_void, _arg: *mut c_void) {
    unsafe { sift_rs_vm_orphan_add_val(val.cast()) };
}
unsafe extern "C" fn orphan_read_cb(val: *mut c_void, arg: *mut c_void) {
    unsafe { sift_rs_vm_orphan_read_val(val.cast(), arg.cast()) };
}
struct OrphanClearArg {
    seen: CSiftVmOrphanSeen,
    cleared: bool,
}
unsafe extern "C" fn orphan_clear_cb(val: *mut c_void, arg: *mut c_void) {
    unsafe {
        let a = &mut *arg.cast::<OrphanClearArg>();
        a.cleared = sift_rs_vm_orphan_clear_val(val.cast(), &a.seen);
    }
}
pub fn sift_tbl_vm_orphan_ensure(relid: u32) {
    unsafe {
        let db = vmo_my_db();
        let _ = vmo_ensure(db, relid, vm_orphan_hash(db, relid));
    }
}
pub fn sift_tbl_vm_orphan_note(relid: u32) {
    unsafe {
        let db = vmo_my_db();
        let h = vm_orphan_hash(db, relid);
        if vmo_ensure(db, relid, h) {
            let _ = vmo_visit(db, relid, h, false, orphan_add_cb, ptr::null_mut());
        }
    }
}
pub fn sift_tbl_vm_orphan_note_ensured(relid: u32) {
    unsafe {
        let db = vmo_my_db();
        let _ = vmo_visit(
            db,
            relid,
            vm_orphan_hash(db, relid),
            true,
            orphan_add_cb,
            ptr::null_mut(),
        );
    }
}
pub extern "C" fn sift_tbl_vm_orphan_dropping(relid: u32) {
    if sift_tbl_tid_written(relid) {
        sift_tbl_vm_orphan_note(relid);
    }
}
pub unsafe fn sift_tbl_vm_orphan_read(rel: *mut sift_abi::HostRel) -> CSiftVmOrphanSeen {
    let mut seen = CSiftVmOrphanSeen::default();
    unsafe {
        let db = vmo_my_db();
        let relid = vmo_relid(rel);
        let h = vm_orphan_hash(db, relid);
        if vmo_ensure(db, relid, h) {
            let _ = vmo_visit(db, relid, h, false, orphan_read_cb, (&raw mut seen).cast());
        }
    }
    seen
}
pub unsafe fn sift_tbl_vm_orphan_clear(
    rel: *mut sift_abi::HostRel,
    seen: CSiftVmOrphanSeen,
) -> bool {
    if seen.made == 0 {
        return false;
    }
    let mut a = OrphanClearArg {
        seen,
        cleared: false,
    };
    unsafe {
        let db = vmo_my_db();
        let relid = vmo_relid(rel);
        let _ = vmo_visit(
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
pub unsafe fn sift_vm_mark_orphans(rel: *mut sift_abi::HostRel) {
    let _ = SIFT_ROCOMPAT_TABLE_VM;
    unsafe {
        tbl_pg_void(rel, || {
            vm_store_try(VmStoreReq {
                rel,
                en: false,
                cnt: false,
                av: 0,
                af: 0,
                tot: 0,
                sf: SIFT_META_FLAG_VM_ORPHANS,
                cf: 0,
                chk: sift_rs_vm_counts_stored,
            })
        });
    }
}
pub unsafe fn sift_tbl_vm_note_orphans(rel: *mut sift_abi::HostRel) {
    unsafe {
        sift_tbl_vm_orphan_note(vmo_relid(rel));
        sift_vm_mark_orphans(rel);
    }
}
