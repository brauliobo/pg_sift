//! Tiered & fused distinct Rust host implementations.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::CSiftAggSlot64;
use crate::agg::exec::abi::vec::CSiftVec;
use crate::agg::exec::common::sift_r3_mcxt_switch;
use crate::agg::exec::distinct::fused_spill::{
    sift_rs_fused_spill_create, sift_rs_fused_spill_finish_part, sift_rs_fused_spill_next_emit,
    sift_rs_fused_spill_put,
};
use crate::agg::exec::distinct::key::{
    sift_dkey_free, sift_dkey_init, sift_dkey_reset, sift_rs_dkey_i64,
};
use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes};
use crate::agg::exec::group::dist::{
    group_dist_key_hash, sift_rs_group_dist_emit_mask, sift_rs_group_dist_key_equal,
};
use crate::agg::exec::group::dist_ops::{
    sift_rs_group_dist_note_group, sift_rs_group_dist_slots_by_gid,
};
use crate::agg::exec::group::dist_tiered::{
    DIST_TIER_ACTIVE, DIST_TIER_IDLE, group_dist_live_bytes, sift_ht_ext_ptr,
};
use crate::agg::exec::group::summary::group_dist_note_peak;
use crate::agg::exec::{abi::agg::CAggAcc, common::set_err};
use crate::agg_plan_ffi::distinct_tiered::sift_tiered_finalize;
use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};

use crate::agg::exec::leaf::dist::{
    FusedSpillWrap, bytes_put_raw, call_dist_put, fused_spill_wrap_drop, register_owned_wrap,
};
use crate::agg::exec::leaf::dist_rows::{
    DrainCtx, drain_gflat_slot, group_dist_add_pair_rs, sift_r3_dist_put_slot_prefix_pg,
    sift_r3_dist_row_to_dist_pg,
};
use crate::agg::exec::leaf::{
    LOP_DU64G_OP, LOP_FUSED_OP, LOP_GROUP_CALL_CB, LOP_TIERED_OP, LQ_CHECK_INTERRUPTS,
    SiftAggLeafArgs, leaf_op, leaf_q,
};

// ---- `agg_exec_host_first.c` tiered & fused distinct replacements ----

const SIFT_TIER_EMPTY: u32 = 0;
const SIFT_TIER_INLINE: u32 = 1;
use crate::agg::exec::consts::SIFT_TIER_TAG_MASK;
const SIFT_TIER_NAN_BIT: u64 = 0x8;
const SIFT_TIER_CNT_SHIFT: u32 = 4;

#[inline]
unsafe fn tiered_tag(acc: *const CAggAcc) -> u32 {
    ((unsafe { (*acc).n } as u64) & SIFT_TIER_TAG_MASK) as u32
}

pub(crate) unsafe fn sift_r3_dt_tiered_add_nan(acc: *mut CAggAcc) {
    unsafe {
        (*acc).n = (((*acc).n as u64) | SIFT_TIER_NAN_BIT) as i64;
    }
}

pub(crate) unsafe fn sift_r3_dt_tiered_try_inline(acc: *mut CAggAcc, val: u64) -> bool {
    unsafe {
        let w = (*acc).n as u64;
        let tag = (w & SIFT_TIER_TAG_MASK) as u32;
        if tag == SIFT_TIER_EMPTY {
            (*acc).v0 = val;
            (*acc).n = ((w & SIFT_TIER_NAN_BIT)
                | u64::from(SIFT_TIER_INLINE)
                | (1u64 << SIFT_TIER_CNT_SHIFT)) as i64;
            return true;
        }
        if tag == SIFT_TIER_INLINE {
            let cnt = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as u32;
            if (*acc).v0 == val {
                return true;
            }
            if cnt >= 2 && (*acc).v1 as u64 == val {
                return true;
            }
            if cnt == 3 {
                return (*acc).aux as u64 == val;
            }
            if cnt == 1 {
                (*acc).v1 = val as i64;
            } else {
                (*acc).aux = val as i64;
            }
            (*acc).n = ((w & !0xF0u64) | (u64::from(cnt + 1) << SIFT_TIER_CNT_SHIFT)) as i64;
            return true;
        }
        false
    }
}

