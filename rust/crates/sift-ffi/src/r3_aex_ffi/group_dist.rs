//! Live C-ABI replacement for `src/agg/group/dist.c` (988 LOC) — init, emit_mask,
//! key_hash/equal, dist_of, flat_add, dict slots, and plain distinct.

pub(crate) use crate::flip5_agg_exec::dictseen::sift_dictseen_fits;
pub(crate) use crate::flip5_agg_exec::distinct_key::{sift_dkey_free, sift_dkey_init};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::VEC_LEN;

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DICT32};
use crate::agg1_exec_ffi::{
    CAggAcc, CSiftDistinctStats, CSiftKeyDict, SAGG_AVG_DISTINCT, SAGG_C_BOOL, SAGG_C_I32,
    SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT_DISTINCT, SAGG_SUM_DISTINCT, agg_class_of_oid,
    agg_col_class, agg_kind_distinct, alloc_pg_bytes, set_err, vec_int_at, vec_is_valid,
};
use crate::flip5_agg_exec::CSiftAggSlot64;

use super::agg_abi::CSiftAggCall;
use super::group_abi::{CAggDictSlot, CAggFusedGroup, CAggSet, CSiftAggGroup, CSiftBytes};
use super::group_dist_tiered::{
    DIST_PHASE_FINISHED, group_dist_live_bytes, sift_rs_group_dist_fused_init,
};

/// C-ABI mirror of `SiftDictSrc` (`src/agg/dictseen.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDictSrc {
    pub r#gen: u64,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const u8,
}

/// Wire header of a grouped generic distinct key `(plen, nulls, hash)`.
#[repr(C, packed)]
#[derive(Copy, Clone)]
struct DistKeyHdr {
    plen: u32,
    nulls: u64,
    hash: u64,
}

pub(crate) type AggDistKeyFn = unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32);

pub(crate) use super::leaf::{
    sift_distinct_bytes, sift_distinct_count, sift_distinct_free, sift_distinct_reset,
    sift_distinct_set_budget, sift_distinct_stats, sift_r3_dist_add_dkey, sift_r3_dist_add_raw,
    sift_r3_dist_add_u64, sift_r3_dist_create_for_set, sift_r3_dist_dict_batch,
    sift_r3_dist_dict_create, sift_r3_dist_dict_drain_one, sift_r3_dist_dict_exact,
    sift_r3_dist_dict_part, sift_r3_dist_dict_rows, sift_r3_dist_finish_add_fn,
    sift_r3_dist_finish_d, sift_r3_dist_flat_add_u64, sift_r3_dist_flat_create,
    sift_r3_dist_flat_move, sift_r3_dist_fold_value_pg, sift_r3_dist_genkeys_equal,
    sift_r3_dist_genkeys_is, sift_r3_dist_gflat_add_batch, sift_r3_dist_gflat_create,
    sift_r3_dist_gflat_move, sift_r3_dist_group_state, sift_r3_dist_hash_budget,
    sift_r3_dist_plain_row, sift_r3_dist_put_slot_prefix_pg, sift_r3_dist_row_to_dist_pg,
    sift_r3_dist_spill_if_over,
};

#[inline]
pub(crate) unsafe extern "C" fn sift_du64_count(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDistinctU64`.
    unsafe { crate::agg_core_b_ffi::pg_exec::sift_du64_count(d.cast()) }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_du64_free(d: *mut c_void) {
    // SAFETY: `d` is null or a valid `CSiftDistinctU64`.
    unsafe { crate::agg_core_b_ffi::pg_exec::sift_du64_free(d.cast()) }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_dictseen_count(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDictSeen`.
    unsafe { crate::agg_core_b_ffi::shells::sift_dictseen_count(d.cast()) }
}

#[inline]
pub(crate) unsafe extern "C" fn sift_dictseen_free(d: *mut c_void) {
    // SAFETY: `d` is null or a valid `CSiftDictSeen`.
    unsafe { crate::agg_core_b_ffi::shells::sift_dictseen_free(d.cast()) }
}


#[inline]
const fn agg_kind_valued(kind: u32) -> bool {
    kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT
}

#[inline]
pub(crate) fn dist_by_row(a: &CSiftAggCall) -> bool {
    let cls = agg_col_class(a.arg.typid, a.arg.scale);
    a.nxcols > 0 || !matches!(cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL) || agg_kind_valued(a.kind)
}

#[inline]
pub(crate) unsafe fn dist_valued(g: &CSiftAggGroup, slot: u32) -> bool {
    let w = slot >> 6;
    if w >= g.dvalued_words {
        return false;
    }
    // SAFETY: `w < g.dvalued_words` is within `g.dvalued`.
    unsafe { ((*g.dvalued.add(w as usize) >> (slot & 63)) & 1) != 0 }
}

