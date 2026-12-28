use crate::abi::agg::CAggAcc;
use crate::abi::vec::CSiftAggSlot64;
use crate::c::sift_host_limit_get;
use crate::distinct::fused_spill::{sift_rs_fused_spill_create, sift_rs_fused_spill_next_emit};
use crate::distinct::key::{sift_dkey_free, sift_dkey_init, sift_dkey_reset};
use crate::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes};
use crate::group::dist_tiered::{
    DIST_TIER_ACTIVE, DIST_TIER_IDLE, group_dist_live_bytes, sift_ht_ext_ptr,
};
use crate::group::summary::group_dist_note_peak;
use crate::leaf::LeafOp;
use crate::leaf::SiftAggLeafArgs;
use crate::leaf::dist::{FusedSpillWrap, fused_spill_wrap_drop, register_owned_wrap};
use crate::leaf::dist_rows::{DrainCtx, group_dist_put_slot_prefix, sift_r3_dist_row_to_dist_pg};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
const SIFT_TIER_EMPTY: u32 = 0;
const SIFT_TIER_INLINE: u32 = 1;
use crate::consts::SIFT_TIER_TAG_MASK;
const SIFT_TIER_NAN_BIT: u64 = 0x8;
const SIFT_TIER_CNT_SHIFT: u32 = 4;
#[inline]
fn tiered_tag(acc: &CAggAcc) -> u32 {
    ((acc.n as u64) & SIFT_TIER_TAG_MASK) as u32
}
pub fn sift_r3_dt_tiered_add_nan(acc: &mut CAggAcc) {
    acc.n = ((acc.n as u64) | SIFT_TIER_NAN_BIT) as i64;
}
pub fn sift_r3_dt_tiered_try_inline(acc: &mut CAggAcc, val: u64) -> bool {
    let w = acc.n as u64;
    let tag = (w & SIFT_TIER_TAG_MASK) as u32;
    if tag == SIFT_TIER_EMPTY {
        acc.v0 = val;
        acc.n = ((w & SIFT_TIER_NAN_BIT)
            | u64::from(SIFT_TIER_INLINE)
            | (1u64 << SIFT_TIER_CNT_SHIFT)) as i64;
        return true;
    }
    if tag == SIFT_TIER_INLINE {
        let cnt = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as u32;
        if acc.v0 == val || (cnt >= 2 && acc.v1 as u64 == val) {
            return true;
        }
        if cnt == 3 {
            return acc.aux as u64 == val;
        }
        if cnt == 1 {
            acc.v1 = val as i64;
        } else {
            acc.aux = val as i64;
        }
        acc.n = ((w & !0xF0u64) | (u64::from(cnt + 1) << SIFT_TIER_CNT_SHIFT)) as i64;
        return true;
    }
    false
}
#[derive(Debug)]
pub struct SiftR3DtTieredAddSlowArgs<'a0> {
    pub cx: *mut HostMemCtx,
    pub avail: u64,
    pub ts_io: *mut *mut c_void,
    pub gflat_io: *mut *mut c_void,
    pub acc: *mut CAggAcc,
    pub gid: u32,
    pub val: u64,
    pub ok_out: &'a0 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_dt_tiered_add_slow(
    SiftR3DtTieredAddSlowArgs {
        cx,
        avail,
        ts_io,
        gflat_io,
        acc,
        gid,
        val,
        ok_out,
        err,
    }: SiftR3DtTieredAddSlowArgs<'_>,
) -> SiftStatus {
    unsafe {
        super::direct::pg_out(
            err,
            || {
                u64::from(crate::pipe::pg_exec::sift_tiered_add_slow(
                    cx.cast::<c_void>(),
                    avail,
                    ts_io.cast(),
                    gflat_io.cast(),
                    acc.cast(),
                    gid,
                    val,
                ))
            },
            |ok| *ok_out = ok != 0,
        )
    }
}
unsafe extern "C" fn drain_tiered_cb(arg: *mut c_void, val: u64) {
    unsafe {
        let c = &mut *arg.cast::<DrainCtx>();
        if c.st.is_ok() {
            c.st = crate::leaf::dist_rows::group_dist_add_pair(
                c.g, c.set, c.slot, c.k, c.s, val as i64,
            );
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
unsafe fn ensure_fused_spill(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    avail_override: Option<u64>,
) -> Result<*mut c_void, sift_host::SiftError> {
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
            (*g).exec_budget,
            if has_gk { set } else { ptr::null() },
        );
        if rs.is_null() {
            return Err(sift_host::SiftError::oom(
                "out of memory creating fused spill",
                String::new(),
            ));
        }
        let wrap = Box::into_raw(Box::new(FusedSpillWrap {
            cx: (*g).cx,
            own: ptr::null_mut(),
            rs,
        }));
        (*wrap).own = register_owned_wrap((*g).cx, wrap.cast(), fused_spill_wrap_drop)?;
        *slot_p = wrap.cast();
        Ok(wrap.cast())
    }
}
unsafe fn fused_spill_put(
    fs: *mut c_void,
    gkey: *const u8,
    gkey_len: u32,
    val: u64,
    mask: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let w = &*fs.cast::<FusedSpillWrap>();
        let old = sift_r3_mcxt_switch(w.cx);
        let mut ci = false;
        let st =
            crate::distinct::fused_spill::fused_spill_put(w.rs, gkey, gkey_len, val, mask, &mut ci);
        sift_r3_mcxt_switch(old);
        if st.is_ok() && ci {
            crate::abi::pg_leaves::check_interrupts()?;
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
            c.st = fused_spill_put(c.fs, ptr::null(), 0, val, mask);
        } else {
            let st = group_dist_put_slot_prefix(c.g, c.set, c.k, *c.by_gid.add(gid as usize));
            if !st.is_ok() {
                c.st = st;
                return;
            }
            c.st = fused_spill_put(c.fs, (*c.k).buf, (*c.k).len, val, mask);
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
            c.st = super::direct::try_pg(|| {
                fp((*c.g).dist_arg, set_idx, f_idx, s, val, mask);
            });
            return;
        }
        while mask != 0 {
            let bit = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let dslot = (*c.fg).dslots[bit];
            if (*c.set).nk == 0 {
                sift_dkey_reset(&mut *c.k);
                let st = crate::distinct::key::integer(&mut *c.k, val as i64);
                if !st.is_ok() {
                    c.st = st;
                    return;
                }
                c.st =
                    crate::leaf::dist::try_call_dist_put(c.g, c.set, dslot, (*c.k).buf, (*c.k).len);
            } else {
                c.st = crate::leaf::dist_rows::group_dist_add_pair(
                    c.g, c.set, dslot, c.k, s, val as i64,
                );
            }
            if !c.st.is_ok() {
                return;
            }
        }
    }
}
pub unsafe fn sift_r3_dt_tiered_drain_slot(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(dt_tiered_drain_slot(g, set, slot), err) }
}
pub(crate) unsafe fn dt_tiered_drain_slot(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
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
        sift_dkey_init(&raw mut k, (*g).cx);
        let groups_in_pairs = crate::group::dist_ops::group_dist_groups_in_pairs(g, set);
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
                st: Ok(()),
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
                let tag = tiered_tag(&*(acc));
                if groups_in_pairs && tag == 0 {
                    let st = crate::group::dist_ops::group_dist_note_group(g, set, s);
                    if !st.is_ok() {
                        sift_dkey_free(&raw mut k);
                        return st;
                    }
                } else {
                    ctx.s = s;
                    let st = super::direct::try_pg(|| {
                        crate::pipe::pg_exec::sift_tiered_drain_acc(
                            ts.cast(),
                            acc.cast(),
                            drain_tiered_cb as *const () as *mut c_void,
                            (&raw mut ctx).cast::<c_void>(),
                        );
                    });
                    if !st.is_ok() || !ctx.st.is_ok() {
                        sift_dkey_free(&raw mut k);
                        return if !st.is_ok() { st } else { ctx.st };
                    }
                }
            }
            *(*set).dstate.tier.add(slot as usize) = DIST_TIER_IDLE;
        }
        if !(*set).dstate.gflat.is_null() && !(*(*set).dstate.gflat.add(slot as usize)).is_null() {
            let st = crate::leaf::dist_rows::try_drain_gflat_slot(g, set, slot, &raw mut k, 5);
            if !st.is_ok() {
                sift_dkey_free(&raw mut k);
                return st;
            }
        }
        sift_dkey_free(&raw mut k);
        if !ts.is_null() {
            group_dist_note_peak(g.cast());
            let _ = super::direct::try_pg(|| {
                crate::pipe::pg_exec::sift_tiered_free(ts.cast());
            });
            *(*set).dstate.tiered.add(slot as usize) = ptr::null_mut();
        }
        Ok(())
    }
}
struct TryRunEmitWithByGidArgs<'a0> {
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    need_by_gid: bool,
    by_gid_io: &'a0 mut *mut *const CSiftAggSlot64,
    op: u32,
    sub_op: u64,
    target: *mut c_void,
    cb: *mut c_void,
    avail: u64,
    fg: *const crate::group::abi::CAggFusedGroup,
    off: u32,
}
unsafe fn try_run_emit_with_by_gid(
    TryRunEmitWithByGidArgs {
        g,
        set,
        need_by_gid,
        by_gid_io,
        op,
        sub_op,
        target,
        cb,
        avail,
        fg,
        off,
    }: TryRunEmitWithByGidArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if need_by_gid && (*by_gid_io).is_null() {
            crate::group::dist_ops::group_dist_slots_by_gid(&(*set).ht, by_gid_io)?;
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
            st: Ok(()),
        };
        if op == LeafOp::Du64gOp as u32 {
            super::direct::try_pg(|| {
                crate::pipe::pg_exec::sift_du64g_set_budget(target.cast(), avail);
                crate::pipe::pg_exec::sift_du64g_groups(target.cast(), cb, (&raw mut ctx).cast());
            })
        } else {
            SiftAggLeafArgs::new(&[target, cb, (&raw mut ctx).cast()], &[sub_op, avail], &[])
                .dispatch(op)
                .map(|_| ())
        }?;
        ctx.st
    }
}
pub(crate) unsafe fn dt_gflat_emit(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    k: i32,
    by_gid_io: &mut *mut *const CSiftAggSlot64,
    avail: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let agg_i = *(*g).dagg.add(k as usize) as usize;
        try_run_emit_with_by_gid(TryRunEmitWithByGidArgs {
            g,
            set,
            need_by_gid: (*set).ht.inline_ext,
            by_gid_io,
            op: LeafOp::Du64gOp as u32,
            sub_op: 3,
            target: *(*set).dstate.gflat.add(k as usize),
            cb: tier3_emit_cb as *const () as *mut c_void,
            avail,
            fg: ptr::null(),
            off: *(*g).off.add(agg_i),
        })
    }
}
pub(crate) unsafe fn dt_fused_finish_one(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    by_gid_io: &mut *mut *const CSiftAggSlot64,
    avail: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        try_run_emit_with_by_gid(TryRunEmitWithByGidArgs {
            g,
            set,
            need_by_gid: (*set).nk > 0 && (*set).ht.inline_ext,
            by_gid_io,
            op: LeafOp::FusedOp as u32,
            sub_op: 2,
            target: *(*set).dstate.fused.add(f as usize),
            cb: fused_finish_cb as *const () as *mut c_void,
            avail,
            fg: (*g).fused_plan.add(f as usize),
            off: 0,
        })
    }
}
pub(crate) unsafe fn dt_fused_spill_finish(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    fs: *mut c_void,
    avail: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let w = &*fs.cast::<FusedSpillWrap>();
        let fg = (*g).fused_plan.add(f as usize);
        let (mut nparts, mut part) = (0u32, 0u32);
        loop {
            crate::abi::pg_leaves::check_interrupts()?;
            crate::distinct::fused_spill::fused_spill_finish_part(w.rs, part, avail, &mut nparts)?;
            let (mut prefix, mut plen, mut mask) = (ptr::null(), 0u32, 0u64);
            while sift_rs_fused_spill_next_emit(w.rs, &mut prefix, &mut plen, &mut mask) {
                crate::group::dist::group_dist_emit_mask(g, set, fg, prefix, plen, mask)?;
            }
            if part >= nparts {
                break;
            }
            part += 1;
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_dt_row_to_dist(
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
pub(crate) unsafe fn dt_fused_spill_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    avail: u64,
    fs_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    match unsafe { crate::leaf::dist_tiered::ensure_fused_spill(g, set, f, Some(avail)) } {
        Ok(fs) => {
            *fs_out = fs;
            Ok(())
        }
        Err(st) => Err(st),
    }
}
pub(crate) unsafe fn dt_fused_flush_to_dist(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fd = *(*set).dstate.fused.add(f as usize);
        if fd.is_null() {
            return Ok(());
        }
        group_dist_note_peak(g.cast());
        let mut k = CSiftBytes {
            cx: ptr::null_mut(),
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        sift_dkey_init(&raw mut k, (*g).cx);
        let mut by_gid = ptr::null_mut();
        if (*set).nk > 0 {
            let st = crate::group::dist_ops::group_dist_slots_by_gid(&(*set).ht, &mut by_gid);
            if !st.is_ok() {
                sift_dkey_free(&raw mut k);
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
            st: Ok(()),
        };
        let cb: *mut c_void = if (*g).dist_put.is_some() {
            fused_flush_cb as *const () as *mut c_void
        } else {
            match crate::leaf::dist_tiered::ensure_fused_spill(g, set, f, None) {
                Ok(fs) => {
                    ctx.fs = fs;
                    fused_drain_spill_cb as *const () as *mut c_void
                }
                Err(st) => {
                    sift_pg_base::guard::free_opt(by_gid);
                    sift_dkey_free(&raw mut k);
                    return Err(st);
                }
            }
        };
        let a = SiftAggLeafArgs::new(&[fd, cb, (&raw mut ctx).cast()], &[3], &[]);
        let st = a.dispatch(LeafOp::FusedOp as u32).map(|_| ());
        sift_pg_base::guard::free_opt(by_gid);
        sift_dkey_free(&raw mut k);
        group_dist_note_peak(g.cast());
        if !st.is_ok() { st } else { ctx.st }
    }
}
pub(crate) unsafe fn dt_fused_create(
    cx: *mut HostMemCtx,
    avail: u64,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let [_, value, ..] = SiftAggLeafArgs::new(&[cx.cast()], &[0, avail], &[])
            .dispatch(LeafOp::FusedOp as u32)?
            .p;
        *out = value;
    }
    Ok(())
}
pub(crate) unsafe fn dt_fused_add_batch(
    fd: *mut c_void,
    gids: *const u32,
    vals: *const u64,
    masks: *const u64,
    n: u32,
    done_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let [_, _, value, ..] = SiftAggLeafArgs::new(
            &[
                fd,
                gids.cast_mut().cast(),
                vals.cast_mut().cast(),
                masks.cast_mut().cast(),
            ],
            &[1, n.into()],
            &[],
        )
        .dispatch(LeafOp::FusedOp as u32)?
        .u;
        *done_out = value as u32;
    }
    Ok(())
}
pub unsafe fn sift_r3_dt_fused_emit_mask_to_dist(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    s: *const CSiftAggSlot64,
    val: u64,
    mask: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(dt_fused_emit_mask_to_dist(g, set, f, s, val, mask), err) }
}
pub(crate) unsafe fn dt_fused_emit_mask_to_dist(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    f: i32,
    s: *const CSiftAggSlot64,
    val: u64,
    mut mask: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fg = (*g).fused_plan.add(f as usize);
        let k = &raw mut (*g).dkey;
        if let Some(fp) = (*g).dist_fused_put {
            let set_idx = set.offset_from((*g).set) as u32;
            return super::direct::try_pg(|| {
                fp((*g).dist_arg, set_idx, (f as u64) as u32, s, val, mask);
            });
        }
        if (*g).dist_put.is_none() {
            let fs = match crate::leaf::dist_tiered::ensure_fused_spill(g, set, f, None) {
                Ok(v) => v,
                Err(st) => return Err(st),
            };
            if (*set).nk == 0 {
                return fused_spill_put(fs, ptr::null(), 0, val, mask);
            }
            group_dist_put_slot_prefix(g, set, k, s)?;
            return fused_spill_put(fs, (*k).buf, (*k).len, val, mask);
        }
        while mask != 0 {
            let bit = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let dslot = (*fg).dslots[bit];
            if (*set).nk == 0 {
                sift_dkey_reset(&mut *k);
                let st = crate::distinct::key::integer(&mut *k, val as i64);
                st?;
                crate::leaf::dist::try_call_dist_put(g, set, dslot, (*k).buf, (*k).len)
            } else {
                crate::leaf::dist_rows::group_dist_add_pair(g, set, dslot, k, s, val as i64)
            }?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn dt_fused_spill_put_pfx(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    fs: *mut c_void,
    prefix: *const u8,
    plen: u32,
    val: u64,
    mask: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*set).nk == 0 {
            return fused_spill_put(fs, ptr::null(), 0, val, mask);
        }
        let k = &raw mut (*g).dkey;
        sift_dkey_reset(&mut *k);
        crate::leaf::dist::try_bytes_put_raw(
            &mut *k,
            (&raw const plen).cast(),
            size_of::<u32>() as u32,
        )?;
        crate::leaf::dist::try_bytes_put_raw(&mut *k, prefix, plen)?;
        fused_spill_put(fs, (*k).buf, (*k).len, val, mask)
    }
}
