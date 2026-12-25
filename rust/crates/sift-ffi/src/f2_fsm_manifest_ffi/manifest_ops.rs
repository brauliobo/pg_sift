//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]` `sift-f2-manifest`
//! for `src/core/f2/manifest/{log,partlist,part_edit,tail,tree_io,manifest,combine,split,owners}.c`.

use core::ffi::{CStr, c_char};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::manifest::edit::{merge_partition_bounds, split_partition_entry};
use sift_f2_manifest::part_tail::validate_part_tail_payload;
use sift_f2_manifest::partdir::{
    dedup_sorted_leaves, int_search, leaf_search, validate_partdir_page_buf,
};
use sift_f2_manifest::partlist::{
    decode_partlist_anchor_from_page, fold_entry, format_partlist_delta_page,
};
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftPartDesc, SiftPartDirKey, SiftPartitionEntry,
};
use sift_host::{BlockNo, SiftError};

use crate::ffi_guard;

use super::{in_slice, page_mut, page_ref};

/// Live `sift_mf_partlist_anchor` (`log.c`) backed by `decode_partlist_anchor_from_page`.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes; `out` and `err` are writable.
pub unsafe extern "C" fn sift_rs_mf_partlist_anchor(
    page: *const u8,
    out: *mut SiftColDeltaAnchor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable BLCKSZ page buffer.
        let buf = unsafe { page_ref(page, "sift_rs_mf_partlist_anchor") }?;
        // SAFETY: caller provides a writable output anchor.
        let Some(dst) = (unsafe { out.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_partlist_anchor: out must not be null".to_owned(),
            });
        };
        *dst = decode_partlist_anchor_from_page(buf)?;
        Ok(())
    })
}

/// Live `sift_mf_write_delta` page formatter (`log.c`) backed by `format_partlist_delta_page`.
///
/// # Safety
/// `img` points to `BLCKSZ` writable bytes; slice pointers match their counts; `anchor` optional.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_mf_format_delta_page(
    img: *mut u8,
    part_id: u64,
    generation: u64,
    prev_blk: u32,
    prev_gen: u64,
    depth: u16,
    drop_gens: *const u64,
    ndrop: i32,
    add_parts: *const SiftPartDesc,
    nadd: i32,
    upd_parts: *const SiftPartDesc,
    nupdate: i32,
    anchor: *const SiftColDeltaAnchor,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ndrop < 0 || nadd < 0 || nupdate < 0 {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_format_delta_page: negative counts".to_owned(),
            });
        }
        // SAFETY: caller provides a writable BLCKSZ buffer and valid input arrays.
        let buf = unsafe { page_mut(img, "sift_rs_mf_format_delta_page") }?;
        // SAFETY: `drop_gens` holds `ndrop` readable u64s.
        let drops = unsafe { in_slice(drop_gens, ndrop as usize, "drop_gens") }?;
        // SAFETY: `add_parts` holds `nadd` readable `SiftPartDesc`s.
        let adds = unsafe { in_slice(add_parts, nadd as usize, "add_parts") }?;
        // SAFETY: `upd_parts` holds `nupdate` readable `SiftPartDesc`s.
        let upds = unsafe { in_slice(upd_parts, nupdate as usize, "upd_parts") }?;
        // SAFETY: `anchor` is optional; when non-null it points to a readable `SiftColDeltaAnchor`.
        let anc = unsafe { anchor.as_ref() };
        format_partlist_delta_page(
            buf,
            part_id,
            generation,
            BlockNo::new(prev_blk),
            prev_gen,
            depth,
            drops,
            adds,
            upds,
            anc,
        )
    })
}

/// Direct C-ABI export replacing `sift_mf_fold_entry` (`core/f2/manifest/int.h`).
///
/// # Safety
/// `e` is writable; `parts` holds `n` readable `SiftPartDesc`s when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_fold_entry(
    e: *mut SiftPartitionEntry,
    parts: *const SiftPartDesc,
    n: i32,
) {
    // SAFETY: caller passes a valid writable `SiftPartitionEntry`.
    let Some(entry) = (unsafe { e.as_mut() }) else {
        return;
    };
    let slice = if n <= 0 || parts.is_null() {
        &[]
    } else {
        // SAFETY: `parts` holds `n` readable `SiftPartDesc`s.
        unsafe { slice::from_raw_parts(parts, n as usize) }
    };
    fold_entry(entry, slice);
}

