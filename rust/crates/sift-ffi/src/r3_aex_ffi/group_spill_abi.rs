//! Live Rust C-ABI cutover for `src/agg/group/spill.c` — group state spill,
//! budget accounting, own-record serialization/merge, two-level HT promotion,
//! and group table reset/recycle logic.
//!
//! All potentially-throwing PostgreSQL and C spill callbacks run behind
//! `SIFT_HOST_TRY` trampolines in `src/agg/exec/r3_aex_shells_w7.c` so zero
//! `siglongjmp` unwinds ever cross a Rust stack frame.

pub(super) use crate::agg1_exec_ffi::group_fast::{sift_pack_get, sift_pack_key};
pub(super) use crate::agg1_exec_ffi::group_summary::group_note_peak;
pub(super) use crate::flip5_agg_exec::ht_twolevel::sift_tlht_bytes;
pub(super) use crate::r3_aex_ffi::group_dist_ops::group_dist_groups_in_pairs;
pub(super) use crate::r3_aex_ffi::group_dist_tiered::group_dist_tiered_live_bytes;
use crate::r3_aex_ffi::group_rows_abi::CALL_ARG_TYPID;
use crate::r3_aex_ffi::group_rows_abi::CALL_KIND;
use crate::r3_aex_ffi::group_rows_abi::G_BUDGET;
use crate::r3_aex_ffi::group_rows_abi::G_GEN;
use crate::r3_aex_ffi::group_rows_abi::G_GKEYS;
use crate::r3_aex_ffi::group_rows_abi::G_NSETS;
use crate::r3_aex_ffi::group_rows_abi::G_SET;
use crate::r3_aex_ffi::group_rows_abi::G_TX;
use crate::r3_aex_ffi::group_rows_abi::HT_LOCK_AT;
use crate::r3_aex_ffi::group_rows_abi::SET_HT;
use crate::r3_aex_ffi::group_rows_abi::SET_NK;
use crate::r3_aex_ffi::group_rows_abi::SIZEOF_AGG_CALL;
use crate::r3_aex_ffi::group_rows_abi::SIZEOF_AGG_SET;
use crate::r3_aex_ffi::group_rows_abi::SPEC_AGG;
use crate::r3_aex_ffi::group_rows_abi::TARENA_CAP;
pub(super) use crate::r3_agv_ffi::kern::sift_aggk_hash_bytes;
pub(super) use crate::r3_apv_ffi::ht_spill::sift_gspill_buffer_bytes;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
pub(super) use sift_abi::agg::{
    SAGG_C_TEXT, SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SAGG_OSA, SAGG_STRING_AGG, SVEC_DATUM,
    SVEC_DICT32, SVEC_STRVIEW,
};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg1_exec_ffi::CSiftAggBudget;

pub(super) const SIFT_HT_MIN_SLOTS: u64 = 64;
pub(super) const SIFT_HT_MAX_LOAD_NUM: u64 = 7;
pub(super) const SIFT_HT_MAX_LOAD_DEN: u64 = 8;
pub(super) const SIFT_SPILL_LOCAL_CAP: u64 = 4096;
pub(super) const SIFT_TWOLEVEL_BUCKETS: u64 = 256;
pub(super) const SIFT_TWOLEVEL_THRESHOLD: u64 = 98304;
pub(super) const SIFT_MEM_MIN_QUERY_BYTES: u64 = 262_144;
pub(super) const SIFT_AGG_MAX_KEYS: usize = 32;
pub(super) const SIFT_PACK_MAX_KEYS: usize = 12;
pub(super) const MAX_ALLOC_SIZE: u64 = 1_073_741_823;
pub(super) const SIFT_REC_OWN: u32 = 4;
pub(super) const OWN_HDR: usize = 24;
pub(crate) const SIFT_TSLOT_INLINE: i64 = 1;
pub(super) const TSLOT_SAME_SHIFT: u32 = 1;
pub(super) const SIZEOF_SLOT64: u64 = 64;
pub(super) const SIZEOF_AGG_ACC: usize = 32;
pub(super) const SIZEOF_TLHT: u64 = 31_232;
pub(super) const SIZEOF_AGG_COL: usize = 44;
pub(super) const SIZEOF_DICT_ELEM: usize = 48;
pub(super) const SIZEOF_CODE_SLOT: u64 = 16;
pub(super) const SIZEOF_CODE_EPOCH: u64 = 4;
pub(super) const SIZEOF_HUGE_BYTES: usize = 32;

