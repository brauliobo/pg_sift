use crate::common::invariant_err;
use crate::store::freelist::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CFreePlan, CUT_ONLINE, alloc_blocks_below_rs, alloc_blocks_rs,
    coalesce_exts, extend_rel, free_own_pages, free_tail, is_space_exclusive, prepare_free_rs, read_chain_rs,
    reuse_blocks, rewrite_chain, sift_f1c_apply_free_page, sift_f1c_init_new_pages_try, sift_f1c_lock_meta_try,
    sift_f1c_rel_nblocks_try, sift_f1c_rel_truncate_inval_try, sift_f1c_unlock_release_buf, sift_in_vacuum,
};
use crate::store::types::CSiftExtent;
use core::cell::Cell;
use sift_abi::HostRel;
use sift_abi::bytes::PageBytes;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_host::SiftError;
pub(crate) const MAX_LOCKED_ALLOCATION_BLOCKS: u32 = 32;
fn cut_horizon() -> u64 {
    if CUT_ONLINE.with(Cell::get) {
        return 0;
    }
    if unsafe { sift_in_vacuum() } { u64::MAX } else { 0 }
}
pub fn sift_store_cut_online(on: bool) {
    CUT_ONLINE.with(|c| c.set(on));
}
pub(crate) fn apply_free(meta: &mut PageBytes, flpage: Option<&mut PageBytes>, p: &CFreePlan) {
    sift_f1c_apply_free_page(meta, flpage, &p.ext, p.newhead);
}
pub(crate) fn sift_rs_f1_alloc_blocks(
    index: &HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
) -> Result<(u32, u32), SiftError> {
    let mut got = 0u32;
    let blk = alloc_blocks_rs(index, metabuf, want, min, &mut got)?;
    Ok((blk, got))
}
pub(crate) fn sift_rs_f1_alloc_blocks_below(
    index: &HostRel,
    metabuf: i32,
    want: u32,
    min: u32,
    limit: u32,
) -> Result<(u32, u32), SiftError> {
    let mut got = 0u32;
    let blk = alloc_blocks_below_rs(index, metabuf, want, min, limit, &mut got)?;
    Ok((blk, got))
}
pub(crate) fn with_locked_meta<T>(
    index: &HostRel,
    lock_mode: i32,
    f: impl FnOnce(i32, u32, u32) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let (metabuf, hwm, fl_head) = sift_f1c_lock_meta_try(index, lock_mode)?;
    let res = f(metabuf, hwm, fl_head);
    sift_f1c_unlock_release_buf(metabuf);
    res
}
pub fn sift_rs_f1_alloc_extent(
    rel: &HostRel,
    nblocks: u32,
    ptype: u16,
    generation: u64,
    bufs: Option<&mut [i32]>,
) -> Result<u32, SiftError> {
    if nblocks == 0
        || bufs.as_ref().is_some_and(|b| nblocks > MAX_LOCKED_ALLOCATION_BLOCKS || b.len() < nblocks as usize)
    {
        return Err(invariant_err(format!("sift: cannot allocate {nblocks} locked blocks")));
    }
    with_locked_meta(rel, BUFFER_LOCK_EXCLUSIVE, |metabuf, _, _| {
        let mut got = 0;
        let first = alloc_blocks_rs(rel, metabuf, nblocks, nblocks, &mut got)?;
        if let Some(bufs) = bufs {
            sift_f1c_init_new_pages_try(rel, first, ptype, generation, &mut bufs[..nblocks as usize])?;
        }
        Ok(first)
    })
}
pub(crate) fn try_alloc_page(rel: &HostRel, ptype: u16, generation: u64) -> Result<i32, SiftError> {
    with_locked_meta(rel, BUFFER_LOCK_EXCLUSIVE, |metabuf, _, _| {
        let mut got = 0;
        let first = reuse_blocks(rel, metabuf, 1, 1, &mut got)?;
        if first != INVALID_BLOCK_NUMBER {
            let mut buf = INVALID_BUFFER;
            sift_f1c_init_new_pages_try(rel, first, ptype, generation, core::slice::from_mut(&mut buf))?;
            Ok(buf)
        } else {
            let (_first, buf) = extend_rel(rel, metabuf, 1, ptype, generation)?;
            Ok(buf)
        }
    })
}
pub(crate) fn sift_rs_f1_prepare_free(
    index: &HostRel,
    metabuf: i32,
    release: &[CSiftExtent],
    safexid: u64,
    plan: &mut CFreePlan,
) -> Result<(), SiftError> {
    prepare_free_rs(index, metabuf, release, safexid, plan)
}
pub fn recycle_rel(index: &HostRel) -> Result<i32, SiftError> {
    with_locked_meta(index, BUFFER_LOCK_EXCLUSIVE, |metabuf, _, _| {
        let mut c = read_chain_rs(index, metabuf, 0)?;
        let raw = c.ext.len();
        coalesce_exts(&mut c.ext);
        if c.pages.is_empty() || (c.cleared == 0 && c.ext.len() == raw && c.pages.len() == 1) {
            Ok(0)
        } else {
            let _ = rewrite_chain(index, metabuf, &mut c, false)?;
            Ok(c.cleared)
        }
    })
}
pub(crate) fn sift_rs_f1_store_tail_blocks(index: &HostRel) -> Result<u32, SiftError> {
    let tail = with_locked_meta(index, BUFFER_LOCK_SHARE, |metabuf, hwm, _| {
        let mut c = read_chain_rs(index, metabuf, cut_horizon())?;
        Ok(if !c.pages.is_empty() {
            coalesce_exts(&mut c.ext);
            free_own_pages(&mut c);
            free_tail(&c, hwm)
        } else {
            hwm
        })
    })?;
    let nblocks = sift_f1c_rel_nblocks_try(index)?;
    Ok(nblocks.saturating_sub(tail))
}
pub(crate) fn sift_rs_f1_store_truncate(index: &HostRel) -> Result<u32, SiftError> {
    let (hwm, mut newhwm) = with_locked_meta(index, BUFFER_LOCK_EXCLUSIVE, |metabuf, hwm, _| {
        let mut c = read_chain_rs(index, metabuf, cut_horizon())?;
        let nh = if !c.pages.is_empty() { rewrite_chain(index, metabuf, &mut c, true)? } else { INVALID_BLOCK_NUMBER };
        Ok((hwm, nh))
    })?;
    if newhwm == INVALID_BLOCK_NUMBER {
        newhwm = hwm;
    }
    let nblocks = sift_f1c_rel_nblocks_try(index)?;
    if nblocks <= newhwm {
        return Ok(0);
    }
    let test_pt = is_space_exclusive() || CUT_ONLINE.with(Cell::get);
    sift_f1c_rel_truncate_inval_try(index, newhwm, test_pt)?;
    Ok(nblocks - newhwm)
}
