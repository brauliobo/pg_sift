//! The visibility checks for C, which gets errors as jumps.

pub use crate::csys::vis::begin as vis_begin;
use crate::csys::vis::{self, CSiftVis, RowMask, SiftTidTestFn, SiftVisNextFn, Visibility};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::write_opt;
use sift_pg_base::pg::frame::pg_result_out;

/// Runs `work` on a record; an error names its heap.
///
/// # Safety
/// As [`Visibility::of`], and no frame between the caller and the guard of PostgreSQL may need a destructor.
unsafe fn with<T: Default>(v: *mut CSiftVis, work: impl FnOnce(&mut Visibility<'_>) -> Result<T, SiftError>) -> T {
    // SAFETY: as the caller promises.
    unsafe {
        let Some(mut v) = Visibility::of(v) else { return T::default() };
        pg_result_out(v.heap(), T::default(), |out| {
            *out = work(&mut v)?;
            Ok(())
        })
    }
}

/// # Safety
/// As [`vis::count`]; `visible` must be writable, and `clean` null or writable.
pub unsafe extern "C" fn sift_vis_count(heap: *mut HostRel, nblocks: u32, visible: *mut u32, clean: *mut u32) {
    // SAFETY: as the caller promises.
    unsafe {
        let counts = pg_result_out(heap, (0, 0), |out| {
            *out = vis::count(heap, nblocks)?;
            Ok(())
        });
        *visible = counts.0;
        write_opt(clean, counts.1);
    }
}

/// # Safety
/// As [`vis::begin`].
pub unsafe extern "C" fn sift_vis_begin(
    v: *mut CSiftVis,
    heap: *mut HostRel,
    snapshot: *mut HostSnap,
    index: *mut HostRel,
    dir_version: u32,
) {
    // SAFETY: as the caller promises.
    unsafe { pg_result_out(heap, (), |_| vis::begin(v, heap, snapshot, index, dir_version)) }
}

/// # Safety
/// As [`Visibility::of`].
pub unsafe extern "C" fn sift_vis_end(v: *mut CSiftVis) {
    // SAFETY: as the caller promises.
    unsafe { with(v, |v| v.end()) }
}

/// # Safety
/// As [`Visibility::of`]; `pagemask` must have room for the pages of a superblock.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_sb_mask(v: *mut CSiftVis, sb: u32, pagemask: *mut u64) {
    // SAFETY: as the caller promises.
    unsafe { with(v, |v| v.superblock(sb, &mut *pagemask.cast())) }
}

/// # Safety
/// As [`vis::filter_mask`]; `offmask` must have room for the rows of a page.
pub unsafe extern "C" fn sift_vis_filter_mask(
    blk: u32,
    offmask: *mut u64,
    test: SiftTidTestFn,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: as the caller promises.
    unsafe {
        pg_result_out(ptr::null_mut(), 0, |left| {
            *left = vis::filter_mask(blk, &mut *offmask.cast::<RowMask>(), test, arg)?;
            Ok(())
        })
    }
}

/// # Safety
/// As [`Visibility::stream`].
pub unsafe extern "C" fn sift_vis_stream_begin(v: *mut CSiftVis, next: SiftVisNextFn, arg: *mut c_void, whole: bool) {
    // SAFETY: as the caller promises.
    unsafe { with(v, |v| v.stream(next, arg, whole)) }
}

/// # Safety
/// As [`Visibility::of`].
pub unsafe extern "C" fn sift_vis_stream_end(v: *mut CSiftVis) {
    // SAFETY: as the caller promises.
    if let Some(mut v) = unsafe { Visibility::of(v) } {
        v.end_stream();
    }
}

/// # Safety
/// As [`Visibility::of`]; `offmask` must have room for the rows of a page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_filter_page(v: *mut CSiftVis, blk: u32, offmask: *mut u64) -> c_int {
    // SAFETY: as the caller promises.
    unsafe { with(v, |v| v.filter_page(blk, &mut *offmask.cast())) }
}

/// # Safety
/// As [`Visibility::fetch`].
pub unsafe extern "C" fn sift_vis_fetch(v: *mut CSiftVis, tid: *mut c_void, slot: *mut HostSlot) -> bool {
    // SAFETY: as the caller promises.
    unsafe { with(v, |v| v.fetch(tid, slot)) }
}

/// Whether the map says that all pages from `lo` to `hi` are visible.
///
/// # Safety
/// As [`Visibility::of`].
pub unsafe fn vis_range_visible(v: *mut CSiftVis, lo: u32, hi: u32) -> Result<bool, SiftError> {
    // SAFETY: as the caller promises.
    unsafe { Visibility::of(v) }.map_or(Ok(false), |mut v| v.is_range_visible(lo, hi))
}

/// Sets the bit of each of the sorted `blocks` that is all visible.
///
/// # Safety
/// As [`Visibility::of`].
pub unsafe fn vis_visible_blocks(v: *mut CSiftVis, blocks: &[u32], bits: &mut [u64]) -> Result<(), SiftError> {
    // SAFETY: as the caller promises.
    unsafe { Visibility::of(v) }.map_or(Ok(()), |mut v| v.visible_blocks(blocks, bits))
}

/// Keeps the rows of the page `blk` that the snapshot sees.
///
/// # Safety
/// As [`Visibility::of`].
pub unsafe fn vis_filter_page(v: *mut CSiftVis, blk: u32, rows: &mut RowMask) -> Result<c_int, SiftError> {
    // SAFETY: as the caller promises.
    unsafe { Visibility::of(v) }.map_or(Ok(0), |mut v| v.filter_page(blk, rows))
}

/// # Safety
/// As [`Visibility::stream`].
pub unsafe fn vis_stream(
    v: *mut CSiftVis,
    next: SiftVisNextFn,
    arg: *mut c_void,
    whole: bool,
) -> Result<(), SiftError> {
    // SAFETY: as the caller promises.
    unsafe { Visibility::of(v).map_or(Ok(()), |mut v| v.stream(next, arg, whole)) }
}