pub(crate) unsafe fn dist_set_budget(g: *const CSiftAggGroup, set: *const CAggSet) -> u64 {
    // SAFETY: computes dynamic per-set distinct budget.
    unsafe {
        let g_ref = &*g;
        let dist = (*set).dstate.dist;
        let self_b = if !dist.is_null() {
            sift_distinct_bytes(dist)
        } else {
            0
        };
        let live = group_dist_live_bytes(g.cast());
        let other = live.saturating_sub(self_b);
        let db = g_ref.dist_budget;
        let avail = db.saturating_sub(other);
        let grp_share = g_ref.budget.saturating_sub(db);
        let grp_excess = g_ref.tracked_group.saturating_sub(grp_share);
        let eb = g_ref.exec_budget;
        let room = if eb.is_null() || (*eb).total == u64::MAX {
            u64::MAX
        } else {
            let other_res = (*eb).reserved.saturating_sub(self_b + grp_excess);
            (*eb).total.saturating_sub(other_res)
        };
        let nsets = g_ref.nsets as u64;
        let share = if nsets <= 1 {
            db
        } else {
            avail.max((db / nsets).min(32 * 1024))
        };
        share.min(room).max(32 * 1024)
    }
}

/// Rust entrypoint for `group_dist_init`.
///
/// # Safety
/// `g`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_init(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: populates distinct slot maps, valued bitmask, budgets, and fused plan.
    unsafe {
        let g_ref = &mut *g;
        let spec = &*g_ref.spec;
        let naggs = spec.naggs;
        let aggs = spec.agg;
        let n_alloc = naggs.max(1) as usize;
        let Some((dslot, dagg)) = super::group_dist_ops::alloc_i32_pair(n_alloc, err) else {
            return SiftStatus::ErrOom;
        };
        g_ref.dslot = dslot;
        g_ref.dagg = dagg;
        let mut k = 0i32;
        let mut has_valued = false;
        for j in 0..naggs {
            *dslot.add(j as usize) = -1;
            let kind = (*aggs.add(j as usize)).kind;
            if agg_kind_distinct(kind) {
                *dagg.add(k as usize) = j;
                has_valued |= agg_kind_valued(kind);
                *dslot.add(j as usize) = k;
                k += 1;
            }
        }
        g_ref.ndist = k;
        if has_valued {
            let words = ((k + 63) / 64) as u32;
            let dv =
                alloc_pg_bytes(ptr::null_mut(), (words as usize) * 8, 8, true, err).cast::<u64>();
            if dv.is_null() {
                return SiftStatus::ErrOom;
            }
            g_ref.dvalued_words = words;
            g_ref.dvalued = dv;
            for i in 0..(k as usize) {
                let kind = (*aggs.add(*dagg.add(i) as usize)).kind;
                if agg_kind_valued(kind) {
                    *dv.add(i >> 6) |= 1u64 << (i & 63);
                }
            }
        }
        let dist_only = naggs == 1 && (*aggs).kind == SAGG_COUNT_DISTINCT && !dist_by_row(&*aggs);
        g_ref.dist_only = dist_only;
        let has_put = g_ref.dist_put.is_some();
        let budget = g_ref.budget;
        let hbudget = sift_r3_dist_hash_budget();
        g_ref.dist_budget = if k > 0 {
            if dist_only && !has_put {
                (budget / 4 * 3).min(hbudget / 4 * 3)
            } else {
                (budget / 2).min(hbudget / 2)
            }
        } else {
            0
        };
        let cx = g_ref.cx;
        sift_dkey_init((&raw mut g_ref.dkey).cast(), cx);
        sift_dkey_init((&raw mut g_ref.pkey).cast(), cx);
        sift_rs_group_dist_fused_init(g, err)
    }
}

/// Rust entrypoint for `group_dist_emit_mask`.
///
/// # Safety
/// `g`, `set`, `fg`, `prefix`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_emit_mask(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    fg: *const CAggFusedGroup,
    prefix: *const u8,
    plen: u32,
    mut mask: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: increments `v0` for every arm set in `mask`.
    unsafe {
        let nk = (*set).nk;
        let state = if nk == 0 {
            (*set).plain.cast::<u8>()
        } else {
            let mut st_ptr = ptr::null_mut();
            let st = sift_r3_dist_group_state(set, prefix, plen, &mut st_ptr, err);
            if !st.is_ok() {
                return st;
            }
            st_ptr
        };
        let off = (*g).off;
        let fg_ref = &*fg;
        while mask != 0 {
            let arm = mask.trailing_zeros() as usize;
            let agg_j = fg_ref.aggs[arm] as usize;
            let acc = state.add(*off.add(agg_j) as usize).cast::<CAggAcc>();
            (*acc).v0 += 1;
            mask &= mask - 1;
        }
        if nk > 0 {
            return sift_r3_dist_spill_if_over(g, err);
        }
    }
    SiftStatus::Ok
}

