//! C-ABI struct mirrors for `src/agg/group/int.h` (`SiftAggGroup`, `AggSet`,
//! `AggDistState`, `AggDictSlot`, `AggFusedGroup`, `AggDistBatch`) and their
//! embedded C structs.
//!
//! All layouts are automatically verified against C headers by
//! `scripts/check/rust-abi.py`.

use crate::agg1_exec_ffi::SIFT_AGG_MAX_DERIVE;
use core::ffi::{c_char, c_int, c_void};

use sift_abi::HostMemCtx;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::filter_pivot::CSiftFilterMasks;
use crate::agg_exec_f2_ffi::group_lock::{CSiftLockSet, CSiftPackSpec};
use crate::agg1_exec_ffi::group_fast::{CSiftInlineKey16, CSiftWideBatch};
use crate::agg1_exec_ffi::{
    CAggAcc, CSiftAggBudget, CSiftHugeBytes, SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64,
    SAGG_COUNT_DISTINCT, agg_col_class,
};
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftSaltedHT};

use super::agg_abi::{CSiftAggCall, CSiftAggSpec, SIFT_AGG_MAX_KEYS};

pub(crate) const SIFT_FUSED_MAX_ARMS: usize = 64;
pub(crate) const SIFT_AGG_MAX_FILTERS: usize = 64;
pub(crate) const SIFT_SEL_SLACK: usize = 8;

pub(crate) type SiftAggDistPutFn = unsafe extern "C" fn(*mut c_void, u32, u32, *const c_void, u32);
pub(crate) type SiftAggDistFusedPutFn =
    unsafe extern "C" fn(*mut c_void, u32, u32, *const CSiftAggSlot64, u64, u64);
pub(crate) type SiftAggRowPrepareFn = unsafe extern "C" fn(*mut c_void);

/// C-ABI mirror of `SiftRadixShape` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRadixShape {
    pub wide_key: bool,
    pub inline_ext: bool,
    pub ext_stride: u32,
    pub ext_dist_off: u32,
    pub ctx: *const c_void,
    pub init: *const c_void,
    pub merge: *const c_void,
    pub flush: *const c_void,
    pub merge_rec: *const c_void,
    pub part_begin: *const c_void,
    pub held: *const c_void,
}

/// C-ABI mirror of `SiftMemTracker` (`src/core/memtrack.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMemTracker {
    pub name: *const c_char,
    pub root_cx: *mut HostMemCtx,
    pub cls: u32,
    pub budget: usize,
    pub soft_limit: usize,
    pub hard_limit: usize,
    pub peak_bytes: usize,
    pub checks: u64,
    pub sample_mask: u32,
    pub sample_cnt: u32,
    pub last_used: usize,
    pub admitted_bytes: usize,
    pub admit_denied: bool,
    pub owns_cx: bool,
    pub parent: *mut CSiftMemTracker,
    pub base: usize,
}

/// C-ABI mirror of `SiftBytes` (`src/agg/bytes.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBytes {
    pub cx: *mut HostMemCtx,
    pub buf: *mut u8,
    pub len: u32,
    pub cap: u32,
}

/// C-ABI mirror of `SiftTextArena` (`src/agg/group/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTextArena {
    pub cx: *mut HostMemCtx,
    pub chunks: *mut HostMemCtx,
    pub cap: u64,
}

/// C-ABI mirror of `AggDictSlot` (`src/agg/group/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDictSlot {
    pub g: *mut CSiftAggGroup,
    pub set: *mut CAggSet,
    pub slot: u32,
    pub seen: *mut c_void,
    pub mixed: bool,
    pub direct: bool,
    pub direct_n: u64,
}

/// C-ABI mirror of `AggCodeSlot` (`src/agg/group/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggCodeSlot {
    pub slot: *mut CSiftAggSlot64,
    pub hash: u64,
}

/// C-ABI mirror of `AggDistState` (`src/agg/group/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDistState {
    pub phase: u32,
    pub dist: *mut c_void,
    pub dict: *mut CAggDictSlot,
    pub flat: *mut *mut c_void,
    pub flat_moved: *mut bool,
    pub gflat: *mut *mut c_void,
    pub tier: *mut u32,
    pub dpairs: *mut *mut c_void,
    pub tiered: *mut *mut c_void,
    pub fused: *mut *mut c_void,
    pub fused_spill: *mut *mut c_void,
    pub fused_moved: *mut bool,
}

/// C-ABI mirror of `AggSet` (`src/agg/group/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggSet {
    pub owner: *mut CSiftAggGroup,
    pub mask: u32,
    pub nk: c_int,
    pub kidx: [c_int; SIFT_AGG_MAX_KEYS],
    pub wide: bool,
    pub packed: bool,
    pub pack: CSiftPackSpec,
    pub ht: CSiftSaltedHT,
    pub tlht: *mut c_void,
    pub tlht_bucket: u32,
    pub plain: *mut CAggAcc,
    pub plain_row: bool,
    pub emit_at: u64,
    pub emitted: bool,
    pub shape: CSiftRadixShape,
    pub spill: *mut c_void,
    pub dstate: CAggDistState,
    pub it: *mut c_void,
    pub out: *const CSiftSaltedHT,
    pub cmp: *mut c_void,
    pub cmp_off: bool,
    pub lock: CSiftLockSet,
    pub frozen: bool,
    pub last_ng: u16,
    pub last_n: u16,
    pub gid_skip: u8,
}

