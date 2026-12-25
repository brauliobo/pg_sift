//! Live C-ABI replacement for `src/agg/group/dist_tiered.c` — fused distinct
//! 256-row tile batching (`group_dist_fused_*`).

use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::agg1_exec_ffi::{vec_int_at, vec_is_valid};
use crate::flip5_agg_exec::CSiftAggSlot64;

use super::agg_abi::CSiftAggCall;
use super::group_abi::{CAggFusedGroup, CAggSet, CSiftAggGroup};
use super::group_dist_tiered::{
    avail_dist_budget, ensure_fused_arrays, fused_moved, group_row_takes_c, nan_row,
    row_takes_value, sift_fused_bytes, sift_fused_set_budget, sift_r3_dt_fused_add_batch,
    sift_r3_dt_fused_create, sift_r3_dt_fused_emit_mask_to_dist, sift_r3_dt_fused_flush_to_dist,
    sift_r3_dt_fused_spill_of, sift_r3_dt_fused_spill_put_pfx, sift_r3_fmasks_rows,
};

const FUSED_TILE_LEN: usize = 256;

struct FusedTile {
    gids: [u32; FUSED_TILE_LEN],
    vals: [u64; FUSED_TILE_LEN],
    masks: [u64; FUSED_TILE_LEN],
    sidx: [u16; FUSED_TILE_LEN],
    m: usize,
}

impl FusedTile {
    fn new() -> Self {
        Self {
            gids: [0; FUSED_TILE_LEN],
            vals: [0; FUSED_TILE_LEN],
            masks: [0; FUSED_TILE_LEN],
            sidx: [0; FUSED_TILE_LEN],
            m: 0,
        }
    }
}

#[inline]
unsafe fn row_arm_mask(fg: &CAggFusedGroup, frows: *const u64, r: u16) -> u64 {
    let mut mask = fg.unfiltered_mask;
    if !frows.is_null() {
        // SAFETY: `frows` covers row `r`.
        let mut fm = unsafe { *frows.add(usize::from(r)) } & fg.fclause_mask;
        while fm != 0 {
            let fc = fm.trailing_zeros() as usize;
            mask |= fg.clause_arms[fc];
            fm &= fm - 1;
        }
    }
    mask
}

#[allow(clippy::too_many_arguments)]
unsafe fn fused_try_add_batch(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    n: u32,
    done_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates/budgets `dstate.fused[f]` and adds batch, flushing to spill/dist on full.
    unsafe {
        let ds = &mut (*set).dstate;
        let fd_slot = ds.fused.add(f as usize);
        let fmoved = ds.fused_moved;
        let self_bytes = if !(*fd_slot).is_null() {
            sift_fused_bytes((*fd_slot).cast())
        } else {
            0
        };
        let avail = avail_dist_budget(g, self_bytes);
        if (*fd_slot).is_null() {
            if avail < 4096 {
                *fmoved.add(f as usize) = true;
            } else {
                let st = sift_r3_dt_fused_create((*g).cx, avail, fd_slot, err);
                if !st.is_ok() {
                    return st;
                }
            }
        } else {
            sift_fused_set_budget((*fd_slot).cast(), avail);
        }
        if !fused_moved(set, f) {
            let mut done = 0u32;
            let st = sift_r3_dt_fused_add_batch(*fd_slot, gids, vals, masks, n, &mut done, err);
            if !st.is_ok() {
                return st;
            }
            if done == n {
                *done_out = n;
                return SiftStatus::Ok;
            }
            let st = sift_r3_dt_fused_flush_to_dist(g, set, f, err);
            if !st.is_ok() {
                return st;
            }
            *fmoved.add(f as usize) = true;
            *done_out = done;
            return SiftStatus::Ok;
        }
        *done_out = 0;
    }
    SiftStatus::Ok
}

