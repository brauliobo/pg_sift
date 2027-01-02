use crate::abi::vec::{CSiftAggSlot64, CSiftBatchSel};
use crate::common::{vec_int_at, vec_is_valid};
use crate::group::abi::{CAggFusedGroup, CSiftAggGroup};
use crate::group::dist_tiered::{
    avail_dist_budget, ensure_fused_arrays, fused_moved, group_row_takes, nan_row, row_takes_value, sift_fused_bytes,
    sift_fused_set_budget, sift_r3_dt_fused_emit_mask_to_dist,
};
use crate::hash::fused::FUSED_TILE as FUSED_TILE_LEN;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group::SetIndex;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
struct FusedTile {
    gids: [u32; FUSED_TILE_LEN],
    vals: [u64; FUSED_TILE_LEN],
    masks: [u64; FUSED_TILE_LEN],
    sidx: [u16; FUSED_TILE_LEN],
    m: usize,
}
impl FusedTile {
    #[inline]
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
fn row_arm_mask(fg: &CAggFusedGroup, frows: Option<&[u64]>, r: u16) -> u64 {
    let mut mask = fg.unfiltered_mask;
    if let Some(frows) = frows {
        let mut fm = frows[usize::from(r)] & fg.fclause_mask;
        while fm != 0 {
            let fc = fm.trailing_zeros() as usize;
            mask |= fg.clause_arms[fc];
            fm &= fm - 1;
        }
    }
    mask
}
crate::pg_safe_fns! {
    fused_try_add_batch(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    gids: &[u32],
    vals: &[u64],
    masks: &[u64],
) -> Result<u32, sift_host::SiftError> => {
    let n = gids.len() as u32;
    if vals.len() != gids.len() || masks.len() != gids.len() {
        return Err(sift_host::SiftError::invariant("inconsistent fused aggregate batch lengths"));
    }
    let set = g.set_ptr(set_index.ordinal() as usize);
    {
        if fused_moved(set_index.get(g), f) {
            return Ok(0);
        }
        let nf = g.nfused().max(0) as usize;
        let ds = &(*set).dstate;
        let fd_slot = &raw mut opt_slice_mut(ds.fused, nf)[f as usize];
        let moved = &raw mut opt_slice_mut(ds.fused_moved, nf)[f as usize];
        let self_bytes = sift_fused_bytes((*fd_slot).cast::<crate::hash::fused::CSiftFusedDistinct>().as_ref());
        let avail = avail_dist_budget(g, self_bytes);
        if (*fd_slot).is_null() {
            if avail < 4096 {
                *moved = true;
                return Ok(0);
            }
            *fd_slot = crate::leaf::dist_tiered::dt_fused_create(&*(*g).cx, avail)?.as_ptr().cast();
        } else {
            sift_fused_set_budget((*fd_slot).cast::<crate::hash::fused::CSiftFusedDistinct>().as_mut(), avail);
        }
        let done = crate::leaf::direct::try_pg(|| {
            crate::hash::fused::sift_fused_add_batch((*fd_slot).cast(), gids.as_ptr(), vals.as_ptr(), masks.as_ptr(), n)
        })?;
        if done != n {
            crate::leaf::dist_tiered::dt_fused_flush_to_dist(g, set_index, f)?;
            *moved = true;
        }
        Ok(done)
    }
};
    fused_flush_tile(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    t: &FusedTile,
) -> Result<(), sift_host::SiftError> => {
    let set = g.set_ptr(set_index.ordinal() as usize);
    {
        let done = fused_try_add_batch(g, set_index, f, &t.gids[..t.m], &t.vals[..t.m], &t.masks[..t.m])?;
        if (done as usize) == t.m {
            return Ok(());
        }
        let grouped = (*set).nk > 0;
        for i in (done as usize)..t.m {
            let s = grouped.then(|| &*g.slots[usize::from(t.sidx[i])]);
            sift_r3_dt_fused_emit_mask_to_dist(g, set_index, f, s, t.vals[i], t.masks[i])?;
        }
    }
    Ok(())
};
}
fn fused_tile_push(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    t: &mut FusedTile,
    gid: u32,
    val: u64,
    mask: u64,
    k: u16,
) -> Result<(), sift_host::SiftError> {
    let idx = t.m;
    t.gids[idx] = gid;
    t.vals[idx] = val;
    t.masks[idx] = mask;
    t.sidx[idx] = k;
    t.m += 1;
    if t.m == FUSED_TILE_LEN {
        let res = fused_flush_tile(g, set_index, f, t);
        t.m = 0;
        return res;
    }
    Ok(())
}
pub unsafe fn sift_rs_group_dist_fused_direct_slice(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    gids: &[u32],
    vals: &[u64],
    masks: &[u64],
    slots: &[*mut CSiftAggSlot64],
) -> Result<(), sift_host::SiftError> {
    if gids.is_empty() {
        return Ok(());
    }
    unsafe {
        ensure_fused_arrays(g, set_index)?;
        let done = fused_try_add_batch(g, set_index, f, gids, vals, masks)? as usize;
        let grouped = set_index.get(g).nk > 0;
        for i in done..gids.len() {
            let s = grouped.then(|| &*slots[i]);
            sift_r3_dt_fused_emit_mask_to_dist(g, set_index, f, s, vals[i], masks[i])?;
        }
        Ok(())
    }
}

crate::pg_safe_fns! {
    pub sift_rs_group_dist_fused_group_arms(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    vref: &CSiftVec,
    arms: u64,
    n: u16,
) -> Result<(), sift_host::SiftError> => {
        ensure_fused_arrays(g, set_index)?;
        g.with_fused_group(f, |g, fg| {
            let frows = if g.filters_active && fg.fclause_mask != 0 { Some((*g.fmasks).rows()) } else { None };
            let mut t = FusedTile::new();
            for k in 0..(n as usize) {
                let r = g.sel[k];
                let mask = if frows.is_none() { arms } else { row_arm_mask(fg, frows, r) & arms };
                if mask == 0 {
                    continue;
                }
                if !vec_is_valid(vref, usize::from(r)) {
                    if !vref.nan_ptr().is_null() && ((*vref.nan_ptr().add(usize::from(r) >> 6) >> (r & 63)) & 1) != 0 {
                        let mut am = mask;
                        while am != 0 {
                            let bit = am.trailing_zeros() as usize;
                            nan_row(g, set_index, k, fg.aggs[bit] as usize);
                            am &= am - 1;
                        }
                    }
                    continue;
                }
                let val = vec_int_at(vref, usize::from(r)) as u64;
                let s = g.slots[k];
                fused_emit_or_push(g, set_index, f, &mut t, Some(&*s), val, mask, k as u16)?;
            }
            fused_finish_tile(g, set_index, f, &t)
        })
    };
}
#[inline]
fn fused_emit_or_push(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    t: &mut FusedTile,
    slot: Option<&CSiftAggSlot64>,
    val: u64,
    mask: u64,
    row_tag: u16,
) -> Result<(), sift_host::SiftError> {
    if fused_moved(set_index.get(g), f) {
        sift_r3_dt_fused_emit_mask_to_dist(g, set_index, f, slot, val, mask)
    } else {
        fused_tile_push(g, set_index, f, t, slot.map_or(0, |s| s.ext_idx), val, mask, row_tag)
    }
}
fn fused_finish_tile(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    t: &FusedTile,
) -> Result<(), sift_host::SiftError> {
    if t.m > 0 { fused_flush_tile(g, set_index, f, t) } else { Ok(()) }
}
pub fn sift_rs_group_dist_fused_plain_arms(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    vref: &CSiftVec,
    arms: u64,
    bs: &CSiftBatchSel,
    frows: Option<&[u64]>,
) -> Result<(), sift_host::SiftError> {
    ensure_fused_arrays(g, set_index)?;
    g.with_fused_group(f, |g, fg| {
        let mut t = FusedTile::new();
        crate::group::dist_ops::for_each_mask_bit(&bs.mask, usize::from(bs.n_raw), |ru| {
            let r = ru as u16;
            let mask = if frows.is_none() { arms } else { row_arm_mask(fg, frows, r) & arms };
            if mask == 0 || !vec_is_valid(vref, ru) {
                return Ok(());
            }
            let val = vec_int_at(vref, ru) as u64;
            fused_emit_or_push(g, set_index, f, &mut t, None, val, mask, r)
        })?;
        fused_finish_tile(g, set_index, f, &t)
    })
}
enum FusedMode<'a> {
    Group(u16),
    Plain(&'a CSiftBatchSel),
}
crate::pg_safe_fns! {
    run_dist_fused(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    argvec: &[Option<&CSiftVec>],
    mode: FusedMode<'_>,
    err: &mut SiftErrBuf,
) -> SiftStatus => {
        crate::common::status(
            g.with_fused_group(f, |g, fg| {
                if fg.multi_vec {
                    ensure_fused_arrays(g, set_index)?;
                    let aggs = &*(*g.spec).calls;
                    let mut t = FusedTile::new();
                    let mut emit = |g: &mut CSiftAggGroup, slot: Option<&CSiftAggSlot64>, r: u16, sidx: u16| {
                        let (mut mask, mut val) = (0u64, 0u64);
                        for a in 0..fg.narms as usize {
                            let j = fg.aggs[a] as usize;
                            let Some(v) = argvec[j] else { continue };
                            if !group_row_takes(g, &aggs[j], r) || !vec_is_valid(v, usize::from(r)) {
                                continue;
                            }
                            if mask == 0 {
                                val = vec_int_at(v, usize::from(r)) as u64;
                            }
                            mask |= 1u64 << a;
                        }
                        if mask == 0 {
                            return Ok(());
                        }
                        fused_emit_or_push(g, set_index, f, &mut t, slot, val, mask, sidx)
                    };
                    match mode {
                        FusedMode::Group(n) => {
                            for k in 0..(n as usize) {
                                let s = g.slots[k];
                                emit(g, Some(&*s), g.sel[k], k as u16)?;
                            }
                        }
                        FusedMode::Plain(bs) => {
                            crate::group::dist_ops::for_each_mask_bit(&bs.mask, usize::from(bs.n_raw), |ru| {
                                let r = ru as u16;
                                emit(g, None, r, r)
                            })?;
                        }
                    }
                    return fused_finish_tile(g, set_index, f, &t);
                }
                let Some(v0) = argvec[fg.aggs[0] as usize] else { return Ok(()) };
                match mode {
                    FusedMode::Group(n) => {
                        let arms = if g.filters_active && fg.fclause_mask != 0 { u64::MAX } else { fg.unfiltered_mask };
                        sift_rs_group_dist_fused_group_arms(g, set_index, f, v0, arms, n)
                    }
                    FusedMode::Plain(bs) => {
                        let frows =
                            if g.nfilters > 0 && fg.fclause_mask != 0 { Some((*g.fmasks).rows()) } else { None };
                        let arms = if frows.is_some() { u64::MAX } else { fg.unfiltered_mask };
                        sift_rs_group_dist_fused_plain_arms(g, set_index, f, v0, arms, bs, frows)
                    }
                }
            }),
            err,
        )
    };
}
pub unsafe fn sift_rs_group_dist_fused_group(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let args = unsafe { opt_slice(argvec.cast::<Option<&CSiftVec>>(), (*(*g.spec).calls).len()) };
    run_dist_fused(g, set_index, f, args, FusedMode::Group(n), err)
}
pub unsafe fn sift_rs_group_dist_fused_plain(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    bs: &CSiftBatchSel,
    argvec: *const *mut CSiftVec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let args = unsafe { opt_slice(argvec.cast::<Option<&CSiftVec>>(), (*(*g.spec).calls).len()) };
    run_dist_fused(g, set_index, f, args, FusedMode::Plain(bs), err)
}
crate::pg_safe_fns! {
    pub sift_rs_group_dist_fused_single(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    j: i32,
    v: &CSiftVec,
    n: u16,
) -> Result<(), sift_host::SiftError> => {
        let spec = &*g.spec;
        let slot = opt_slice(g.dslot, spec.calls.len())[j as usize] as usize;
        let nd = g.ndist().max(0) as usize;
        let f = opt_slice(g.dfused, nd)[slot];
        let arm_bit = 1u64 << (opt_slice(g.dfused_arm, nd)[slot] as u32);
        let a = &spec.calls[j as usize];
        ensure_fused_arrays(g, set_index)?;
        let mut t = FusedTile::new();
        for k in 0..(n as usize) {
            let r = g.sel[k];
            if !row_takes_value(g, set_index, a, v, k, j as usize) {
                continue;
            }
            let s = g.slots[k];
            fused_emit_or_push(
                g,
                set_index,
                f,
                &mut t,
                Some(&*s),
                vec_int_at(v, usize::from(r)) as u64,
                arm_bit,
                k as u16,
            )?;
        }
        fused_finish_tile(g, set_index, f, &t)
    };
    pub(crate) group_dist_fused_merge_batch(
    g: &mut CSiftAggGroup,
    set_index: SetIndex,
    f: i32,
    batch: &sift_agg_exec::par::radix_buf::FusedSlotBatch,
) -> Result<(), sift_host::SiftError> => {
    {
        ensure_fused_arrays(g, set_index)?;
        let b = &batch.base;
        let done = fused_try_add_batch(g, set_index, f, &b.gid, &b.val, &batch.mask)? as usize;
        if done < b.len() {
            let avail = avail_dist_budget(g, 0);
            let grouped = set_index.get(g).nk > 0;
            crate::leaf::dist_tiered::with_fused_spill(g, set_index, f, Some(avail), |g, spill| {
                for i in done..b.len() {
                    let key = if grouped {
                        let off = b.off[i] as usize;
                        let prefix = &b.prefix[off..off + b.plen[i] as usize];
                        let k = &mut g.dkey;
                        crate::distinct::key::sift_dkey_reset(k);
                        crate::distinct::key::append(k, &b.plen[i].to_ne_bytes())?;
                        crate::distinct::key::append(k, prefix)?;
                        opt_slice(k.buf, k.len as usize)
                    } else {
                        &[]
                    };
                    spill.put(key, b.val[i], batch.mask[i])?;
                }
                Ok(())
            })?;
        }
    }
    Ok(())
};
}
