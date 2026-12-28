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
        (*v).vm_trusted = trusted;
        (*v).vm_arg = arg;
    }
}
unsafe fn row_visible(
    v: &mut CSiftAggVet,
    addr: u64,
    vis_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let blk = (addr >> 16) as u32;
    if blk != v.vm_blk {
        v.vm_blk = blk;
        let mut vis = false;
        crate::try_status!(unsafe { sift_r3_vet_vm_all_visible(v, blk, &mut vis, err) });
        v.vm_visible = vis;
    }
    *vis_out = v.vm_visible;
    SiftStatus::Ok
}
struct CollectDirtyArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    v: &'a0 mut CSiftAggVet,
    tid: *const u64,
    off: usize,
    words: usize,
    bs: &'a1 CSiftBatchSel,
    vm: bool,
    dirty: &'a2 mut [VetRow; VEC_LEN],
    ndirty_out: &'a3 mut usize,
    vm_used: &'a4 mut bool,
    err: *mut SiftErrBuf,
}
unsafe fn collect_dirty(
    CollectDirtyArgs {
        v,
        tid,
        off,
        words,
        bs,
        vm,
        dirty,
        ndirty_out,
        vm_used,
        err,
    }: CollectDirtyArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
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
                    crate::try_status!(row_visible(v, addr, &mut skip, err));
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
        SiftStatus::Ok
    }
}
unsafe fn prefetch_to(
    heap: *mut HostRel,
    dirty: &[VetRow],
    mut pf: usize,
    mut nblocks: i32,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    while pf < dirty.len() && nblocks > 0 {
        if pf == 0 || dirty[pf].blk != dirty[pf - 1].blk {
            let st = unsafe { sift_r3_vet_prefetch_block(heap, dirty[pf].blk, err) };
            st.into_result()?;
            nblocks -= 1;
        }
        pf += 1;
    }
    Ok(pf)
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
            crate::try_status!(collect_dirty(CollectDirtyArgs {
                v: v_ref,
                tid,
                off: off as usize,
                words,
                bs: bs_ref,
                vm: is_mvcc,
                dirty: &mut dirty,
                ndirty_out: &mut ndirty,
                vm_used: &mut vm_used,
                err
            }));
        }
        if vm_used && let Some(trust_fn) = v_ref.vm_trusted {
            let mut trusted = false;
            crate::try_status!(sift_r3_vet_vm_trusted(
                trust_fn,
                v_ref.vm_arg.cast(),
                &mut trusted,
                err
            ));
            if !trusted {
                fenced = true;
                crate::try_status!(collect_dirty(CollectDirtyArgs {
                    v: v_ref,
                    tid,
                    off: off as usize,
                    words,
                    bs: bs_ref,
                    vm: false,
                    dirty: &mut dirty,
                    ndirty_out: &mut ndirty,
                    vm_used: &mut vm_used,
                    err
                }));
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
                match prefetch_to(v_ref.heap, slice, 0, dist, err) {
                    Ok(next_pf) => pf = next_pf,
                    Err(st) => return st,
                }
            }
        }
        let (mut dead, mut blocks) = (0u16, 0u16);
        for i in 0..slice.len() {
            let r = slice[i];
            if i == 0 || r.blk != slice[i - 1].blk {
                blocks += 1;
                if dist > 0 && i > 0 {
                    match prefetch_to(v_ref.heap, slice, pf, 1, err) {
                        Ok(next_pf) => pf = next_pf,
                        Err(st) => return st,
                    }
                }
            }
            let mut found = false;
            crate::try_status!(sift_r3_vet_fetch_blkoff(
                v_ref, r.blk, r.off, &mut found, err
            ));
            if !found {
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
        bs_ref.n_raw = n as u16;
        bs_ref.n_active = active;
        bs_ref.all_active = active == n as u16;
        bs_ref.has_sel = false;
        *active_out = active;
        SiftStatus::Ok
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
    unsafe {
        let (v_ref, bs_ref) = (&mut *v, &mut *bs);
        let n_usize = n.max(0) as usize;
        let words = n_usize.div_ceil(64);
        let mut active = 0u16;
        for w in 0..words {
            let mut bits = bs_ref.mask[w];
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
                            let st =
                                sift_r3_vet_fetch_ctid(v_ref, addr, &mut found, &mut ctid, err);
                            sift_pg_base::try_status!(st);
                            found && ctid >= lo && ctid < hi
                        }
                    }
                } else {
                    false
                };
                if keep {
                    active += 1;
                } else {
                    bs_ref.mask[w] &= !(1u64 << (r & 63));
                }
            }
        }
        bs_ref.n_raw = n as u16;
        bs_ref.n_active = active;
        bs_ref.all_active = active == n as u16;
        bs_ref.has_sel = false;
        *active_out = active;
        SiftStatus::Ok
    }
}
