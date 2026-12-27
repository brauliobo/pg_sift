//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/pairs.c`
//! - `src/col/f2/scope/probe.c`
//! - `src/col/f2/scope/build_fused_par.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::host_palloc;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};

/// Exact C ABI layout of `SiftPartGidxMap` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftPartGidxMap {
    pub local_base: u32,
    pub ngranules: u32,
    pub global_base: u32,
}

pub use crate::f2::scope::store::common::CSiftScopePartMapEntry;

/// Exact C ABI layout of `SiftScopeMergeSrc` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMergeSrc {
    pub meta: *const crate::cube::abi::SiftScopeMetaC,
    pub gidx_shift: u32,
    pub pad0: u32,
    pub part_gidx_map: *const CSiftPartGidxMap,
    pub npart_gidx_map: u32,
    pub pad1: u32,
}

const _: () = assert!(size_of::<CSiftPartGidxMap>() == 12);
const _: () = assert!(size_of::<CSiftScopePartMapEntry>() == 16);
const _: () = assert!(size_of::<CSiftScopeMergeSrc>() == 32);

use super::dims_lin_rt::sift_f2b_hook_gen_map_find;
use super::handoff_rt::{
    sift_f2b_hook_fuse_part_missing_inv, sift_f2b_hook_gen_map_init_put,
    sift_f2b_hook_meta_nparts_part_at, sift_f2b_hook_meta_part_at,
};

use super::pair_pages_rt::sift_f2b_hook_pair_bytes;
#[cfg(feature = "testing")]
use super::pair_pages_rt::sift_f2b_hook_pair_fold_run;

/* ---- 1. pairs.c ---- */

/// Replaces `sift_f2s_int_type` (`src/col/f2/scope/pairs.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s_int_type(oid: u32) -> bool {
    oid == INT2OID || oid == INT4OID || oid == INT8OID
}

pub(crate) use super::pairs_rt::sift_f2b_hook_object_pairs_run as sift_rs_f2b_object_pairs;

pub(crate) use super::pairs_rt::sift_f2b_hook_key_map_run as sift_rs_f2b_key_map;

/* ---- 2. probe.c ---- */

/// Replaces `sift_f2s_pair_bytes` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// `pm` must be a valid `SiftScopePairMap` pointer.
pub(crate) unsafe fn sift_f2s_pair_bytes(pm: *const c_void) -> usize {
    // SAFETY: computes serialized CSR byte size (infallible).
    unsafe { sift_f2b_hook_pair_bytes(pm.cast()) }
}

#[cfg(feature = "testing")]
/// Replaces `sift_f2s_pair_fold` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// `pm` must be a valid `SiftScopePairMap` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pair_fold(pm: *const c_void, begin: bool) {
    // SAFETY: records pair probe testing telemetry.
    unsafe { sift_f2b_hook_pair_fold_run(pm.cast(), begin) };
}

pub(crate) use super::pair_pages_rt::sift_f2b_hook_pair_attach_run as sift_rs_f2b_pair_attach;

pub(crate) use super::pair_pages_rt::sift_f2b_hook_pair_share_run as sift_rs_f2b_pair_share;

pub(crate) use super::pair_pages_rt::sift_f2b_hook_pair_pages_run as sift_rs_f2b_pair_pages;

pub(crate) use super::pair_pages_rt::sift_f2b_hook_build_pairs_run as sift_rs_f2b_build_pairs;

/* ---- 3. build_fused_par.c ---- */

/// Replaces `sift_f2s_fuse_parts_gen_map` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_fuse_parts_gen_map(
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: populates `SiftGenMap` from `parts[..nparts]`.
    unsafe { host_result!(sift_f2b_hook_gen_map_init_put(gm.cast(), parts, nparts)) }
}

/// Replaces `sift_f2s_fuse_build_part_map` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_fuse_build_part_map(
    m: *const crate::cube::abi::SiftScopeMetaC,
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *const c_void,
    out: *mut CSiftScopeMergeSrc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        // SAFETY: initializes `out`.
        unsafe {
            *out = CSiftScopeMergeSrc {
                meta: m,
                gidx_shift: 0,
                pad0: 0,
                part_gidx_map: ptr::null(),
                npart_gidx_map: 0,
                pad1: 0,
            };
        }
        let mut np = 0u32;
        // SAFETY: reads `m->hdr.nparts`.
        unsafe { sift_f2b_hook_meta_nparts_part_at(m, &mut np) };
        if np == 0 {
            return Ok(());
        }
        let mut map: Vec<CSiftPartGidxMap> = Vec::with_capacity(np as usize);
        let mut shift0 = 0u32;
        let mut contig = true;
        for j in 0..np {
            let e =
                sift_pg_base::guard::host_out(CSiftScopePartMapEntry::default(), |output, eb| {
                    // SAFETY: reads part map entry `j`.
                    unsafe { sift_f2b_hook_meta_part_at(m, j, output, eb) }
                })?;
            let mut idx = 0u32;
            // SAFETY: looks up `e.part_gen` in `gm`.
            let found = e.part_gen != 0
                && unsafe { sift_f2b_hook_gen_map_find(gm, e.part_gen, &mut idx) }
                && idx < nparts;
            if !found {
                return unsafe {
                    // SAFETY: raises `SIFT_INVARIANT`.
                    sift_pg_base::host_result!(sift_f2b_hook_fuse_part_missing_inv(
                        e.part_gen,
                        e.ngranules
                    ))
                };
            }
            // SAFETY: `idx < nparts`.
            let pe = unsafe { *parts.add(idx as usize) };
            if pe.ngranules != e.ngranules {
                return unsafe {
                    // SAFETY: raises `SIFT_INVARIANT`.
                    sift_pg_base::host_result!(sift_f2b_hook_fuse_part_missing_inv(
                        e.part_gen,
                        e.ngranules
                    ))
                };
            }
            map.push(CSiftPartGidxMap {
                local_base: e.base_granule_idx,
                ngranules: e.ngranules,
                global_base: pe.base_granule_idx,
            });
            if pe.base_granule_idx < e.base_granule_idx {
                contig = false;
            } else if j == 0 {
                shift0 = pe.base_granule_idx - e.base_granule_idx;
            } else if pe.base_granule_idx - e.base_granule_idx != shift0 {
                contig = false;
            }
        }
        if contig {
            // SAFETY: writes contiguous shift.
            unsafe { (*out).gidx_shift = shift0 };
        } else {
            map.sort_unstable_by_key(|x| x.local_base);
            let pg_map = host_palloc(map.len() * size_of::<CSiftPartGidxMap>(), false)?
                as *mut CSiftPartGidxMap;
            // SAFETY: copies sorted map into PG allocation.
            unsafe {
                sift_pg_base::guard::write_slice(pg_map, map.as_ref());
                (*out).part_gidx_map = pg_map as *const CSiftPartGidxMap;
                (*out).npart_gidx_map = np;
            }
        }
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_srcs_open_run as sift_rs_f2b_fuse_srcs_open;

pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_srcs_close_run as sift_rs_f2b_fuse_srcs_close;

pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_par_leader_run as sift_rs_f2b_fuse_par_leader;

pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_par_worker_run as sift_rs_f2b_fuse_par_worker;

pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_par_cleanup_run as sift_rs_f2b_fuse_par_cleanup;
