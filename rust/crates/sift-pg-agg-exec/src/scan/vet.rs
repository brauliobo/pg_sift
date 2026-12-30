use crate::abi::spec::CSiftAggScanStats;
use crate::abi::vec::CSiftBatchSel;
use core::ffi::c_void;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_vec::VEC_LEN;
const SIFT_VET_NONE: u32 = 0;
pub const SIFT_VET_UNSETTLED: u32 = 2;
const SIFT_VET_FENCE: u32 = 3;
pub const SIFT_VET_L0_SLAB: u32 = 4;
pub fn vet_why(visible: bool, of_part: bool) -> u32 {
    if visible {
        SIFT_VET_NONE
    } else if of_part {
        SIFT_VET_UNSETTLED
    } else {
        SIFT_VET_L0_SLAB
    }
}
const VET_PREFETCH_DIST: i32 = 16;
/// C-ABI mirror of `SiftAggVet` (`src/agg/ffi.h`, size 80).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggVet {
    pub heap: *mut HostRel,
    pub snap: *mut sift_abi::HostSnap,
    pub fetch: *mut sift_abi::handles::IndexFetchTableData,
    pub slot: *mut sift_abi::HostSlot,
    pub vmbuf: i32,
    pub vm_blk: u32,
    pub vm_visible: bool,
    pub heard_xmin: u64,
    pub stats: *mut CSiftAggScanStats,
    pub vm_trusted: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub vm_arg: *mut c_void,
}
#[derive(Copy, Clone)]
struct VetRow {
    blk: u32,
    off: u16,
    row: u16,
}
use crate::leaf::{
    sift_r3_vet_fetch_blkoff, sift_r3_vet_fetch_ctid, sift_r3_vet_is_mvcc,
    sift_r3_vet_prefetch_block, sift_r3_vet_prefetch_dist, sift_r3_vet_vm_all_visible,
    sift_r3_vet_vm_trusted,
};
pub unsafe fn sift_agg_vet_fence(
    v: *mut CSiftAggVet,
    trusted: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    arg: *mut c_void,
) {
    unsafe {
        let v = &mut *v;
        v.vm_trusted = trusted;
        v.vm_arg = arg;
    }
}
unsafe fn row_visible(v: &mut CSiftAggVet, addr: u64) -> Result<bool, sift_host::SiftError> {
    let blk = (addr >> 16) as u32;
    if blk != v.vm_blk {
        v.vm_blk = blk;
        let mut vis = false;
        unsafe { sift_r3_vet_vm_all_visible(v, blk, &mut vis)? };
        v.vm_visible = vis;
    }
    Ok(v.vm_visible)
}
unsafe fn collect_dirty(
    v: &mut CSiftAggVet,
    tid: *const u64,
    off: usize,
    words: usize,
    bs: &CSiftBatchSel,
    vm: bool,
    dirty: &mut [VetRow; VEC_LEN],
    ndirty_out: &mut usize,
    vm_used: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut ndirty = 0usize;
        for w in 0..words {
            let mut bits = bs.mask[w];
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + tz;
                let addr = *tid.add(off + r);
                let mut skip = false;
                if vm {
                    skip = row_visible(v, addr)?;
                    if skip {
                        *vm_used = true;
                    }
                }
                if !skip {
                    dirty[ndirty] = VetRow {
                        blk: (addr >> 16) as u32,
                        off: addr as u16,
                        row: r as u16,
                    };
                    ndirty += 1;
                }
            }
        }
        *ndirty_out = ndirty;
        Ok(())
    }
}
unsafe fn prefetch_to(
    heap: *mut HostRel,
    dirty: &[VetRow],
    pf: usize,
    mut nblocks: i32,
) -> Result<usize, sift_host::SiftError> {
    for (i, row) in dirty.iter().enumerate().skip(pf) {
        if nblocks <= 0 {
            return Ok(i);
        }
        if i == 0 || row.blk != dirty[i - 1].blk {
            unsafe { sift_r3_vet_prefetch_block(heap, row.blk) }?;
            nblocks -= 1;
        }
    }
    Ok(dirty.len())
}
fn finish_mask(bs: &mut CSiftBatchSel, n: i32, active: u16, active_out: *mut u16) {
    bs.n_raw = n as u16;
    bs.n_active = active;
    bs.all_active = active == n as u16;
    bs.has_sel = false;
    unsafe { *active_out = active };
}
#[derive(Debug)]
pub struct SiftRsAggVetMaskArgs {
    pub v: *mut CSiftAggVet,
    pub tid: *const u64,
    pub off: i32,
    pub why: u32,
    pub n: i32,
    pub bs: *mut CSiftBatchSel,
    pub active_out: *mut u16,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_agg_vet_mask(
    SiftRsAggVetMaskArgs {
        v,
        tid,
        off,
        why,
        n,
        bs,
        active_out,
        err,
    }: SiftRsAggVetMaskArgs,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                let (v_ref, bs_ref) = (&mut *v, &mut *bs);
                let n_usize = n.max(0) as usize;
                let words = n_usize.div_ceil(64);
                let mut dirty = [VetRow {
                    blk: 0,
                    off: 0,
                    row: 0,
                }; VEC_LEN];
                let mut active = 0u16;
                for w in 0..words {
                    active += bs_ref.mask[w].count_ones() as u16;
                }
                v_ref.vm_blk = INVALID_BLOCK_NUMBER;
                let (mut ndirty, mut vm_used, mut fenced) = (0usize, false, false);
                if why != SIFT_VET_NONE {
                    let is_mvcc = sift_r3_vet_is_mvcc(v_ref.snap);
                    collect_dirty(
                        v_ref,
                        tid,
                        off as usize,
                        words,
                        bs_ref,
                        is_mvcc,
                        &mut dirty,
                        &mut ndirty,
                        &mut vm_used,
                    )?;
                }
                if vm_used && let Some(trust_fn) = v_ref.vm_trusted {
                    let trusted = sift_r3_vet_vm_trusted(trust_fn, v_ref.vm_arg.cast())?;
                    if !trusted {
                        fenced = true;
                        collect_dirty(
                            v_ref,
                            tid,
                            off as usize,
                            words,
                            bs_ref,
                            false,
                            &mut dirty,
                            &mut ndirty,
                            &mut vm_used,
                        )?;
                    }
                }
                let slice = &mut dirty[..ndirty];
                let (mut dist, mut pf) = (0i32, 0usize);
                if slice.len() > 1 {
                    slice.sort_unstable_by_key(|r| r.blk);
                    if slice[0].blk != slice[slice.len() - 1].blk {
                        dist = sift_r3_vet_prefetch_dist(v_ref.heap, VET_PREFETCH_DIST);
                    }
                    if dist > 0 {
                        pf = prefetch_to(v_ref.heap, slice, 0, dist)?;
                    }
                }
                let (mut dead, mut blocks) = (0u16, 0u16);
                for i in 0..slice.len() {
                    let r = slice[i];
                    if i == 0 || r.blk != slice[i - 1].blk {
                        blocks += 1;
                        if dist > 0 && i > 0 {
                            pf = prefetch_to(v_ref.heap, slice, pf, 1)?;
                        }
                    }
                    if !sift_r3_vet_fetch_blkoff(v_ref, r.blk, r.off)? {
                        let row = usize::from(r.row);
                        bs_ref.mask[row >> 6] &= !(1u64 << (row & 63));
                        dead += 1;
                    }
                }
                if ndirty > 0 && !v_ref.stats.is_null() {
                    let why_idx = if fenced { SIFT_VET_FENCE } else { why } as usize;
                    let st = &mut *v_ref.stats;
                    st.heap_vet_rows += ndirty as u64;
                    st.heap_vet_blocks += u64::from(blocks);
                    st.heap_vet_why[why_idx] += ndirty as u64;
                    st.heap_rows_dead += u64::from(dead);
                }
                active -= dead;
                finish_mask(bs_ref, n, active, active_out);
                Ok(())
            })(),
            err,
        )
    }
}
#[derive(Debug)]
pub struct SiftRsAggTidMaskArgs {
    pub v: *mut CSiftAggVet,
    pub lo: u64,
    pub hi: u64,
    pub tid: *const u64,
    pub off: i32,
    pub n: i32,
    pub bs: *mut CSiftBatchSel,
    pub active_out: *mut u16,
    pub err: *mut SiftErrBuf,
}
unsafe fn tid_mask_inner(
    v: *mut CSiftAggVet,
    lo: u64,
    hi: u64,
    tid: *const u64,
    off: i32,
    n: i32,
    bs: *mut CSiftBatchSel,
    active_out: *mut u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v_ref, bs_ref) = (&mut *v, &mut *bs);
        let words = (n.max(0) as usize).div_ceil(64);
        let mut active = 0u16;
        for (w, mask_word) in bs_ref.mask.iter_mut().enumerate().take(words) {
            let mut bits = *mask_word;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + tz;
                let keep = if lo < hi {
                    let addr = *tid.add(off as usize + r);
                    if v_ref.heap.is_null() {
                        addr >= lo && addr < hi
                    } else {
                        let blk = (addr >> 16) as u32;
                        let lo_blk = (lo >> 16) as u32;
                        let hi_blk = ((hi - 1) >> 16) as u32;
                        if blk < lo_blk || blk > hi_blk {
                            false
                        } else if blk > lo_blk && blk < hi_blk {
                            true
                        } else {
                            let (mut found, mut ctid) = (false, 0u64);
                            sift_r3_vet_fetch_ctid(v_ref, addr, &mut found, &mut ctid)?;
                            found && ctid >= lo && ctid < hi
                        }
                    }
                } else {
                    false
                };
                if keep {
                    active += 1;
                } else {
                    *mask_word &= !(1u64 << (r & 63));
                }
            }
        }
        finish_mask(bs_ref, n, active, active_out);
        Ok(())
    }
}
pub unsafe fn sift_rs_agg_tid_mask(
    SiftRsAggTidMaskArgs {
        v,
        lo,
        hi,
        tid,
        off,
        n,
        bs,
        active_out,
        err,
    }: SiftRsAggTidMaskArgs,
) -> SiftStatus {
    unsafe { crate::common::status(tid_mask_inner(v, lo, hi, tid, off, n, bs, active_out), err) }
}