pub(crate) unsafe fn sift_r3_dt_tiered_finalize(acc: *mut CAggAcc) {
    unsafe { sift_tiered_finalize(acc.cast()) }
}

pub(crate) unsafe fn sift_r3_dt_tiered_add_slow(
    cx: *mut HostMemCtx,
    avail: u64,
    ts_io: *mut *mut c_void,
    gflat_io: *mut *mut c_void,
    acc: *mut CAggAcc,
    gid: u32,
    val: u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftAggLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = cx.cast();
    a.p[1] = ts_io.cast();
    a.p[2] = gflat_io.cast();
    a.p[3] = acc.cast();
    a.u[1] = avail;
    a.u[2] = u64::from(gid);
    a.u[3] = val;
    let st = unsafe { leaf_op(LOP_TIERED_OP, &mut a, err) };
    if st.is_ok() {
        unsafe { *ok_out = a.u[4] != 0 };
    }
    st
}

unsafe extern "C" fn drain_tiered_cb(arg: *mut c_void, val: u64) {
    unsafe {
        let c = &mut *arg.cast::<DrainCtx>();
        if c.st.is_ok() {
            c.st = group_dist_add_pair_rs(c.g, c.set, c.slot, c.k, c.s, val as i64, c.err);
        }
    }
}

unsafe extern "C" fn tier3_emit_cb(arg: *mut c_void, gid: u32, count: u64) {
    unsafe {
        let c = &*arg.cast::<DrainCtx>();
        let ht = &(*c.set).ht;
        let st = if !c.by_gid.is_null() {
            sift_ht_ext_ptr(ht, *c.by_gid.add(gid as usize))
        } else {
            ht.ext_slab.add((gid as usize) * (ht.ext_stride as usize))
        };
        let acc = st.add(c.off as usize).cast::<CAggAcc>();
        (*acc).v0 = (*acc).v0.wrapping_add(count);
    }
}

unsafe extern "C" fn fused_finish_cb(arg: *mut c_void, gid: u32, _val: u64, mut mask: u64) {
    unsafe {
        let c = &*arg.cast::<DrainCtx>();
        let st = if (*c.set).nk == 0 {
            (*c.set).plain.cast::<u8>()
        } else if !c.by_gid.is_null() {
            sift_ht_ext_ptr(&(*c.set).ht, *c.by_gid.add(gid as usize))
        } else {
            let ht = &(*c.set).ht;
            ht.ext_slab.add((gid as usize) * (ht.ext_stride as usize))
        };
        while mask != 0 {
            let bit = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let agg_i = (*c.fg).aggs[bit] as usize;
            let acc = st.add(*(*c.g).off.add(agg_i) as usize).cast::<CAggAcc>();
            (*acc).v0 = (*acc).v0.wrapping_add(1);
        }
    }
}

unsafe fn ensure_fused_spill_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    avail_override: Option<u64>,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let slot_p = (*set).dstate.fused_spill.add(f as usize);
        if !(*slot_p).is_null() {
            return Ok(*slot_p);
        }
        let avail = match avail_override {
            Some(v) => v,
            None => {
                let live = group_dist_live_bytes(g.cast());
                let local = (*g).dist_budget.saturating_sub(live);
                let eb = (*g).exec_budget;
                let room = if eb.is_null() || (*eb).total == u64::MAX {
                    u64::MAX
                } else {
                    (*eb).total.saturating_sub((*eb).reserved)
                };
                let av = local.min(room);
                let lim = sift_host_limit_get(c"dist_bucket_bytes".as_ptr(), -1);
                if lim > 0 { av.min(lim as u64) } else { av }
            }
        };
        let has_gk = (*set).nk > 0 && !(*g).gkeys.is_null();
        let rs = sift_rs_fused_spill_create(
            (*g).cx,
            avail,
            (*g).exec_budget.cast(),
            if has_gk {
                Some(group_dist_key_hash)
            } else {
                None
            },
            if has_gk {
                Some(sift_rs_group_dist_key_equal)
            } else {
                None
            },
            set.cast(),
        );
        if rs.is_null() {
            set_err(
                err,
                SiftStatus::ErrOom,
                "out of memory creating fused spill",
            );
            return Err(SiftStatus::ErrOom);
        }
        let wrap = Box::into_raw(Box::new(FusedSpillWrap {
            cx: (*g).cx,
            own: ptr::null_mut(),
            rs,
        }));
        (*wrap).own = register_owned_wrap((*g).cx, wrap.cast(), fused_spill_wrap_drop);
        *slot_p = wrap.cast();
        Ok(wrap.cast())
    }
}