/// Direct C-ABI export replacing `sift_mf_entry_no_parts` (`core/f2/manifest/int.h`).
///
/// # Safety
/// `e` must point to a writable `SiftPartitionEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_entry_no_parts(e: *mut SiftPartitionEntry) {
    // SAFETY: caller passes a valid writable `SiftPartitionEntry`.
    if let Some(entry) = unsafe { e.as_mut() } {
        entry.reset_no_parts();
    }
}

/// Direct C-ABI export replacing `sift_mf_refresh_hot_active` (`core/f2/manifest/int.h`).
///
/// # Safety
/// `e` must point to a writable `SiftPartitionEntry`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mf_refresh_hot_active(e: *mut SiftPartitionEntry) {
    // SAFETY: caller passes a valid writable `SiftPartitionEntry`.
    if let Some(entry) = unsafe { e.as_mut() } {
        entry.refresh_hot_active();
    }
}

/// Live `sift_part_tail_page_check` payload validator (`tail.c`).
/// Returns null if valid, or a static NUL-terminated diagnostic string on error.
///
/// # Safety
/// `page` must point to `BLCKSZ` readable bytes.
pub(crate) unsafe fn sift_rs_part_tail_validate_payload(page: *const u8) -> *const c_char {
    // SAFETY: caller provides a readable BLCKSZ page buffer.
    let Ok(buf) = (unsafe { page_ref(page, "sift_rs_part_tail_validate_payload") }) else {
        return c"a partition tail page has an unexpected payload length".as_ptr();
    };
    match validate_part_tail_payload(buf) {
        Ok(()) => ptr::null(),
        Err("a partition tail page has an unexpected payload length") => {
            c"a partition tail page has an unexpected payload length".as_ptr()
        }
        Err("a partition tail page has a header this format does not have") => {
            c"a partition tail page has a header this format does not have".as_ptr()
        }
        Err("a partition tail page has an invalid column delta anchor") => {
            c"a partition tail page has an invalid column delta anchor".as_ptr()
        }
        Err("a partition tail page counts L0 pages or rows without an L0 slab") => {
            c"a partition tail page counts L0 pages or rows without an L0 slab".as_ptr()
        }
        Err("a partition tail page has unknown L0 bounds flags") => {
            c"a partition tail page has unknown L0 bounds flags".as_ptr()
        }
        Err("a partition tail page carries L0 bounds without an L0 slab") => {
            c"a partition tail page carries L0 bounds without an L0 slab".as_ptr()
        }
        Err("a partition tail page counts pending delete pages or records without a chain") => {
            c"a partition tail page counts pending delete pages or records without a chain".as_ptr()
        }
        Err(_) => c"a partition tail page has a header this format does not have".as_ptr(),
    }
}

/// Live `sift_mf_read_dir` validation (`tree_io.c`) backed by `validate_partdir_page_buf`.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes; `err` null or writable.
pub unsafe extern "C" fn sift_rs_mf_validate_dir_page(
    page: *const u8,
    blk: u32,
    level: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable BLCKSZ page buffer.
        let buf = unsafe { page_ref(page, "sift_rs_mf_validate_dir_page") }?;
        validate_partdir_page_buf(buf, BlockNo::new(blk), level)
    })
}

/// Live `sift_mf_leaf_search` (`tree_io.c`) backed by `sift_f2_manifest::partdir::leaf_search`.
///
/// # Safety
/// `entries` holds `n` readable `SiftPartitionEntry`s; `key` points to `BoundBytes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mf_leaf_search(
    entries: *const SiftPartitionEntry,
    n: i32,
    key: *const u8,
) -> i32 {
    if entries.is_null() || key.is_null() || n <= 1 {
        return 0;
    }
    // SAFETY: `entries` holds `n` readable entries and `key` points to `BoundBytes`.
    let slice = unsafe { slice::from_raw_parts(entries, n as usize) };
    // SAFETY: `key` points to `SIFT_BOUND_BYTES` readable bytes.
    let k = unsafe { &*key.cast::<BoundBytes>() };
    leaf_search(slice, k) as i32
}

