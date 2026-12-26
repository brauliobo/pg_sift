//! MVCC snapshot visibility key helpers replacing `src/core/visibility/snapkey.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

/// Snapshot visibility cache key (`src/core/visibility/snapkey.h` `SiftSnapVisKey`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftSnapVisKey {
    pub mvcc: bool,
    pub xmin: u32,
    pub xmax: u32,
    pub xcnt: u32,
    pub nsub: u32,
    pub suboverflowed: bool,
    pub recovery: bool,
    pub xids: *mut u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct PgSnapFields {
    pub(crate) mvcc: bool,
    pub(crate) suboverflowed: bool,
    pub(crate) recovery: bool,
    pub(crate) xmin: u32,
    pub(crate) xmax: u32,
    pub(crate) xcnt: u32,
    pub(crate) subxcnt: i32,
    pub(crate) xip: *const u32,
    pub(crate) subxip: *const u32,
}

use crate::r3_core_ffi::core_entry_pg_ops::flip7_pg_snap_read as sift_flip7_pg_snap_read;

#[inline]
fn snap_nsub(f: &PgSnapFields) -> u32 {
    if f.suboverflowed && !f.recovery {
        0
    } else {
        f.subxcnt.max(0) as u32
    }
}

unsafe fn same_xids(a: *const u32, b: *const u32, n: u32) -> bool {
    if n == 0 {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `a` and `b` hold `n` readable `u32`s.
    let sa = unsafe { core::slice::from_raw_parts(a, n as usize) };
    // SAFETY: caller guarantees `b` holds `n` readable `u32`s.
    let sb = unsafe { core::slice::from_raw_parts(b, n as usize) };
    sa == sb
}

/// Returns byte size required to store the XIDs of `snap`.
///
/// # Safety
/// `snap` must be a valid PostgreSQL `Snapshot` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_snap_vis_bytes(snap: *const c_void) -> usize {
    if snap.is_null() {
        return 0;
    }
    let mut f = PgSnapFields::default();
    // SAFETY: `sift_flip7_pg_snap_read` reads fields of `SnapshotData` without longjmp.
    unsafe { sift_flip7_pg_snap_read(snap, &mut f) };
    ((f.xcnt as usize) + (snap_nsub(&f) as usize)) * size_of::<u32>()
}

/// Copies `snap`'s XIDs into `xids` and returns its `SiftSnapVisKey`.
///
/// # Safety
/// `snap` must be a valid `Snapshot`; when `sift_snap_vis_bytes(snap) > 0`, `xids` must
/// have at least that many writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_snap_vis_copy(snap: *const c_void, xids: *mut u32) -> SiftSnapVisKey {
    let mut f = PgSnapFields::default();
    if !snap.is_null() {
        // SAFETY: reads `SnapshotData` fields without longjmp.
        unsafe { sift_flip7_pg_snap_read(snap, &mut f) };
    }
    let nsub = snap_nsub(&f);
    if f.xcnt > 0 && !xids.is_null() && !f.xip.is_null() {
        // SAFETY: `xids` has room for `xcnt + nsub` XIDs and `f.xip` holds `xcnt` XIDs.
        unsafe { ptr::copy_nonoverlapping(f.xip, xids, f.xcnt as usize) };
    }
    if nsub > 0 && !xids.is_null() && !f.subxip.is_null() {
        // SAFETY: `xids.add(xcnt)` has room for `nsub` XIDs and `f.subxip` holds `nsub` XIDs.
        unsafe { ptr::copy_nonoverlapping(f.subxip, xids.add(f.xcnt as usize), nsub as usize) };
    }
    SiftSnapVisKey {
        mvcc: f.mvcc,
        xmin: f.xmin,
        xmax: f.xmax,
        xcnt: f.xcnt,
        nsub,
        suboverflowed: f.suboverflowed,
        recovery: f.recovery,
        xids,
    }
}

/// Returns whether MVCC snapshot `snap` sees the same visibility set as `k`.
///
/// # Safety
/// `k` must be a valid `SiftSnapVisKey`; `snap` may be null or a valid `Snapshot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_snap_vis_equal(
    k: *const SiftSnapVisKey,
    snap: *const c_void,
) -> bool {
    if k.is_null() || snap.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `k` is readable.
    let key = unsafe { &*k };
    if !key.mvcc {
        return false;
    }
    let mut f = PgSnapFields::default();
    // SAFETY: reads `SnapshotData` fields without longjmp.
    unsafe { sift_flip7_pg_snap_read(snap, &mut f) };
    if !f.mvcc
        || key.xmin != f.xmin
        || key.xmax != f.xmax
        || key.xcnt != f.xcnt
        || key.nsub != snap_nsub(&f)
        || key.suboverflowed != f.suboverflowed
        || key.recovery != f.recovery
    {
        return false;
    }
    // SAFETY: `key.xids` holds `xcnt + nsub` XIDs; `f.xip` holds `xcnt` and `f.subxip` holds `nsub`.
    unsafe {
        same_xids(key.xids, f.xip, key.xcnt)
            && (key.nsub == 0 || same_xids(key.xids.add(key.xcnt as usize), f.subxip, key.nsub))
    }
}