unsafe fn fused_flush_tile(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    t: &FusedTile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut done = 0u32;
    // SAFETY: adds tile batch to fused table and emits any overflow rows to spill/dist.
    unsafe {
        let st = fused_try_add_batch(
            g,
            set,
            f,
            t.gids.as_ptr(),
            t.vals.as_ptr(),
            t.masks.as_ptr(),
            t.m as u32,
            &mut done,
            err,
        );
        if !st.is_ok() {
            return st;
        }
        if (done as usize) == t.m {
            return SiftStatus::Ok;
        }
        let grouped = (*set).nk > 0;
        for i in (done as usize)..t.m {
            let s = if grouped {
                (*g).slots[usize::from(t.sidx[i])].cast_const()
            } else {
                ptr::null()
            };
            let st = sift_r3_dt_fused_emit_mask_to_dist(g, set, f, s, t.vals[i], t.masks[i], err);
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn fused_tile_push(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    t: &mut FusedTile,
    gid: u32,
    val: u64,
    mask: u64,
    k: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let idx = t.m;
    t.gids[idx] = gid;
    t.vals[idx] = val;
    t.masks[idx] = mask;
    t.sidx[idx] = k;
    t.m += 1;
    if t.m == FUSED_TILE_LEN {
        // SAFETY: flushes full tile.
        let st = unsafe { fused_flush_tile(g, set, f, t, err) };
        t.m = 0;
        return st;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_fused_group_arms`.
///
/// # Safety
/// `g`, `set`, `v`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_fused_group_arms(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    v: *const CSiftVec,
    arms: u64,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: tiles active grouped rows into `dstate.fused[f]` or spills/emits.
    unsafe {
        let st = ensure_fused_arrays(g, set, err);
        if !st.is_ok() {
            return st;
        }
        let fg = &*(*g).fused_plan.add(f as usize);
        let frows = if (*g).filters_active && fg.fclause_mask != 0 {
            sift_r3_fmasks_rows((*g).fmasks.cast())
        } else {
            ptr::null()
        };
        let vref = &*v;
        let mut t = FusedTile::new();

        for k in 0..(n as usize) {
            let r = (*g).sel[k];
            let mask = if frows.is_null() {
                arms
            } else {
                row_arm_mask(fg, frows, r) & arms
            };
            if mask == 0 {
                continue;
            }
            if !vec_is_valid(vref, usize::from(r)) {
                if !vref.nan.is_null()
                    && ((*vref.nan.add(usize::from(r) >> 6) >> (r & 63)) & 1) != 0
                {
                    let mut am = mask;
                    while am != 0 {
                        let bit = am.trailing_zeros() as usize;
                        let agg_j = fg.aggs[bit] as usize;
                        nan_row(g, set, k, agg_j);
                        am &= am - 1;
                    }
                }
                continue;
            }
            let val = vec_int_at(vref, usize::from(r)) as u64;
            let s = (*g).slots[k];
            let st =
                fused_emit_or_push(g, set, f, &mut t, s, (*s).ext_idx, val, mask, k as u16, err);
            if !st.is_ok() {
                return st;
            }
        }
        fused_finish_tile(g, set, f, &t, err)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn fused_emit_or_push(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    t: &mut FusedTile,
    slot: *const CSiftAggSlot64,
    ext_idx: u32,
    val: u64,
    mask: u64,
    row_tag: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `g`, `set`, `slot` (when grouped), `err` are valid.
    unsafe {
        if fused_moved(set, f) {
            sift_r3_dt_fused_emit_mask_to_dist(g, set, f, slot, val, mask, err)
        } else {
            fused_tile_push(g, set, f, t, ext_idx, val, mask, row_tag, err)
        }
    }
}

unsafe fn multi_vec_row_mask_val(
    g: *mut CSiftAggGroup,
    fg: &CAggFusedGroup,
    aggs: *const CSiftAggCall,
    argvec: *const *mut CSiftVec,
    narms: usize,
    r: u16,
) -> (u64, u64) {
    let mut mask = 0u64;
    let mut val = 0u64;
    // SAFETY: `fg`, `aggs`, `argvec` cover `narms`.
    unsafe {
        for a in 0..narms {
            let j = fg.aggs[a] as usize;
            let v = &**argvec.add(j);
            if !group_row_takes_c(g, aggs.add(j), r) || !vec_is_valid(v, usize::from(r)) {
                continue;
            }
            if mask == 0 {
                val = vec_int_at(v, usize::from(r)) as u64;
            }
            mask |= 1u64 << a;
        }
    }
    (mask, val)
}

unsafe fn fused_finish_tile(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    t: &FusedTile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if t.m > 0 {
        // SAFETY: flushes accumulated fused tile into `dstate`.
        unsafe { fused_flush_tile(g, set, f, t, err) }
    } else {
        SiftStatus::Ok
    }
}

unsafe fn fused_prepare_multi(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    fg: &CAggFusedGroup,
    err: *mut SiftErrBuf,
) -> Result<(*const CSiftAggCall, usize), SiftStatus> {
    // SAFETY: ensures fused arrays and reads aggregate call table & arm count.
    unsafe {
        let st = ensure_fused_arrays(g, set, err);
        if !st.is_ok() {
            return Err(st);
        }
        Ok(((*(*g).spec).agg, fg.narms as usize))
    }
}

/// Rust entrypoint for `group_dist_fused_plain_arms`.
///
/// # Safety
/// `g`, `set`, `v`, `bs`, `err` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_dist_fused_plain_arms(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    v: *const CSiftVec,
    arms: u64,
    bs: *const CSiftBatchSel,
    frows: *const u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: tiles active ungrouped rows into `dstate.fused[f]` or spills/emits.
    unsafe {
        let st = ensure_fused_arrays(g, set, err);
        if !st.is_ok() {
            return st;
        }
        let fg = &*(*g).fused_plan.add(f as usize);
        let vref = &*v;
        let bs_ref = &*bs;
        let mut t = FusedTile::new();
        let st = super::group_dist_ops::for_each_mask_bit(
            bs_ref.mask.as_ptr(),
            usize::from(bs_ref.n_raw),
            |ru| {
                let r = ru as u16;
                let mask = if frows.is_null() {
                    arms
                } else {
                    row_arm_mask(fg, frows, r) & arms
                };
                if mask == 0 || !vec_is_valid(vref, ru) {
                    return SiftStatus::Ok;
                }
                let val = vec_int_at(vref, ru) as u64;
                fused_emit_or_push(g, set, f, &mut t, ptr::null(), 0, val, mask, r, err)
            },
        );
        if !st.is_ok() {
            return st;
        }
        if t.m > 0 {
            return fused_flush_tile(g, set, f, &t, err);
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_fused_group`.
///
/// # Safety
/// `g`, `set`, `argvec`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_fused_group(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: dispatches multi-vector or single-vector grouped fused distinct.
    unsafe {
        let fg = &*(*g).fused_plan.add(f as usize);
        if fg.multi_vec {
            let (aggs, narms) = match fused_prepare_multi(g, set, fg, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let mut t = FusedTile::new();
            for k in 0..(n as usize) {
                let r = (*g).sel[k];
                let (mask, val) = multi_vec_row_mask_val(g, fg, aggs, argvec, narms, r);
                if mask == 0 {
                    continue;
                }
                let s = (*g).slots[k];
                let st = fused_emit_or_push(
                    g,
                    set,
                    f,
                    &mut t,
                    s,
                    (*s).ext_idx,
                    val,
                    mask,
                    k as u16,
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            }
            return fused_finish_tile(g, set, f, &t, err);
        }
        let agg0 = fg.aggs[0] as usize;
        let arms = if (*g).filters_active && fg.fclause_mask != 0 {
            u64::MAX
        } else {
            fg.unfiltered_mask
        };
        sift_rs_group_dist_fused_group_arms(g, set, f, *argvec.add(agg0), arms, n, err)
    }
}

/// Rust entrypoint for `group_dist_fused_plain`.
///
/// # Safety
/// `g`, `set`, `bs`, `argvec`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_fused_plain(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: dispatches multi-vector or single-vector plain fused distinct.
    unsafe {
        let fg = &*(*g).fused_plan.add(f as usize);
        if fg.multi_vec {
            let (aggs, narms) = match fused_prepare_multi(g, set, fg, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            let bs_ref = &*bs;
            let mut t = FusedTile::new();
            let st = super::group_dist_ops::for_each_mask_bit(
                bs_ref.mask.as_ptr(),
                usize::from(bs_ref.n_raw),
                |ru| {
                    let r = ru as u16;
                    let (mask, val) = multi_vec_row_mask_val(g, fg, aggs, argvec, narms, r);
                    if mask == 0 {
                        return SiftStatus::Ok;
                    }
                    fused_emit_or_push(g, set, f, &mut t, ptr::null(), 0, val, mask, r, err)
                },
            );
            if !st.is_ok() {
                return st;
            }
            return fused_finish_tile(g, set, f, &t, err);
        }
        let frows = if (*g).nfilters > 0 && fg.fclause_mask != 0 {
            sift_r3_fmasks_rows((*g).fmasks.cast())
        } else {
            ptr::null()
        };
        let agg0 = fg.aggs[0] as usize;
        let arms = if !frows.is_null() {
            u64::MAX
        } else {
            fg.unfiltered_mask
        };
        sift_rs_group_dist_fused_plain_arms(g, set, f, *argvec.add(agg0), arms, bs, frows, err)
    }
}

/// Rust entrypoint for `group_dist_fused_single`.
///
/// # Safety
/// `g`, `set`, `argvec`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_fused_single(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: routes a single distinct aggregate into its fused group slot.
    unsafe {
        let slot = *(*g).dslot.add(j as usize) as usize;
        let f = *(*g).dfused.add(slot);
        let arm_bit = 1u64 << (*(*g).dfused_arm.add(slot) as u32);
        let a = (*(*g).spec).agg.add(j as usize);
        let v = &**argvec.add(j as usize);
        let st = ensure_fused_arrays(g, set, err);
        if !st.is_ok() {
            return st;
        }
        let mut t = FusedTile::new();
        for k in 0..(n as usize) {
            let r = (*g).sel[k];
            if !row_takes_value(g, set, a, v, k, j as usize) {
                continue;
            }
            let s = (*g).slots[k];
            let st = fused_emit_or_push(
                g,
                set,
                f,
                &mut t,
                s,
                (*s).ext_idx,
                vec_int_at(v, usize::from(r)) as u64,
                arm_bit,
                k as u16,
                err,
            );
            if !st.is_ok() {
                return st;
            }
        }
        fused_finish_tile(g, set, f, &t, err)
    }
}

/// Rust entrypoint for `group_dist_fused_merge_batch`.
///
/// # Safety
/// `g`, `set`, `gids`, `vals`, `masks`, `prefix_buf`, `offs`, `plens`, `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_dist_fused_merge_batch(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    prefix_buf: *const u8,
    offs: *const u32,
    plens: *const u32,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: merges parallel fused distinct batch into shared fused table or spill.
    unsafe {
        let st = ensure_fused_arrays(g, set, err);
        if !st.is_ok() {
            return st;
        }
        let mut done = 0u32;
        if !fused_moved(set, f) {
            let st = fused_try_add_batch(g, set, f, gids, vals, masks, n, &mut done, err);
            if !st.is_ok() {
                return st;
            }
            if done == n {
                return SiftStatus::Ok;
            }
        }
        if done < n {
            let avail = avail_dist_budget(g, 0);
            let mut fs = ptr::null_mut();
            let st = sift_r3_dt_fused_spill_of(g, set, f, avail, &mut fs, err);
            if !st.is_ok() {
                return st;
            }
            let grouped = (*set).nk > 0;
            for i in (done as usize)..(n as usize) {
                let (pfx, plen) = if grouped {
                    (prefix_buf.add(*offs.add(i) as usize), *plens.add(i))
                } else {
                    (ptr::null(), 0)
                };
                let st = sift_r3_dt_fused_spill_put_pfx(
                    g,
                    set,
                    fs,
                    pfx,
                    plen,
                    *vals.add(i),
                    *masks.add(i),
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            }
        }
    }
    SiftStatus::Ok
}
