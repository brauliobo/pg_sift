//! Live Rust C-ABI cutover for `src/agg/group/spill.c` — group state spill,
//! budget accounting, own-record serialization/merge, two-level HT promotion,
//! and group table reset/recycle logic.
//!
//! All potentially-throwing PostgreSQL and C spill callbacks run behind
//! `SIFT_HOST_TRY` trampolines in `src/agg/exec/r3_aex_shells_w7.c` so zero
//! `siglongjmp` unwinds ever cross a Rust stack frame.

use crate::abi::spec::{CSiftAggCall, CSiftAggSpec};
use crate::abi::vec::CSiftAggSlot64;
use crate::group::abi::{CAggSet, CSiftAggGroup};
pub use crate::group::dist_ops::group_dist_groups_in_pairs;
pub use crate::group::dist_tiered::group_dist_tiered_live_bytes;
pub use crate::group::fast::{sift_pack_get, sift_pack_key};
pub use crate::group::summary::group_note_peak;
pub use crate::hash::twolevel::sift_tlht_bytes;
pub use crate::host::sift_gspill_buffer_bytes;
pub use crate::vexpr::agg_kern::sift_aggk_hash_bytes;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
pub use sift_abi::agg::{
    SAGG_C_TEXT, SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SAGG_OSA, SAGG_STRING_AGG, SVEC_DATUM,
    SVEC_DICT32, SVEC_STRVIEW,
};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::shared::exec::CSiftAggBudget;

pub use crate::abi::vec::SIFT_HT_MAX_LOAD_DEN;
pub use crate::abi::vec::SIFT_HT_MAX_LOAD_NUM;
pub use crate::consts::SIFT_HT_MIN_SLOTS;
pub const SIFT_SPILL_LOCAL_CAP: u64 = 4096;
pub use crate::consts::MAX_ALLOC_SIZE;
pub use crate::consts::SIFT_AGG_MAX_KEYS;
pub use crate::consts::SIFT_PACK_MAX_KEYS;
pub use crate::consts::SIFT_REC_OWN;
pub use crate::consts::SIFT_TWOLEVEL_BUCKETS;
pub use crate::consts::SIFT_TWOLEVEL_THRESHOLD;
pub use sift_pg_base::abi::consts::SIFT_MEM_MIN_QUERY_BYTES;
pub const OWN_HDR: usize = 24;
pub use crate::consts::SIFT_TSLOT_INLINE;
pub const TSLOT_SAME_SHIFT: u32 = 1;
pub const SIZEOF_SLOT64: u64 = size_of::<CSiftAggSlot64>() as u64;
pub const SIZEOF_AGG_ACC: usize = size_of::<crate::abi::agg::CAggAcc>();
pub const SIZEOF_TLHT: u64 = size_of::<crate::abi::vec::CSiftTwoLevelHT>() as u64;
pub const SIZEOF_CODE_SLOT: u64 = size_of::<crate::group::abi::CAggCodeSlot>() as u64;
pub const SIZEOF_CODE_EPOCH: u64 = size_of::<u32>() as u64;

pub const AGG_RESET_SPILL: i32 = 0;
pub use crate::consts::AGG_RESET_EXPORT;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftAggStrIn {
    pub p: *const c_char,
    pub len: u32,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct SiftTextSlot {
    pub n: i64,
    pub v0: u64,
    pub v1: u64,
    pub pad: i64,
}

#[inline]
pub fn sift_r3_sp_agg_class(typid: u32) -> i32 {
    use sift_abi::agg::{
        SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
    };
    use sift_abi::pg::{
        BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
        TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
    };
    (match typid {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }) as i32
}

#[inline]
pub unsafe fn group_rows_sorting(g: *const CSiftAggGroup) -> bool {
    // SAFETY: caller guarantees `g` is a valid `SiftAggGroup`.
    unsafe { crate::spill::rows_replay::group_rows_sorting(g.cast()) }
}

#[inline]
pub unsafe fn group_can_freeze(g: *const CSiftAggGroup) -> bool {
    // SAFETY: caller guarantees `g` is a valid `SiftAggGroup`.
    unsafe { crate::spill::rows::group_can_freeze(g.cast()) }
}

#[inline]
pub unsafe fn group_rows_cheaper(g: *const CSiftAggGroup) -> bool {
    // SAFETY: caller guarantees `g` is a valid `SiftAggGroup`.
    unsafe { crate::spill::rows::group_rows_cheaper(g.cast()) }
}

#[inline]
pub unsafe fn sift_r3_sp_ht_destroy(ht: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `ht` is valid.
    unsafe { crate::hash::table::sift_ht_destroy(ht.cast()) };
    SiftStatus::Ok
}

#[inline]
pub unsafe fn sift_r3_sp_group_freeze(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::common::status(native_sp_group_freeze(g.cast()), err) }
}

pub(crate) unsafe fn native_sp_group_freeze(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller guarantees `g` and `err` are valid.
    unsafe { crate::spill::rows::native_group_freeze(g) }
}

