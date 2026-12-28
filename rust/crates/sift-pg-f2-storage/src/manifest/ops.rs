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
    FormatPartlistDeltaPageArgs, decode_partlist_anchor_from_page, fold_entry,
    format_partlist_delta_page,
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
            return Err(SiftError::invalid(
                "sift_rs_mf_partlist_anchor: out must not be null",
            ));
        };
        *dst = decode_partlist_anchor_from_page(buf)?;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsMfFormatDeltaPageArgs {
    pub img: *mut u8,
    pub part_id: u64,
    pub generation: u64,
    pub prev_blk: u32,
    pub prev_gen: u64,
    pub depth: u16,
    pub drop_gens: *const u64,
    pub ndrop: i32,
    pub add_parts: *const SiftPartDesc,
    pub nadd: i32,
    pub upd_parts: *const SiftPartDesc,
    pub nupdate: i32,
    pub anchor: *const SiftColDeltaAnchor,
}
pub unsafe fn sift_rs_mf_format_delta_page(
    SiftRsMfFormatDeltaPageArgs {
        img,
        part_id,
        generation,
        prev_blk,
        prev_gen,
        depth,
        drop_gens,
        ndrop,
        add_parts,
        nadd,
        upd_parts,
        nupdate,
        anchor,
    }: SiftRsMfFormatDeltaPageArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if ndrop < 0 || nadd < 0 || nupdate < 0 {
            return Err(SiftError::invalid(
                "sift_rs_mf_format_delta_page: negative counts",
            ));
        }
        let buf = page_mut(img, "sift_rs_mf_format_delta_page")?;
        let drops = in_slice(drop_gens, ndrop as usize, "drop_gens")?;
        let adds = in_slice(add_parts, nadd as usize, "add_parts")?;
        let upds = in_slice(upd_parts, nupdate as usize, "upd_parts")?;
        let anc = anchor.as_ref();
        format_partlist_delta_page(FormatPartlistDeltaPageArgs {
            img: buf,
            part_id,
            generation,
            prev_blk: BlockNo::new(prev_blk),
            prev_gen,
            delta_depth: depth,
            drop_gens: drops,
            add_parts: adds,
            update_parts: upds,
            anchor: anc,
        })
    }
}
pub(crate) unsafe fn sift_mf_fold_entry(
    e: *mut SiftPartitionEntry,
    parts: &[SiftPartDesc],
    _n: i32,
) {
    unsafe {
        let Some(entry) = e.as_mut() else {
            return;
        };
        let slice = parts;
        fold_entry(entry, slice);
    }
}
pub(crate) unsafe fn sift_mf_refresh_hot_active(e: *mut SiftPartitionEntry) {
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
pub fn sift_rs_mf_dedup_leaves(leaves: &mut [i32], n: u32) -> i32 {
    if leaves.is_empty() || n == 0 {
        return 0;
    }
    let slice = leaves;
    dedup_sorted_leaves(slice) as i32
}
fn prefix_rel_err(rel_name: *const c_char, err: SiftError) -> SiftError {
    if rel_name.is_null() {
        return err;
    }
    let name = unsafe { CStr::from_ptr(rel_name) }.to_string_lossy();
    match err.into_kind() {
        sift_host::SiftErrorKind::InvalidParam { msg } => {
            SiftError::invalid(format!("sift index \"{name}\": {msg}"))
        }
        sift_host::SiftErrorKind::Prereq { msg, detail, hint } => {
            SiftError::prereq(format!("sift index \"{name}\": {msg}"), hint).with_detail(detail)
        }
        other => SiftError::new(other),
    }
}
#[derive(Debug)]
pub struct SiftRsMfSplitEntryArgs<'a0> {
    pub rel_name: *const c_char,
    pub ent: *mut SiftPartitionEntry,
    pub split_key: *const u8,
    pub new_id: u64,
    pub parts: &'a0 [SiftPartDesc],
    pub _nparts: i32,
    pub out_new: *mut SiftPartitionEntry,
    pub out_retired_tail: *mut u32,
}
pub unsafe fn sift_rs_mf_split_entry(
    SiftRsMfSplitEntryArgs {
        rel_name,
        ent,
        split_key,
        new_id,
        parts,
        _nparts,
        out_new,
        out_retired_tail,
    }: SiftRsMfSplitEntryArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (Some(entry), Some(new_dst), Some(tail_dst)) =
            (ent.as_mut(), out_new.as_mut(), out_retired_tail.as_mut())
        else {
            return Err(SiftError::invalid(
                "sift_rs_mf_split_entry: null entry or output pointer",
            ));
        };
        if split_key.is_null() {
            return Err(SiftError::invalid("sift_rs_mf_split_entry: null split_key"));
        }
        let sk = &*split_key.cast::<BoundBytes>();
        let part_slice = parts;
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
            return Err(SiftError::invalid("sift_rs_mf_merge_bounds: null entry"));
        };
        merge_partition_bounds(k, d, drop_is_right).map_err(|e| prefix_rel_err(rel_name, e))
    }
}
