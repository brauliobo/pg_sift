use crate::manifest::{CSiftExtent, in_slice, page_mut, page_ref};
use core::{ptr, slice};
use sift_f2_fsm::ops::{
    append_mvcc_release_in_buf, apply_promoted_to_root, build_slab_dir_index, check_root_page_buf,
    compact_queue_page_buf, find_slab_in_sorted, fits_bounded_repack, fsm_xid_matured,
    init_chain_page_buf, init_list_page_buf, pop_list_head_in_buf, seal_chain_page_buf,
    seal_root_page_buf,
};
use sift_f2_fsm::wire::{
    SiftFsmExtent, SiftFsmMetaPageData, SiftFsmRootV2, SiftFsmSlab, high_water_check,
};
use sift_host::{BlockNo, ExtentRange};
pub(crate) unsafe extern "C" fn sift_fsm_root_seal(page: *mut u8) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_fsm_root_seal") } {
        seal_root_page_buf(buf);
    }
}
pub(crate) unsafe extern "C" fn sift_fsm_slab_page_seal(page: *mut u8) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_fsm_slab_page_seal") } {
        seal_chain_page_buf(buf);
    }
}
pub unsafe fn sift_rs_fsm_init_chain_page(
    page: *mut u8,
    start: u32,
    nblocks: u32,
) -> Result<(), sift_host::SiftError> {
    let buf = unsafe { page_mut(page, "sift_rs_fsm_init_chain_page") }?;
    init_chain_page_buf(buf, BlockNo::new(start), nblocks)
}
pub unsafe extern "C" fn sift_rs_fsm_init_list_page(
    page: *mut u8,
    size_class: u16,
    flags: u16,
    next_blk: u32,
) {
    if let Ok(buf) = unsafe { page_mut(page, "sift_rs_fsm_init_list_page") } {
        init_list_page_buf(buf, size_class, flags, next_blk);
    }
}
pub unsafe fn sift_rs_fsm_check_root(page: *const u8) -> Result<(), sift_host::SiftError> {
    let buf = unsafe { page_ref(page, "sift_rs_fsm_check_root") }?;
    check_root_page_buf(buf)
}
pub fn sift_rs_fsm_high_water_check(start: u32, n: u32) -> Result<(), sift_host::SiftError> {
    high_water_check(BlockNo::new(start), n)
}
pub unsafe fn sift_rs_fsm_pop_list_head(
    page: *mut u8,
    cls: u16,
    out_ext: *mut SiftFsmExtent,
    out_emptied: &mut bool,
    out_next_blk: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let buf = page_mut(page, "sift_rs_fsm_pop_list_head")?;
        let (ext, emptied_next) = pop_list_head_in_buf(buf, cls)?;
        {
            *out_ext = ext;
            *out_emptied = emptied_next.is_some();
            if let Some(nb) = emptied_next {
                *out_next_blk = nb;
            }
        }
        Ok(())
    }
}
pub fn sift_rs_fsm_xid_matured(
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
pub unsafe fn sift_rs_fsm_fits_repack(m: *const SiftFsmMetaPageData) -> bool {
    unsafe { m.as_ref() }.is_some_and(fits_bounded_repack)
}
pub unsafe fn sift_rs_fsm_compact_queue(
    page: *mut u8,
    eligible: *mut bool,
    eligible_len: usize,
    out_more: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (buf, elig) = unsafe {
        (
            page_mut(page, "sift_rs_fsm_compact_queue")?,
            slice::from_raw_parts_mut(eligible, eligible_len),
        )
    };
    let more = compact_queue_page_buf(buf, elig)?;
    *out_more = more;
    Ok(())
}
pub unsafe fn sift_rs_fsm_release_mvcc_in(
    root_page: *mut u8,
    head_page: *mut u8,
    ext: *const CSiftExtent,
    n: i32,
    safexid: u64,
) -> Result<(), sift_host::SiftError> {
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
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_fsm_apply_promoted(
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_fsm_index_slabs(
    slabs: *mut *mut SiftFsmSlab,
    on: *mut i32,
    chain_hosts: *const bool,
    n: u32,
    has_free_bits: *mut u64,
    has_partial_bits: *mut u64,
    words: u32,
    out_lowest_free: &mut i32,
    out_lowest_partial: &mut i32,
) {
    if n == 0 {
        *out_lowest_free = -1;
        *out_lowest_partial = -1;
        return;
    }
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
pub unsafe fn sift_rs_fsm_dir_find(slab_ptrs: *const *const SiftFsmSlab, n: u32, blk: u32) -> i32 {
    if slab_ptrs.is_null() || n == 0 {
        return -1;
    }
    let ranges: Vec<(u32, u32)> = unsafe {
        slice::from_raw_parts(slab_ptrs, n as usize)
            .iter()
            .map(|&p| ((*p).start, (*p).nblocks))
            .collect()
    };
    find_slab_in_sorted(&ranges, blk).map_or(-1, |idx| idx as i32)
}
