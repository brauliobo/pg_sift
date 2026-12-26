//! Direct Rust implementations for `agg_exec_host_dist.c`, `SiftDistinct` /
//! `SiftFusedSpill` handles, and `agg_exec_host_first.c` tiered/fused distinct.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_plan_ffi::distinct_tiered::sift_tiered_finalize;
use crate::agg1_exec_ffi::distinct_exact_ffi::{
    sift_rs_distinct_add, sift_rs_distinct_bytes, sift_rs_distinct_count, sift_rs_distinct_create,
    sift_rs_distinct_drop, sift_rs_distinct_drop_mem, sift_rs_distinct_finish,
    sift_rs_distinct_group_keys, sift_rs_distinct_next_group, sift_rs_distinct_next_value,
    sift_rs_distinct_reset, sift_rs_distinct_set_budget, sift_rs_distinct_stats,
    sift_rs_distinct_visit_values,
};
use crate::agg1_exec_ffi::distinct_fused_spill::{
    sift_rs_fused_spill_drop, sift_rs_fused_spill_drop_mem, sift_rs_fused_spill_stats,
};
use crate::agg1_exec_ffi::group_fast::{CSiftInlineKey16, sift_pack_key};
use crate::agg1_exec_ffi::group_rec::CSiftAggStrIn;
use crate::agg1_exec_ffi::group_summary::group_dist_note_peak;
use crate::agg1_exec_ffi::{
    CAggAcc, CSiftDistinctStats, SAGG_C_F64, agg_class_of_oid, set_err, vec_int_at,
};
use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};
use crate::flip5_agg_exec::distinct_key::{
    sift_dkey_free, sift_dkey_init, sift_dkey_reset, sift_rs_dkey_bytes, sift_rs_dkey_i64,
    sift_rs_dkey_vec,
};
use crate::flip5_agg_exec::ht::{
    sift_rs_ht_reserve, sift_rs_ht_upsert_batch, sift_rs_ht_upsert_wide,
};
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::r3_aex_ffi::group_abi::{
    CAggDictSlot, CAggFusedGroup, CAggSet, CSiftAggGroup, CSiftBytes,
};
use crate::r3_aex_ffi::group_dist::{
    AggDistKeyFn, CSiftDictSrc, dist_valued, group_dist_key_hash, sift_rs_group_dist_dist_of,
    sift_rs_group_dist_emit_mask, sift_rs_group_dist_key_equal,
};
use crate::r3_aex_ffi::group_dist_ops::{
    sift_rs_group_dist_note_group, sift_rs_group_dist_slots_by_gid,
};
use crate::r3_aex_ffi::group_dist_tiered::{
    DIST_TIER_ACTIVE, DIST_TIER_IDLE, DIST_TIER_MOVED, group_dist_live_bytes, sift_ht_ext_ptr,
};
use crate::r3_aex_ffi::group_spill::{
    sift_rs_group_keys_put, sift_rs_group_keys_take, sift_rs_group_slot_of,
};
use crate::r3_aex_ffi::group_spill_ops::sift_rs_group_spill_if_over;
use crate::r3_aex_ffi::sift_r3_mcxt_switch;
use crate::r3_apv_ffi::group_ffi::sift_rs_group_append_key_str;

use super::{
    LOP_DICTSEEN_OP, LOP_DIST_CALLBACK_OP, LOP_DKEY_DATUM, LOP_DU64_OP, LOP_DU64G_OP, LOP_FUSED_OP,
    LOP_GENKEYS_OP, LOP_GROUP_CALL_CB, LOP_HBYTES_OP, LOP_TIERED_OP, LQ_CHECK_INTERRUPTS,
    LQ_FN_PTR, LQ_GENKEYS_IS, LQ_HASH_BUDGET, LQ_OWN_DROP, LQ_OWN_REG, LQ_TX_LIVE, SiftAggLeafArgs,
    leaf_op, leaf_q,
};