unsafe fn fused_spill_put_rs(
    fs: *mut c_void,
    gkey: *const u8,
    gkey_len: u32,
    val: u64,
    mask: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = &*fs.cast::<FusedSpillWrap>();
        let old = sift_r3_mcxt_switch(w.cx);
        let mut ci = false;
        let st = sift_rs_fused_spill_put(w.rs, gkey, gkey_len, val, mask, &mut ci, err);
        sift_r3_mcxt_switch(old);
        if st.is_ok() && ci {
            let _ = sift_host_check_interrupts(err);
        }
        st
    }
}

unsafe extern "C" fn fused_drain_spill_cb(arg: *mut c_void, gid: u32, val: u64, mask: u64) {
    unsafe {
        let c = &mut *arg.cast::<DrainCtx>();
        if !c.st.is_ok() {
            return;
        }
        if (*c.set).nk == 0 {
            c.st = fused_spill_put_rs(c.fs, ptr::null(), 0, val, mask, c.err);
        } else {
            let st = sift_r3_dist_put_slot_prefix_pg(
                c.g,
                c.set,
                c.k,
                *c.by_gid.add(gid as usize),
                c.err,
            );
            if !st.is_ok() {
                c.st = st;
                return;
            }
            c.st = fused_spill_put_rs(c.fs, (*c.k).buf, (*c.k).len, val, mask, c.err);
        }
    }
}

unsafe extern "C" fn fused_flush_cb(arg: *mut c_void, gid: u32, val: u64, mut mask: u64) {
    unsafe {
        let c = &mut *arg.cast::<DrainCtx>();
        if !c.st.is_ok() {
            return;
        }
        let s = if !c.by_gid.is_null() {
            *c.by_gid.add(gid as usize)
        } else {
            ptr::null()
        };
        if let Some(fp) = (*c.g).dist_fused_put {
            let set_idx = c.set.offset_from((*c.g).set) as u32;
            let f_idx = c.fg.offset_from((*c.g).fused_plan) as u32;
            let mut a = SiftAggLeafArgs::default();
            a.p[0] = fp as *const () as *mut c_void;
            a.p[1] = (*c.g).dist_arg;
            a.p[2] = s.cast_mut().cast();
            a.u[0] = 1;
            a.u[1] = u64::from(set_idx);
            a.u[2] = u64::from(f_idx);
            a.u[3] = val;
            a.u[4] = mask;
            c.st = leaf_op(LOP_GROUP_CALL_CB, &mut a, c.err);
            return;
        }
        while mask != 0 {
            let bit = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let dslot = (*c.fg).dslots[bit];
            if (*c.set).nk == 0 {
                sift_dkey_reset(c.k.cast());
                let st = sift_rs_dkey_i64(c.k.cast(), val as i64, c.err);
                if !st.is_ok() {
                    c.st = st;
                    return;
                }
                c.st = call_dist_put(c.g, c.set, dslot, (*c.k).buf, (*c.k).len, c.err);
            } else {
                c.st = group_dist_add_pair_rs(c.g, c.set, dslot, c.k, s, val as i64, c.err);
            }
            if !c.st.is_ok() {
                return;
            }
        }
    }
}

