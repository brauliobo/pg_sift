//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]` `sift-f2-manifest`
//! and `sift-f2-fsm` for `src/core/f2/{io_stream,meta,bulk_run,block_walk,vm_xlog}.c`.

use core::ffi::c_char;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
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
    vm_page_bits, vm_page_clear_block, vm_page_clear_words, vm_page_nonzero_words,
    vm_page_or_words, vm_page_word,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::ffi_guard;

use super::{CSiftExtent, page_mut, page_ref, write_out_slice};

/// Live `sift_ios_begin_range` extent-cursor positioning (`io_stream.c`).
///
/// # Safety
/// `pagestart` must point to `nextents` readable `u64`s when `nextents > 0`.
pub unsafe extern "C" fn sift_rs_ios_seek_range(
    pagestart: *const u64,
    nextents: u32,
    first_lpage: u64,
) -> u32 {
    if pagestart.is_null() || nextents == 0 {
        return 0;
    }
    // SAFETY: `pagestart` holds `nextents` readable u64s.
    let ps = unsafe { slice::from_raw_parts(pagestart, nextents as usize) };
    extent_stream_seek(ps, first_lpage) as u32
}

/// Live `next_block` for request-list streams (`io_stream.c`).
///
/// # Safety
/// `reqs` holds `nreqs` readable `SiftBlockReq`s; `req_cursor`, `out_req_idx`, `out_blkno` writable.
pub unsafe extern "C" fn sift_rs_ios_next_req(
    reqs: *const SiftBlockReq,
    nreqs: u32,
    req_cursor: *mut u32,
    out_req_idx: *mut u32,
    out_blkno: *mut u32,
) -> bool {
    if reqs.is_null() || nreqs == 0 {
        return false;
    }
    // SAFETY: caller passes valid writable cursor and output pointers.
    let (Some(cur), Some(idx_out), Some(blk_out)) = (
        unsafe { req_cursor.as_mut() },
        unsafe { out_req_idx.as_mut() },
        unsafe { out_blkno.as_mut() },
    ) else {
        return false;
    };
    // SAFETY: `reqs` holds `nreqs` readable `SiftBlockReq`s.
    let slice = unsafe { slice::from_raw_parts(reqs, nreqs as usize) };
    let mut c = *cur as usize;
    let Some(meta) = extent_stream_next_req(slice, &mut c) else {
        return false;
    };
    *cur = c as u32;
    *idx_out = meta.req_idx;
    *blk_out = meta.blkno.as_u32();
    true
}

/// Live `next_block` for linear extent-range streams (`io_stream.c`).
///
/// # Safety
/// `extents` and `pagestart` hold `nextents` readable entries; cursor and outputs writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ios_next_range(
    extents: *const CSiftExtent,
    pagestart: *const u64,
    nextents: u32,
    ext_cursor: *mut u32,
    cur_lpage: *mut u64,
    end_lpage: u64,
    out_req_idx: *mut u32,
    out_blkno: *mut u32,
) -> bool {
    if extents.is_null() || pagestart.is_null() || nextents == 0 {
        return false;
    }
    // SAFETY: caller passes valid writable cursors and output pointers.
    let (Some(ec), Some(cl), Some(idx_out), Some(blk_out)) = (
        unsafe { ext_cursor.as_mut() },
        unsafe { cur_lpage.as_mut() },
        unsafe { out_req_idx.as_mut() },
        unsafe { out_blkno.as_mut() },
    ) else {
        return false;
    };
    // SAFETY: `extents` holds `nextents` readable `CSiftExtent`s.
    let exts = unsafe { slice::from_raw_parts(extents, nextents as usize) };
    // SAFETY: `pagestart` holds `nextents` readable u64s.
    let ps = unsafe { slice::from_raw_parts(pagestart, nextents as usize) };
    let mut cur = *ec as usize;
    // Direct linear advance without heap allocation on hot ReadStream callback path.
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

/// Live `sift_crc32c` (`core_f2_io_meta_pg.c`) backed by `sift_f2_wire::page::crc32c`.
///
/// # Safety
/// `data` must point to `len` readable bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_crc32c(data: *const u8, len: usize) -> u32 {
    if data.is_null() || len == 0 {
        return crc32c(&[]);
    }
    // SAFETY: caller guarantees `data` points to `len` readable bytes.
    let slice = unsafe { slice::from_raw_parts(data, len) };
    crc32c(slice)
}

/// Direct C-ABI export replacing `sift_page_seal` (`core/f2/meta.h`).
///
/// # Safety
/// `page` must point to `BLCKSZ` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_seal(page: *mut u8) {
    // SAFETY: caller guarantees `page` points to `BLCKSZ` writable bytes.
    if let Ok(buf) = unsafe { page_mut(page, "sift_page_seal") } {
        page_seal_buf(buf);
    }
}

