use super::{in_slice, page_mut, page_ref};
use core::ffi::{CStr, c_char};
use core::{ptr, slice};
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
pub unsafe fn sift_rs_mf_partlist_anchor(
    page: *const u8,
    out: *mut SiftColDeltaAnchor,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let buf = page_ref(page, "sift_rs_mf_partlist_anchor")?;
        let Some(dst) = out.as_mut() else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_partlist_anchor: out must not be null".to_owned(),
            });
        };
        *dst = decode_partlist_anchor_from_page(buf)?;
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_mf_format_delta_page(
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if ndrop < 0 || nadd < 0 || nupdate < 0 {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_format_delta_page: negative counts".to_owned(),
            });
        }
        let buf = page_mut(img, "sift_rs_mf_format_delta_page")?;
        let drops = in_slice(drop_gens, ndrop as usize, "drop_gens")?;
        let adds = in_slice(add_parts, nadd as usize, "add_parts")?;
        let upds = in_slice(upd_parts, nupdate as usize, "upd_parts")?;
        let anc = anchor.as_ref();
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
    }
}
pub(crate) unsafe extern "C" fn sift_mf_fold_entry(
    e: *mut SiftPartitionEntry,
    parts: *const SiftPartDesc,
    n: i32,
) {
    unsafe {
        let Some(entry) = e.as_mut() else {
            return;
        };
        let slice = if n <= 0 || parts.is_null() {
            &[]
        } else {
            slice::from_raw_parts(parts, n as usize)
        };
        fold_entry(entry, slice);
    }
}
pub(crate) unsafe extern "C" fn sift_mf_refresh_hot_active(e: *mut SiftPartitionEntry) {
    if let Some(entry) = unsafe { e.as_mut() } {
        entry.refresh_hot_active();
    }
}
pub(crate) unsafe fn sift_rs_part_tail_validate_payload(page: *const u8) -> *const c_char {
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
pub unsafe fn sift_rs_mf_validate_dir_page(
    page: *const u8,
    blk: u32,
    level: u16,
) -> Result<(), sift_host::SiftError> {
    let buf = unsafe { page_ref(page, "sift_rs_mf_validate_dir_page") }?;
    validate_partdir_page_buf(buf, BlockNo::new(blk), level)
}
pub unsafe fn sift_rs_mf_leaf_search(
    entries: *const SiftPartitionEntry,
    n: i32,
    key: *const u8,
) -> i32 {
    if entries.is_null() || key.is_null() || n <= 1 {
        return 0;
    }
    let (slice, k) = unsafe {
        (
            slice::from_raw_parts(entries, n as usize),
            &*key.cast::<BoundBytes>(),
        )
    };
    leaf_search(slice, k) as i32
}
pub unsafe fn sift_rs_mf_int_search(keys: *const SiftPartDirKey, n: i32, key: *const u8) -> i32 {
    if keys.is_null() || key.is_null() || n <= 1 {
        return 0;
    }
    let (slice, k) = unsafe {
        (
            slice::from_raw_parts(keys, n as usize),
            &*key.cast::<BoundBytes>(),
        )
    };
    int_search(slice, k) as i32
}
pub unsafe fn sift_rs_mf_dedup_leaves(leaves: *mut i32, n: u32) -> i32 {
    if leaves.is_null() || n == 0 {
        return 0;
    }
    let slice = unsafe { slice::from_raw_parts_mut(leaves, n as usize) };
    dedup_sorted_leaves(slice) as i32
}
fn prefix_rel_err(rel_name: *const c_char, err: SiftError) -> SiftError {
    if rel_name.is_null() {
        return err;
    }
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_mf_split_entry(
    rel_name: *const c_char,
    ent: *mut SiftPartitionEntry,
    split_key: *const u8,
    new_id: u64,
    parts: *const SiftPartDesc,
    nparts: i32,
    out_new: *mut SiftPartitionEntry,
    out_retired_tail: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (Some(entry), Some(new_dst), Some(tail_dst)) =
            (ent.as_mut(), out_new.as_mut(), out_retired_tail.as_mut())
        else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_split_entry: null entry or output pointer".to_owned(),
            });
        };
        if split_key.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_split_entry: null split_key".to_owned(),
            });
        }
        let sk = &*split_key.cast::<BoundBytes>();
        let part_slice = if nparts <= 0 || parts.is_null() {
            &[]
        } else {
            slice::from_raw_parts(parts, nparts as usize)
        };
        let (neu, retired_tail) = split_partition_entry(entry, sk, new_id, part_slice)
            .map_err(|e| prefix_rel_err(rel_name, e))?;
        *new_dst = neu;
        *tail_dst = retired_tail.map_or(BlockNo::INVALID.as_u32(), BlockNo::as_u32);
        Ok(())
    }
}
pub unsafe fn sift_rs_mf_merge_bounds(
    rel_name: *const c_char,
    keep: *mut SiftPartitionEntry,
    drop_ent: *const SiftPartitionEntry,
    drop_is_right: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (Some(k), Some(d)) = (keep.as_mut(), drop_ent.as_ref()) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_mf_merge_bounds: null entry".to_owned(),
            });
        };
        merge_partition_bounds(k, d, drop_is_right).map_err(|e| prefix_rel_err(rel_name, e))
    }
}
