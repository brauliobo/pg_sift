use crate::abi::spec::CSiftAggCall;
use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel};
use crate::common::{vec_int_at, vec_is_valid};
use crate::group::abi::{CAggFusedGroup, CAggSet, CSiftAggGroup};
use crate::group::dist_tiered::{
    avail_dist_budget, ensure_fused_arrays, fused_moved, group_row_takes_c, nan_row,
    row_takes_value, sift_fused_bytes, sift_fused_set_budget, sift_r3_dt_fused_emit_mask_to_dist,
    sift_r3_fmasks_rows,
};
use crate::shared::exec_abi_vec::CSiftVec;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
const FUSED_TILE_LEN: usize = 256;
struct FusedTile {
    gids: [core::mem::MaybeUninit<u32>; FUSED_TILE_LEN],
    vals: [core::mem::MaybeUninit<u64>; FUSED_TILE_LEN],
    masks: [core::mem::MaybeUninit<u64>; FUSED_TILE_LEN],
    sidx: [core::mem::MaybeUninit<u16>; FUSED_TILE_LEN],
    m: usize,
}
impl FusedTile {
    #[inline]
    fn new() -> Self {
        Self {
            gids: [core::mem::MaybeUninit::uninit(); FUSED_TILE_LEN],
            vals: [core::mem::MaybeUninit::uninit(); FUSED_TILE_LEN],
            masks: [core::mem::MaybeUninit::uninit(); FUSED_TILE_LEN],
            sidx: [core::mem::MaybeUninit::uninit(); FUSED_TILE_LEN],
            m: 0,
        }
    }
}
#[inline]
unsafe fn row_arm_mask(fg: &CAggFusedGroup, frows: *const u64, r: u16) -> u64 {
    let mut mask = fg.unfiltered_mask;
    if !frows.is_null() {
        let mut fm = unsafe { *frows.add(usize::from(r)) } & fg.fclause_mask;
        while fm != 0 {
            let fc = fm.trailing_zeros() as usize;
            mask |= fg.clause_arms[fc];
            fm &= fm - 1;
        }
    }
    mask
}
unsafe fn fused_try_add_batch(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    n: u32,
    done_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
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
                crate::leaf::dist_tiered::dt_fused_create((*g).cx, avail, fd_slot)?;
            }
        } else {
            sift_fused_set_budget((*fd_slot).cast(), avail);
        }
        if !fused_moved(set, f) {
            let mut done = 0u32;
            crate::leaf::dist_tiered::dt_fused_add_batch(
                *fd_slot, gids, vals, masks, n, &mut done,
            )?;
            if done == n {
                *done_out = n;
                return Ok(());
            }
            crate::leaf::dist_tiered::dt_fused_flush_to_dist(g, set, f)?;
            *fmoved.add(f as usize) = true;
            *done_out = done;
            return Ok(());
        }
        *done_out = 0;
    }
    Ok(())
}
unsafe fn fused_flush_tile(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    t: &FusedTile,
) -> Result<(), sift_host::SiftError> {
    let mut done = 0u32;
    unsafe {
        (fused_try_add_batch(
            g,
            set,
            f,
            t.gids.as_ptr().cast::<u32>(),
            t.vals.as_ptr().cast::<u64>(),
            t.masks.as_ptr().cast::<u64>(),
            t.m as u32,
            &mut done,
        ))?;
        if (done as usize) == t.m {
            return Ok(());
        }
        let grouped = (*set).nk > 0;
        for i in (done as usize)..t.m {
            let s = if grouped {
                (*g).slots[usize::from(t.sidx[i].assume_init())].cast_const()
            } else {
                ptr::null()
            };
            (sift_r3_dt_fused_emit_mask_to_dist(
                g,
                set,
                f,
                s,
                t.vals[i].assume_init(),
                t.masks[i].assume_init(),
            ))?;
        }
    }
    Ok(())
}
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
    t.gids[idx].write(gid);
    t.vals[idx].write(val);
    t.masks[idx].write(mask);
    t.sidx[idx].write(k);
    t.m += 1;
    if t.m == FUSED_TILE_LEN {
        let st = unsafe { crate::common::status(fused_flush_tile(g, set, f, t), err) };
        t.m = 0;
        return st;
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_group_dist_fused_direct_slice(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    slots: *const *mut CSiftAggSlot64,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if n == 0 {
        return SiftStatus::Ok;
    }
    unsafe {
        crate::try_status!(crate::common::status(ensure_fused_arrays(g, set), err));
        let mut done = 0u32;
        crate::try_status!(crate::common::status(
            fused_try_add_batch(g, set, f, gids, vals, masks, n, &mut done),
            err,
        ));
        if done == n {
            return SiftStatus::Ok;
        }
        let grouped = (*set).nk > 0;
        for i in (done as usize)..(n as usize) {
            let s = if grouped {
                (*slots.add(i)).cast_const()
            } else {
                ptr::null()
            };
            crate::try_status!(crate::common::status(
                sift_r3_dt_fused_emit_mask_to_dist(g, set, f, s, *vals.add(i), *masks.add(i)),
                err,
            ));
        }
        SiftStatus::Ok
    }
}

pub unsafe fn sift_rs_group_dist_fused_group_arms(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    v: *const CSiftVec,
    arms: u64,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(crate::common::status(ensure_fused_arrays(g, set), err));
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
            crate::try_status!(fused_emit_or_push(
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
            ));
        }
        crate::common::status(fused_finish_tile(g, set, f, &t), err)
    }
}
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
    unsafe {
        if fused_moved(set, f) {
            crate::common::status(
                sift_r3_dt_fused_emit_mask_to_dist(g, set, f, slot, val, mask),
                err,
            )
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
    let (mut mask, mut val) = (0u64, 0u64);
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
) -> Result<(), sift_host::SiftError> {
    if t.m > 0 {
        unsafe { fused_flush_tile(g, set, f, t) }
    } else {
        Ok(())
    }
}
unsafe fn fused_prepare_multi(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    fg: &CAggFusedGroup,
    err: &mut SiftErrBuf,
) -> Result<(*const CSiftAggCall, usize), SiftStatus> {
    unsafe {
        let st = crate::common::status(ensure_fused_arrays(g, set), err);
        st.into_result()?;
        Ok(((*(*g).spec).agg, fg.narms as usize))
    }
}
pub unsafe fn sift_rs_group_dist_fused_plain_arms(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    v: *const CSiftVec,
    arms: u64,
    bs: *const CSiftBatchSel,
    frows: *const u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        (ensure_fused_arrays(g, set))?;
        let fg = &*(*g).fused_plan.add(f as usize);
        let (vref, bs_ref) = (&*v, &*bs);
        let mut t = FusedTile::new();
        crate::guard::call_host(|__eb| {
            crate::group::dist_ops::for_each_mask_bit(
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
                    fused_emit_or_push(g, set, f, &mut t, ptr::null(), 0, val, mask, r, __eb)
                },
            )
        })?;
        if t.m > 0 {
            return fused_flush_tile(g, set, f, &t);
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_group_dist_fused_group(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fg = &*(*g).fused_plan.add(f as usize);
        if fg.multi_vec {
            let (aggs, narms) =
                sift_pg_base::try_status!(value, fused_prepare_multi(g, set, fg, err));
            let mut t = FusedTile::new();
            for k in 0..(n as usize) {
                let r = (*g).sel[k];
                let (mask, val) = multi_vec_row_mask_val(g, fg, aggs, argvec, narms, r);
                if mask == 0 {
                    continue;
                }
                let s = (*g).slots[k];
                crate::try_status!(fused_emit_or_push(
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
                ));
            }
            return crate::common::status(fused_finish_tile(g, set, f, &t), err);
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
pub unsafe fn sift_rs_group_dist_fused_plain(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fg = &*(*g).fused_plan.add(f as usize);
        if fg.multi_vec {
            let (aggs, narms) =
                sift_pg_base::try_status!(value, fused_prepare_multi(g, set, fg, err));
            let bs_ref = &*bs;
            let mut t = FusedTile::new();
            crate::try_status!(crate::group::dist_ops::for_each_mask_bit(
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
            ));
            return crate::common::status(fused_finish_tile(g, set, f, &t), err);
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
        crate::common::status(
            sift_rs_group_dist_fused_plain_arms(g, set, f, *argvec.add(agg0), arms, bs, frows),
            err,
        )
    }
}
pub unsafe fn sift_rs_group_dist_fused_single(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let slot = *(*g).dslot.add(j as usize) as usize;
        let f = *(*g).dfused.add(slot);
        let arm_bit = 1u64 << (*(*g).dfused_arm.add(slot) as u32);
        let a = (*(*g).spec).agg.add(j as usize);
        let v = &**argvec.add(j as usize);
        crate::try_status!(crate::common::status(ensure_fused_arrays(g, set), err));
        let mut t = FusedTile::new();
        for k in 0..(n as usize) {
            let r = (*g).sel[k];
            if !row_takes_value(g, set, a, v, k, j as usize) {
                continue;
            }
            let s = (*g).slots[k];
            crate::try_status!(fused_emit_or_push(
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
            ));
        }
        crate::common::status(fused_finish_tile(g, set, f, &t), err)
    }
}
pub(crate) unsafe fn group_dist_fused_merge_batch(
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::group::dist_tiered::try_ensure_fused_arrays(g, set)?;
        let mut done = 0u32;
        if !fused_moved(set, f) {
            fused_try_add_batch(g, set, f, gids, vals, masks, n, &mut done)?;
            if done == n {
                return Ok(());
            }
        }
        if done < n {
            let avail = avail_dist_budget(g, 0);
            let mut fs = ptr::null_mut();
            crate::leaf::dist_tiered::dt_fused_spill_of(g, set, f, avail, &mut fs)?;
            let grouped = (*set).nk > 0;
            for i in (done as usize)..(n as usize) {
                let (pfx, plen) = if grouped {
                    (prefix_buf.add(*offs.add(i) as usize), *plens.add(i))
                } else {
                    (ptr::null(), 0)
                };
                crate::leaf::dist_tiered::dt_fused_spill_put_pfx(
                    g,
                    set,
                    fs,
                    pfx,
                    plen,
                    *vals.add(i),
                    *masks.add(i),
                )?;
            }
        }
    }
    Ok(())
}