/// Extracts precomputed hash from a grouped generic distinct key.
///
/// # Safety
/// `key` must have at least 20 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_dist_key_hash(key: *const u8) -> u64 {
    // SAFETY: `key` begins with the packed `(plen, nulls, hash)` header.
    unsafe { ptr::read_unaligned(key.cast::<DistKeyHdr>()).hash }
}

/// Rust entrypoint for `group_dist_key_equal`.
///
/// # Safety
/// `arg`, `a`, `b`, `eq_out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_key_equal(
    arg: *mut c_void,
    a: *const u8,
    alen: u32,
    b: *const u8,
    blen: u32,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: compares grouped generic distinct keys `(plen, nulls, hash, keys, value)`.
    unsafe {
        let set = &*arg.cast::<CAggSet>();
        let g = &*set.owner;
        let ha = ptr::read_unaligned(a.cast::<DistKeyHdr>());
        let hb = ptr::read_unaligned(b.cast::<DistKeyHdr>());
        let aplen = ha.plen + 4;
        let bplen = hb.plen + 4;
        let va_len = (alen - aplen) as usize;
        let vb_len = (blen - bplen) as usize;
        if va_len != vb_len
            || core::slice::from_raw_parts(a.add(aplen as usize), va_len)
                != core::slice::from_raw_parts(b.add(bplen as usize), vb_len)
        {
            *eq_out = false;
            return SiftStatus::Ok;
        }
        let anulls = ha.nulls;
        if anulls != hb.nulls {
            *eq_out = false;
            return SiftStatus::Ok;
        }
        let mut pa = a.add(size_of::<DistKeyHdr>());
        let mut pb = b.add(size_of::<DistKeyHdr>());
        let nk = set.nk as usize;
        let gkeys = g.gkeys;
        let keys = (*g.spec).key;

        for i in 0..nk {
            if ((anulls >> i) & 1) != 0 {
                continue;
            }
            let k = set.kidx[i];
            if sift_r3_dist_genkeys_is(gkeys, k) {
                let mut eq = false;
                let st = sift_r3_dist_genkeys_equal(gkeys, k, &mut pa, &mut pb, &mut eq, err);
                if !st.is_ok() {
                    return st;
                }
                if !eq {
                    *eq_out = false;
                    return SiftStatus::Ok;
                }
                continue;
            }
            let typid = (*keys.add(k as usize)).typid;
            let len = if agg_class_of_oid(typid) == SAGG_C_TEXT {
                let la = ptr::read_unaligned(pa.cast::<u32>());
                let lb = ptr::read_unaligned(pb.cast::<u32>());
                if la != lb {
                    *eq_out = false;
                    return SiftStatus::Ok;
                }
                pa = pa.add(4);
                pb = pb.add(4);
                la as usize
            } else {
                8usize
            };
            if core::slice::from_raw_parts(pa, len) != core::slice::from_raw_parts(pb, len) {
                *eq_out = false;
                return SiftStatus::Ok;
            }
            pa = pa.add(len);
            pb = pb.add(len);
        }
        *eq_out = true;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_dist_of`.
///
/// # Safety
/// `g`, `set`, `out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_dist_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: lazily creates `set->dstate.dist`.
    unsafe {
        let ds = &mut (*set).dstate;
        if !ds.dist.is_null() {
            *out = ds.dist;
            return SiftStatus::Ok;
        }
        if ds.phase == DIST_PHASE_FINISHED {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "count distinct: a pair came after the counts reached the groups",
            );
            return SiftStatus::ErrInvariant;
        }
        let budget = dist_set_budget(g, set);
        let mut d = ptr::null_mut();
        let st = sift_r3_dist_create_for_set(g, set, budget, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        (*set).dstate.dist = d;
        *out = d;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn flat_add(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    vals: *const u64,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: inserts integers into ungrouped flat set, spilling to `SiftDistinct` on overflow.
    unsafe {
        let cx = (*g).cx;
        let nd = (*g).ndist as usize;
        let ds = &mut (*set).dstate;
        let st = super::group_dist_ops::ensure_dist_slot_pair(
            cx,
            &mut ds.flat,
            &mut ds.flat_moved,
            nd,
            err,
        );
        if !st.is_ok() {
            return st;
        }
        let flat_arr = (*set).dstate.flat;
        let moved_arr = (*set).dstate.flat_moved;
        let mut done = 0u32;
        if !*moved_arr.add(slot as usize) {
            let fslot = flat_arr.add(slot as usize);
            if (*fslot).is_null() {
                let db = (*g).dist_budget;
                let nsets = (*g).nsets as u64;
                let st = sift_r3_dist_flat_create(cx, db / (nsets * (nd as u64)), fslot, err);
                if !st.is_ok() {
                    return st;
                }
            }
            let st = sift_r3_dist_flat_add_u64(*fslot, vals, n, &mut done, err);
            if !st.is_ok() {
                return st;
            }
            if done == n {
                return SiftStatus::Ok;
            }
            let st = sift_r3_dist_flat_move(g, set, slot, err);
            if !st.is_ok() {
                return st;
            }
        }
        let mut d = ptr::null_mut();
        let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        for i in (done as usize)..(n as usize) {
            let st = sift_r3_dist_add_u64(d, slot, *vals.add(i), err);
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn dict_slot_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    out: &mut *mut CAggDictSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: lazily initializes `dstate.dict` array of `AggDictSlot`.
    unsafe {
        let ds = &mut (*set).dstate;
        if ds.dict.is_null() {
            let cx = (*g).cx;
            let nd = (*g).ndist;
            let n = nd.max(1) as usize;
            let arr = alloc_pg_bytes(cx, n * size_of::<CAggDictSlot>(), 8, true, err)
                .cast::<CAggDictSlot>();
            if arr.is_null() {
                return SiftStatus::ErrOom;
            }
            for k in 0..(nd as usize) {
                let ent = &mut *arr.add(k);
                ent.g = g;
                ent.set = set;
                ent.slot = k as u32;
            }
            ds.dict = arr;
        }
        *out = ds.dict.add(slot as usize);
    }
    SiftStatus::Ok
}

unsafe fn dict_slot(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    out: &mut *mut CAggDictSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `ds->seen` when null.
    unsafe {
        let st = dict_slot_of(g, set, slot, out, err);
        if !st.is_ok() {
            return st;
        }
        let ent = &mut **out;
        if ent.seen.is_null() {
            let cx = (*g).cx;
            let base = if (*g).dist_put.is_none() {
                (*g).dist_budget / 2
            } else {
                sift_r3_dist_hash_budget()
            };
            let nsets = (*g).nsets as u64;
            let nd = (*g).ndist as u64;
            let mut seen = ptr::null_mut();
            let st = sift_r3_dist_dict_create(cx, base / (nsets * nd), &mut seen, err);
            if !st.is_ok() {
                return st;
            }
            ent.seen = seen;
        }
    }
    SiftStatus::Ok
}

/// Returns whether the query is purely ungrouped, unfiltered `COUNT(DISTINCT)` calls.
///
/// # Safety
/// `g` must point to a valid `SiftAggGroup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_dist_dict_only(g: *const CSiftAggGroup) -> bool {
    // SAFETY: inspects `nsets`, `set[0].nk`, `nfilters`, and `spec->agg`.
    unsafe {
        let g = &*g;
        let spec = &*g.spec;
        if g.nsets != 1 || (*g.set).nk != 0 || g.nfilters != 0 || spec.naggs == 0 {
            return false;
        }
        for j in 0..(spec.naggs as usize) {
            let a = &*spec.agg.add(j);
            if a.kind != SAGG_COUNT_DISTINCT || a.nxcols != 0 || a.arg.derive != 0 || a.fclause != 0
            {
                return false;
            }
        }
        true
    }
}

/// Delegates to `sift_dictseen_fits`.
///
/// # Safety
/// `src` must point to a valid `SiftDictSrc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_dist_dict_fits(src: *const CSiftDictSrc) -> bool {
    // SAFETY: `src` is valid.
    unsafe { sift_dictseen_fits(src.cast()) }
}

/// Rust entrypoint for `group_dist_dict_part`.
///
/// # Safety
/// `g`, `src`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_dict_part(
    g: *mut CSiftAggGroup,
    attno: i32,
    src: *const CSiftDictSrc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: registers whole-part dictionary for matching `COUNT(DISTINCT)` aggregates.
    unsafe {
        let spec = &*(*g).spec;
        let naggs = spec.naggs as usize;
        let aggs = spec.agg;
        let set0 = (*g).set;
        let dslot = (*g).dslot;
        for j in 0..naggs {
            if (*aggs.add(j)).arg.attno == attno {
                let mut ds = ptr::null_mut();
                let st = dict_slot(g, set0, *dslot.add(j) as u32, &mut ds, err);
                if !st.is_ok() {
                    return st;
                }
                let st = sift_r3_dist_dict_part(ds, src, err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_dict_drain`.
///
/// # Safety
/// `g`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_dict_drain(
    g: *mut CSiftAggGroup,
    fn_cb: AggDistKeyFn,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: drains all non-direct dictionary-seen stores across sets.
    unsafe {
        let nsets = (*g).nsets as usize;
        let nd = (*g).ndist as usize;
        let sets = (*g).set;
        for s in 0..nsets {
            let dict = (*sets.add(s)).dstate.dict;
            if dict.is_null() {
                continue;
            }
            for k in 0..nd {
                let ent = dict.add(k);
                if !(*ent).seen.is_null() && !(*ent).direct {
                    let st = sift_r3_dist_dict_drain_one(ent, fn_cb, arg, err);
                    if !st.is_ok() {
                        return st;
                    }
                }
            }
        }
    }
    SiftStatus::Ok
}

/// Returns total entries currently tracked in dictionary-seen stores.
///
/// # Safety
/// `g` must point to a valid `SiftAggGroup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_dist_dict_load(g: *const CSiftAggGroup) -> u64 {
    // SAFETY: sums `sift_dictseen_count` over all sets and distinct slots.
    unsafe {
        let g = &*g;
        let nsets = g.nsets as usize;
        let nd = g.ndist as usize;
        let mut n = 0u64;
        for s in 0..nsets {
            let dict = (*g.set.add(s)).dstate.dict;
            if dict.is_null() {
                continue;
            }
            for k in 0..nd {
                let seen = (*dict.add(k)).seen;
                if !seen.is_null() {
                    n += sift_dictseen_count(seen);
                }
            }
        }
        n
    }
}

/// Rust entrypoint for `group_dist_plain`.
///
/// # Safety
/// `g`, `set`, `take`, `argvec`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_plain(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    n_raw: u16,
    take: *const u64,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: folds ungrouped distinct rows through flat/dict/exact paths.
    unsafe {
        let a = &*(*(*g).spec).agg.add(j as usize);
        let v = &**argvec.add(j as usize);
        let slot = *(*g).dslot.add(j as usize) as u32;
        let row_key = dist_by_row(a);
        let has_put = (*g).dist_put.is_some();

        if !has_put && (*set).nk == 0 && !row_key {
            let mut vals = [0u64; VEC_LEN];
            let mut n = 0usize;
            super::group_dist_ops::for_each_mask_bit(take, usize::from(n_raw), |r| {
                if vec_is_valid(v, r) {
                    vals[n] = vec_int_at(v, r) as u64;
                    n += 1;
                }
                SiftStatus::Ok
            });
            if n > 0 {
                return flat_add(g, set, slot, vals.as_ptr(), n as u32, err);
            }
            return SiftStatus::Ok;
        }

        let mut d = ptr::null_mut();
        if !has_put {
            let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
            if !st.is_ok() {
                return st;
            }
        }
        let nxcols = a.nxcols;
        if v.r#type == SVEC_DICT32 && nxcols == 0 {
            let mut ds = ptr::null_mut();
            let st = dict_slot(g, set, slot, &mut ds, err);
            if !st.is_ok() {
                return st;
            }
            let kd = &*v.dict.cast::<CSiftKeyDict>();
            let src = CSiftDictSrc {
                r#gen: kd.gen_id,
                n: kd.d.n,
                off: kd.d.off,
                bytes: kd.d.bytes.cast(),
            };
            let mut handled = false;
            let valid_p = if v.all_valid { ptr::null() } else { v.valid };
            let st =
                sift_r3_dist_dict_batch(ds, &src, v.data, take, valid_p, n_raw, &mut handled, err);
            if !st.is_ok() || handled {
                return st;
            }
        }
        let mut ds = ptr::null_mut();
        let st = dict_slot_of(g, set, slot, &mut ds, err);
        if !st.is_ok() {
            return st;
        }
        (*ds).mixed = true;

        let st = super::group_dist_ops::for_each_mask_bit(take, usize::from(n_raw), |r| {
            if nxcols == 0 && !vec_is_valid(v, r) {
                return SiftStatus::Ok;
            }
            if !has_put && !row_key {
                return sift_r3_dist_add_u64(d, slot, vec_int_at(v, r) as u64, err);
            }
            sift_r3_dist_plain_row(g, set, j, slot, row_key, argvec, r as u16, err)
        });
        if !st.is_ok() {
            return st;
        }
    }
    SiftStatus::Ok
}
