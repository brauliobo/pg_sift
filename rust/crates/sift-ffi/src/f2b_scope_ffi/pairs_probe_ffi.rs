//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/pairs.c`
//! - `src/col/f2/scope/probe.c`
//! - `src/col/f2/scope/build_fused_par.c`

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{host_palloc, host_pfree};
use crate::ffi_guard;

use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;

/// Exact C ABI layout of `SiftPartGidxMap` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftPartGidxMap {
    pub local_base: u32,
    pub ngranules: u32,
    pub global_base: u32,
}

/// Exact C ABI layout of `SiftScopePartMapEntry` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopePartMapEntry {
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}

/// Exact C ABI layout of `SiftScopeMergeSrc` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeMergeSrc {
    pub meta: *const c_void,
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

use super::fuse_rt::{
    sift_f2b_hook_fuse_par_cleanup_run, sift_f2b_hook_fuse_par_leader_run,
    sift_f2b_hook_fuse_par_worker_run, sift_f2b_hook_fuse_srcs_close_run,
    sift_f2b_hook_fuse_srcs_open_run,
};
#[cfg(feature = "testing")]
use super::pair_pages_rt::sift_f2b_hook_pair_fold_run;
use super::pair_pages_rt::{
    sift_f2b_hook_build_pairs_run, sift_f2b_hook_pair_attach_run, sift_f2b_hook_pair_bytes,
    sift_f2b_hook_pair_pages_run, sift_f2b_hook_pair_share_run,
};
use super::pairs_rt::{sift_f2b_hook_key_map_run, sift_f2b_hook_object_pairs_run};

/* ---- 1. pairs.c ---- */

/// Replaces `sift_f2s_int_type` (`src/col/f2/scope/pairs.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s_int_type(oid: u32) -> bool {
    oid == INT2OID || oid == INT4OID || oid == INT8OID
}

/// Replaces `sift_f2s_object_pairs` (`src/col/f2/scope/pairs.c`).
///
/// # Safety
/// `p`, `pm_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_object_pairs(
    p: *mut c_void,
    pm_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: loads or pins cached scope pair map inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_object_pairs_run(p, pm_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_key_map` (`src/col/f2/scope/pairs.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_key_map(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const c_void,
    write: bool,
    km_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: opens scope relation keymap inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_key_map_run(heap, index, spec, write, km_out, eb) }
        })
    })
}

/* ---- 2. probe.c ---- */

/// Replaces `sift_f2s_pair_bytes` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// `pm` must be a valid `SiftScopePairMap` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pair_bytes(pm: *const c_void) -> usize {
    // SAFETY: computes serialized CSR byte size (infallible).
    unsafe { sift_f2b_hook_pair_bytes(pm) }
}

#[cfg(feature = "testing")]
/// Replaces `sift_f2s_pair_fold` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// `pm` must be a valid `SiftScopePairMap` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pair_fold(pm: *const c_void, begin: bool) {
    // SAFETY: records pair probe testing telemetry.
    unsafe { sift_f2b_hook_pair_fold_run(pm, begin) };
}