/// Direct C-ABI export replacing `sift_page_sum_ok` (`core/f2/meta.h`).
///
/// # Safety
/// `page` must point to `BLCKSZ` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_page_sum_ok(page: *const u8) -> bool {
    // SAFETY: caller guarantees `page` points to `BLCKSZ` readable bytes.
    let Ok(buf) = (unsafe { page_ref(page, "sift_page_sum_ok") }) else {
        return false;
    };
    page_sum_ok_buf(buf)
}

/// Live `sift_meta_seal` (`meta.c`) backed by `sift_f2_manifest::meta::meta_seal_buf`.
///
/// # Safety
/// `page` must point to `BLCKSZ` writable bytes.
pub unsafe extern "C" fn sift_rs_f2_meta_seal(page: *mut u8, struct_size: usize) {
    // SAFETY: caller guarantees `page` points to `BLCKSZ` writable bytes.
    if let Ok(buf) = unsafe { page_mut(page, "sift_rs_f2_meta_seal") } {
        meta_seal_buf(buf, struct_size);
    }
}

/// Live `blk_last` (`meta.c`) backed by `sift_f2_manifest::io::max_block_no`.
///
/// # Safety
/// `blks` must point to `n` readable `u32`s when `n > 0`.
pub unsafe extern "C" fn sift_rs_f2_max_block_no(blks: *const u32, n: i32) -> u32 {
    if blks.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: `blks` holds `n` readable u32s.
    let slice = unsafe { slice::from_raw_parts(blks, n as usize) };
    max_block_no(slice)
}

/// Live `extend_run_extents` sorting & overflow check (`bulk_run.c`).
///
/// # Safety
/// `extents` holds `n` writable `CSiftExtent`s; `out_max_end` and `err` are writable.
pub unsafe extern "C" fn sift_rs_bulk_run_sort_extents(
    extents: *mut CSiftExtent,
    n: i32,
    max_block_number: u32,
    out_max_end: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes writable `out_max_end`.
        let Some(max_dst) = (unsafe { out_max_end.as_mut() }) else {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_bulk_run_sort_extents: out_max_end must not be null".to_owned(),
            });
        };
        if n <= 0 || extents.is_null() {
            *max_dst = 0;
            return Ok(());
        }
        // SAFETY: `extents` holds `n` writable `CSiftExtent`s.
        let slice = unsafe { slice::from_raw_parts_mut(extents, n as usize) };
        let mut pairs: Vec<(u32, u32)> = slice.iter().map(|e| (e.start, e.nblocks)).collect();
        let max_end = sort_extents_and_max_end(&mut pairs, max_block_number)?;
        for (dst, (start, nblocks)) in slice.iter_mut().zip(pairs) {
            dst.start = start;
            dst.nblocks = nblocks;
        }
        *max_dst = max_end;
        Ok(())
    })
}

/// Live `sift_bulk_run_fresh` (`bulk_run.c`) backed by `extents_contain_block`.
///
/// # Safety
/// `extents` holds `n` readable `CSiftExtent`s when `n > 0`.
pub unsafe extern "C" fn sift_rs_bulk_run_fresh(
    extents: *const CSiftExtent,
    n: i32,
    blk: u32,
) -> bool {
    if extents.is_null() || n <= 0 {
        return false;
    }
    // SAFETY: `extents` holds `n` readable `CSiftExtent`s.
    let slice = unsafe { slice::from_raw_parts(extents, n as usize) };
    let pairs: Vec<(u32, u32)> = slice.iter().map(|e| (e.start, e.nblocks)).collect();
    extents_contain_block(&pairs, blk)
}

/// Live `flush_packed` sort & dedup (`block_walk.c`) backed by `dedup_sorted_blocks`.
///
/// # Safety
/// `blks` holds `n` writable `u32`s.
pub unsafe extern "C" fn sift_rs_block_walk_dedup(blks: *mut u32, n: usize) -> usize {
    if blks.is_null() || n == 0 {
        return 0;
    }
    // SAFETY: `blks` holds `n` writable u32s.
    let slice = unsafe { slice::from_raw_parts_mut(blks, n) };
    dedup_sorted_blocks(slice)
}

/// Live `emit_one` pool_seen bitmask update (`block_walk.c`) backed by `mark_pool_seen`.
///
/// # Safety
/// `pool_seen` must be non-null and writable.
pub unsafe extern "C" fn sift_rs_block_walk_mark_pool(
    pool_lo: u32,
    pool_span: u32,
    start: u32,
    nblocks: u32,
    pool_seen: *mut u32,
) {
    // SAFETY: caller passes a valid writable `pool_seen`.
    if let Some(seen) = unsafe { pool_seen.as_mut() } {
        mark_pool_seen(pool_lo, pool_span, start, nblocks, seen);
    }
}