// ---- Internal Rust handle for `SiftDistinct` (zero external C callers) ----

struct DistinctWrap {
    cx: *mut HostMemCtx,
    own: *mut c_void,
    rs: *mut c_void,
    pub(super) set: *mut CAggSet,
    grouped: bool,
    has_visit: bool,
}

unsafe extern "C" fn distinct_wrap_drop(p: *mut c_void) {
    if !p.is_null() {
        let w = unsafe { Box::from_raw(p.cast::<DistinctWrap>()) };
        unsafe { super::drop_tx_guarded(w.rs, sift_rs_distinct_drop, sift_rs_distinct_drop_mem) };
    }
}

pub(crate) unsafe fn sift_distinct_bytes(d: *const c_void) -> u64 {
    // SAFETY: `d` is a `DistinctWrap` created by `sift_r3_dist_create_for_set`.
    unsafe { sift_rs_distinct_bytes((*d.cast::<DistinctWrap>()).rs) }
}

pub(crate) unsafe fn sift_distinct_count(d: *const c_void, slot: u32) -> u64 {
    // SAFETY: `d` is a valid `DistinctWrap`.
    unsafe { sift_rs_distinct_count((*d.cast::<DistinctWrap>()).rs, slot) }
}

pub(crate) unsafe fn sift_distinct_set_budget(d: *mut c_void, b: u64) {
    // SAFETY: `d` is a valid `DistinctWrap`.
    unsafe { sift_rs_distinct_set_budget((*d.cast::<DistinctWrap>()).rs, b) }
}

pub(crate) unsafe fn sift_distinct_reset(d: *mut c_void) {
    // SAFETY: `d` is a valid `DistinctWrap`.
    unsafe { sift_rs_distinct_reset((*d.cast::<DistinctWrap>()).rs) }
}

pub(crate) unsafe extern "C" fn sift_distinct_free(d: *mut c_void) {
    if d.is_null() {
        return;
    }
    // SAFETY: `sift_rs_owned_drop` invokes `distinct_wrap_drop` once and unregisters callback.
    let own = unsafe { (*d.cast::<DistinctWrap>()).own };
    unsafe { leaf_q(LQ_OWN_DROP, own, ptr::null(), 0) };
}

pub(crate) unsafe fn sift_distinct_stats(d: *const c_void) -> *const CSiftDistinctStats {
    // SAFETY: `CSiftDistinctFullStats` has `CSiftDistinctStats` as its leading prefix.
    unsafe { sift_rs_distinct_stats((*d.cast::<DistinctWrap>()).rs).cast() }
}

// ---- Internal Rust handle for `SiftFusedSpill` (zero external C callers) ----

pub(super) struct FusedSpillWrap {
    pub(super) cx: *mut HostMemCtx,
    pub(super) own: *mut c_void,
    pub(super) rs: *mut c_void,
}

pub(super) unsafe extern "C" fn fused_spill_wrap_drop(p: *mut c_void) {
    if !p.is_null() {
        let w = unsafe { Box::from_raw(p.cast::<FusedSpillWrap>()) };
        unsafe {
            super::drop_tx_guarded(w.rs, sift_rs_fused_spill_drop, sift_rs_fused_spill_drop_mem)
        };
    }
}

pub(crate) unsafe extern "C" fn sift_fused_spill_free(fs: *mut c_void) {
    if fs.is_null() {
        return;
    }
    // SAFETY: invokes `fused_spill_wrap_drop` once via PG owned callback drop.
    let own = unsafe { (*fs.cast::<FusedSpillWrap>()).own };
    unsafe { leaf_q(LQ_OWN_DROP, own, ptr::null(), 0) };
}

