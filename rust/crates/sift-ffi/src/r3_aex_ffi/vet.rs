//! Live C-ABI replacement for `src/agg/vet.c` (241 LOC).
//!
//! Heap visibility vetting and `ctid` range masking over `SiftBatchSel`.
//! PostgreSQL VM / PrefetchBuffer / `table_index_fetch_tuple` calls go through
//! `SIFT_HOST_TRY` C trampolines in `r3_aex_shells.c`.

use core::ffi::c_void;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_LEN;

use crate::agg_exec_f2_ffi::CSiftBatchSel;

use super::agg_abi::CSiftAggScanStats;

const SIFT_VET_NONE: u32 = 0;
const SIFT_VET_FENCE: u32 = 3;
const VET_PREFETCH_DIST: i32 = 16;

/// C-ABI mirror of `SiftAggVet` (`src/agg/vet.h`, size 80).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggVet {
    pub heap: *mut c_void,
    pub snap: *mut c_void,
    pub fetch: *mut c_void,
    pub slot: *mut c_void,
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

use super::leaf::{
    sift_r3_vet_fetch_blkoff, sift_r3_vet_fetch_ctid, sift_r3_vet_is_mvcc,
    sift_r3_vet_prefetch_block, sift_r3_vet_prefetch_dist, sift_r3_vet_vm_all_visible,
    sift_r3_vet_vm_trusted,
};