#[inline]
pub unsafe fn sift_r3_sp_rows_spill_if_grown(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `g` and `err` are valid.
    unsafe { crate::spill::rows::sift_rs_group_rows_spill_if_grown(g, err) }
}

pub use crate::leaf::{
    sift_distinct_bytes, sift_r3_sp_agg_gen_state_put, sift_r3_sp_agg_gen_state_take,
    sift_r3_sp_arena_limit, sift_r3_sp_datum_size, sift_r3_sp_gspill_iter_begin,
    sift_r3_sp_hbytes_free, sift_r3_sp_hbytes_init_cur, sift_r3_sp_hbytes_put,
    sift_r3_sp_hbytes_put1, sift_r3_sp_hbytes_room_zero, sift_r3_sp_install_own_cbs,
    sift_r3_sp_mem_begin, sift_r3_sp_merge_acc, sift_r3_sp_own_put_cb, sift_r3_sp_tlht_free,
};

#[inline]
pub unsafe extern "C" fn sift_du64_bytes(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDistinctU64`.
    unsafe { crate::pipe::pg_exec::sift_du64_bytes(d.cast()) }
}

#[inline]
pub unsafe extern "C" fn sift_du64g_bytes(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDu64G`.
    unsafe { crate::pipe::pg_exec::sift_du64g_bytes(d.cast()) }
}

