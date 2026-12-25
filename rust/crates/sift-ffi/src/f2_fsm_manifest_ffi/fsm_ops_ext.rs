//! Thin C-ABI FFI shims backed by `#![forbid(unsafe_code)]` `sift_f2_fsm::ops_helpers`
//! replacing C state machines in `src/core/f2/fsm/{fsm,reclaim,chain,sweep}.c` and
//! `src/core/f2/block_walk.c`.

use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_fsm::ops_helpers::{
    append_mvcc_release_in_buf, apply_promoted_to_root, build_slab_dir_index, check_root_page_buf,
    compact_queue_page_buf, find_slab_in_sorted, fits_bounded_repack, fsm_xid_matured,
    init_chain_page_buf, init_list_page_buf, pop_list_head_in_buf, seal_chain_page_buf,
    seal_root_page_buf,
};
use sift_f2_fsm::wire::{
    SiftFsmExtent, SiftFsmMetaPageData, SiftFsmRootV2, SiftFsmSlab, high_water_check,
};
use sift_host::{BlockNo, ExtentRange};

use crate::ffi_guard;

use super::{CSiftExtent, in_slice, page_mut, page_ref};

/// Direct C-ABI export replacing `sift_fsm_root_seal` (`core/f2/fsm/int.h`).
///
/// # Safety
/// `page` points to `BLCKSZ` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_root_seal(page: *mut u8) {
    // SAFETY: caller provides a writable `BLCKSZ` page buffer.
    if let Ok(buf) = unsafe { page_mut(page, "sift_fsm_root_seal") } {
        seal_root_page_buf(buf);
    }
}

/// Direct C-ABI export replacing `sift_fsm_slab_page_seal` (`core/f2/fsm/int.h`).
///
/// # Safety
/// `page` points to `BLCKSZ` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_slab_page_seal(page: *mut u8) {
    // SAFETY: caller provides a writable `BLCKSZ` page buffer.
    if let Ok(buf) = unsafe { page_mut(page, "sift_fsm_slab_page_seal") } {
        seal_chain_page_buf(buf);
    }
}

/// Live `chain.c:chain_page_new` page formatter.
///
/// # Safety
/// `page` points to `BLCKSZ` writable bytes; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_init_chain_page(
    page: *mut u8,
    start: u32,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a writable `BLCKSZ` page buffer.
        let buf = unsafe { page_mut(page, "sift_rs_fsm_init_chain_page") }?;
        init_chain_page_buf(buf, BlockNo::new(start), nblocks)
    })
}

/// Live `fsm.c:sift_fsm_init_list_page`.
///
/// # Safety
/// `page` points to `BLCKSZ` writable bytes.
pub unsafe extern "C" fn sift_rs_fsm_init_list_page(
    page: *mut u8,
    size_class: u16,
    flags: u16,
    next_blk: u32,
) {
    // SAFETY: caller provides a writable `BLCKSZ` page buffer.
    if let Ok(buf) = unsafe { page_mut(page, "sift_rs_fsm_init_list_page") } {
        init_list_page_buf(buf, size_class, flags, next_blk);
    }
}

/// Live `fsm.c:sift_fsm_check_root`.
///
/// # Safety
/// `page` points to `BLCKSZ` readable bytes; `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_check_root(
    page: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a readable `BLCKSZ` page buffer.
        let buf = unsafe { page_ref(page, "sift_rs_fsm_check_root") }?;
        check_root_page_buf(buf)
    })
}

/// Live `fsm.c:sift_fsm_high_water_check`.
///
/// # Safety
/// `err` valid or null.
pub unsafe extern "C" fn sift_rs_fsm_high_water_check(
    start: u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, { high_water_check(BlockNo::new(start), n) })
}

/// Live `fsm.c:sift_fsm_pop_class_in` page pop & seal.
///
/// # Safety
/// `page` writable `BLCKSZ`; `out_ext`, `out_emptied`, `out_next_blk` writable; `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_pop_list_head(
    page: *mut u8,
    cls: u16,
    out_ext: *mut SiftFsmExtent,
    out_emptied: *mut bool,
    out_next_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `page` is writable `BLCKSZ` and outputs are writable.
        let buf = unsafe { page_mut(page, "sift_rs_fsm_pop_list_head") }?;
        let (ext, emptied_next) = pop_list_head_in_buf(buf, cls)?;
        // SAFETY: caller provides valid output pointers.
        unsafe {
            *out_ext = ext;
            *out_emptied = emptied_next.is_some();
            if let Some(nb) = emptied_next {
                *out_next_blk = nb;
            }
        }
        Ok(())
    })
}

/// Live `reclaim.c:xid_matured`.
pub extern "C" fn sift_rs_fsm_xid_matured(
    safexid: u64,
    exclusive: bool,
    standby_horizon: u64,
    vacuum_reading: bool,
    horizon: u64,
    lag: u64,
) -> bool {
    fsm_xid_matured(
        safexid,
        exclusive,
        standby_horizon,
        vacuum_reading,
        horizon,
        lag,
    )
}

/// Live `reclaim.c:fits_repack`.
///
/// # Safety
/// `m` is null or a valid `SiftFsmMetaPageData`.
pub unsafe extern "C" fn sift_rs_fsm_fits_repack(m: *const SiftFsmMetaPageData) -> bool {
    // SAFETY: caller passes null or valid `SiftFsmMetaPageData`.
    unsafe { m.as_ref() }.is_some_and(fits_bounded_repack)
}

