//! The visibility checks for C, which gets errors as jumps.

pub use crate::csys::vis::begin as vis_begin;
use crate::csys::vis::{self, CSiftVis, RowMask, SiftVisNextFn, Visibility};
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, HostSlot, HostSnap};
use sift_host::SiftError;
use sift_pg_base::guard::write_opt;
use sift_pg_base::pg::frame::pg_result_out;

/// Runs `work` on a record; an error names its heap.
///
/// # Safety
/// As [`Visibility::of`], and no frame between the caller and the guard of PostgreSQL may need a destructor.
fn with<T: Default>(v: Option<&mut CSiftVis>, work: impl FnOnce(&mut Visibility<'_>) -> Result<T, SiftError>) -> T {
    let Some(mut v) = Visibility::of(v) else { return T::default() };
    unsafe {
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
        let Some(heap_ref) = heap.as_ref() else { return };
        let counts = pg_result_out(heap, (0, 0), |out| {
            *out = vis::count(heap_ref, nblocks)?;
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
    unsafe {
        let (Some(v), Some(heap_ref)) = (v.as_mut(), heap.as_ref()) else { return };
        pg_result_out(heap, (), |_| vis::begin(v, heap_ref, snapshot.as_ref(), index.as_ref(), dir_version))
    }
}

/// # Safety
/// As [`Visibility::of`].
pub unsafe extern "C" fn sift_vis_end(v: *mut CSiftVis) {
    with(unsafe { v.as_mut() }, |v| v.end())
}

/// # Safety
/// As [`Visibility::of`]; `pagemask` must have room for the pages of a superblock.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_sb_mask(v: *mut CSiftVis, sb: u32, pagemask: *mut u64) {
    unsafe { with(v.as_mut(), |v| v.superblock(sb, &mut *pagemask.cast())) }
}

/// # Safety
/// As [`Visibility::stream`].
pub unsafe extern "C" fn sift_vis_stream_begin(v: *mut CSiftVis, next: SiftVisNextFn, arg: *mut c_void, whole: bool) {
    unsafe { with(v.as_mut(), |v| v.stream(next, arg, whole)) }
}

/// # Safety
/// As [`Visibility::of`].
pub unsafe extern "C" fn sift_vis_stream_end(v: *mut CSiftVis) {
    if let Some(mut v) = Visibility::of(unsafe { v.as_mut() }) {
        v.end_stream();
    }
}

/// # Safety
/// As [`Visibility::of`]; `offmask` must have room for the rows of a page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_filter_page(v: *mut CSiftVis, blk: u32, offmask: *mut u64) -> c_int {
    unsafe { with(v.as_mut(), |v| v.filter_page(blk, &mut *offmask.cast())) }
}

/// # Safety
/// As [`Visibility::fetch`].
pub unsafe extern "C" fn sift_vis_fetch(v: *mut CSiftVis, tid: *mut c_void, slot: *mut HostSlot) -> bool {
    unsafe {
        let (Some(tid), Some(slot)) = (tid.cast::<sift_abi::ffi::CItemPointerData>().as_ref(), slot.as_mut()) else {
            return false;
        };
        with(v.as_mut(), |v| v.fetch(tid, slot))
    }
}

/// Whether the map says that all pages from `lo` to `hi` are visible.
///
/// # Safety
/// As [`Visibility::of`].
pub unsafe fn vis_range_visible(v: *mut CSiftVis, lo: u32, hi: u32) -> Result<bool, SiftError> {
    Visibility::of(unsafe { v.as_mut() }).map_or(Ok(false), |mut v| v.is_range_visible(lo, hi))
}

/// Sets the bit of each of the sorted `blocks` that is all visible.
///
/// # Safety
/// As [`Visibility::of`].
pub unsafe fn vis_visible_blocks(v: *mut CSiftVis, blocks: &[u32], bits: &mut [u64]) -> Result<(), SiftError> {
    Visibility::of(unsafe { v.as_mut() }).map_or(Ok(()), |mut v| v.visible_blocks(blocks, bits))
}

/// Keeps the rows of the page `blk` that the snapshot sees.
///
/// # Safety
/// As [`Visibility::of`].
pub unsafe fn vis_filter_page(v: *mut CSiftVis, blk: u32, rows: &mut RowMask) -> Result<c_int, SiftError> {
    Visibility::of(unsafe { v.as_mut() }).map_or(Ok(0), |mut v| v.filter_page(blk, rows))
}

/// # Safety
/// As [`Visibility::stream`].
pub unsafe fn vis_stream(
    v: *mut CSiftVis,
    next: SiftVisNextFn,
    arg: *mut c_void,
    whole: bool,
) -> Result<(), SiftError> {
    unsafe { Visibility::of(v.as_mut()).map_or(Ok(()), |mut v| v.stream(next, arg, whole)) }
}