pub(super) const AGG_RESET_SPILL: i32 = 0;
pub(super) const AGG_RESET_EXPORT: i32 = 1;

// SiftAggGroup offsets (measured against PG 18.7 headers)
pub(super) const G_CODES_IN_FLIGHT: usize = 16;
pub(super) const G_FOLD_OFF: usize = 52;
pub(super) const G_FOLD_OWED: usize = 53;
pub(super) const G_STRIDE: usize = 60;
pub(super) const G_OFF: usize = 64;
pub(super) const G_DIST_BUDGET: usize = 160;
pub(super) const G_DIST_PEAK_BYTES: usize = 168;
pub(super) const G_EXEC_BUDGET: usize = 336;
pub(super) const G_TRACKED_GROUP: usize = 344;
pub(super) const G_MT: usize = 360;
pub(super) const G_SPILL_OVERFLOW: usize = 482;
pub(super) const G_USED_TWOLEVEL: usize = 484;
pub(super) const G_KBUF: usize = 488;
pub(super) const G_WB: usize = 520;
pub(super) const G_DIST_PUT: usize = 608;
pub(super) const G_HASH: usize = 5584;
pub(super) const G_IKEY: usize = 21968;
pub(super) const G_CODE_CAP: usize = 71144;

// AggSet offsets
pub(super) const SET_OWNER: usize = 0;
pub(super) const SET_MASK: usize = 8;
pub(super) const SET_WIDE: usize = 144;
pub(super) const SET_PACKED: usize = 145;
pub(super) const SET_PACK: usize = 148;
pub(super) const SET_PLAIN: usize = 320;
pub(super) const SET_PLAIN_ROW: usize = 328;
pub(super) const SET_EMIT_AT: usize = 336;
pub(super) const SET_EMITTED: usize = 344;
pub(super) const SET_SHAPE: usize = 352;
pub(super) const SET_SPILL: usize = 424;
pub(super) const SET_DSTATE_DIST: usize = 440;
pub(super) const SET_DSTATE_DICT: usize = 448;
pub(super) const SET_DSTATE_FLAT: usize = 456;
pub(super) const SET_DSTATE_GFLAT: usize = 472;
pub(super) const SET_IT: usize = 528;
pub(super) const SET_OUT: usize = 536;
pub(super) const SET_CMP: usize = 544;
pub(super) const SET_LAST_NG: usize = 2610;
pub(super) const SET_LAST_N: usize = 2612;
pub(super) const SET_GID_SKIP: usize = 2614;

pub(super) const DICT_SEEN: usize = 24;

// SiftSaltedHT offsets
pub(super) const HT_CTRL: usize = 0;
pub(super) const HT_SLOTS: usize = 8;
pub(super) const HT_CAPACITY: usize = 16;
pub(super) const HT_GROW_AT: usize = 28;
pub(super) const HT_CXT: usize = 40;
pub(super) const HT_EXT_STRIDE: usize = 52;
pub(super) const HT_EXT_CAP: usize = 64;
pub(super) const HT_EXT_SLAB: usize = 72;
pub(super) const HT_ARENA_CAP: usize = 88;
pub(super) const HT_INLINE_EXT: usize = 104;

// SiftTwoLevelHT
pub(super) const TLHT_COUNT: usize = 31_216;

// SiftRadixShape
pub(super) const SHAPE_INLINE_EXT: usize = 1;
pub(super) const SHAPE_FLUSH: usize = 40;

// SiftRecMerge
pub(super) const MERGE_HT: usize = 8;
pub(super) const MERGE_EXT_COPY: usize = 24;

// SiftTextArena / SiftHugeBytes / SiftWideBatch
pub(super) const HB_BUF: usize = 8;
pub(super) const HB_LEN: usize = 16;
pub(super) const WB_CAP: usize = 8;

// SiftAggSpec / SiftAggCall / SiftAggCol / AggGen
pub(super) const SPEC_KEY: usize = 112;
pub(super) const SPEC_PAR_STRATEGY: usize = 6928;
pub(super) const COL_TYPID: usize = 4;
pub(super) const GEN_AGG: usize = 64;

// SiftAggSlot64
pub(super) const SLOT_KEY: usize = 8;
pub(super) const SLOT_EXT_IDX: usize = 28;
pub(super) const SLOT_AGG_RAW: usize = 32;