/// Registers the visibility-map trust fence callback on `v`.
///
/// # Safety
/// `v` must point to a valid `CSiftAggVet`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_vet_fence(
    v: *mut CSiftAggVet,
    trusted: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    arg: *mut c_void,
) {
    // SAFETY: `v` is a valid writable `CSiftAggVet`.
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
        // SAFETY: trampoline wraps `VM_ALL_VISIBLE` in `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_vet_vm_all_visible(v, blk, &mut vis, err) };
        if !st.is_ok() {
            return st;
        }
        v.vm_visible = vis;
    }
    *vis_out = v.vm_visible;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ndirty = 0usize;
    for w in 0..words {
        let mut bits = bs.mask[w];
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + tz;
            // SAFETY: `tid` covers `off + r`.
            let addr = unsafe { *tid.add(off + r) };
            let mut skip = false;
            if vm {
                // SAFETY: `v` and `err` are valid.
                let st = unsafe { row_visible(v, addr, &mut skip, err) };
                if !st.is_ok() {
                    return st;
                }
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

unsafe fn prefetch_to(
    heap: *mut c_void,
    dirty: &[VetRow],
    mut pf: usize,
    mut nblocks: i32,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    while pf < dirty.len() && nblocks > 0 {
        if pf == 0 || dirty[pf].blk != dirty[pf - 1].blk {
            // SAFETY: trampoline wraps `PrefetchBuffer` in `SIFT_HOST_TRY`.
            let st = unsafe { sift_r3_vet_prefetch_block(heap, dirty[pf].blk, err) };
            if !st.is_ok() {
                return Err(st);
            }
            nblocks -= 1;
        }
        pf += 1;
    }
    Ok(pf)
}

/// Rust entrypoint for `sift_agg_vet_mask`.
///
/// # Safety
/// `v`, `tid`, `bs`, `active_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_vet_mask(
    v: *mut CSiftAggVet,
    tid: *const u64,
    off: i32,
    why: u32,
    n: i32,
    bs: *mut CSiftBatchSel,
    active_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `v` and `bs` are valid pointers.
    let (v_ref, bs_ref) = unsafe { (&mut *v, &mut *bs) };
    let n_usize = n.max(0) as usize;
    let words = n_usize.div_ceil(64);
    let mut dirty = [VetRow {
        blk: 0,
        off: 0,
        row: 0,
    }; VEC_LEN];
    let mut active: u16 = 0;
    for w in 0..words {
        active += bs_ref.mask[w].count_ones() as u16;
    }
    v_ref.vm_blk = INVALID_BLOCK_NUMBER;
    let mut ndirty = 0usize;
    let mut vm_used = false;
    let mut fenced = false;

    if why != SIFT_VET_NONE {
        // SAFETY: `v_ref.snap` is a valid PG snapshot.
        let is_mvcc = unsafe { sift_r3_vet_is_mvcc(v_ref.snap) };
        // SAFETY: `tid` covers `off..off+n`.
        let st = unsafe {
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
                err,
            )
        };
        if !st.is_ok() {
            return st;
        }
    }
    if vm_used && let Some(trust_fn) = v_ref.vm_trusted {
        let mut trusted = false;
        // SAFETY: trampoline wraps `trust_fn` in `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_vet_vm_trusted(trust_fn, v_ref.vm_arg, &mut trusted, err) };
        if !st.is_ok() {
            return st;
        }
        if !trusted {
            fenced = true;
            // SAFETY: re-collect every active row without VM pruning.
            let st = unsafe {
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
                    err,
                )
            };
            if !st.is_ok() {
                return st;
            }
        }
    }

    let slice = &mut dirty[..ndirty];
    let mut dist = 0i32;
    let mut pf = 0usize;
    if slice.len() > 1 {
        slice.sort_unstable_by_key(|r| r.blk);
        if slice[0].blk != slice[slice.len() - 1].blk {
            // SAFETY: `v_ref.heap` is a valid PG relation.
            dist = unsafe { sift_r3_vet_prefetch_dist(v_ref.heap, VET_PREFETCH_DIST) };
        }
        if dist > 0 {
            // SAFETY: `v_ref.heap` is valid.
            match unsafe { prefetch_to(v_ref.heap, slice, 0, dist, err) } {
                Ok(next_pf) => pf = next_pf,
                Err(st) => return st,
            }
        }
    }

    let mut dead: u16 = 0;
    let mut blocks: u16 = 0;
    for i in 0..slice.len() {
        let r = slice[i];
        if i == 0 || r.blk != slice[i - 1].blk {
            blocks += 1;
            if dist > 0 && i > 0 {
                // SAFETY: `v_ref.heap` is valid.
                match unsafe { prefetch_to(v_ref.heap, slice, pf, 1, err) } {
                    Ok(next_pf) => pf = next_pf,
                    Err(st) => return st,
                }
            }
        }
        let mut found = false;
        // SAFETY: trampoline wraps `table_index_fetch_tuple` in `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_vet_fetch_blkoff(v_ref, r.blk, r.off, &mut found, err) };
        if !st.is_ok() {
            return st;
        }
        if !found {
            let row = usize::from(r.row);
            bs_ref.mask[row >> 6] &= !(1u64 << (row & 63));
            dead += 1;
        }
    }

    if ndirty > 0 && !v_ref.stats.is_null() {
        let why_idx = if fenced { SIFT_VET_FENCE } else { why } as usize;
        // SAFETY: `v_ref.stats` points to a valid `SiftAggScanStats`.
        let st = unsafe { &mut *v_ref.stats };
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
    // SAFETY: `active_out` is valid.
    unsafe { *active_out = active };
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_tid_mask`.
///
/// # Safety
/// `v`, `tid`, `bs`, `active_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_tid_mask(
    v: *mut CSiftAggVet,
    lo: u64,
    hi: u64,
    tid: *const u64,
    off: i32,
    n: i32,
    bs: *mut CSiftBatchSel,
    active_out: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `v` and `bs` are valid.
    let (v_ref, bs_ref) = unsafe { (&mut *v, &mut *bs) };
    let n_usize = n.max(0) as usize;
    let words = n_usize.div_ceil(64);
    let mut active: u16 = 0;

    for w in 0..words {
        let mut bits = bs_ref.mask[w];
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let r = w * 64 + tz;
            let keep = if lo < hi {
                // SAFETY: `tid` covers `off + r`.
                let addr = unsafe { *tid.add(off as usize + r) };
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
                        let mut found = false;
                        let mut ctid = 0u64;
                        // SAFETY: trampoline wraps `sift_agg_vet_fetch` in `SIFT_HOST_TRY`.
                        let st = unsafe {
                            sift_r3_vet_fetch_ctid(v_ref, addr, &mut found, &mut ctid, err)
                        };
                        if !st.is_ok() {
                            return st;
                        }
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
    // SAFETY: `active_out` is valid.
    unsafe { *active_out = active };
    SiftStatus::Ok
}
