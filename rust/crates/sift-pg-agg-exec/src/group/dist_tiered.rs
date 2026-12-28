use crate::abi::agg::CAggAcc;
use crate::abi::spec::{CSiftAggCall, agg_col_same};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::c::{sift_host_free, sift_host_limit_get};
use crate::common::{agg_col_class, alloc_pg_bytes, realloc_pg_bytes, vec_int_at, vec_is_valid};
use crate::group::abi::{
    CAggFusedGroup, CAggSet, CSiftAggGroup, SIFT_FUSED_MAX_ARMS, call_fusable,
};
pub use crate::group::summary::group_dist_note_peak;
pub use crate::hash::fused::{sift_fused_bytes, sift_fused_free, sift_fused_set_budget};
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
pub const DIST_TIER_IDLE: u32 = 0;
pub const DIST_TIER_ACTIVE: u32 = 1;
pub use crate::consts::{DIST_PHASE_FAST, DIST_TIER_MOVED};
pub const DIST_PHASE_SPILLED: u32 = 1;
pub const DIST_PHASE_FINISHED: u32 = 2;
#[inline]
pub unsafe fn sift_ht_ext_ptr(ht: *const CSiftSaltedHT, slot: *const CSiftAggSlot64) -> *mut u8 {
    unsafe {
        let h = &*ht;
        if h.inline_ext {
            slot.cast::<u8>()
                .add(core::mem::offset_of!(CSiftAggSlot64, agg_raw))
                .cast_mut()
        } else {
            let idx = (*slot).ext_idx as usize;
            h.ext_slab.add(idx * h.ext_stride as usize)
        }
    }
}
pub use crate::group::dist_ops::sift_rs_group_dist_note_group as sift_r3_dt_note_group;
pub use crate::leaf::{
    SiftR3DtTieredAddSlowArgs, group_row_takes_c, sift_fused_spill_free, sift_fused_spill_stats,
    sift_r3_dt_fused_emit_mask_to_dist, sift_r3_dt_row_to_dist, sift_r3_dt_tiered_add_nan,
    sift_r3_dt_tiered_add_slow, sift_r3_dt_tiered_drain_slot, sift_r3_dt_tiered_try_inline,
    sift_r3_fmasks_rows,
};
pub use crate::spill::group::sift_rs_group_dist_live_bytes as group_dist_live_bytes;
#[inline]
pub unsafe fn sift_tiered_bytes(ts: *const c_void) -> u64 {
    unsafe { crate::pipe::pg_exec::sift_tiered_bytes(ts.cast()) }
}
#[inline]
pub unsafe fn sift_tiered_free(ts: *mut c_void) {
    unsafe { crate::pipe::pg_exec::sift_tiered_free(ts.cast()) }
}
#[inline]
pub unsafe fn sift_du64g_bytes(d: *const c_void) -> u64 {
    unsafe { crate::pipe::pg_exec::sift_du64g_bytes(d.cast()) }
}
#[inline]
pub unsafe fn sift_du64g_free(d: *mut c_void) {
    unsafe { crate::pipe::pg_exec::sift_du64g_free(d.cast()) }
}
#[inline]
fn fused_same_target(a: &CSiftAggCall, b: &CSiftAggCall) -> bool {
    if agg_col_same(&a.arg, &b.arg) {
        return true;
    }
    if a.dist_fuse_key > 0 && a.dist_fuse_key == b.dist_fuse_key {
        return agg_col_class(a.arg.typid, a.arg.scale) == agg_col_class(b.arg.typid, b.arg.scale);
    }
    false
}
#[inline]
pub unsafe fn avail_dist_budget(g: *const CSiftAggGroup, self_bytes: u64) -> u64 {
    unsafe {
        let g_ref = &*g;
        let live = group_dist_live_bytes(g.cast());
        let other = live.saturating_sub(self_bytes);
        let local = g_ref.dist_budget.saturating_sub(other);
        let eb = g_ref.exec_budget;
        let room = if eb.is_null() || (*eb).total == u64::MAX {
            u64::MAX
        } else {
            let other_res = (*eb).reserved.saturating_sub(self_bytes);
            (*eb).total.saturating_sub(other_res)
        };
        let avail = local.min(room);
        let lim = sift_host_limit_get(c"dist_bucket_bytes".as_ptr(), -1);
        if lim > 0 {
            avail.min(lim as u64)
        } else {
            avail
        }
    }
}
#[inline]
pub unsafe fn fused_moved(set: *const CAggSet, f: i32) -> bool {
    unsafe {
        let ds = &(*set).dstate;
        if ds.phase != DIST_PHASE_FAST {
            return true;
        }
        !ds.fused_moved.is_null() && *ds.fused_moved.add(f as usize)
    }
}
#[inline]
pub unsafe fn group_dist_fast(set: *const CAggSet, k: u32) -> bool {
    unsafe {
        let ds = &(*set).dstate;
        if ds.phase != DIST_PHASE_FAST {
            return false;
        }
        ds.tier.is_null() || *ds.tier.add(k as usize) != DIST_TIER_MOVED
    }
}
#[inline]
pub unsafe fn ensure_fused_arrays(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(try_ensure_fused_arrays(g, set), err) }
}
pub(crate) unsafe fn try_ensure_fused_arrays(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ds = &mut (*set).dstate;
        let nfused = (*g).nfused;
        if ds.fused.is_null() && nfused > 0 {
            let (cx, n) = ((*g).cx, nfused as usize);
            let p1 = crate::abi::vec::allocate(cx, n * size_of::<*mut c_void>(), 8, true)?;
            let p2 = crate::abi::vec::allocate(cx, n * size_of::<*mut c_void>(), 8, true)?;
            let p3 = crate::abi::vec::allocate(cx, n * size_of::<bool>(), 1, true)?;
            ds.fused = p1.cast();
            ds.fused_spill = p2.cast();
            ds.fused_moved = p3.cast();
        }
    }
    Ok(())
}
#[inline]
unsafe fn ensure_tiered_arrays(
    g: &mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ds = &mut (*set).dstate;
        let nd = g.ndist.max(1) as usize;
        let cx = g.cx;
        if ds.tiered.is_null() {
            let p = alloc_pg_bytes(cx, nd * size_of::<*mut c_void>(), 8, true, err);
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            ds.tiered = p.cast();
        }
        if ds.gflat.is_null() {
            let p1 = alloc_pg_bytes(cx, nd * size_of::<*mut c_void>(), 8, true, err);
            let p2 = alloc_pg_bytes(cx, nd * size_of::<u32>(), 4, true, err);
            if p1.is_null() || p2.is_null() {
                return SiftStatus::ErrOom;
            }
            ds.gflat = p1.cast();
            ds.tier = p2.cast();
        }
    }
    SiftStatus::Ok
}
#[inline]
pub unsafe fn nan_row(g: *mut CSiftAggGroup, set: *mut CAggSet, k: usize, j: usize) {
    unsafe {
        let ht: *const CSiftSaltedHT = &raw const (*set).ht;
        let acc = sift_ht_ext_ptr(ht, (*g).slots[k])
            .add(*(*g).off.add(j) as usize)
            .cast::<CAggAcc>();
        (*acc).aux += 1;
    }
}
#[inline]
pub unsafe fn row_takes_value(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    a: *const CSiftAggCall,
    v: &CSiftVec,
    k: usize,
    j: usize,
) -> bool {
    unsafe {
        let r = (*g).sel[k];
        if !group_row_takes_c(g, a, r) {
            return false;
        }
        if !vec_is_valid(v, usize::from(r)) {
            if !v.nan.is_null() && ((*v.nan.add(usize::from(r) >> 6) >> (r & 63)) & 1) != 0 {
                nan_row(g, set, k, j);
            }
            return false;
        }
        true
    }
}
pub unsafe fn sift_rs_group_dist_fused_init(
    g: *mut CSiftAggGroup,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g = &mut *g;
        let (aggs, nd, dagg) = ((*g.spec).agg, g.ndist, g.dagg);
        let Some((dfused, dfused_arm)) =
            crate::group::dist_ops::alloc_i32_pair(nd.max(1) as usize, err)
        else {
            return SiftStatus::ErrOom;
        };
        g.dfused = dfused;
        g.dfused_arm = dfused_arm;
        for k in 0..(nd as usize) {
            *dfused.add(k) = -1;
            *dfused_arm.add(k) = -1;
        }
        let (mut cap, mut i) = (0i32, 0i32);
        while i < nd {
            let iu = i as usize;
            let ai = &*aggs.add(*dagg.add(iu) as usize);
            if *dfused.add(iu) >= 0 || !call_fusable(ai) {
                i += 1;
                continue;
            }
            let mut matched = [0i32; SIFT_FUSED_MAX_ARMS];
            let mut nm = 0usize;
            for m in i..nd {
                let mu = m as usize;
                let am = &*aggs.add(*dagg.add(mu) as usize);
                if *dfused.add(mu) < 0 && call_fusable(am) && fused_same_target(ai, am) {
                    if nm == SIFT_FUSED_MAX_ARMS {
                        break;
                    }
                    matched[nm] = m;
                    nm += 1;
                }
            }
            if nm < 2 {
                i += 1;
                continue;
            }
            let nfused = g.nfused;
            if nfused == cap {
                cap = (cap * 2).max(4);
                let bytes = (cap as usize) * size_of::<CAggFusedGroup>();
                let np = if g.fused_plan.is_null() {
                    alloc_pg_bytes(ptr::null_mut(), bytes, 8, false, err)
                } else {
                    realloc_pg_bytes(g.fused_plan.cast(), bytes, err)
                };
                if np.is_null() {
                    return SiftStatus::ErrOom;
                }
                g.fused_plan = np.cast();
            }
            let fg_ptr = g.fused_plan.add(nfused as usize);
            ptr::write_bytes(fg_ptr, 0, 1);
            let fg = &mut *fg_ptr;
            fg.narms = nm as i32;
            let (mut unf, mut fcm, mut multi_vec) = (0u64, 0u64, false);
            let agg0 = *dagg.add(matched[0] as usize) as usize;
            let arg0 = &(*aggs.add(agg0)).arg;
            for (a, &slot) in matched.iter().enumerate().take(nm) {
                let j = *dagg.add(slot as usize);
                let call = &*aggs.add(j as usize);
                fg.aggs[a] = j;
                fg.dslots[a] = slot as u32;
                if a > 0 && !agg_col_same(arg0, &call.arg) {
                    multi_vec = true;
                }
                *dfused.add(slot as usize) = nfused;
                *dfused_arm.add(slot as usize) = a as i32;
                if call.fclause == 0 {
                    unf |= 1u64 << a;
                } else {
                    let fci = (call.fclause - 1) as usize;
                    fcm |= 1u64 << fci;
                    fg.clause_arms[fci] |= 1u64 << a;
                }
            }
            fg.unfiltered_mask = unf;
            fg.fclause_mask = fcm;
            fg.multi_vec = multi_vec;
            g.nfused = nfused + 1;
            if nm != SIFT_FUSED_MAX_ARMS {
                i += 1;
            }
        }
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_group_dist_tiered_rows(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(ensure_tiered_arrays(&mut *(g), set, err));
        let a = (*(*g).spec).agg.add(j as usize);
        let v = &**argvec.add(j as usize);
        let slot = *(*g).dslot.add(j as usize) as u32;
        let (sel, slots) = ((*g).sel.as_ptr(), (*g).slots.as_ptr());
        if !group_dist_fast(set, slot) {
            return fallback_rows_to_dist(FallbackRowsToDistArgs {
                g,
                set,
                j,
                a,
                v,
                argvec,
                sel,
                slots,
                start_k: 0,
                n: n as usize,
                err,
            });
        }
        let ds = &mut (*set).dstate;
        *ds.tier.add(slot as usize) = DIST_TIER_ACTIVE;
        let (tiered_arr, gflat_arr) = (ds.tiered, ds.gflat);
        let ts_p = *tiered_arr.add(slot as usize);
        let gf_p = *gflat_arr.add(slot as usize);
        let self_bytes = (if !ts_p.is_null() {
            sift_tiered_bytes(ts_p)
        } else {
            0
        }) + (if !gf_p.is_null() {
            sift_du64g_bytes(gf_p)
        } else {
            0
        });
        let avail = avail_dist_budget(g, self_bytes);
        let ht: *const CSiftSaltedHT = &raw const (*set).ht;
        let agg_off = *(*g).off.add(j as usize) as usize;
        let cx = (*g).cx;
        for k in 0..(n as usize) {
            let r = *sel.add(k);
            if !group_row_takes_c(g, a, r) {
                continue;
            }
            let s = *slots.add(k);
            let acc = sift_ht_ext_ptr(ht, s).add(agg_off).cast::<CAggAcc>();
            if !vec_is_valid(v, usize::from(r)) {
                if !v.nan.is_null() && ((*v.nan.add(usize::from(r) >> 6) >> (r & 63)) & 1) != 0 {
                    sift_r3_dt_tiered_add_nan(&mut *acc);
                }
                continue;
            }
            let val = vec_int_at(v, usize::from(r)) as u64;
            if sift_r3_dt_tiered_try_inline(&mut *acc, val) {
                continue;
            }
            let mut added = false;
            crate::try_status!(sift_r3_dt_tiered_add_slow(SiftR3DtTieredAddSlowArgs {
                cx,
                avail,
                ts_io: tiered_arr.add(slot as usize),
                gflat_io: gflat_arr.add(slot as usize),
                acc,
                gid: (*s).ext_idx,
                val,
                ok_out: &mut added,
                err
            }));
            if !added {
                crate::try_status!(sift_r3_dt_tiered_drain_slot(g, set, slot, err));
                *(*set).dstate.tier.add(slot as usize) = DIST_TIER_MOVED;
                return fallback_rows_to_dist(FallbackRowsToDistArgs {
                    g,
                    set,
                    j,
                    a,
                    v,
                    argvec,
                    sel,
                    slots,
                    start_k: k,
                    n: n as usize,
                    err,
                });
            }
        }
    }
    SiftStatus::Ok
}
struct FallbackRowsToDistArgs<'a0> {
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    a: *const CSiftAggCall,
    v: &'a0 CSiftVec,
    argvec: *const *mut CSiftVec,
    sel: *const u16,
    slots: *const *mut CSiftAggSlot64,
    start_k: usize,
    n: usize,
    err: *mut SiftErrBuf,
}
unsafe fn fallback_rows_to_dist(
    FallbackRowsToDistArgs {
        g,
        set,
        j,
        a,
        v,
        argvec,
        sel,
        slots,
        start_k,
        n,
        err,
    }: FallbackRowsToDistArgs<'_>,
) -> SiftStatus {
    unsafe {
        for k in start_k..n {
            let r = *sel.add(k);
            if !row_takes_value(g, set, a, v, k, j as usize) {
                if crate::group::dist_ops::group_dist_groups_in_pairs(g, set) {
                    crate::try_status!(sift_r3_dt_note_group(g, set, *slots.add(k), err));
                }
                continue;
            }
            crate::try_status!(sift_r3_dt_row_to_dist(
                g,
                set,
                j,
                argvec,
                r,
                *slots.add(k),
                err
            ));
        }
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn group_dist_flush_set(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*g).dist_done {
            return Ok(());
        }
        let aggs = (*(*g).spec).agg;
        let (nd, dagg, dfused) = ((*g).ndist, (*g).dagg, (*g).dfused);
        let has_put = (*g).dist_put.is_some();
        let tier = (*set).dstate.tier;
        for k in 0..(nd as usize) {
            let a = &*aggs.add(*dagg.add(k) as usize);
            if *dfused.add(k) < 0 && call_fusable(a) {
                crate::leaf::dist_tiered::dt_tiered_drain_slot(g, set, k as u32)?;
            }
            if has_put && !tier.is_null() {
                *tier.add(k) = DIST_TIER_IDLE;
            }
        }
        let (fused, fused_moved_arr) = ((*set).dstate.fused, (*set).dstate.fused_moved);
        let nfused = (*g).nfused;
        if !fused.is_null() {
            for f in 0..nfused {
                if !(*fused.add(f as usize)).is_null() {
                    crate::leaf::dist_tiered::dt_fused_flush_to_dist(g, set, f)?;
                }
                if has_put && !fused_moved_arr.is_null() {
                    *fused_moved_arr.add(f as usize) = false;
                }
            }
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_group_dist_gflat_emit(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    k: i32,
    by_gid_io: &mut *mut *const CSiftAggSlot64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(group_dist_gflat_emit(g, set, k, by_gid_io), err) }
}
pub(crate) unsafe fn group_dist_gflat_emit(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    k: i32,
    by_gid_io: &mut *mut *const CSiftAggSlot64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gflat = (*set).dstate.gflat;
        if gflat.is_null() || (*gflat.add(k as usize)).is_null() {
            return Ok(());
        }
        let gf = *gflat.add(k as usize);
        let avail = avail_dist_budget(g, sift_du64g_bytes(gf));
        crate::leaf::dist_tiered::dt_gflat_emit(g, set, k, by_gid_io, avail)?;
        group_dist_note_peak(g.cast());
        sift_du64g_free(gf);
        *gflat.add(k as usize) = ptr::null_mut();
    }
    Ok(())
}
pub unsafe fn sift_rs_group_dist_tiered_finish(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(group_dist_tiered_finish(g, set), err) }
}
pub(crate) unsafe fn group_dist_tiered_finish(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*g).dist_put.is_some() {
            return Ok(());
        }
        let aggs = (*(*g).spec).agg;
        let (nd, dagg, dfused, off) = ((*g).ndist, (*g).dagg, (*g).dfused, (*g).off);
        let (nk, phase, tier) = ((*set).nk, (*set).dstate.phase, (*set).dstate.tier);
        let (tiered, gflat) = ((*set).dstate.tiered, (*set).dstate.gflat);
        let ht: *const CSiftSaltedHT = &raw const (*set).ht;
        let mut by_gid: *mut *const CSiftAggSlot64 = ptr::null_mut();
        let mut fail = Ok(());
        'done: {
            for k in 0..(nd as usize) {
                let j = *dagg.add(k) as usize;
                if nk == 0 || *dfused.add(k) >= 0 || !call_fusable(&*aggs.add(j)) {
                    continue;
                }
                if phase != DIST_PHASE_FAST && !tier.is_null() && *tier.add(k) == DIST_TIER_ACTIVE {
                    fail = Err(sift_host::SiftError::new(
                        sift_host::SiftErrorKind::Invariant {
                            msg: "count distinct: a spilled set holds pairs by group number".into(),
                        },
                    ));
                    break 'done;
                }
                if !tier.is_null() && *tier.add(k) == DIST_TIER_ACTIVE {
                    let ht_ref = &*ht;
                    let agg_off = *off.add(j) as usize;
                    for pos in 0..(ht_ref.capacity as usize) {
                        if (*ht_ref.ctrl.add(pos) & 0x80) != 0 {
                            let acc = sift_ht_ext_ptr(ht, ht_ref.slots.add(pos))
                                .add(agg_off)
                                .cast::<CAggAcc>();
                            crate::host::sift_tiered_finalize(acc.cast());
                        }
                    }
                }
                if !gflat.is_null() {
                    let st = group_dist_gflat_emit(g, set, k as i32, &mut by_gid);
                    if !st.is_ok() {
                        fail = st;
                        break 'done;
                    }
                }
                if !tiered.is_null() && !(*tiered.add(k)).is_null() {
                    group_dist_note_peak(g.cast());
                    sift_tiered_free(*tiered.add(k));
                    *tiered.add(k) = ptr::null_mut();
                }
            }
            let (nfused, fused) = ((*g).nfused, (*set).dstate.fused);
            if !fused.is_null() {
                for f in 0..nfused {
                    let fd = *fused.add(f as usize);
                    if fd.is_null() {
                        continue;
                    }
                    if fused_moved(set, f) {
                        fail = Err(sift_host::SiftError::new(
                            sift_host::SiftErrorKind::Invariant {
                                msg: "count distinct: a fused set whose pairs moved holds pairs"
                                    .into(),
                            },
                        ));
                        break 'done;
                    }
                    let avail = avail_dist_budget(g, sift_fused_bytes(fd.cast()));
                    let st = crate::leaf::dist_tiered::dt_fused_finish_one(
                        g,
                        set,
                        f,
                        &mut by_gid,
                        avail,
                    );
                    if !st.is_ok() {
                        fail = st;
                        break 'done;
                    }
                    group_dist_note_peak(g.cast());
                    sift_fused_free(fd.cast());
                    *fused.add(f as usize) = ptr::null_mut();
                }
            }
            let fused_spill = (*set).dstate.fused_spill;
            if !fused_spill.is_null() {
                for f in 0..nfused {
                    let fs = *fused_spill.add(f as usize);
                    if fs.is_null() {
                        continue;
                    }
                    let avail = avail_dist_budget(g, 0);
                    let st = crate::leaf::dist_tiered::dt_fused_spill_finish(
                        g,
                        set,
                        f,
                        fs.cast(),
                        avail,
                    );
                    if !st.is_ok() {
                        fail = st;
                        break 'done;
                    }
                    sift_fused_spill_stats(
                        fs.cast(),
                        &raw mut (*g).dist_spill_puts,
                        &raw mut (*g).dist_spill_bytes,
                        &raw mut (*g).dist_spill_parts,
                        &raw mut (*g).dist_peak_bytes,
                    );
                    sift_fused_spill_free(fs);
                    *fused_spill.add(f as usize) = ptr::null_mut();
                }
            }
        }
        sift_pg_base::guard::free_opt(by_gid);
        fail
    }
}
pub unsafe fn group_dist_tiered_free_set(set: *mut CAggSet) {
    unsafe {
        let owner = &*(*set).owner;
        let (nd, nf) = (owner.ndist as usize, owner.nfused as usize);
        let ds = &mut (*set).dstate;
        if !ds.tiered.is_null() {
            crate::group::dist_ops::free_ptr_table(ds.tiered, nd, sift_tiered_free);
            ds.tiered = ptr::null_mut();
        }
        unsafe fn fused_free_void(p: *mut c_void) {
            unsafe { sift_fused_free(p.cast()) }
        }
        crate::group::dist_ops::free_ptr_table(ds.fused, nf, fused_free_void);
        crate::group::dist_ops::free_ptr_table(ds.fused_spill, nf, sift_fused_spill_free);
        if !ds.fused_moved.is_null() {
            sift_host_free(ds.fused_moved);
        }
        ds.fused = ptr::null_mut();
        ds.fused_spill = ptr::null_mut();
        ds.fused_moved = ptr::null_mut();
    }
}
pub unsafe fn group_dist_gflat_free(set: *mut CAggSet) {
    unsafe {
        let nd = (*(*set).owner).ndist as usize;
        let ds = &mut (*set).dstate;
        if !ds.gflat.is_null() {
            crate::group::dist_ops::free_ptr_table(ds.gflat, nd, sift_du64g_free);
            if !ds.tier.is_null() {
                sift_host_free(ds.tier);
            }
        }
        ds.gflat = ptr::null_mut();
        ds.tier = ptr::null_mut();
    }
}
pub unsafe fn group_dist_tiered_live_bytes(g: *const CSiftAggGroup, set: *const CAggSet) -> u64 {
    unsafe {
        let (nd, nf) = ((*g).ndist as usize, (*g).nfused as usize);
        let ds = &(*set).dstate;
        crate::group::dist_ops::sum_ptr_table_bytes(ds.tiered.cast(), nd, sift_tiered_bytes) + {
            unsafe fn fused_bytes_void(p: *const c_void) -> u64 {
                unsafe { sift_fused_bytes(p.cast()) }
            }
            crate::group::dist_ops::sum_ptr_table_bytes(ds.fused.cast(), nf, fused_bytes_void)
        }
    }
}
