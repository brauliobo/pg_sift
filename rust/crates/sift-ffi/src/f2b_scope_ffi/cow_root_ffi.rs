//! Live Rust FFI implementation replacing `src/col/f2/scope/cow.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;

use super::chunk_cow::CScopeCowSpan;
use super::pack_open::CSiftManifestScopeRef;
use crate::ffi_guard;

/// Exact C ABI layout of `ScopeChunkExtent` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeChunkExtent {
    pub chunk_gen: u64,
    pub len: u64,
    pub header_blk: u32,
    pub extent_count: u32,
}

const _: () = assert!(size_of::<CScopeChunkExtent>() == 24);

use super::cow_ext_rt::{
    sift_f2b_hook_cow_extent_open_run, sift_f2b_hook_cow_extent_read_run,
    sift_f2b_hook_cow_move_chunk_run, sift_f2b_hook_cow_obj_append, sift_f2b_hook_cow_obj_close,
    sift_f2b_hook_cow_obj_init, sift_f2b_hook_cow_obj_limit, sift_f2b_hook_cow_obj_read,
    sift_f2b_hook_cow_part_blocks_run, sift_f2b_hook_cow_publish_borrowed_run,
    sift_f2b_hook_cow_reserve_pub, sift_f2b_hook_cow_root_read_run,
    sift_f2b_hook_cow_write_root_hdr_run,
};
use super::cow_root_rt::sift_f2b_hook_cow_write_object_run;

/// Pure Rust CRC32C of `ScopeRootHeader` (`owner_gen || first_gen || extents`).
///
/// # Safety
/// `exts` must cover `nextents` valid `ScopeChunkExtent` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cow_root_crc(
    owner_gen: u64,
    first_gen: u64,
    exts: *const CScopeChunkExtent,
    nextents: u32,
) -> u32 {
    let mut buf = Vec::with_capacity(16 + (nextents as usize) * size_of::<CScopeChunkExtent>());
    buf.extend_from_slice(&owner_gen.to_ne_bytes());
    buf.extend_from_slice(&first_gen.to_ne_bytes());
    if nextents > 0 && !exts.is_null() {
        // SAFETY: `exts` has `nextents` structs.
        let bytes = unsafe {
            slice::from_raw_parts(
                exts as *const u8,
                (nextents as usize) * size_of::<CScopeChunkExtent>(),
            )
        };
        buf.extend_from_slice(bytes);
    }
    crc32c(&buf)
}

/// Pure Rust binary search for `logical_to_phys` over `ScopeCowSpan` array.
///
/// # Safety
/// `spans` and `span_borrowed` must have `nspans` valid elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_cow_logical_to_phys(
    spans: *const CScopeCowSpan,
    span_borrowed: *const u64,
    nspans: u32,
    borrowed_total: u64,
    off: u64,
) -> u64 {
    if borrowed_total == 0 || nspans == 0 {
        return off;
    }
    // SAFETY: `spans` has `nspans` elements.
    let sl = unsafe { slice::from_raw_parts(spans, nspans as usize) };
    let lo = sl.partition_point(|s| s.off + s.len <= off);
    let sub = if lo > 0 {
        // SAFETY: `lo - 1 < nspans`.
        unsafe { *span_borrowed.add(lo - 1) }
    } else {
        0
    };
    off - sub
}

/// Replaces `sift_f2s_obj_limit` (`src/col/f2/scope/cow.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s_obj_limit() -> u64 {
    // SAFETY: reads inline pool cap from maintenance memory budget.
    unsafe { sift_f2b_hook_cow_obj_limit() }
}

/// Replaces `sift_f2s_obj_init` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// `obj` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_obj_init(
    obj: *mut c_void,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: initializes spill pool inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_obj_init(obj, limit, eb) }
        })
    })
}

/// Replaces `sift_f2s_obj_close` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// `obj` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_obj_close(obj: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: closes spill pool inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_obj_close(obj, eb) }
        })
    })
}

/// Replaces `sift_f2s_obj_append` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_obj_append(
    arg: *mut c_void,
    bytes: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: appends bytes to spill pool inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_obj_append(arg, bytes, len, eb) }
        })
    })
}

