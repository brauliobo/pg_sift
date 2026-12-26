//! Direct C-ABI export of `sift_f2_delta_ops` (replaces `src/col/f2/col_delta/reader.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use crate::f2::preagg::common::f2c_phase_visit;

const F2C_PV_PATCH_OPEN: i32 = 53;
const F2C_PV_PATCH_NEXT: i32 = 54;
const F2C_PV_PATCH_CHANGES: i32 = 55;
const F2C_PV_PATCH_CLOSE: i32 = 56;

/// C-ABI mirror of `SiftDeltaReader` (`src/core/store/delta.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDeltaReader {
    pub snapshot: *mut c_void,
    pub source: *mut c_void,
    pub position: u32,
    pub _pad0: u32,
}

const _: () = assert!(size_of::<CSiftDeltaReader>() == 24);

/// C-ABI mirror of `SiftDeltaPart` (`src/col/f2/col_delta/idx.h`, 56 bytes).
#[repr(C)]
struct CSiftDeltaPart {
    rel: *mut c_void,
    entry: *const c_void,
    tail: *const c_void,
    version: u64,
    part: *const c_void,
    xc: *mut c_void,
    observer: *const c_void,
}

const _: () = assert!(size_of::<CSiftDeltaPart>() == 56);

/// C-ABI mirror of `SiftColDeltaGranMap` (`src/core/f2/col_delta/col_delta.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColDeltaGranMap {
    pub granule_id: u32,
    pub npatches: u32,
    pub attnum_bloom: u64,
    pub delta_cut: u64,
    pub patches: *mut crate::abi::sift_types::CSiftColDeltaPatch,
    pub under: *const CSiftColDeltaGranMap,
}

const _: () = assert!(size_of::<CSiftColDeltaGranMap>() == 40);

/// Prefix mirror of `SiftColDeltaPartMap` (`src/core/f2/col_delta/col_delta.h`).
#[repr(C)]
struct ColDeltaPartMapPrefix {
    part_gen: u64,
    dirty_attnum_bloom: u64,
    dirty_tid_bloom: u64,
    delta_cut: u64,
    ngranules: u32,
    ndirty_granules: u32,
    granule_dirty_bits: *mut u64,
    grans: *mut CSiftColDeltaGranMap,
}

/// C-ABI mirror of `SiftDeltaOps` (`src/core/store/delta.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDeltaOps {
    pub open: unsafe extern "C" fn(*mut CSiftDeltaReader, *const c_void),
    pub next: unsafe extern "C" fn(*mut CSiftDeltaReader) -> *const c_void,
    pub changes: unsafe extern "C" fn(*const c_void, u32) -> *const c_void,
    pub close: unsafe extern "C" fn(*mut CSiftDeltaReader),
    pub writer: *const c_void,
}

// SAFETY: `sift_f2_delta_ops` is an immutable static vtable of C function pointers and a static pointer.
unsafe impl Sync for CSiftDeltaOps {}

const _: () = assert!(size_of::<CSiftDeltaOps>() == 40);

unsafe extern "C" {
    static sift_delta_writer: c_void;

}
use crate::pg::externs::sift_col_delta_part_map_free;

#[inline]
unsafe fn sift_cdi_part_map(
    rel: *mut c_void,
    e: *const c_void,
    tv: *const c_void,
    snap_manifest_ver: u64,
    part: *const c_void,
    xc: *mut c_void,
    observer: *const c_void,
) -> *mut c_void {
    (unsafe {
        crate::f2::storage::col_delta::srv_scan::sift_cdi_part_map(
            rel,
            e.cast(),
            tv.cast(),
            snap_manifest_ver,
            part.cast(),
            xc,
            observer,
        )
    })
    .cast()
}

unsafe extern "C" fn delta_open(r: *mut CSiftDeltaReader, baseline: *const c_void) {
    f2c_phase_visit(F2C_PV_PATCH_OPEN);
    // SAFETY: `r` and `baseline` (`SiftDeltaPart`) are valid; zero live `Drop` locals.
    unsafe {
        let p = &*baseline.cast::<CSiftDeltaPart>();
        (*r).position = 0;
        (*r).source =
            sift_cdi_part_map(p.rel, p.entry, p.tail, p.version, p.part, p.xc, p.observer);
    }
}

unsafe extern "C" fn delta_next(r: *mut CSiftDeltaReader) -> *const c_void {
    f2c_phase_visit(F2C_PV_PATCH_NEXT);
    // SAFETY: `r` is valid; `r.source` is null or a valid `SiftColDeltaPartMap`.
    unsafe {
        let src = (*r).source;
        if src.is_null() {
            return ptr::null();
        }
        let map = &*src.cast::<ColDeltaPartMapPrefix>();
        if (*r).position < map.ndirty_granules {
            let pos = (*r).position as usize;
            (*r).position += 1;
            map.grans.add(pos).cast::<c_void>()
        } else {
            ptr::null()
        }
    }
}

unsafe extern "C" fn delta_changes(source: *const c_void, unit: u32) -> *const c_void {
    f2c_phase_visit(F2C_PV_PATCH_CHANGES);
    // SAFETY: delegates to `sift_col_delta_gran_map` with zero live `Drop` locals.
    unsafe {
        crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map(source.cast(), unit)
            .cast::<c_void>()
    }
}

unsafe extern "C" fn delta_close(r: *mut CSiftDeltaReader) {
    f2c_phase_visit(F2C_PV_PATCH_CLOSE);
    // SAFETY: `r` is valid; delegates to `sift_col_delta_part_map_free` with zero live `Drop` locals.
    unsafe { sift_col_delta_part_map_free((*r).source) };
}

/// Exported Format 2 column-delta ops table (`sift_f2_delta_ops`).
#[unsafe(no_mangle)]
pub static sift_f2_delta_ops: CSiftDeltaOps = CSiftDeltaOps {
    open: delta_open,
    next: delta_next,
    changes: delta_changes,
    close: delta_close,
    writer: &raw const sift_delta_writer,
};