/// C-ABI mirror of `AggDistBatch` (`src/agg/group/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDistBatch {
    pub gid: [u32; VEC_LEN],
    pub val: [u64; VEC_LEN],
    pub row: [u16; VEC_LEN],
}

/// C-ABI mirror of `AggFusedGroup` (`src/agg/group/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggFusedGroup {
    pub narms: c_int,
    pub aggs: [c_int; SIFT_FUSED_MAX_ARMS],
    pub dslots: [u32; SIFT_FUSED_MAX_ARMS],
    pub unfiltered_mask: u64,
    pub fclause_mask: u64,
    pub clause_arms: [u64; SIFT_AGG_MAX_FILTERS],
    pub multi_vec: bool,
}

/// C-ABI mirror of `SiftAggGroup` (`src/agg/group/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggGroup {
    pub spec: *const CSiftAggSpec,
    pub gkeys: *mut c_void,
    pub codes_in_flight: bool,
    pub merge_cells: bool,
    pub cx: *mut HostMemCtx,
    pub nsets: c_int,
    pub set: *mut CAggSet,
    pub fold: c_int,
    pub fold_off: bool,
    pub fold_owed: bool,
    pub cur: c_int,
    pub stride: u32,
    pub off: *mut u32,
    pub dist_off: u32,
    pub ndist: c_int,
    pub dagg: *mut c_int,
    pub dvalued: *mut u64,
    pub dvalued_words: u32,
    pub dist_only: bool,
    pub dist_count_pieces: u64,
    pub dist_done: bool,
    pub dslot: *mut c_int,
    pub nfused: c_int,
    pub fused_plan: *mut CAggFusedGroup,
    pub dfused: *mut c_int,
    pub dfused_arm: *mut c_int,
    pub dist_budget: u64,
    pub dist_peak_bytes: u64,
    pub dist_spill_puts: u64,
    pub dist_spill_bytes: u64,
    pub dist_spill_parts: u64,
    pub peak_bytes: u64,
    pub budget: u64,
    pub local_budget: CSiftAggBudget,
    pub exec_budget: *mut CSiftAggBudget,
    pub tracked_group: u64,
    pub tracked_dist: u64,
    pub mt: CSiftMemTracker,
    pub desc: *mut c_void,
    pub spilled: bool,
    pub may_overflow: bool,
    pub spill_overflow: bool,
    pub merge_raises: bool,
    pub used_twolevel: bool,
    pub own_recs: bool,
    pub kbuf: CSiftHugeBytes,
    pub wb: CSiftWideBatch,
    pub dkey: CSiftBytes,
    pub dist_put: Option<SiftAggDistPutFn>,
    pub dist_arg: *mut c_void,
    pub dist_fused_put: Option<SiftAggDistFusedPutFn>,
    pub pkey: CSiftBytes,
    pub nfilters: c_int,
    pub clause: *mut c_void,
    pub fmasks: *mut CSiftFilterMasks,
    pub filter_cached: bool,
    pub filter_sliced: bool,
    pub filter_n_raw: u16,
    pub filter_mask: [u64; VEC_WORDS],
    pub filter_all_true: u64,
    pub filters_active: bool,
    pub dclause: [u64; SIFT_AGG_MAX_DERIVE],
    pub sel: [u16; VEC_LEN + SIFT_SEL_SLACK],
    pub hash: [u64; VEC_LEN],
    pub ikey: [CSiftInlineKey16; VEC_LEN],
    pub slots: [*mut CSiftAggSlot64; VEC_LEN],
    pub dbatch: *mut CAggDistBatch,
    pub code_slots: *mut CAggCodeSlot,
    pub code_epoch: *mut u32,
    pub code_cap: u32,
    pub code_epoch_cur: u32,
    pub tx: CSiftTextArena,
    pub r#gen: *mut c_void,
    pub bulk: *mut c_void,
    pub frozen: bool,
    pub rows: *mut c_void,
    pub row_prepare: Option<SiftAggRowPrepareFn>,
    pub row_prepare_arg: *mut c_void,
}

#[inline]
pub(crate) const fn group_dist_tiers(g: &CSiftAggGroup) -> bool {
    !g.dist_done && g.dist_count_pieces == 0
}

#[inline]
pub(crate) fn call_fusable(a: &CSiftAggCall) -> bool {
    let cls = agg_col_class(a.arg.typid, a.arg.scale);
    a.kind == SAGG_COUNT_DISTINCT
        && a.nxcols == 0
        && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL)
}
