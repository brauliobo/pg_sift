//! Live C-ABI FFI exports replacing pure layout helpers in `src/col/f2/proj/build.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_KEY_DESC;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;

use crate::f2_derived_compact_ffi::derived::{SiftProjColumn, SiftProjColumns, SiftProjSpec};

const SPR_KEY: u8 = 0;
const SPR_INCLUDE: u8 = 1;
// Verified byte offsets in `SiftF2Store` (592 bytes) and `SiftProjPartSpec` (2536 bytes):
const STORE_OFF_HINTS: usize = 216;
const STORE_OFF_SCALES: usize = 224;

const PARTSPEC_OFF_NCOLS: usize = 0;
const PARTSPEC_OFF_KINDS: usize = 8;
const PARTSPEC_OFF_NSORT: usize = 16;
const PARTSPEC_OFF_SORT_COLS: usize = 24;
const PARTSPEC_OFF_SORT_FLAGS: usize = 32;
const PARTSPEC_OFF_HINTS: usize = 56;
const PARTSPEC_OFF_SCALES: usize = 64;

const PROJ_PARTSPEC_SIZE: usize = 2536;
const PROJ_PARTSPEC_OFF_NLAY: usize = 176;
const PROJ_PARTSPEC_OFF_LAY: usize = 180;
const PROJ_PARTSPEC_OFF_KINDS: usize = 1740;
const PROJ_PARTSPEC_OFF_HINTS: usize = 2260;
const PROJ_PARTSPEC_OFF_SCALES: usize = 2390;
const PROJ_PARTSPEC_OFF_SORT: usize = 2520;

/// C-ABI mirror of `SiftProjLayoutCol` in `src/col/f2/proj/proj.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftProjLayoutCol {
    pub role: u8,
    pub kind: u32,
    pub leaf: i16,
}

const _: () = assert!(size_of::<SiftProjLayoutCol>() == 12);

fn sort_keeps(s: &SiftProjSpec, cols: &[SiftProjColumn], c: usize) -> bool {
    let mut keep = cols[c].usable && s.all_columns;
    for i in 0..(s.nkeys.max(0) as usize) {
        if i32::from(s.key[i].leaf) == c as i32 {
            keep = false;
        }
    }
    for i in 0..(s.ninclude.max(0) as usize) {
        if i32::from(s.include[i]) == c as i32 {
            keep = true;
        }
    }
    keep
}

/// Returns the number of columns stored in a projection part.
///
/// # Safety
/// `s` and `cols` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_layout_width(
    s: *const SiftProjSpec,
    cols: *const SiftProjColumns,
) -> c_int {
    // SAFETY: `s` and `cols` are valid per caller contract.
    let spec = unsafe { &*s };
    // SAFETY: `cols` is valid per caller contract.
    let cdesc = unsafe { &*cols };
    let cslice = if cdesc.n <= 0 || cdesc.col.is_null() {
        &[]
    } else {
        // SAFETY: `cdesc.col` holds `cdesc.n` entries.
        unsafe { slice::from_raw_parts(cdesc.col, cdesc.n as usize) }
    };
    let mut n = spec.nkeys;
    for c in 0..cslice.len() {
        if sort_keeps(spec, cslice, c) {
            n += 1;
        }
    }
    n
}

/// Computes the ordered layout of key and include columns for a projection part.
///
/// # Safety
/// `s`, `cols`, and `out` (with sufficient capacity) must be valid.
pub(crate) unsafe fn sift_proj_layout(
    s: *const SiftProjSpec,
    cols: *const SiftProjColumns,
    out: *mut SiftProjLayoutCol,
) -> c_int {
    // SAFETY: `s` and `cols` are valid per caller contract.
    let spec = unsafe { &*s };
    // SAFETY: `cols` is valid per caller contract.
    let cdesc = unsafe { &*cols };
    let cslice = if cdesc.n <= 0 || cdesc.col.is_null() {
        &[]
    } else {
        // SAFETY: `cdesc.col` holds `cdesc.n` entries.
        unsafe { slice::from_raw_parts(cdesc.col, cdesc.n as usize) }
    };
    let mut n = 0usize;
    for i in 0..(spec.nkeys.max(0) as usize) {
        let leaf = spec.key[i].leaf;
        // SAFETY: `out` has capacity for all layout columns.
        unsafe {
            *out.add(n) = SiftProjLayoutCol {
                role: SPR_KEY,
                kind: cslice[leaf as usize].kind,
                leaf,
            };
        }
        n += 1;
    }
    for c in 0..cslice.len() {
        if sort_keeps(spec, cslice, c) {
            // SAFETY: `out` has capacity for all layout columns.
            unsafe {
                *out.add(n) = SiftProjLayoutCol {
                    role: SPR_INCLUDE,
                    kind: cslice[c].kind,
                    leaf: c as i16,
                };
            }
            n += 1;
        }
    }
    n as c_int
}