// SiftVec / SiftGranuleDict
pub(super) const VEC_DATA: usize = 0;
pub(super) const VEC_VALID: usize = 8;
pub(super) const VEC_ALL_VALID: usize = 26;
pub(super) const VEC_TYPE: usize = 28;
pub(super) const VEC_DICT: usize = 40;
pub(super) const VEC_TYPLEN: usize = 60;
pub(super) const VEC_TYPBYVAL: usize = 62;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftAggStrIn {
    pub p: *const c_char,
    pub len: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SiftTextSlot {
    pub(super) n: i64,
    pub(super) v0: u64,
    pub(super) v1: u64,
    pub(super) pad: i64,
}

#[inline]
pub(crate) fn sift_r3_sp_agg_class(typid: u32) -> i32 {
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
pub(super) unsafe fn group_rows_sorting(g: *const c_void) -> bool {
    // SAFETY: caller guarantees `g` is a valid `SiftAggGroup`.
    unsafe { super::group_rows_replay::group_rows_sorting(g) }
}

#[inline]
pub(super) unsafe fn group_can_freeze(g: *const c_void) -> bool {
    // SAFETY: caller guarantees `g` is a valid `SiftAggGroup`.
    unsafe { super::group_rows::group_can_freeze(g) }
}

#[inline]
pub(super) unsafe fn group_rows_cheaper(g: *const c_void) -> bool {
    // SAFETY: caller guarantees `g` is a valid `SiftAggGroup`.
    unsafe { super::group_rows::group_rows_cheaper(g) }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_ht_reserve(
    ht: *mut c_void,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `ht` and `err` are valid.
    unsafe { crate::flip5_agg_exec::ht::sift_rs_ht_reserve(ht.cast(), n, err) }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_ht_upsert_batch(
    ht: *mut c_void,
    hash: *const u64,
    ikey: *const c_void,
    n: u32,
    slots: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut created = 0u32;
    // SAFETY: caller guarantees pointers are valid.
    unsafe {
        crate::flip5_agg_exec::ht::sift_rs_ht_upsert_batch(
            ht.cast(),
            hash,
            ikey.cast(),
            n,
            slots.cast(),
            &mut created,
            err,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_ht_upsert_wide(
    ht: *mut c_void,
    hash: u64,
    data: *const c_void,
    len: u32,
    nulls: u64,
    out_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut found = false;
    // SAFETY: caller guarantees pointers are valid.
    unsafe {
        crate::flip5_agg_exec::ht::sift_rs_ht_upsert_wide(
            ht.cast(),
            hash,
            data,
            len,
            nulls,
            false,
            &mut found,
            out_slot.cast(),
            err,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_ht_clear(ht: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `ht` is valid.
    unsafe { crate::flip5_agg_exec::ht::sift_ht_clear(ht.cast()) };
    SiftStatus::Ok
}

#[inline]
pub(super) unsafe fn sift_r3_sp_ht_shrink_to(
    ht: *mut c_void,
    cap: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `ht` and `err` are valid.
    unsafe { crate::flip5_agg_exec::ht::sift_rs_ht_shrink_to(ht.cast(), cap, err) }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_ht_destroy(ht: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `ht` is valid.
    unsafe { crate::flip5_agg_exec::ht::sift_ht_destroy(ht.cast()) };
    SiftStatus::Ok
}

#[inline]
pub(super) unsafe fn sift_r3_sp_ext_merge_text(
    g: *mut c_void,
    call: *const c_void,
    dst: *mut c_void,
    src: *const c_void,
    bytes: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees pointers are valid.
    unsafe {
        crate::agg1_exec_ffi::group_ext::sift_rs_group_ext_merge_text(
            g.cast(),
            call.cast(),
            dst.cast(),
            src.cast(),
            bytes.cast(),
            err,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_compact_free(
    set: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `set` is valid.
    unsafe { crate::agg1_exec_ffi::group_compact_emit::group_compact_free(set) };
    SiftStatus::Ok
}

#[inline]
pub(super) unsafe fn sift_r3_sp_dist_recycle(g: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `g` is valid.
    unsafe { super::group_dist_ops::group_dist_recycle(g.cast()) };
    SiftStatus::Ok
}

#[inline]
pub(super) unsafe fn sift_r3_sp_bulk_free(g: *mut c_void, _err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `g` is valid.
    unsafe { crate::agg1_exec_ffi::group_rec::group_bulk_free(g) };
    SiftStatus::Ok
}

#[inline]
pub(super) unsafe fn sift_r3_sp_dist_enter_spill(
    g: *mut c_void,
    set: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `g`, `set`, `err` are valid.
    unsafe { super::group_dist_ops::sift_rs_group_dist_enter_spill(g.cast(), set.cast(), err) }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_group_freeze(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller guarantees `g` and `err` are valid.
    unsafe { super::group_rows::sift_rs_group_freeze(g, err) }
}

#[inline]
pub(super) unsafe fn sift_r3_sp_rows_spill_if_grown(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `g` and `err` are valid.
    unsafe { super::group_rows::sift_rs_group_rows_spill_if_grown(g, err) }
}

pub(super) use super::leaf::{
    sift_distinct_bytes, sift_r3_sp_agg_gen_release, sift_r3_sp_agg_gen_restart,
    sift_r3_sp_agg_gen_state_put, sift_r3_sp_agg_gen_state_take, sift_r3_sp_append_key_str,
    sift_r3_sp_arena_limit, sift_r3_sp_datum_size, sift_r3_sp_genkeys_get, sift_r3_sp_genkeys_put,
    sift_r3_sp_gspill_ensure, sift_r3_sp_gspill_iter_begin, sift_r3_sp_gspill_iter_next,
    sift_r3_sp_gspill_put_ht, sift_r3_sp_hbytes_free, sift_r3_sp_hbytes_init_cur,
    sift_r3_sp_hbytes_put, sift_r3_sp_hbytes_put1, sift_r3_sp_hbytes_room_zero,
    sift_r3_sp_ht_any_overflow, sift_r3_sp_install_own_cbs, sift_r3_sp_mem_begin,
    sift_r3_sp_mem_check, sift_r3_sp_merge_acc, sift_r3_sp_own_put_cb, sift_r3_sp_tarena_reset,
    sift_r3_sp_tarena_resize, sift_r3_sp_tlht_evict, sift_r3_sp_tlht_flush, sift_r3_sp_tlht_free,
    sift_r3_sp_tlht_promote, sift_r3_sp_tx_reset,
};

#[inline]
pub(super) unsafe extern "C" fn sift_du64_bytes(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDistinctU64`.
    unsafe { crate::agg_core_b_ffi::pg_exec::sift_du64_bytes(d.cast()) }
}

#[inline]
pub(super) unsafe extern "C" fn sift_du64g_bytes(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDu64G`.
    unsafe { crate::agg_core_b_ffi::pg_exec::sift_du64g_bytes(d.cast()) }
}

#[inline]
pub(super) unsafe extern "C" fn sift_dictseen_bytes(d: *const c_void) -> u64 {
    // SAFETY: `d` is a valid `CSiftDictSeen`.
    unsafe { crate::agg_core_b_ffi::shells::sift_dictseen_bytes(d.cast()) }
}

pub(super) use crate::r3_agv_ffi::s1_gen_exports::{agg_gen_bytes, agg_gen_can_spill};

#[inline]
pub(super) unsafe fn sift_agg_genkeys_is(gk: *const c_void, k: c_int) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_is(gk.cast(), k) }
}

#[inline]
pub(super) unsafe fn sift_agg_genkeys_bytes(gk: *const c_void) -> u64 {
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_bytes(gk.cast()) }
}

#[inline]
pub(super) unsafe fn sift_agg_genkeys_hash(gk: *const c_void, k: c_int, code: i64) -> u32 {
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_hash(gk.cast(), k, code) }
}

#[inline]
pub(super) unsafe fn sift_agg_genkeys_reset(gk: *mut c_void) {
    unsafe { crate::r3_apv_ffi::core_a::genkeys::sift_agg_genkeys_reset(gk.cast()) };
}

#[inline]
pub(super) unsafe fn rd<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: Caller supplies a valid pointer and measured field offset.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
pub(super) unsafe fn wr<T>(base: *mut c_void, off: usize, val: T) {
    // SAFETY: Caller supplies a valid mutable pointer and measured field offset.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), val) }
}

#[inline]
pub(super) unsafe fn fp(base: *const c_void, off: usize) -> *const c_void {
    // SAFETY: Caller supplies a valid pointer and offset within struct.
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

#[inline]
pub(super) unsafe fn fpm(base: *mut c_void, off: usize) -> *mut c_void {
    // SAFETY: Caller supplies a valid mutable pointer and offset within struct.
    unsafe { base.cast::<u8>().add(off).cast::<c_void>() }
}

#[inline]
pub(super) fn aggk_hash1(mut x: u64) -> u64 {
    x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}

#[inline]
pub(super) fn prevpower2_32(x: u32) -> u32 {
    if x == 0 {
        0
    } else {
        1u32 << (31 - x.leading_zeros())
    }
}

#[inline]
pub(super) unsafe fn set_at(g: *const c_void, s: i32) -> *const c_void {
    // SAFETY: s is in 0..g.nsets.
    unsafe {
        let base: *const u8 = rd(g, G_SET);
        base.add((s as usize) * SIZEOF_AGG_SET).cast()
    }
}

#[inline]
pub(super) unsafe fn set_at_mut(g: *mut c_void, s: i32) -> *mut c_void {
    // SAFETY: s is in 0..g.nsets.
    unsafe {
        let base: *mut u8 = rd(g, G_SET);
        base.add((s as usize) * SIZEOF_AGG_SET).cast()
    }
}

#[inline]
pub(super) unsafe fn call_at(spec: *const c_void, j: i32) -> *const c_void {
    // SAFETY: j is in 0..spec.naggs.
    unsafe {
        let base: *const u8 = rd(spec, SPEC_AGG);
        base.add((j as usize) * SIZEOF_AGG_CALL).cast()
    }
}

#[inline]
pub(super) unsafe fn key_typid(spec: *const c_void, k: i32) -> u32 {
    // SAFETY: k is in 0..spec.nkeys.
    unsafe {
        let base: *const u8 = rd(spec, SPEC_KEY);
        rd::<u32>(base.add((k as usize) * SIZEOF_AGG_COL).cast(), COL_TYPID)
    }
}

#[inline]
pub(super) unsafe fn is_text_slot(call: *const c_void) -> bool {
    // SAFETY: call points to a valid SiftAggCall.
    unsafe {
        let kind: i32 = rd(call, CALL_KIND);
        if kind == (SAGG_STRING_AGG as i32) {
            return true;
        }
        (kind == (SAGG_MIN as i32) || kind == (SAGG_MAX as i32))
            && sift_r3_sp_agg_class(rd(call, CALL_ARG_TYPID)) == (SAGG_C_TEXT as i32)
    }
}

#[inline]
pub(super) unsafe fn is_gen_call(call: *const c_void) -> bool {
    // SAFETY: call points to a valid SiftAggCall.
    unsafe {
        let kind: i32 = rd(call, CALL_KIND);
        kind == (SAGG_GEN_PG as i32) || kind == (SAGG_OSA as i32)
    }
}

#[inline]
pub(super) unsafe fn ht_bytes(ht: *const c_void) -> u64 {
    // SAFETY: ht points to a valid SiftSaltedHT.
    unsafe {
        let cap: u32 = rd(ht, HT_CAPACITY);
        let ext_cap: u32 = rd(ht, HT_EXT_CAP);
        let ext_stride: u32 = rd(ht, HT_EXT_STRIDE);
        let arena_cap: u64 = rd(ht, HT_ARENA_CAP);
        (cap as u64) * (SIZEOF_SLOT64 + 1) + (ext_cap as u64) * (ext_stride as u64) + arena_cap
    }
}

#[inline]
pub(super) unsafe fn ht_ext(ht: *const c_void, slot: *const c_void) -> *mut u8 {
    // SAFETY: ht and slot are valid pointers into the same SiftSaltedHT.
    unsafe {
        let inline_ext: bool = rd(ht, HT_INLINE_EXT);
        if inline_ext {
            slot.cast::<u8>().add(SLOT_AGG_RAW).cast_mut()
        } else {
            let ext_slab: *mut u8 = rd(ht, HT_EXT_SLAB);
            let ext_idx: u32 = rd(slot, SLOT_EXT_IDX);
            let ext_stride: u32 = rd(ht, HT_EXT_STRIDE);
            ext_slab.add((ext_idx as usize) * (ext_stride as usize))
        }
    }
}

#[inline]
pub(super) unsafe fn ht_next_occupied(ht: *const c_void, mut pos: u32) -> u32 {
    // SAFETY: ht->ctrl has capacity + 16 readable bytes.
    unsafe {
        let cap: u32 = rd(ht, HT_CAPACITY);
        let ctrl: *const u8 = rd(ht, HT_CTRL);
        while pos < cap {
            let mut w: u64 = 0;
            ptr::copy_nonoverlapping(ctrl.add(pos as usize), (&raw mut w).cast::<u8>(), 8);
            w &= 0x8080_8080_8080_8080;
            if w != 0 {
                return (pos + (w.trailing_zeros() >> 3)).min(cap);
            }
            pos += 8;
        }
        cap
    }
}

#[inline]
pub(super) unsafe fn ht_wide_key(slot: *const c_void, len_out: *mut u32) -> *const u8 {
    // SAFETY: slot holds a valid wide key pointer.
    unsafe {
        let wk: *const u8 = rd(slot, SLOT_KEY);
        let len: u32 = ptr::read(wk.cast::<u32>());
        *len_out = len;
        wk.add(4)
    }
}

#[inline]
pub(super) unsafe fn budget_room(b: *const c_void, self_bytes: u64) -> u64 {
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
pub(super) unsafe fn spill_avail(g: *const c_void) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let budget: u64 = rd(g, G_BUDGET);
        let dist_budget: u64 = rd(g, G_DIST_BUDGET);
        let local = budget.saturating_sub(dist_budget);
        let exec_b: *const c_void = rd(g, G_EXEC_BUDGET);
        let tracked: u64 = rd(g, G_TRACKED_GROUP);
        local.min(budget_room(exec_b, tracked))
    }
}

#[inline]
pub(super) unsafe fn spill_active_sets(g: *const c_void) -> i32 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let fold_owed: bool = rd(g, G_FOLD_OWED);
        let fold_off: bool = rd(g, G_FOLD_OFF);
        if fold_owed && !fold_off {
            1
        } else {
            rd(g, G_NSETS)
        }
    }
}

#[inline]
pub(super) unsafe fn spill_io_budget(g: *const c_void) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe { spill_avail(g) / 2 / (spill_active_sets(g) as u64) }
}

#[inline]
pub(super) unsafe fn spill_cache_budget(g: *const c_void) -> u64 {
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
pub(super) unsafe fn spill_local_cap(g: *const c_void) -> u32 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let active = spill_active_sets(g) as u64;
        let stride: u32 = rd(g, G_STRIDE);
        let per_slot = SIZEOF_SLOT64 + 1 + stride as u64;
        let avail = spill_avail(g);
        let total_io = sift_gspill_buffer_bytes(spill_io_budget(g)) * active;
        let bytes = if avail > total_io + (avail / 4) {
            (avail - total_io) / active
        } else {
            avail / active / 4
        };
        let floor = if (active == 1 && avail < SIFT_MEM_MIN_QUERY_BYTES)
            || bytes / per_slot >= SIFT_SPILL_LOCAL_CAP
        {
            SIFT_SPILL_LOCAL_CAP
        } else {
            SIFT_HT_MIN_SLOTS
        };
        let target = floor.max((bytes / per_slot).min(1u64 << 30)) as u32;
        prevpower2_32(target)
    }
}

#[inline]
pub(super) unsafe fn batch_chunk_cap_impl(g: *const c_void) -> u16 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let cap = spill_local_cap(g);
        (SIFT_VEC_LEN as u32).min((cap / 2).max((SIFT_HT_MIN_SLOTS as u32) / 2)) as u16
    }
}

#[inline]
pub(super) unsafe fn is_generic(g: *const c_void, k: i32) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let gkeys: *const c_void = rd(g, G_GKEYS);
        !gkeys.is_null() && sift_agg_genkeys_is(gkeys, k)
    }
}

#[inline]
pub(super) unsafe fn tx_external(call: *const c_void, acc: *const c_void) -> bool {
    // SAFETY: call and acc are valid pointers.
    unsafe {
        if !is_text_slot(call) {
            return false;
        }
        let ts = ptr::read(acc.cast::<SiftTextSlot>());
        ts.n > 0 && (ts.pad & SIFT_TSLOT_INLINE) == 0
    }
}

#[inline]
pub(super) unsafe fn values_held(g: *const c_void) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let tx_cap: u64 = rd(fp(g, G_TX), TARENA_CAP);
        let gkeys: *const c_void = rd(g, G_GKEYS);
        let agen: *const c_void = rd(g, G_GEN);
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
pub(super) unsafe fn all_keyed(g: *const c_void) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            let set = set_at(g, s);
            let nk: i32 = rd(set, SET_NK);
            let lock_at: u32 = rd(fp(set, SET_HT), HT_LOCK_AT);
            if nk == 0 || lock_at != 0 {
                return false;
            }
        }
        true
    }
}

#[inline]
pub(super) unsafe fn states_spill_impl(g: *const c_void) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        if !all_keyed(g) {
            return false;
        }
        let agen: *const c_void = rd(g, G_GEN);
        agen.is_null() || agg_gen_can_spill(agen)
    }
}