/// Direct C-ABI export replacing `sift_vm_page_word` (`core/f2/vm_xlog.h`).
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vm_page_word(page: *mut u8, word: i32) -> u64 {
    if word < 0 {
        return 0;
    }
    // SAFETY: caller guarantees `page` points to `BLCKSZ` readable bytes.
    let Ok(buf) = (unsafe { page_ref(page.cast_const(), "sift_vm_page_word") }) else {
        return 0;
    };
    vm_page_word(buf, word as usize)
}

/// Live `log_vm_buffer` nonzero-word count (`vm_xlog.c`) backed by `vm_page_nonzero_words`.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes.
pub(crate) unsafe fn sift_rs_vm_page_nonzero_words(page: *const u8) -> i32 {
    // SAFETY: caller guarantees `page` points to `BLCKSZ` readable bytes.
    let Ok(buf) = (unsafe { page_ref(page, "sift_rs_vm_page_nonzero_words") }) else {
        return 0;
    };
    vm_page_nonzero_words(buf) as i32
}

/// Live `page_or` (`vm_xlog.c`) backed by `vm_page_or_words`.
///
/// # Safety
/// `page` points to `BLCKSZ` writable bytes; `word_idx` and `bit_or` hold `nwords` entries.
pub(crate) unsafe fn sift_rs_vm_page_or(
    page: *mut u8,
    word_idx: *const u16,
    bit_or: *const u64,
    nwords: i32,
) {
    if nwords <= 0 || word_idx.is_null() || bit_or.is_null() {
        return;
    }
    // SAFETY: caller guarantees `page` points to `BLCKSZ` writable bytes.
    let Ok(buf) = (unsafe { page_mut(page, "sift_rs_vm_page_or") }) else {
        return;
    };
    // SAFETY: `word_idx` holds `nwords` readable u16s.
    let idx = unsafe { slice::from_raw_parts(word_idx, nwords as usize) };
    // SAFETY: `bit_or` holds `nwords` readable u64s.
    let bits = unsafe { slice::from_raw_parts(bit_or, nwords as usize) };
    vm_page_or_words(buf, idx, bits);
}

/// Live `page_bits` (`vm_xlog.c`) backed by `vm_page_bits`.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes.
pub(crate) unsafe fn sift_rs_vm_page_bits(page: *const u8, vblock: u32) -> u8 {
    // SAFETY: caller guarantees `page` points to `BLCKSZ` readable bytes.
    let Ok(buf) = (unsafe { page_ref(page, "sift_rs_vm_page_bits") }) else {
        return 0;
    };
    vm_page_bits(buf, vblock)
}

/// Live `page_clear` (`vm_xlog.c`) backed by `vm_page_clear_block`.
///
/// # Safety
/// `page` points to `BLCKSZ` writable bytes.
pub(crate) unsafe fn sift_rs_vm_page_clear(page: *mut u8, vblock: u32, flags: u8) {
    // SAFETY: caller guarantees `page` points to `BLCKSZ` writable bytes.
    if let Ok(buf) = unsafe { page_mut(page, "sift_rs_vm_page_clear") } {
        vm_page_clear_block(buf, vblock, flags);
    }
}

/// Live `sift_vm_apply_clear_words` (`vm_xlog.c`) backed by `vm_page_clear_words`.
///
/// # Safety
/// `page` points to `BLCKSZ` writable bytes; `words` holds `nwords` readable `u64`s.
pub(crate) unsafe fn sift_rs_vm_page_clear_words(
    page: *mut u8,
    words: *const u64,
    nwords: usize,
) -> bool {
    if words.is_null() || nwords == 0 {
        return false;
    }
    // SAFETY: caller guarantees `page` points to `BLCKSZ` writable bytes.
    let Ok(buf) = (unsafe { page_mut(page, "sift_rs_vm_page_clear_words") }) else {
        return false;
    };
    // SAFETY: `words` holds `nwords` readable u64s.
    let slice = unsafe { slice::from_raw_parts(words, nwords) };
    vm_page_clear_words(buf, slice)
}

/// Direct C-ABI export replacing `sift_f2_block_label` (`core/f2/block_walk.h`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_block_label(kind: u32) -> *const c_char {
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

/// Direct C-ABI export replacing `sift_f2_block_extent_name` (`core/f2/block_walk.h`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2_block_extent_name(kind: u32) -> *const c_char {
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

/// Live `block_walk.c:emit_lost_pool`.
///
/// # Safety
/// `out` has capacity `out_cap`; `out_n` and `err` are writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_block_walk_lost_pool(
    pool_lo: u32,
    pool_mask: u32,
    pool_seen: u32,
    pool_span: u32,
    high_water: u32,
    out: *mut u32,
    out_cap: u32,
    out_n: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let blks = lost_pool_blocks(pool_lo, pool_mask, pool_seen, pool_span, high_water);
        // SAFETY: caller provides writable `out[0..out_cap]` and `out_n`.
        unsafe {
            write_out_slice(
                &blks,
                out,
                out_cap as usize,
                out_n,
                "sift_rs_block_walk_lost_pool",
            )
        }
    })
}