#[inline]
pub unsafe extern "C" fn sift_dictseen_bytes(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDictSeen`.
    unsafe { crate::vexpr::host::sift_dictseen_bytes(d.cast()) }
}

pub use crate::generic::exports::{agg_gen_bytes, agg_gen_can_spill};

#[inline]
pub unsafe fn sift_agg_genkeys_is(gk: *const c_void, k: c_int) -> bool {
    unsafe { crate::host::genkeys_sift_agg_genkeys_is(gk.cast(), k) }
}

#[inline]
pub unsafe fn sift_agg_genkeys_bytes(gk: *const c_void) -> u64 {
    unsafe { crate::host::sift_agg_genkeys_bytes(gk.cast()) }
}

#[inline]
pub unsafe fn sift_agg_genkeys_hash(gk: *const c_void, k: c_int, code: i64) -> u32 {
    unsafe { crate::host::sift_agg_genkeys_hash(gk.cast(), k, code) }
}

#[inline]
pub unsafe fn sift_agg_genkeys_reset(gk: *mut c_void) {
    unsafe { crate::host::sift_agg_genkeys_reset(gk.cast()) };
}

#[inline]
pub fn aggk_hash1(mut x: u64) -> u64 {
    x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}

#[inline]
pub fn prevpower2_32(x: u32) -> u32 {
    if x == 0 {
        0
    } else {
        1u32 << (31 - x.leading_zeros())
    }
}

#[inline]
pub unsafe fn set_at(g: *const CSiftAggGroup, s: i32) -> *const CAggSet {
    // SAFETY: s is in 0..g.nsets.
    unsafe { (*g).set.add(s as usize) }
}

#[inline]
pub unsafe fn set_at_mut(g: *mut CSiftAggGroup, s: i32) -> *mut CAggSet {
    // SAFETY: s is in 0..g.nsets.
    unsafe { (*g).set.add(s as usize) }
}

#[inline]
pub unsafe fn call_at(spec: *const CSiftAggSpec, j: i32) -> *const CSiftAggCall {
    // SAFETY: j is in 0..spec.naggs.
    unsafe { (*spec).agg.add(j as usize) }
}

#[inline]
pub unsafe fn key_typid(spec: *const CSiftAggSpec, k: i32) -> u32 {
    // SAFETY: k is in 0..spec.nkeys.
    unsafe { (*(*spec).key.add(k as usize)).typid }
}

#[inline]
pub unsafe fn is_text_slot(call: *const CSiftAggCall) -> bool {
    // SAFETY: call points to a valid SiftAggCall.
    unsafe {
        let kind: i32 = (*call).kind as i32;
        if kind == (SAGG_STRING_AGG as i32) {
            return true;
        }
        (kind == (SAGG_MIN as i32) || kind == (SAGG_MAX as i32))
            && sift_r3_sp_agg_class((*call).arg.typid) == (SAGG_C_TEXT as i32)
    }
}

#[inline]
pub unsafe fn is_gen_call(call: *const CSiftAggCall) -> bool {
    // SAFETY: call points to a valid SiftAggCall.
    unsafe {
        let kind: i32 = (*call).kind as i32;
        kind == (SAGG_GEN_PG as i32) || kind == (SAGG_OSA as i32)
    }
}

pub(crate) use crate::common::{ht_bytes, ht_next_occupied};
pub use crate::group::dist_tiered::sift_ht_ext_ptr as ht_ext;

#[inline]
pub unsafe fn ht_wide_key(slot: *const c_void, len_out: *mut u32) -> *const u8 {
    // SAFETY: slot holds a valid wide key pointer.
    unsafe {
        let wk: *const u8 = (*slot.cast::<CSiftAggSlot64>()).key[0] as *const u8;
        let len: u32 = ptr::read(wk.cast::<u32>());
        *len_out = len;
        wk.add(4)
    }
}

#[inline]
pub unsafe fn budget_room(b: *const c_void, self_bytes: u64) -> u64 {
    if b.is_null() {
        return u64::MAX;
    }
    // SAFETY: b points to a valid SiftAggBudget.
    unsafe {
        let sb = &*b.cast::<CSiftAggBudget>();
        if sb.total == u64::MAX {
            return u64::MAX;
        }
        let other = sb.reserved.saturating_sub(self_bytes);
        sb.total.saturating_sub(other)
    }
}

#[inline]
pub unsafe fn spill_avail(g: *const CSiftAggGroup) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let budget = (*g).budget;
        let dist_budget = (*g).dist_budget;
        let local = budget.saturating_sub(dist_budget);
        let exec_b: *const c_void = (*g).exec_budget.cast();
        let tracked = (*g).tracked_group;
        local.min(budget_room(exec_b, tracked))
    }
}

#[inline]
pub unsafe fn spill_active_sets(g: *const CSiftAggGroup) -> i32 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let fold_owed = (*g).fold_owed;
        let fold_off = (*g).fold_off;
        if fold_owed && !fold_off {
            1
        } else {
            (*g).nsets
        }
    }
}

#[inline]
pub unsafe fn spill_io_budget(g: *const CSiftAggGroup) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe { spill_avail(g) / 2 / (spill_active_sets(g) as u64) }
}

#[inline]
pub unsafe fn spill_cache_budget(g: *const CSiftAggGroup) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let avail = spill_avail(g);
        let total_io = sift_gspill_buffer_bytes(spill_io_budget(g)) * (spill_active_sets(g) as u64);
        if avail > total_io + (avail / 4) {
            avail - total_io
        } else {
            avail / 2
        }
    }
}

#[inline]
pub unsafe fn spill_local_cap(g: *const CSiftAggGroup) -> u32 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let active = spill_active_sets(g) as u64;
        let stride = (*g).stride;
        let per_slot = SIZEOF_SLOT64 + 1 + stride as u64;
        let avail = spill_avail(g);
        let total_io = sift_gspill_buffer_bytes(spill_io_budget(g)) * active;
        let bytes = if avail > total_io + (avail / 4) {
            (avail - total_io) / active
        } else {
            avail / active / 4
        };
        let floor = if (active == 1 && avail < SIFT_MEM_MIN_QUERY_BYTES as u64)
            || bytes / per_slot >= SIFT_SPILL_LOCAL_CAP
        {
            SIFT_SPILL_LOCAL_CAP
        } else {
            SIFT_HT_MIN_SLOTS as u64
        };
        let target = floor.max((bytes / per_slot).min(1u64 << 30)) as u32;
        prevpower2_32(target)
    }
}

#[inline]
pub unsafe fn batch_chunk_cap_impl(g: *const CSiftAggGroup) -> u16 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let cap = spill_local_cap(g);
        (SIFT_VEC_LEN as u32).min((cap / 2).max(SIFT_HT_MIN_SLOTS / 2)) as u16
    }
}

#[inline]
pub unsafe fn is_generic(g: *const CSiftAggGroup, k: i32) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let gkeys = (*g).gkeys;
        !gkeys.is_null() && sift_agg_genkeys_is(gkeys, k)
    }
}

#[inline]
pub unsafe fn tx_external(call: *const CSiftAggCall, acc: *const c_void) -> bool {
    // SAFETY: call and acc are valid pointers.
    unsafe {
        if !is_text_slot(call) {
            return false;
        }
        let ts = ptr::read(acc.cast::<SiftTextSlot>());
        ts.n > 0 && (ts.pad & SIFT_TSLOT_INLINE as i64) == 0
    }
}

#[inline]
pub unsafe fn values_held(g: *const CSiftAggGroup) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let tx_cap = (*g).tx.cap;
        let gkeys = (*g).gkeys;
        let agen = (*g).r#gen;
        tx_cap
            + if !gkeys.is_null() {
                sift_agg_genkeys_bytes(gkeys)
            } else {
                0
            }
            + if !agen.is_null() {
                agg_gen_bytes(agen)
            } else {
                0
            }
    }
}

#[inline]
pub unsafe fn all_keyed(g: *const CSiftAggGroup) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets = (*g).nsets;
        for s in 0..nsets {
            let set = set_at(g, s);
            let nk = (*set).nk;
            let lock_at = (*set).ht.lock_at;
            if nk == 0 || lock_at != 0 {
                return false;
            }
        }
        true
    }
}

#[inline]
pub unsafe fn states_spill_impl(g: *const CSiftAggGroup) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        if !all_keyed(g) {
            return false;
        }
        let agen = (*g).r#gen;
        agen.is_null() || agg_gen_can_spill(agen)
    }
}