pub(crate) unsafe fn sift_fused_spill_stats(
    fs: *const c_void,
    puts: *mut u64,
    bytes: *mut u64,
    parts: *mut u64,
    peak: *mut u64,
) {
    if !fs.is_null() {
        // SAFETY: `fs` is a valid `FusedSpillWrap`.
        unsafe {
            sift_rs_fused_spill_stats((*fs.cast::<FusedSpillWrap>()).rs, puts, bytes, parts, peak)
        };
    }
}

// ---- Small pure helpers shared by distinct & tiered distinct ----

#[inline]
fn pack_hash(ik: &CSiftInlineKey16) -> u64 {
    sift_ht::hash1(ik.u64s[0] ^ sift_ht::hash1(ik.u64s[1]))
}

#[inline]
pub(super) unsafe fn bytes_put_raw(
    k: *mut CSiftBytes,
    src: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: appends raw bytes directly via `flip5_agg_exec::distinct_key::sift_bytes_put_rs` or `leaf_op`.
    unsafe {
        crate::flip5_agg_exec::distinct_key::bytes_append(
            &mut *k.cast(),
            core::slice::from_raw_parts(src, len as usize),
            err,
        )
        .err()
        .unwrap_or(SiftStatus::Ok)
    }
}

unsafe fn dkey_append_vec(
    k: *mut CSiftBytes,
    v: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut need_datum = false;
    // SAFETY: encodes vector element into `k` directly in Rust.
    let st =
        unsafe { sift_rs_dkey_vec(k.cast(), v, u32::from(r), ptr::null(), &mut need_datum, err) };
    if !st.is_ok() || !need_datum {
        return st;
    }
    let mut a = SiftAggLeafArgs::default();
    a.p[0] = k.cast();
    a.p[1] = v.cast_mut().cast();
    a.u[0] = u64::from(r);
    unsafe { leaf_op(LOP_DKEY_DATUM, &mut a, err) }
}