/// Live `reclaim.c:compact_queue`.
///
/// # Safety
/// `page` writable `BLCKSZ`; `eligible` holds `SIFT_FSM_PAGE_CAP` writable bools; `out_more` & `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_compact_queue(
    page: *mut u8,
    eligible: *mut bool,
    eligible_len: usize,
    out_more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `page` is writable `BLCKSZ` and `eligible` holds `eligible_len` writable bools.
        let (buf, elig) = unsafe {
            (
                page_mut(page, "sift_rs_fsm_compact_queue")?,
                slice::from_raw_parts_mut(eligible, eligible_len),
            )
        };
        let more = compact_queue_page_buf(buf, elig)?;
        // SAFETY: `out_more` is writable.
        unsafe { *out_more = more };
        Ok(())
    })
}

/// Live `reclaim.c:sift_fsm_release_mvcc_in`.
///
/// # Safety
/// `root_page` & `head_page` writable `BLCKSZ`; `ext` holds `n` readable `CSiftExtent`s; `err` valid.
pub unsafe extern "C" fn sift_rs_fsm_release_mvcc_in(
    root_page: *mut u8,
    head_page: *mut u8,
    ext: *const CSiftExtent,
    n: i32,
    safexid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `root_page` and `head_page` are writable `BLCKSZ` buffers; `ext` holds `n` readable entries.
        let (root_buf, head_buf, slice) = unsafe {
            (
                page_mut(root_page, "sift_rs_fsm_release_mvcc_in")?,
                page_mut(head_page, "sift_rs_fsm_release_mvcc_in")?,
                in_slice(ext, n.max(0) as usize, "sift_rs_fsm_release_mvcc_in")?,
            )
        };
        let mut ranges = Vec::with_capacity(slice.len());
        for e in slice {
            ranges.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
        append_mvcc_release_in_buf(root_buf, head_buf, &ranges, safexid)
    })
}

/// Live `reclaim.c:promote_entries` post-push accounting.
///
/// # Safety
/// All pointers valid for `n` promoted slots and `q_nentries` queue extents.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_apply_promoted(
    meta: *mut SiftFsmMetaPageData,
    v2: *mut SiftFsmRootV2,
    q_extents: *mut SiftFsmExtent,
    q_nentries: u32,
    slots: *const i32,
    pieces: *const SiftFsmExtent,
    n: i32,
) {
    if n <= 0 || meta.is_null() || v2.is_null() || q_extents.is_null() {
        return;
    }
    // SAFETY: caller provides valid writable `meta`, `v2`, `q_extents[0..q_nentries]`, and `n` slots/pieces.
    unsafe {
        let q = slice::from_raw_parts_mut(q_extents, q_nentries as usize);
        let sl: Vec<usize> = slice::from_raw_parts(slots, n as usize)
            .iter()
            .map(|&s| s as usize)
            .collect();
        let blks: Vec<u32> = slice::from_raw_parts(pieces, n as usize)
            .iter()
            .map(|p| p.nblocks)
            .collect();
        apply_promoted_to_root(&mut *meta, &mut *v2, q, &sl, &blks);
    }
}

/// Live `chain.c:index_slabs` sorting and bitmap builder.
///
/// # Safety
/// `slabs[0..n]`, `on[0..n]`, `chain_hosts[0..n]`, `has_free_bits[0..words]`, `has_partial_bits[0..words]` valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fsm_index_slabs(
    slabs: *mut *mut SiftFsmSlab,
    on: *mut i32,
    chain_hosts: *const bool,
    n: u32,
    has_free_bits: *mut u64,
    has_partial_bits: *mut u64,
    words: u32,
    out_lowest_free: *mut i32,
    out_lowest_partial: *mut i32,
) {
    if n == 0 {
        // SAFETY: outputs valid per caller contract.
        unsafe {
            *out_lowest_free = -1;
            *out_lowest_partial = -1;
        }
        return;
    }
    // SAFETY: caller provides valid arrays of length `n` and bitmap words of length `words`.
    unsafe {
        let slab_ptrs = slice::from_raw_parts_mut(slabs, n as usize);
        let on_s = slice::from_raw_parts_mut(on, n as usize);
        let host_s = slice::from_raw_parts(chain_hosts, n as usize);
        let input: Vec<(SiftFsmSlab, i32, bool)> = (0..n as usize)
            .map(|i| (*slab_ptrs[i], on_s[i], host_s[i]))
            .collect();
        let (order, free_b, part_b, low_f, low_p) = build_slab_dir_index(&input);
        let orig_ptrs = slab_ptrs.to_vec();
        let orig_on = on_s.to_vec();
        for (dst_i, &src_i) in order.iter().enumerate() {
            slab_ptrs[dst_i] = orig_ptrs[src_i];
            on_s[dst_i] = orig_on[src_i];
        }
        let w = (words as usize).min(free_b.len());
        ptr::copy_nonoverlapping(free_b.as_ptr(), has_free_bits, w);
        ptr::copy_nonoverlapping(part_b.as_ptr(), has_partial_bits, w);
        *out_lowest_free = low_f;
        *out_lowest_partial = low_p;
    }
}

/// Live `chain.c:sift_fsm_dir_find`.
///
/// # Safety
/// `slab_ptrs` holds `n` valid pointers to `SiftFsmSlab` sorted by ascending `start`.
pub unsafe extern "C" fn sift_rs_fsm_dir_find(
    slab_ptrs: *const *const SiftFsmSlab,
    n: u32,
    blk: u32,
) -> i32 {
    if slab_ptrs.is_null() || n == 0 {
        return -1;
    }
    // SAFETY: `slab_ptrs` holds `n` valid `SiftFsmSlab` pointers.
    let ranges: Vec<(u32, u32)> = unsafe {
        slice::from_raw_parts(slab_ptrs, n as usize)
            .iter()
            .map(|&p| ((*p).start, (*p).nblocks))
            .collect()
    };
    find_slab_in_sorted(&ranges, blk).map_or(-1, |idx| idx as i32)
}
