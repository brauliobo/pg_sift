use crate::host::f2c_phase_visit;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
const F2C_PV_PATCH_OPEN: i32 = 53;
const F2C_PV_PATCH_NEXT: i32 = 54;
const F2C_PV_PATCH_CHANGES: i32 = 55;
const F2C_PV_PATCH_CLOSE: i32 = 56;
/// C-ABI mirror of `SiftDeltaReader` (`src/core/store/ops.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDeltaReader {
    pub snapshot: *mut sift_abi::HostSnap,
    pub source: *mut c_void,
    pub position: u32,
    pub _pad0: u32,
}
const _: () = assert!(size_of::<CSiftDeltaReader>() == 24);
/// C-ABI mirror of `SiftDeltaPart` (`src/col/granule/filter.h`, 56 bytes).
#[repr(C)]
struct CSiftDeltaPart {
    rel: *mut sift_abi::HostRel,
    entry: *const c_void,
    tail: *const c_void,
    version: u64,
    part: *const sift_pg_col::host::types::CSiftPart,
    xc: *mut c_void,
    observer: *const c_void,
}
const _: () = assert!(size_of::<CSiftDeltaPart>() == 56);
pub use sift_pg_table::types::CSiftColDeltaGranMap;
/// Prefix mirror of `SiftColDeltaPartMap` (`src/core/f2/ffi.h`).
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
/// C-ABI mirror of `SiftDeltaOps` (`src/core/store/ops.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDeltaOps {
    pub open: unsafe extern "C" fn(*mut CSiftDeltaReader, *const c_void),
    pub next: unsafe extern "C" fn(*mut CSiftDeltaReader) -> *const c_void,
    pub changes: unsafe extern "C" fn(*const c_void, u32) -> *const c_void,
    pub close: unsafe extern "C" fn(*mut CSiftDeltaReader),
    pub writer: *const c_void,
}
unsafe impl Sync for CSiftDeltaOps {}
const _: () = assert!(size_of::<CSiftDeltaOps>() == 40);
unsafe extern "C" {
    static sift_delta_writer: c_void;
}
#[inline]
unsafe fn sift_cdi_part_map(
    rel: *mut sift_abi::HostRel,
    e: *const c_void,
    tv: *const c_void,
    snap_manifest_ver: u64,
    part: *const sift_pg_col::host::types::CSiftPart,
    xc: *mut c_void,
    observer: *const c_void,
) -> *mut c_void {
    (unsafe {
        crate::f2::storage::col_delta::srv_scan::sift_cdi_part_map(
            rel,
            e.cast(),
            tv.cast(),
            snap_manifest_ver,
            part,
            xc,
            observer,
        )
    })
    .cast()
}
unsafe extern "C" fn delta_open(r: *mut CSiftDeltaReader, baseline: *const c_void) {
    f2c_phase_visit(F2C_PV_PATCH_OPEN);
    unsafe {
        let p = &*baseline.cast::<CSiftDeltaPart>();
        (*r).position = 0;
        (*r).source =
            sift_cdi_part_map(p.rel, p.entry, p.tail, p.version, p.part, p.xc, p.observer);
    }
}
unsafe extern "C" fn delta_next(r: *mut CSiftDeltaReader) -> *const c_void {
    f2c_phase_visit(F2C_PV_PATCH_NEXT);
    unsafe {
        let src = (*r).source;
        if src.is_null() {
            return ptr::null();
        }
        let map = &*src.cast::<ColDeltaPartMapPrefix>();
        if (*r).position < map.ndirty_granules {
            let pos = (*r).position as usize;
            (*r).position += 1;
            map.grans.add(pos).cast()
        } else {
            ptr::null()
        }
    }
}
unsafe extern "C" fn delta_changes(source: *const c_void, unit: u32) -> *const c_void {
    f2c_phase_visit(F2C_PV_PATCH_CHANGES);
    unsafe {
        crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map(source.cast(), unit)
            .cast()
    }
}
unsafe extern "C" fn delta_close(r: *mut CSiftDeltaReader) {
    f2c_phase_visit(F2C_PV_PATCH_CLOSE);
    unsafe {
        sift_pg_base::pg::frame::pg_rs_call(core::ptr::null_mut(), |eb| {
            crate::manifest::col_delta_overlay::iter::sift_rs_col_delta_part_map_free(
                (*r).source.cast(),
                eb,
            )
        });
    }
}
#[unsafe(no_mangle)]
pub static sift_f2_delta_ops: CSiftDeltaOps = CSiftDeltaOps {
    open: delta_open,
    next: delta_next,
    changes: delta_changes,
    close: delta_close,
    writer: &raw const sift_delta_writer,
};