pub(super) unsafe fn dkey_append_row(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    j: i32,
    argvec: *const *mut CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `g`, `a`, `argvec` are valid.
    unsafe {
        let st = dkey_append_vec(&raw mut (*g).dkey, *argvec.add(j as usize), r, err);
        if !st.is_ok() {
            return st;
        }
        let nx = (*a).nxcols;
        if nx > 0 {
            let mut base = 2 * (*(*g).spec).naggs;
            for ii in 0..j as usize {
                base += (*(*(*g).spec).agg.add(ii)).nxcols;
            }
            for c in 0..nx {
                let st =
                    dkey_append_vec(&raw mut (*g).dkey, *argvec.add((base + c) as usize), r, err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        SiftStatus::Ok
    }
}

pub(super) unsafe fn call_dist_put(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    buf: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `g->dist_put` inside `SIFT_HOST_TRY` or calls `sift_r3_dist_add_raw`.
    unsafe {
        if let Some(put_fn) = (*g).dist_put {
            let set_idx = set.offset_from((*g).set) as u32;
            return super::leaf_void(
                LOP_GROUP_CALL_CB,
                &[
                    put_fn as *const () as *mut c_void,
                    (*g).dist_arg,
                    buf.cast_mut().cast(),
                ],
                &[0, u64::from(set_idx), u64::from(slot), u64::from(len)],
                &[],
                err,
            );
        }
        let mut d: *mut c_void = ptr::null_mut();
        let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        sift_r3_dist_add_raw(d, slot, buf.cast(), len, err)
    }
}

// ---- `agg_exec_host_dist.c` replacements ----

pub(crate) unsafe fn sift_r3_dist_hash_budget() -> u64 {
    unsafe { leaf_q(LQ_HASH_BUDGET, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_dist_genkeys_is(gkeys: *const c_void, k: i32) -> bool {
    unsafe { leaf_q(LQ_GENKEYS_IS, gkeys, ptr::null(), i64::from(k)) != 0 }
}

pub(crate) unsafe fn sift_r3_dist_genkeys_equal(
    gkeys: *mut c_void,
    k: i32,
    pa: *mut *const u8,
    pb: *mut *const u8,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_bool(
            LOP_GENKEYS_OP,
            &[gkeys, pa.cast(), pb.cast()],
            &[0],
            &[i64::from(k)],
            1,
            eq_out,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dist_group_state(
    set: *mut CAggSet,
    prefix: *const u8,
    plen: u32,
    out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: mirrors `r3_dist_group_state_raw` directly in Rust.
    unsafe {
        let sref = &mut *set;
        let g = sref.owner;
        let mut nulls = 0u64;
        ptr::copy_nonoverlapping(prefix, (&raw mut nulls).cast::<u8>(), size_of::<u64>());
        if !(*g).gkeys.is_null() {
            let mut keys = prefix.add(2 * size_of::<u64>()).cast::<c_char>();
            let mut slot: *mut c_void = ptr::null_mut();
            let st = sift_rs_group_keys_take(
                g.cast(),
                set.cast(),
                (&raw mut sref.ht).cast(),
                nulls,
                &mut keys,
                &mut slot,
                err,
            );
            if !st.is_ok() {
                return st;
            }
            *out = sift_ht_ext_ptr(&sref.ht, slot.cast());
            return SiftStatus::Ok;
        }
        let st = sift_rs_ht_reserve(&raw mut sref.ht, 1, err);
        if !st.is_ok() {
            return st;
        }
        let mut slot: *mut CSiftAggSlot64 = ptr::null_mut();
        if sref.wide {
            let key = prefix.add(size_of::<u64>());
            let klen = plen - size_of::<u64>() as u32;
            let h = sift_ht::hash1(
                sift_ht::hash_bytes(core::slice::from_raw_parts(key, klen as usize)) ^ nulls,
            );
            let mut found = false;
            let st = sift_rs_ht_upsert_wide(
                &raw mut sref.ht,
                h,
                key.cast(),
                klen,
                nulls,
                false,
                &mut found,
                &mut slot,
                err,
            );
            if !st.is_ok() {
                return st;
            }
        } else if sref.packed {
            let mut ik = CSiftInlineKey16 { u64s: [0; 2] };
            ptr::copy_nonoverlapping(
                prefix.add(size_of::<u64>()),
                (&raw mut ik).cast::<u8>(),
                size_of::<CSiftInlineKey16>(),
            );
            let h = pack_hash(&ik);
            let key_u64 = [ik.u64s[0], ik.u64s[1]];
            let mut created = 0u32;
            let st = sift_rs_ht_upsert_batch(
                &raw mut sref.ht,
                &h,
                &key_u64,
                1,
                &mut slot,
                &mut created,
                err,
            );
            if !st.is_ok() {
                return st;
            }
        } else {
            let mut k0 = 0i64;
            ptr::copy_nonoverlapping(
                prefix.add(size_of::<u64>()),
                (&raw mut k0).cast::<u8>(),
                size_of::<i64>(),
            );
            let key_u64 = [k0 as u64, nulls];
            let h = sift_ht::hash1(k0 as u64);
            let mut created = 0u32;
            let st = sift_rs_ht_upsert_batch(
                &raw mut sref.ht,
                &h,
                &key_u64,
                1,
                &mut slot,
                &mut created,
                err,
            );
            if !st.is_ok() {
                return st;
            }
        }
        *out = sift_ht_ext_ptr(&sref.ht, slot);
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_dist_spill_if_over(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_group_spill_if_over(g.cast(), err) }
}

pub(crate) unsafe fn sift_r3_dist_create_for_set(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    budget: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates `DistinctWrap` backed by `sift_rs_distinct_create` and registers PG cleanup.
    unsafe {
        let grouped = (*set).nk > 0;
        let rs = sift_rs_distinct_create((*g).cx, budget, grouped);
        if rs.is_null() {
            set_err(
                err,
                SiftStatus::ErrOom,
                "out of memory creating distinct set",
            );
            return SiftStatus::ErrOom;
        }
        if grouped && !(*g).gkeys.is_null() {
            sift_rs_distinct_group_keys(
                rs,
                Some(group_dist_key_hash),
                Some(sift_rs_group_dist_key_equal),
                set.cast(),
            );
        }
        let has_visit = !(*g).dvalued.is_null();
        if has_visit {
            sift_rs_distinct_visit_values(rs, (*g).dvalued, (*g).dvalued_words, true);
        }
        let wrap = Box::into_raw(Box::new(DistinctWrap {
            cx: (*g).cx,
            own: ptr::null_mut(),
            rs,
            set,
            grouped,
            has_visit,
        }));
        (*wrap).own = register_owned_wrap((*g).cx, wrap.cast(), distinct_wrap_drop);
        *out = wrap.cast();
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_dist_add_raw(
    d: *mut c_void,
    slot: u32,
    key: *const c_void,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `d->cx` and calls `sift_rs_distinct_add` directly.
    unsafe {
        let w = &mut *d.cast::<DistinctWrap>();
        let old = sift_r3_mcxt_switch(w.cx);
        let st = sift_rs_distinct_add(w.rs, slot, key.cast(), len, err);
        sift_r3_mcxt_switch(old);
        st
    }
}

pub(crate) unsafe fn sift_r3_dist_add_u64(
    d: *mut c_void,
    slot: u32,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_r3_dist_add_raw(
            d,
            slot,
            (&raw const val).cast(),
            size_of::<u64>() as u32,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_dist_add_dkey(
    d: *mut c_void,
    slot: u32,
    k: *const CSiftBytes,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_dist_add_raw(d, slot, (*k).buf.cast(), (*k).len, err) }
}

pub(crate) unsafe fn sift_r3_dist_finish_d(d: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: finishes `RsDistinct`, then drains emitted groups and visited values directly in Rust.
    unsafe {
        let w = &mut *d.cast::<DistinctWrap>();
        let st = sift_rs_distinct_finish(w.rs, err);
        if !st.is_ok() {
            return st;
        }
        let set = w.set;
        let g = (*set).owner;
        if w.grouped {
            let (mut slot, mut ptr_p, mut len, mut cnt) = (0u32, ptr::null(), 0u32, 0u64);
            while sift_rs_distinct_next_group(w.rs, &mut slot, &mut ptr_p, &mut len, &mut cnt) {
                if dist_valued(&*g, slot) {
                    continue;
                }
                let mut state = ptr::null_mut();
                let st = sift_r3_dist_group_state(set, ptr_p, len, &mut state, err);
                if !st.is_ok() {
                    return st;
                }
                if slot < (*g).ndist as u32 {
                    let agg_i = *(*g).dagg.add(slot as usize) as usize;
                    let acc = state.add(*(*g).off.add(agg_i) as usize).cast::<CAggAcc>();
                    (*acc).v0 = (*acc).v0.wrapping_add(cnt);
                }
                let st = sift_rs_group_spill_if_over(g.cast(), err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        if w.has_visit {
            let (mut slot, mut ptr_k, mut len) = (0u32, ptr::null(), 0u32);
            while sift_rs_distinct_next_value(w.rs, &mut slot, &mut ptr_k, &mut len) {
                let st = value_visit_one(g, set, slot, ptr_k, err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        SiftStatus::Ok
    }
}

unsafe fn value_visit_one(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: mirrors `r3_value_visit_cb` directly in Rust.
    unsafe {
        let agg_idx = *(*g).dagg.add(slot as usize) as usize;
        let a = (*(*g).spec).agg.add(agg_idx);
        let (acc, valp) = if (*set).nk == 0 {
            ((*set).plain.add(agg_idx), k)
        } else {
            let mut plen = 0u32;
            ptr::copy_nonoverlapping(k, (&raw mut plen).cast::<u8>(), size_of::<u32>());
            let mut state = ptr::null_mut();
            let st = sift_r3_dist_group_state(set, k.add(size_of::<u32>()), plen, &mut state, err);
            if !st.is_ok() {
                return st;
            }
            (
                state.add(*(*g).off.add(agg_idx) as usize).cast::<CAggAcc>(),
                k.add(size_of::<u32>() + plen as usize),
            )
        };
        let mut x = 0i64;
        ptr::copy_nonoverlapping(valp.add(1), (&raw mut x).cast::<u8>(), size_of::<i64>());
        if agg_class_of_oid((*a).arg.typid) == SAGG_C_F64 {
            let d = f64::from_bits(x as u64);
            let mut leaf = SiftAggLeafArgs::default();
            leaf.u[0] = 0; // group_sum_f64
            leaf.p[0] = acc.cast();
            leaf.p[1] = a.cast();
            leaf.u[1] = d.to_bits();
            let st = leaf_op(LOP_DIST_CALLBACK_OP, &mut leaf, err);
            if !st.is_ok() {
                return st;
            }
        } else {
            let s = ((i128::from((*acc).v1)) << 64) | i128::from((*acc).v0);
            let sum = s.wrapping_add(i128::from(x));
            (*acc).v0 = sum as u64;
            (*acc).v1 = (sum >> 64) as i64;
        }
        (*acc).n += 1;
        if (*set).nk > 0 {
            return sift_rs_group_spill_if_over(g.cast(), err);
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_dist_flat_create(
    cx: *mut HostMemCtx,
    budget: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_out_ptr(LOP_DU64_OP, &[cx.cast()], &[0, budget], &[], 1, out, err) }
}

pub(crate) unsafe fn sift_r3_dist_flat_add_u64(
    flat: *mut c_void,
    vals: *const u64,
    n: u32,
    done_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::leaf_out_u32(
            LOP_DU64_OP,
            &[flat, vals.cast_mut().cast()],
            &[1, u64::from(n)],
            &[],
            2,
            done_out,
            err,
        )
    }
}

pub(super) unsafe fn register_owned_wrap(
    cx: *mut HostMemCtx,
    wrap: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> *mut c_void {
    unsafe {
        leaf_q(
            LQ_OWN_REG,
            cx.cast(),
            wrap,
            drop_fn as *const () as usize as i64,
        ) as usize as *mut c_void
    }
}

struct FlatMoveCtx {
    d: *mut c_void,
    slot: u32,
    pub(super) st: SiftStatus,
    err: *mut SiftErrBuf,
}

unsafe extern "C" fn move_value_cb(arg: *mut c_void, v: u64) {
    // SAFETY: `arg` points to `FlatMoveCtx`.
    let c = unsafe { &mut *arg.cast::<FlatMoveCtx>() };
    if c.st.is_ok() {
        c.st = unsafe { sift_r3_dist_add_u64(c.d, c.slot, v, c.err) };
    }
}

pub(crate) unsafe fn sift_r3_dist_flat_move(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: drains `set->dstate.flat[slot]` into `group_dist_dist_of(g, set)` and frees flat.
    unsafe {
        let mut d = ptr::null_mut();
        let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        let flat_p = (*set).dstate.flat.add(slot as usize);
        let mut ctx = FlatMoveCtx {
            d,
            slot,
            st: SiftStatus::Ok,
            err,
        };
        let st = super::leaf_void(
            LOP_DU64_OP,
            &[
                *flat_p,
                move_value_cb as *const () as *mut c_void,
                (&raw mut ctx).cast(),
            ],
            &[2],
            &[],
            err,
        );
        if !st.is_ok() {
            return st;
        }
        if !ctx.st.is_ok() {
            return ctx.st;
        }
        group_dist_note_peak(g.cast());
        let st = super::leaf_void(LOP_DU64_OP, &[*flat_p], &[3], &[], err);
        *flat_p = ptr::null_mut();
        *(*set).dstate.flat_moved.add(slot as usize) = true;
        st
    }
}