/// Replaces `sift_f2s_obj_read` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_obj_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads bytes from spill pool inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_obj_read(arg, off, len, dst, eb) }
        })
    })
}

/// Replaces `sift_f2s_reserve_publication` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_reserve_publication(
    storage: *const c_void,
    started: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: checks maintenance step budget inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_reserve_pub(storage, started, ok_out, eb) }
        })
    })
}

/// Replaces `sift_f2s_write_object` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid (optional pointers may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_write_object(
    storage: *const c_void,
    ord: i32,
    obj: *mut c_void,
    gen_id: u64,
    nkeys: u32,
    smeta_flags: u32,
    old_ctree: *mut c_void,
    chunk_dirty: *const bool,
    prebuilt: bool,
    part: *mut c_void,
    started: u64,
    ref_out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: packs chunk tree and writes COW/derived/flat summary inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cow_write_object_run(
                    storage,
                    ord,
                    obj,
                    gen_id,
                    nkeys,
                    smeta_flags,
                    old_ctree,
                    chunk_dirty,
                    prebuilt,
                    part,
                    started,
                    ref_out,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2s_publish_borrowed_object` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_publish_borrowed_object(
    storage: *const c_void,
    ord: i32,
    old: *const c_void,
    out: *mut c_void,
    smeta_flags: u32,
    allow_borrow: bool,
    sref: *mut CSiftManifestScopeRef,
    summary: *mut c_void,
    started: u64,
    written_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    super::run_eb(err, |eb| {
        // SAFETY: publishes borrowed scope object inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_cow_publish_borrowed_run(
                storage,
                ord,
                old,
                out,
                smeta_flags,
                allow_borrow,
                sref,
                summary,
                started,
                written_out,
                eb,
            )
        }
    })
}

/// Replaces `sift_scope_root_read` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_scope_root_read(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    out: *mut *mut CScopeChunkExtent,
    count: *mut u32,
    bytes_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads and verifies COW root extent directory inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_root_read_run(rel, part, sec, out, count, bytes_out, eb) }
        })
    })
}

/// Replaces `sift_scope_extent_open` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_scope_extent_open(
    rel: *mut c_void,
    ext: *const CScopeChunkExtent,
    part_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: opens and validates scope chunk extent part inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_extent_open_run(rel, ext, part_out, eb) }
        })
    })
}

/// Replaces `sift_scope_extent_read` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_scope_extent_read(
    r: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads bytes from cached extent reader inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_extent_read_run(r, off, len, dst, eb) }
        })
    })
}

/// Replaces `sift_f2s_write_root_header` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_write_root_header(
    rel: *mut c_void,
    ord: i32,
    old: *mut c_void,
    tree: *const c_void,
    hot: *const u8,
    gen_id: u64,
    nkeys: u32,
    ref_out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: writes updated COW root header inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cow_write_root_hdr_run(
                    rel, ord, old, tree, hot, gen_id, nkeys, ref_out, eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2_scope_move_chunk` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_move_chunk(
    rel: *mut c_void,
    ord: i32,
    slot: u32,
    gen_id: u64,
    header: u32,
    cut: u32,
    to: *const c_void,
    nto: i32,
    root_to: *const c_void,
    nroot_to: i32,
    applied_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    super::run_eb(err, |eb| {
        // SAFETY: moves chunk extent below cut and updates root via CAS inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_cow_move_chunk_run(
                rel,
                ord,
                slot,
                gen_id,
                header,
                cut,
                to,
                nto,
                root_to,
                nroot_to,
                applied_out,
                eb,
            )
        }
    })
}

/// Replaces `sift_scope_part_blocks` (`src/col/f2/scope/cow.c`).
///
/// # Safety
/// All pointers must be valid (`keep` may be null).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_scope_part_blocks(
    rel: *mut c_void,
    part: *const c_void,
    keep: *const c_void,
    owned_only: bool,
    n: *mut i32,
    ext_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: collects non-retained block extents of scope part inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_cow_part_blocks_run(rel, part, keep, owned_only, n, ext_out, eb)
            }
        })
    })
}