/// Populates a `SiftProjPartSpec` from `store`, `s`, and `cols`.
///
/// # Safety
/// `store`, `s`, `cols`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_part_spec(
    store: *const c_void,
    s: *const SiftProjSpec,
    cols: *const SiftProjColumns,
    out: *mut c_void,
) {
    // SAFETY: `out` points to a 2536-byte writable `SiftProjPartSpec`.
    let base = out.cast::<u8>();
    // SAFETY: zero-initializing `SiftProjPartSpec`.
    unsafe { ptr::write_bytes(base, 0, PROJ_PARTSPEC_SIZE) };
    // SAFETY: `lay` starts at offset `PROJ_PARTSPEC_OFF_LAY`.
    let lay_ptr = unsafe { base.add(PROJ_PARTSPEC_OFF_LAY).cast::<SiftProjLayoutCol>() };
    // SAFETY: `s`, `cols`, `lay_ptr` are valid.
    let nlay = unsafe { sift_proj_layout(s, cols, lay_ptr) };
    // SAFETY: `nlay` field at verified offset.
    unsafe { base.add(PROJ_PARTSPEC_OFF_NLAY).cast::<c_int>().write(nlay) };

    // SAFETY: reading `store->hints` and `store->scales` at verified offsets.
    let store_hints = unsafe {
        store
            .cast::<u8>()
            .add(STORE_OFF_HINTS)
            .cast::<*const u8>()
            .read()
    };
    // SAFETY: reading `store->scales` at verified offset.
    let store_scales = unsafe {
        store
            .cast::<u8>()
            .add(STORE_OFF_SCALES)
            .cast::<*const u8>()
            .read()
    };

    // SAFETY: embedded arrays at verified offsets inside `SiftProjPartSpec`.
    let kinds_ptr = unsafe { base.add(PROJ_PARTSPEC_OFF_KINDS).cast::<u32>() };
    // SAFETY: embedded `hints` array at verified offset.
    let hints_ptr = unsafe { base.add(PROJ_PARTSPEC_OFF_HINTS) };
    // SAFETY: embedded `scales` array at verified offset.
    let scales_ptr = unsafe { base.add(PROJ_PARTSPEC_OFF_SCALES) };
    // SAFETY: embedded `sort` array at verified offset.
    let sort_ptr = unsafe { base.add(PROJ_PARTSPEC_OFF_SORT).cast::<u16>() };

    for i in 0..(nlay.max(0) as usize) {
        // SAFETY: `i < nlay` lies within `lay`.
        let lc = unsafe { *lay_ptr.add(i) };
        let leaf = lc.leaf as usize;
        // SAFETY: `i < nlay` lies within `kinds`, `hints`, `scales`.
        unsafe {
            *kinds_ptr.add(i) = lc.kind;
            *hints_ptr.add(i) = *store_hints.add(leaf);
            *scales_ptr.add(i) = *store_scales.add(leaf);
        }
    }

    // SAFETY: `s` is valid.
    let spec = unsafe { &*s };
    // SAFETY: writing `out->spec` fields at verified offsets.
    unsafe {
        base.add(PARTSPEC_OFF_NCOLS).cast::<c_int>().write(nlay);
        base.add(PARTSPEC_OFF_KINDS)
            .cast::<*mut u32>()
            .write(kinds_ptr);
        base.add(PARTSPEC_OFF_HINTS)
            .cast::<*mut u8>()
            .write(hints_ptr);
        base.add(PARTSPEC_OFF_SCALES)
            .cast::<*mut u8>()
            .write(scales_ptr);
        base.add(PARTSPEC_OFF_NSORT)
            .cast::<c_int>()
            .write(spec.nkeys);
        base.add(PARTSPEC_OFF_SORT_COLS)
            .cast::<*mut u16>()
            .write(sort_ptr);
        let flags_arr = base.add(PARTSPEC_OFF_SORT_FLAGS);
        for i in 0..(spec.nkeys.max(0) as usize) {
            *sort_ptr.add(i) = i as u16;
            let mut f = 0u8;
            if spec.key[i].desc {
                f |= SIFT_KEY_DESC as u8;
            }
            if spec.key[i].nulls_first {
                f |= SIFT_KEY_NULLS_FIRST as u8;
            }
            *flags_arr.add(i) = f;
        }
    }
}

/// C-ABI mirror of `SiftProjColumn` (`src/col/f2/proj/proj.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjColumnC {
    pub name: *const core::ffi::c_char,
    pub kind: c_int,
    pub scale: u8,
    pub numeric: bool,
    pub boolean: bool,
    pub usable: bool,
}

/// C-ABI mirror of `SiftProjColumns` (`src/col/f2/proj/proj.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftProjColumnsC {
    pub n: c_int,
    pub _pad0: u32,
    pub col: *const SiftProjColumnC,
}

use crate::f2d_storage_ffi::stor_pg::{sift_proj_host_fill_col, sift_proj_host_store_ncols};

/// Builds `SiftProjColumns` descriptor for a store (`sift_proj_columns_of_store`).
///
/// # Safety
/// `rel` and `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_proj_columns_of_store(
    rel: *mut c_void,
    store: *const c_void,
) -> SiftProjColumnsC {
    // SAFETY: zero live `Drop` locals; allocates in current PG MemoryContext and populates each leaf.
    unsafe {
        let ncols = sift_proj_host_store_ncols(store);
        let alloc_n = ncols.max(1) as usize;
        let cols = crate::f2_derived_compact_ffi::host_alloc_bytes(
            alloc_n * core::mem::size_of::<SiftProjColumnC>(),
            true,
        )
        .cast::<SiftProjColumnC>();
        for l in 0..ncols {
            sift_proj_host_fill_col(rel, store, l, cols.add(l as usize));
        }
        SiftProjColumnsC {
            n: ncols,
            _pad0: 0,
            col: cols,
        }
    }
}