pub(crate) unsafe fn sift_r3_dt_tiered_drain_slot(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut k = CSiftBytes {
            cx: ptr::null_mut(),
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let ts = if !(*set).dstate.tiered.is_null() {
            *(*set).dstate.tiered.add(slot as usize)
        } else {
            ptr::null_mut()
        };
        let j = *(*g).dagg.add(slot as usize) as usize;
        sift_dkey_init((&raw mut k).cast(), (*g).cx);
        let groups_in_pairs = (*g).dist_only && (*g).ndist == 1 && !(*g).dist_put.is_none();
        if !(*set).dstate.tier.is_null()
            && *(*set).dstate.tier.add(slot as usize) == DIST_TIER_ACTIVE
        {
            let mut ctx = DrainCtx {
                g,
                set,
                slot,
                k: &raw mut k,
                s: ptr::null(),
                by_gid: ptr::null_mut(),
                fg: ptr::null(),
                fs: ptr::null_mut(),
                off: 0,
                st: SiftStatus::Ok,
                err,
            };
            let ht = &(*set).ht;
            for i in 0..ht.capacity as usize {
                if (*ht.ctrl.add(i) & 0x80) == 0 {
                    continue;
                }
                let s = ht.slots.add(i);
                let acc = sift_ht_ext_ptr(ht, s)
                    .add(*(*g).off.add(j) as usize)
                    .cast::<CAggAcc>();
                let tag = tiered_tag(acc);
                if groups_in_pairs && tag == 0 {
                    let st = sift_rs_group_dist_note_group(g, set, s, err);
                    if !st.is_ok() {
                        sift_dkey_free((&raw mut k).cast());
                        return st;
                    }
                } else {
                    ctx.s = s;
                    let mut a = SiftAggLeafArgs::default();
                    a.u[0] = 1; // sift_tiered_drain_acc
                    a.p[0] = ts;
                    a.p[1] = acc.cast();
                    a.p[2] = drain_tiered_cb as *const () as *mut c_void;
                    a.p[3] = (&raw mut ctx).cast();
                    let st = leaf_op(LOP_TIERED_OP, &mut a, err);
                    if !st.is_ok() || !ctx.st.is_ok() {
                        sift_dkey_free((&raw mut k).cast());
                        return if !st.is_ok() { st } else { ctx.st };
                    }
                }
            }
            *(*set).dstate.tier.add(slot as usize) = DIST_TIER_IDLE;
        }
        if !(*set).dstate.gflat.is_null() && !(*(*set).dstate.gflat.add(slot as usize)).is_null() {
            let st = drain_gflat_slot(g, set, slot, &raw mut k, 5, err);
            if !st.is_ok() {
                sift_dkey_free((&raw mut k).cast());
                return st;
            }
        }
        sift_dkey_free((&raw mut k).cast());
        if !ts.is_null() {
            group_dist_note_peak(g.cast());
            let mut a = SiftAggLeafArgs::default();
            a.u[0] = 2; // tiered_free
            a.p[0] = ts;
            let _ = leaf_op(LOP_TIERED_OP, &mut a, err);
            *(*set).dstate.tiered.add(slot as usize) = ptr::null_mut();
        }
        SiftStatus::Ok
    }
}