/// Replaces `sift_f2s_pair_attach` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// All pointers must be valid (`page` may be null if not packed).
pub(crate) unsafe fn sift_rs_f2b_pair_attach(
    pref: *const c_void,
    page: *const c_void,
    pm_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: attaches shared or paged pair map inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_pair_attach_run(pref, page, pm_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_pair_share` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// All pointers must be valid (`page` may be null if paged).
pub(crate) unsafe fn sift_rs_f2b_pair_share(
    pm: *const c_void,
    page: *mut c_void,
    ref_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: serializes pair map into shared page or returns paged ref.
            unsafe { sift_f2b_hook_pair_share_run(pm, page, ref_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_pair_pages` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_pair_pages(
    pairs: *mut c_void,
    keys: *mut c_void,
    multiset: bool,
    pm_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: builds paged pair directory from spools inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_pair_pages_run(pairs, keys, multiset, pm_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_build_pairs` (`src/col/f2/scope/probe.c`).
///
/// # Safety
/// All pointers must be valid (`km` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_build_pairs(
    heap: *mut c_void,
    index: *mut c_void,
    sc: *const c_void,
    snap: *mut c_void,
    km: *mut c_void,
    pm_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: loads pairs and sets `from_btree` inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_build_pairs_run(heap, index, sc, snap, km, pm_out, eb) }
        })
    })
}

/* ---- 3. build_fused_par.c ---- */

/// Replaces `sift_f2s_fuse_parts_gen_map` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_fuse_parts_gen_map(
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: populates `SiftGenMap` from `parts[..nparts]`.
            unsafe { sift_f2b_hook_gen_map_init_put(gm, parts, nparts, eb) }
        })
    })
}

/// Replaces `sift_f2s_fuse_build_part_map` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_fuse_build_part_map(
    m: *const c_void,
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *const c_void,
    out: *mut CSiftScopeMergeSrc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
            let mut e = CSiftScopePartMapEntry::default();
            crate::guard::host_try(|eb| {
                // SAFETY: reads part map entry `j`.
                unsafe { sift_f2b_hook_meta_part_at(m, j, &mut e, eb) }
            })?;
            let mut idx = 0u32;
            // SAFETY: looks up `e.part_gen` in `gm`.
            let found = e.part_gen != 0
                && unsafe { sift_f2b_hook_gen_map_find(gm, e.part_gen, &mut idx) }
                && idx < nparts;
            if !found {
                return crate::guard::host_try(|eb| {
                    // SAFETY: raises `SIFT_INVARIANT`.
                    unsafe { sift_f2b_hook_fuse_part_missing_inv(e.part_gen, e.ngranules, eb) }
                });
            }
            // SAFETY: `idx < nparts`.
            let pe = unsafe { *parts.add(idx as usize) };
            if pe.ngranules != e.ngranules {
                return crate::guard::host_try(|eb| {
                    // SAFETY: raises `SIFT_INVARIANT`.
                    unsafe { sift_f2b_hook_fuse_part_missing_inv(e.part_gen, e.ngranules, eb) }
                });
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
                ptr::copy_nonoverlapping(map.as_ptr(), pg_map, map.len());
                (*out).part_gidx_map = pg_map as *const CSiftPartGidxMap;
                (*out).npart_gidx_map = np;
            }
        }
        let _ = (host_pfree, slice::from_raw_parts::<u8>);
        Ok(())
    })
}

/// Replaces `sift_f2s_fuse_srcs_open` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// All pointers must be valid (`fs` or `local` may be null depending on mode).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_fuse_srcs_open(
    h: *const c_void,
    s: i32,
    fs: *mut c_void,
    local: *const *mut c_void,
    parts: *const CSiftScopePartMapEntry,
    nparts: u32,
    gm: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: opens participant LZ4 readers and scope metas inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_fuse_srcs_open_run(h, s, fs, local, parts, nparts, gm, out, eb) }
        })
    })
}

/// Replaces `sift_f2s_fuse_srcs_close` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// `srcs` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_fuse_srcs_close(
    srcs: *mut c_void,
    close_file: Option<unsafe extern "C" fn(*mut *mut c_void)>,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: closes metas, readers, and files inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_fuse_srcs_close_run(srcs, close_file, eb) }
        })
    })
}

/// Replaces `sift_f2_scope_fuse_par_leader` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_fuse_par_leader(
    fz: *mut c_void,
    sfs: *mut c_void,
    dsa: *mut c_void,
    ranges: *const c_void,
    range_out: *const c_void,
    nranges: i32,
    concurrent: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: runs Phase 3 leader barrier + parallel merge inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_fuse_par_leader_run(
                    fz, sfs, dsa, ranges, range_out, nranges, concurrent, eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2_scope_fuse_par_worker` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_fuse_par_worker(
    fuse_shm: *mut c_void,
    sfs: *mut c_void,
    dsa: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: runs Phase 3 worker barrier + parallel merge inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_fuse_par_worker_run(fuse_shm, sfs, dsa, eb) }
        })
    })
}

/// Replaces `sift_f2_scope_fuse_par_cleanup` (`src/col/f2/scope/build_fused_par.c`).
///
/// # Safety
/// `fuse_shm` may be null; `dsa` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_fuse_par_cleanup(
    fuse_shm: *mut c_void,
    dsa: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: frees DSA merge parts array inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_fuse_par_cleanup_run(fuse_shm, dsa, eb) }
        })
    })
}
