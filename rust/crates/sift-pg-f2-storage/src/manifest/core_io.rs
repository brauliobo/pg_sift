use crate::manifest::{CSiftExtent, page_mut, page_ref, write_out_slice};
use core::ffi::c_char;
use core::slice;
use sift_f2_fsm::coalesce::{extents_contain_block, sort_extents_and_max_end};
use sift_f2_manifest::block_walk::{
    c_block_kind_extent_name, c_block_kind_label, dedup_sorted_blocks, lost_pool_blocks,
    mark_pool_seen,
};
use sift_f2_manifest::io::{
    SiftBlockReq, extent_stream_next_range, extent_stream_next_req, extent_stream_seek,
    max_block_no,
};
use sift_f2_manifest::meta::{meta_seal_buf, page_seal_buf, page_sum_ok_buf};
use sift_f2_manifest::vm_page::{
    vm_page_bits, vm_page_clear_block, vm_page_clear_words, vm_page_nonzero_words, vm_page_or_words,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
pub fn sift_rs_ios_seek_range(pagestart: &[u64], nextents: u32, first_lpage: u64) -> u32 {
    if pagestart.is_empty() || nextents == 0 {
        return 0;
    }
    let ps = pagestart;
    extent_stream_seek(ps, first_lpage) as u32
}
pub unsafe fn sift_rs_ios_next_req(
    reqs: *const SiftBlockReq,
    nreqs: u32,
    req_cursor: *mut u32,
    out_req_idx: *mut u32,
    out_blkno: *mut u32,
) -> bool {
    unsafe {
        if reqs.is_null() || nreqs == 0 {
            return false;
        }
        let (Some(cur), Some(idx_out), Some(blk_out)) = (
            req_cursor.as_mut(),
            out_req_idx.as_mut(),
            out_blkno.as_mut(),
        ) else {
            return false;
        };
        let slice = slice::from_raw_parts(reqs, nreqs as usize);
        let mut c = *cur as usize;
        let Some(meta) = extent_stream_next_req(slice, &mut c) else {
            return false;
        };
        *cur = c as u32;
        *idx_out = meta.req_idx;
        *blk_out = meta.blkno.as_u32();
        true
    }
}
#[derive(Debug)]
pub struct SiftRsIosNextRangeArgs {
    pub extents: *const CSiftExtent,
    pub pagestart: *const u64,
    pub nextents: u32,
    pub ext_cursor: *mut u32,
    pub cur_lpage: *mut u64,
    pub end_lpage: u64,
    pub out_req_idx: *mut u32,
    pub out_blkno: *mut u32,
}
pub unsafe fn sift_rs_ios_next_range(
    SiftRsIosNextRangeArgs {
        extents,
        pagestart,
        nextents,
        ext_cursor,
        cur_lpage,
        end_lpage,
        out_req_idx,
        out_blkno,
    }: SiftRsIosNextRangeArgs,
) -> bool {
    unsafe {
        if extents.is_null() || pagestart.is_null() || nextents == 0 {
            return false;
        }
        let (Some(ec), Some(cl), Some(idx_out), Some(blk_out)) = (
            ext_cursor.as_mut(),
            cur_lpage.as_mut(),
            out_req_idx.as_mut(),
            out_blkno.as_mut(),
        ) else {
            return false;
        };
        let (exts, ps) = (
            slice::from_raw_parts(extents, nextents as usize),
            slice::from_raw_parts(pagestart, nextents as usize),
        );
        let mut cur = *ec as usize;
        if *cl >= end_lpage || cur >= exts.len() {
            return false;
        }
        while cur + 1 < exts.len() && ps[cur + 1] <= *cl {
            cur += 1;
        }
        let starts_slice = [exts[cur].start];
        let ps_slice = [ps[cur]];
        let mut local_cursor = 0usize;
        let Some(meta) =
            extent_stream_next_range(&starts_slice, &ps_slice, &mut local_cursor, cl, end_lpage)
        else {
            return false;
        };
        *ec = cur as u32;
        *idx_out = meta.req_idx;
        *blk_out = meta.blkno.as_u32();
        true
    }
}
pub unsafe extern "C" fn sift_rs_f2_crc32c(data: *const u8, len: usize) -> u32 {
    if data.is_null() || len == 0 {
        return crc32c(&[]);
    }
    let slice = unsafe { slice::from_raw_parts(data, len) };
    crc32c(slice)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_seal(page: *mut u8) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_page_seal") } {
        page_seal_buf(buf);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_sum_ok(page: *const u8) -> bool {
    let Ok(buf) = (unsafe { page_ref(page, "sift_page_sum_ok") }) else {
        return false;
    };
    page_sum_ok_buf(buf)
}
pub unsafe fn sift_rs_f2_meta_seal(page: *mut u8, struct_size: usize) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_rs_f2_meta_seal") } {
        meta_seal_buf(buf, struct_size);
    }
}
pub fn sift_rs_f2_max_block_no(blks: &[u32], n: i32) -> u32 {
    if blks.is_empty() || n <= 0 {
        return 0;
    }
    let slice = blks;
    max_block_no(slice)
}
pub unsafe fn sift_rs_bulk_run_sort_extents(
    extents: *mut CSiftExtent,
    n: i32,
    max_block_number: u32,
    out_max_end: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let Some(max_dst) = out_max_end.as_mut() else {
            return Err(SiftError::invalid(
                "sift_rs_bulk_run_sort_extents: out_max_end must not be null",
            ));
        };
        if n <= 0 || extents.is_null() {
            *max_dst = 0;
            return Ok(());
        }
        let slice = slice::from_raw_parts_mut(extents, n as usize);
        let mut pairs: Vec<(u32, u32)> = slice.iter().map(|e| (e.start, e.nblocks)).collect();
        let max_end = sort_extents_and_max_end(&mut pairs, max_block_number)?;
        for (dst, (start, nblocks)) in slice.iter_mut().zip(pairs) {
            dst.start = start;
            dst.nblocks = nblocks;
        }
        *max_dst = max_end;
        Ok(())
    }
}
pub fn sift_rs_bulk_run_fresh(extents: &[CSiftExtent], n: i32, blk: u32) -> bool {
    if extents.is_empty() || n <= 0 {
        return false;
    }
    let slice = extents;
    let pairs: Vec<(u32, u32)> = slice.iter().map(|e| (e.start, e.nblocks)).collect();
    extents_contain_block(&pairs, blk)
}
pub unsafe fn sift_rs_block_walk_dedup(blks: *mut u32, n: usize) -> usize {
    if blks.is_null() || n == 0 {
        return 0;
    }
    let slice = unsafe { slice::from_raw_parts_mut(blks, n) };
    dedup_sorted_blocks(slice)
}
pub unsafe fn sift_rs_block_walk_mark_pool(
    pool_lo: u32,
    pool_span: u32,
    start: u32,
    nblocks: u32,
    pool_seen: *mut u32,
) {
    if let Some(seen) = unsafe { pool_seen.as_mut() } {
        mark_pool_seen(pool_lo, pool_span, start, nblocks, seen);
    }
}
pub(crate) unsafe fn sift_rs_vm_page_nonzero_words(page: *const u8) -> i32 {
    let Ok(buf) = (unsafe { page_ref(page, "sift_rs_vm_page_nonzero_words") }) else {
        return 0;
    };
    vm_page_nonzero_words(buf) as i32
}
pub(crate) unsafe fn sift_rs_vm_page_or(
    page: *mut u8,
    word_idx: *const u16,
    bit_or: *const u64,
    nwords: i32,
) {
    unsafe {
        if nwords <= 0 || word_idx.is_null() || bit_or.is_null() {
            return;
        }
        let Ok(buf) = page_mut(page, "sift_rs_vm_page_or") else {
            return;
        };
        let (idx, bits) = (
            slice::from_raw_parts(word_idx, nwords as usize),
            slice::from_raw_parts(bit_or, nwords as usize),
        );
        vm_page_or_words(buf, idx, bits);
    }
}
pub(crate) unsafe fn sift_rs_vm_page_bits(page: *const u8, vblock: u32) -> u8 {
    let Ok(buf) = (unsafe { page_ref(page, "sift_rs_vm_page_bits") }) else {
        return 0;
    };
    vm_page_bits(buf, vblock)
}
pub(crate) unsafe fn sift_rs_vm_page_clear(page: *mut u8, vblock: u32, flags: u8) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_rs_vm_page_clear") } {
        vm_page_clear_block(buf, vblock, flags);
    }
}
pub(crate) unsafe fn sift_rs_vm_page_clear_words(
    page: *mut u8,
    words: *const u64,
    nwords: usize,
) -> bool {
    unsafe {
        if words.is_null() || nwords == 0 {
            return false;
        }
        let Ok(buf) = page_mut(page, "sift_rs_vm_page_clear_words") else {
            return false;
        };
        let slice = slice::from_raw_parts(words, nwords);
        vm_page_clear_words(buf, slice)
    }
}
pub(crate) fn sift_f2_block_label(kind: u32) -> *const c_char {
    match c_block_kind_label(kind) {
        "metapage" => c"metapage".as_ptr(),
        "directory page" => c"directory page".as_ptr(),
        "list page" => c"list page".as_ptr(),
        "partition tail page" => c"partition tail page".as_ptr(),
        "part" => c"part".as_ptr(),
        "packed part page" => c"packed part page".as_ptr(),
        "deletion vector" => c"deletion vector".as_ptr(),
        "micro-slab page" => c"micro-slab page".as_ptr(),
        "pending delete page" => c"pending delete page".as_ptr(),
        "column delta page" => c"column delta page".as_ptr(),
        "scope" => c"scope".as_ptr(),
        "projection" => c"projection".as_ptr(),
        "key journal page" => c"key journal page".as_ptr(),
        "wide value" => c"wide value".as_ptr(),
        "tier directory" => c"tier directory".as_ptr(),
        "free slab" => c"free slab".as_ptr(),
        "free block" => c"free block".as_ptr(),
        "metadata page of a lost pool" => c"metadata page of a lost pool".as_ptr(),
        "retired structural page" => c"retired structural page".as_ptr(),
        _ => c"unknown".as_ptr(),
    }
}
pub(crate) fn sift_f2_block_extent_name(kind: u32) -> *const c_char {
    match c_block_kind_extent_name(kind) {
        "meta" => c"meta".as_ptr(),
        "partdir" => c"partdir".as_ptr(),
        "partlist" => c"partlist".as_ptr(),
        "part_tail" => c"part_tail".as_ptr(),
        "part" => c"part".as_ptr(),
        "packed" => c"packed".as_ptr(),
        "delvec" => c"delvec".as_ptr(),
        "slab" => c"slab".as_ptr(),
        "pend_del" => c"pend_del".as_ptr(),
        "col_delta" => c"col_delta".as_ptr(),
        "scope_dir" => c"scope_dir".as_ptr(),
        "scope" => c"scope".as_ptr(),
        "proj_dir" => c"proj_dir".as_ptr(),
        "proj_part" => c"proj_part".as_ptr(),
        "journal" => c"journal".as_ptr(),
        "wide" => c"wide".as_ptr(),
        "tier_dir" => c"tier_dir".as_ptr(),
        "fsm_list" => c"fsm_list".as_ptr(),
        "free_slab" => c"free_slab".as_ptr(),
        "free_extent" => c"free_extent".as_ptr(),
        "meta_pool" => c"meta_pool".as_ptr(),
        "struct_pending" => c"struct_pending".as_ptr(),
        _ => c"unknown".as_ptr(),
    }
}
#[derive(Debug)]
pub struct SiftRsBlockWalkLostPoolArgs<'a0> {
    pub pool_lo: u32,
    pub pool_mask: u32,
    pub pool_seen: u32,
    pub pool_span: u32,
    pub high_water: u32,
    pub out: *mut u32,
    pub out_cap: u32,
    pub out_n: &'a0 mut u32,
}
pub unsafe fn sift_rs_block_walk_lost_pool(
    SiftRsBlockWalkLostPoolArgs {
        pool_lo,
        pool_mask,
        pool_seen,
        pool_span,
        high_water,
        out,
        out_cap,
        out_n,
    }: SiftRsBlockWalkLostPoolArgs<'_>,
) -> Result<(), SiftError> {
    let blks = lost_pool_blocks(pool_lo, pool_mask, pool_seen, pool_span, high_water);
    unsafe {
        write_out_slice(
            &blks,
            out,
            out_cap as usize,
            out_n,
            "sift_rs_block_walk_lost_pool",
        )
    }
}