unsafe fn run_emit_with_by_gid(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    need_by_gid: bool,
    by_gid_io: *mut *mut *const CSiftAggSlot64,
    op: u32,
    sub_op: u64,
    target: *mut c_void,
    cb: *mut c_void,
    avail: u64,
    fg: *const crate::agg::exec::group::abi::CAggFusedGroup,
    off: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if need_by_gid && (*by_gid_io).is_null() {
            let st = sift_rs_group_dist_slots_by_gid(&(*set).ht, by_gid_io, err);
            if !st.is_ok() {
                return st;
            }
        }
        let mut ctx = DrainCtx {
            g,
            set,
            slot: 0,
            k: ptr::null_mut(),
            s: ptr::null(),
            by_gid: *by_gid_io,
            fg,
            fs: ptr::null_mut(),
            off,
            st: SiftStatus::Ok,
            err,
        };
        crate::agg::exec::leaf::leaf_void(
            op,
            &[target, cb, (&raw mut ctx).cast()],
            &[sub_op, avail],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dt_gflat_emit(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    k: i32,
    by_gid_io: *mut *mut *const CSiftAggSlot64,
    avail: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let agg_i = *(*g).dagg.add(k as usize) as usize;
        run_emit_with_by_gid(
            g,
            set,
            (*set).ht.inline_ext,
            by_gid_io,
            LOP_DU64G_OP,
            3,
            *(*set).dstate.gflat.add(k as usize),
            tier3_emit_cb as *const () as *mut c_void,
            avail,
            ptr::null(),
            *(*g).off.add(agg_i),
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dt_fused_finish_one(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    by_gid_io: *mut *mut *const CSiftAggSlot64,
    avail: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_emit_with_by_gid(
            g,
            set,
            (*set).nk > 0 && (*set).ht.inline_ext,
            by_gid_io,
            LOP_FUSED_OP,
            2,
            *(*set).dstate.fused.add(f as usize),
            fused_finish_cb as *const () as *mut c_void,
            avail,
            (*g).fused_plan.add(f as usize),
            0,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dt_fused_spill_finish(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    fs: *mut c_void,
    avail: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let w = &*fs.cast::<FusedSpillWrap>();
        let fg = (*g).fused_plan.add(f as usize);
        let mut nparts = 0u32;
        let mut part = 0u32;
        loop {
            leaf_q(LQ_CHECK_INTERRUPTS, ptr::null(), ptr::null(), 0);
            let st = sift_rs_fused_spill_finish_part(w.rs, part, avail, &mut nparts, err);
            if !st.is_ok() {
                return st;
            }
            let (mut prefix, mut plen, mut mask) = (ptr::null(), 0u32, 0u64);
            while sift_rs_fused_spill_next_emit(w.rs, &mut prefix, &mut plen, &mut mask) {
                let st = sift_rs_group_dist_emit_mask(g, set, fg, prefix, plen, mask, err);
                if !st.is_ok() {
                    return st;
                }
            }
            if part >= nparts {
                break;
            }
            part += 1;
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_dt_row_to_dist(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    r: u16,
    s: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_dist_row_to_dist_pg(g, set, j, argvec, r, s, err) }
}

pub(crate) unsafe fn sift_r3_dt_fused_spill_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    avail: u64,
    fs_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { ensure_fused_spill_rs(g, set, f, Some(avail), err) } {
        Ok(fs) => {
            unsafe { *fs_out = fs };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_dt_fused_flush_to_dist(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fd = *(*set).dstate.fused.add(f as usize);
        if fd.is_null() {
            return SiftStatus::Ok;
        }
        group_dist_note_peak(g.cast());
        let mut k = CSiftBytes {
            cx: ptr::null_mut(),
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        sift_dkey_init((&raw mut k).cast(), (*g).cx);
        let mut by_gid = ptr::null_mut();
        if (*set).nk > 0 {
            let st = sift_rs_group_dist_slots_by_gid(&(*set).ht, &mut by_gid, err);
            if !st.is_ok() {
                sift_dkey_free((&raw mut k).cast());
                return st;
            }
        }
        *(*set).dstate.fused.add(f as usize) = ptr::null_mut();
        let mut ctx = DrainCtx {
            g,
            set,
            slot: 0,
            k: &raw mut k,
            s: ptr::null(),
            by_gid,
            fg: (*g).fused_plan.add(f as usize),
            fs: ptr::null_mut(),
            off: 0,
            st: SiftStatus::Ok,
            err,
        };
        let cb: *mut c_void = if (*g).dist_put.is_some() {
            fused_flush_cb as *const () as *mut c_void
        } else {
            match ensure_fused_spill_rs(g, set, f, None, err) {
                Ok(fs) => {
                    ctx.fs = fs;
                    fused_drain_spill_cb as *const () as *mut c_void
                }
                Err(st) => {
                    if !by_gid.is_null() {
                        sift_host_free(by_gid.cast());
                    }
                    sift_dkey_free((&raw mut k).cast());
                    return st;
                }
            }
        };
        let mut a = SiftAggLeafArgs::default();
        a.u[0] = 3; // sift_fused_drain
        a.p[0] = fd;
        a.p[1] = cb;
        a.p[2] = (&raw mut ctx).cast();
        let st = leaf_op(LOP_FUSED_OP, &mut a, err);
        if !by_gid.is_null() {
            sift_host_free(by_gid.cast());
        }
        sift_dkey_free((&raw mut k).cast());
        group_dist_note_peak(g.cast());
        if !st.is_ok() { st } else { ctx.st }
    }
}

pub(crate) unsafe fn sift_r3_dt_fused_create(
    cx: *mut HostMemCtx,
    avail: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_ptr(
            LOP_FUSED_OP,
            &[cx.cast()],
            &[0, avail],
            &[],
            1,
            out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dt_fused_add_batch(
    fd: *mut c_void,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    n: u32,
    done_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::agg::exec::leaf::leaf_out_u32(
            LOP_FUSED_OP,
            &[
                fd,
                gids.cast_mut().cast(),
                vals.cast_mut().cast(),
                masks.cast_mut().cast(),
            ],
            &[1, u64::from(n)],
            &[],
            2,
            done_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dt_fused_emit_mask_to_dist(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    s: *const CSiftAggSlot64,
    val: u64,
    mut mask: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let fg = (*g).fused_plan.add(f as usize);
        let k = &raw mut (*g).dkey;
        if let Some(fp) = (*g).dist_fused_put {
            let set_idx = set.offset_from((*g).set) as u32;
            let mut a = SiftAggLeafArgs::default();
            a.p[0] = fp as *const () as *mut c_void;
            a.p[1] = (*g).dist_arg;
            a.p[2] = s.cast_mut().cast();
            a.u[0] = 1;
            a.u[1] = u64::from(set_idx);
            a.u[2] = f as u64;
            a.u[3] = val;
            a.u[4] = mask;
            return leaf_op(LOP_GROUP_CALL_CB, &mut a, err);
        }
        if (*g).dist_put.is_none() {
            let fs = match ensure_fused_spill_rs(g, set, f, None, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if (*set).nk == 0 {
                return fused_spill_put_rs(fs, ptr::null(), 0, val, mask, err);
            }
            let st = sift_r3_dist_put_slot_prefix_pg(g, set, k, s, err);
            if !st.is_ok() {
                return st;
            }
            return fused_spill_put_rs(fs, (*k).buf, (*k).len, val, mask, err);
        }
        while mask != 0 {
            let bit = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let dslot = (*fg).dslots[bit];
            let st = if (*set).nk == 0 {
                sift_dkey_reset(k.cast());
                let st = sift_rs_dkey_i64(k.cast(), val as i64, err);
                if !st.is_ok() {
                    return st;
                }
                call_dist_put(g, set, dslot, (*k).buf, (*k).len, err)
            } else {
                group_dist_add_pair_rs(g, set, dslot, k, s, val as i64, err)
            };
            if !st.is_ok() {
                return st;
            }
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_dt_fused_spill_put_pfx(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    fs: *mut c_void,
    prefix: *const u8,
    plen: u32,
    val: u64,
    mask: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*set).nk == 0 {
            return fused_spill_put_rs(fs, ptr::null(), 0, val, mask, err);
        }
        let k = &raw mut (*g).dkey;
        sift_dkey_reset(k.cast());
        let st = bytes_put_raw(k, (&raw const plen).cast(), size_of::<u32>() as u32, err);
        if !st.is_ok() {
            return st;
        }
        let st = bytes_put_raw(k, prefix, plen, err);
        if !st.is_ok() {
            return st;
        }
        fused_spill_put_rs(fs, (*k).buf, (*k).len, val, mask, err)
    }
}

/// Exported wrapper for `group_dist_put_slot_prefix` (called by `agg_exec_par_radix.c`).
///
/// # Safety
/// `g`, `set`, `k`, `slot`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_group_dist_put_slot_prefix(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    k: *mut CSiftBytes,
    slot: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_dist_put_slot_prefix_pg(g, set, k, slot, err) }
}