/// Live `sift_mf_int_search` (`tree_io.c`) backed by `sift_f2_manifest::partdir::int_search`.
///
/// # Safety
/// `keys` holds `n` readable `SiftPartDirKey`s; `key` points to `BoundBytes`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mf_int_search(
    keys: *const SiftPartDirKey,
    n: i32,
    key: *const u8,
) -> i32 {
    if keys.is_null() || key.is_null() || n <= 1 {
        return 0;
    }
    // SAFETY: `keys` holds `n` readable keys.
    let slice = unsafe { slice::from_raw_parts(keys, n as usize) };
    // SAFETY: `key` points to `SIFT_BOUND_BYTES` readable bytes.
    let k = unsafe { &*key.cast::<BoundBytes>() };
    int_search(slice, k) as i32
}

/// Live `dirty_leaves` sort & dedup (`combine.c`).
///
/// # Safety
/// `leaves` holds `n` writable `i32`s.
pub unsafe extern "C" fn sift_rs_mf_dedup_leaves(leaves: *mut i32, n: u32) -> i32 {
    if leaves.is_null() || n == 0 {
        return 0;
    }
    // SAFETY: `leaves` holds `n` writable i32s.
    let slice = unsafe { slice::from_raw_parts_mut(leaves, n as usize) };
    dedup_sorted_leaves(slice) as i32
}

/// Live `build_split` validation & entry split transform (`split.c`).
fn prefix_rel_err(rel_name: *const c_char, err: SiftError) -> SiftError {
    if rel_name.is_null() {
        return err;
    }
    // SAFETY: caller passes a NUL-terminated relation name from PostgreSQL.
    let name = unsafe { CStr::from_ptr(rel_name) }.to_string_lossy();
    match err {
        SiftError::InvalidParam { msg } => SiftError::InvalidParam {
            msg: format!("sift index \"{name}\": {msg}"),
        },
        SiftError::Prereq { msg, detail, hint } => SiftError::Prereq {
            msg: format!("sift index \"{name}\": {msg}"),
            detail,
            hint,
        },
        other => other,
    }
}

///
/// # Safety
/// `rel_name` is null or NUL-terminated; `ent`, `out_new`, `out_retired_tail` writable;
/// `split_key` points to `BoundBytes`; `parts` holds `nparts`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_mf_split_entry(
    rel_name: *const c_char,
    ent: *mut SiftPartitionEntry,
    split_key: *const u8,
    new_id: u64,
    parts: *const SiftPartDesc,
    nparts: i32,
    out_new: *mut SiftPartitionEntry,
    out_retired_tail: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `ent`, `out_new`, and `out_retired_tail`.
        let (Some(entry), Some(new_dst), Some(tail_dst)) = (
            unsafe { ent.as_mut() },
            unsafe { out_new.as_mut() },
            unsafe { out_retired_tail.as_mut() },
        ) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_split_entry: null entry or output pointer".to_owned(),
            });
        };
        if split_key.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_split_entry: null split_key".to_owned(),
            });
        }
        // SAFETY: `split_key` points to `SIFT_BOUND_BYTES` readable bytes.
        let sk = unsafe { &*split_key.cast::<BoundBytes>() };
        let part_slice = if nparts <= 0 || parts.is_null() {
            &[]
        } else {
            // SAFETY: `parts` holds `nparts` readable entries.
            unsafe { slice::from_raw_parts(parts, nparts as usize) }
        };
        let (neu, retired_tail) = split_partition_entry(entry, sk, new_id, part_slice)
            .map_err(|e| prefix_rel_err(rel_name, e))?;
        *new_dst = neu;
        *tail_dst = retired_tail.map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32);
        Ok(())
    })
}

/// Live `build_merge` validation & bound widening (`split.c`).
///
/// # Safety
/// `rel_name` is null or NUL-terminated; `keep` writable; `drop_ent` readable; `err` null or writable.
pub unsafe extern "C" fn sift_rs_mf_merge_bounds(
    rel_name: *const c_char,
    keep: *mut SiftPartitionEntry,
    drop_ent: *const SiftPartitionEntry,
    drop_is_right: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `keep` and `drop_ent`.
        let (Some(k), Some(d)) = (unsafe { keep.as_mut() }, unsafe { drop_ent.as_ref() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_merge_bounds: null entry".to_owned(),
            });
        };
        merge_partition_bounds(k, d, drop_is_right).map_err(|e| prefix_rel_err(rel_name, e))
    })
}
