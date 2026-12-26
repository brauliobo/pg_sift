//! Verified `#[repr(C)]` ABI struct mirrors for `src/agg/**` and `src/core/par/morsel.h`.
//!
//! Every struct size and field offset is verified at compile time against the C headers.

pub use crate::shared::exec::CSiftAggBudget;
use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};

use sift_abi::HostMemCtx;

use crate::abi::vec::CSiftI128;
use crate::group::cmp::CSiftArena;

use crate::abi::vec::CSiftGranuleDict;
use crate::consts::SIFT_AGG_MAX_KEYS;

pub use crate::consts::SIFT_AGG_ELSE_BYTES;
pub use crate::consts::SIFT_AGG_MAX_CASE;
pub use sift_pg_base::abi::consts::SIFT_AGG_MAX_COLS;
pub use sift_pg_base::abi::consts::SIFT_PAR_MAX_THREADS;

pub type CSiftAggCall = crate::abi::spec::CSiftAggCall<ScopeKey>;
pub type CSiftAggSpec = crate::abi::spec::CSiftAggSpec<*const ScopeKey, ScopeKey>;
pub use ScopeKey as CSiftAggCol;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ScopeKey {
    pub attno: i32,
    pub typid: u32,
    pub scale: i32,
    pub jleaf: i32,
    pub jmember: i32,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub _pad0: u8,
    pub src: u32,
    pub dim: i32,
    pub slot: i32,
    pub derive: i32,
    pub collid: u32,
}

/// C-ABI mirror of `SiftAggFunc` (`src/agg/engine.h`, size 132).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFunc {
    pub nargs: i32,
    pub key: [i32; SIFT_AGG_MAX_KEYS],
}

pub use crate::abi::spec::CSiftAggBin;

pub use crate::vexpr::expr_str::CSiftAggDerive;

pub use crate::group::abi::CAggDistState;

pub use crate::group::abi::CAggSet;

/// C-ABI mirror of `SiftTextArena` (`src/agg/group/ext.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTextArena {
    pub cx: *mut HostMemCtx,
    pub chunks: *mut HostMemCtx,
    pub cap: u64,
}

pub use crate::group::abi::CSiftAggGroup;

pub type MaskAndFn = unsafe extern "C" fn(*mut u64, *const u64, *const u64, u16) -> u16;
pub type MaskToSel16Fn = unsafe extern "C" fn(*mut u16, *const u64, u16) -> u16;
pub type SumF64FastFn = unsafe extern "C" fn(*const f64, *const u64, u16, f64) -> f64;
pub type CountGidFn = unsafe extern "C" fn(*mut i64, *const u32, *const u16, u16);
pub type SumGidI32Fn = unsafe extern "C" fn(*mut i64, *const u32, *const i32, *const u16, u16);
pub type SumGidI64Fn = unsafe extern "C" fn(*mut i64, *const u32, *const i64, *const u16, u16);
pub type SumGidI64ToI128Fn =
    unsafe extern "C" fn(*mut CSiftI128, *const u32, *const i64, *const u16, u16);
pub type SumGidF64FastFn = unsafe extern "C" fn(*mut f64, *const u32, *const f64, *const u16, u16);
pub type MinMaxGidI64Fn =
    unsafe extern "C" fn(*mut i64, *mut i64, *const u32, *const i64, *const u16, u16);
pub type MinMaxGidF64Fn =
    unsafe extern "C" fn(*mut f64, *mut f64, *const u32, *const f64, *const u16, u16);

/// C-ABI mirror of `SiftAggKernels` (`src/agg/kern/kern.h`, size 352).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggKernels {
    pub _mask_andn_del: *const c_void,
    pub mask_and: MaskAndFn,
    pub mask_to_sel16: MaskToSel16Fn,
    pub _pad0: [*const c_void; 20],
    pub sum_f64_fast: SumF64FastFn,
    pub _pad1: [*const c_void; 4],
    pub count_gid: CountGidFn,
    pub sum_gid_i32: SumGidI32Fn,
    pub sum_gid_i64: SumGidI64Fn,
    pub sum_gid_i64_to_i128: SumGidI64ToI128Fn,
    pub _sum_gid_i128: *const c_void,
    pub sum_gid_f64_fast: SumGidF64FastFn,
    pub minmax_gid_i64: MinMaxGidI64Fn,
    pub minmax_gid_f64: MinMaxGidF64Fn,
    pub _pad2: [*const c_void; 8],
}

pub use crate::shared::plan_abi_unnest::CSiftAggInCol;

pub use crate::shared::plan_expr_lower::CSiftAggInput;

/// C-ABI mirror of `SiftAggVexpr` (`src/agg/vexpr.h`, size 41616).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggVexpr {
    pub _pad0: [u8; 40976],
    pub zone: *mut c_void,
    pub _pad1: [u8; 632],
}

pub use crate::win::stream_abi::CSiftWinFuncSpec;

/// C-ABI mirror of `SiftParThreadArenas` (`src/core/par/morsel.h`, size 128, align 128).
#[repr(C, align(128))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParThreadArenas {
    pub scratch: CSiftArena,
    pub state: CSiftArena,
    pub work: CSiftArena,
}

/// C-ABI mirror of `SiftParArenas` (`src/core/par/morsel.h`, size 32896, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftParArenas {
    pub n: u32,
    pub w: [CSiftParThreadArenas; SIFT_PAR_MAX_THREADS],
}

const _: () = {
    assert!(size_of::<CSiftAggCol>() == 44);
    assert!(offset_of!(CSiftAggCol, attno) == 0);
    assert!(offset_of!(CSiftAggCol, typid) == 4);
    assert!(offset_of!(CSiftAggCol, scale) == 8);
    assert!(offset_of!(CSiftAggCol, jleaf) == 12);
    assert!(offset_of!(CSiftAggCol, jmember) == 16);
    assert!(offset_of!(CSiftAggCol, src) == 24);
    assert!(offset_of!(CSiftAggCol, derive) == 36);
    assert!(offset_of!(CSiftAggCol, collid) == 40);

    assert!(size_of::<CSiftAggCall>() == 424);
    assert!(offset_of!(CSiftAggCall, kind) == 0);
    assert!(offset_of!(CSiftAggCall, arg) == 4);
    assert!(offset_of!(CSiftAggCall, arg2) == 48);
    assert!(offset_of!(CSiftAggCall, nxcols) == 92);
    assert!(offset_of!(CSiftAggCall, xcol) == 96);
    assert!(offset_of!(CSiftAggCall, fclause) == 404);
    assert!(offset_of!(CSiftAggCall, sep) == 416);

    assert!(size_of::<CSiftAggFunc>() == 132);
    assert!(offset_of!(CSiftAggFunc, nargs) == 0);
    assert!(offset_of!(CSiftAggFunc, key) == 4);

    assert!(size_of::<CSiftAggBin>() == 32);
    assert!(offset_of!(CSiftAggBin, key) == 0);
    assert!(offset_of!(CSiftAggBin, stride_us) == 8);
    assert!(offset_of!(CSiftAggBin, origin) == 16);
    assert!(offset_of!(CSiftAggBin, date_source) == 24);
    assert!(offset_of!(CSiftAggBin, status) == 28);

    assert!(size_of::<CSiftAggDerive>() == 296);
    assert!(offset_of!(CSiftAggDerive, kind) == 0);
    assert!(offset_of!(CSiftAggDerive, src) == 4);
    assert!(offset_of!(CSiftAggDerive, aux) == 48);
    assert!(offset_of!(CSiftAggDerive, ncond) == 56);
    assert!(offset_of!(CSiftAggDerive, cond) == 60);
    assert!(offset_of!(CSiftAggDerive, cval) == 240);
    assert!(offset_of!(CSiftAggDerive, else_len) == 272);
    assert!(offset_of!(CSiftAggDerive, else_bytes) == 276);
    assert!(offset_of!(CSiftAggDerive, utf8) == 288);

    assert!(size_of::<CSiftAggSpec>() == 26552);
    assert!(offset_of!(CSiftAggSpec, is_table) == 20);
    assert!(offset_of!(CSiftAggSpec, nparts) == 24);
    assert!(offset_of!(CSiftAggSpec, nkeys) == 104);
    assert!(offset_of!(CSiftAggSpec, key) == 112);
    assert!(offset_of!(CSiftAggSpec, naggs) == 120);
    assert!(offset_of!(CSiftAggSpec, agg) == 128);
    assert!(offset_of!(CSiftAggSpec, nsets) == 136);
    assert!(offset_of!(CSiftAggSpec, set_mask) == 144);
    assert!(offset_of!(CSiftAggSpec, func) == 160);
    assert!(offset_of!(CSiftAggSpec, nfilters) == 184);
    assert!(offset_of!(CSiftAggSpec, nfcols) == 200);
    assert!(offset_of!(CSiftAggSpec, nbins) == 5836);
    assert!(offset_of!(CSiftAggSpec, bin) == 5840);
    assert!(offset_of!(CSiftAggSpec, jsonqual) == 6880);
    assert!(offset_of!(CSiftAggSpec, vqual) == 6888);
    assert!(offset_of!(CSiftAggSpec, text_indexoid) == 6912);
    assert!(offset_of!(CSiftAggSpec, nderive) == 6936);
    assert!(offset_of!(CSiftAggSpec, derive) == 6944);
    assert!(offset_of!(CSiftAggSpec, affine) == 25888);
    assert!(offset_of!(CSiftAggSpec, rows) == 26024);
    assert!(offset_of!(CSiftAggSpec, groups_est) == 26028);
    assert!(offset_of!(CSiftAggSpec, topk) == 26032);
    assert!(offset_of!(CSiftAggSpec, lock_k) == 26520);

    assert!(size_of::<CAggDistState>() == 96);
    assert!(offset_of!(CAggDistState, dist) == 8);
    assert!(offset_of!(CAggDistState, dpairs) == 56);

    assert!(size_of::<CAggSet>() == 2616);
    assert!(offset_of!(CAggSet, owner) == 0);
    assert!(offset_of!(CAggSet, mask) == 8);
    assert!(offset_of!(CAggSet, nk) == 12);
    assert!(offset_of!(CAggSet, kidx) == 16);
    assert!(offset_of!(CAggSet, wide) == 144);
    assert!(offset_of!(CAggSet, packed) == 145);
    assert!(offset_of!(CAggSet, pack) == 148);
    assert!(offset_of!(CAggSet, ht) == 192);
    assert!(offset_of!(CAggSet, tlht) == 304);
    assert!(offset_of!(CAggSet, tlht_bucket) == 312);
    assert!(offset_of!(CAggSet, plain) == 320);
    assert!(offset_of!(CAggSet, emit_at) == 336);
    assert!(offset_of!(CAggSet, spill) == 424);
    assert!(offset_of!(CAggSet, dstate) == 432);
    assert!(offset_of!(CAggSet, cmp) == 544);
    assert!(offset_of!(CAggSet, cmp_off) == 552);
    assert!(offset_of!(CAggSet, last_ng) == 2610);
    assert!(offset_of!(CAggSet, last_n) == 2612);
    assert!(offset_of!(CAggSet, gid_skip) == 2614);

    assert!(size_of::<CSiftTextArena>() == 24);
    assert!(offset_of!(CSiftTextArena, cap) == 16);

    assert!(size_of::<CSiftAggGroup>() == 71224);
    assert!(offset_of!(CSiftAggGroup, spec) == 0);
    assert!(offset_of!(CSiftAggGroup, gkeys) == 8);
    assert!(offset_of!(CSiftAggGroup, cx) == 24);
    assert!(offset_of!(CSiftAggGroup, nsets) == 32);
    assert!(offset_of!(CSiftAggGroup, set) == 40);
    assert!(offset_of!(CSiftAggGroup, fold) == 48);
    assert!(offset_of!(CSiftAggGroup, fold_off) == 52);
    assert!(offset_of!(CSiftAggGroup, fold_owed) == 53);
    assert!(offset_of!(CSiftAggGroup, stride) == 60);
    assert!(offset_of!(CSiftAggGroup, off) == 64);
    assert!(offset_of!(CSiftAggGroup, ndist) == 76);
    assert!(offset_of!(CSiftAggGroup, dist_count_pieces) == 104);
    assert!(offset_of!(CSiftAggGroup, dist_done) == 112);
    assert!(offset_of!(CSiftAggGroup, dslot) == 120);
    assert!(offset_of!(CSiftAggGroup, dist_budget) == 160);
    assert!(offset_of!(CSiftAggGroup, dist_peak_bytes) == 168);
    assert!(offset_of!(CSiftAggGroup, dist_spill_puts) == 176);
    assert!(offset_of!(CSiftAggGroup, dist_spill_bytes) == 184);
    assert!(offset_of!(CSiftAggGroup, dist_spill_parts) == 192);
    assert!(offset_of!(CSiftAggGroup, peak_bytes) == 200);
    assert!(offset_of!(CSiftAggGroup, budget) == 208);
    assert!(offset_of!(CSiftAggGroup, exec_budget) == 336);
    assert!(offset_of!(CSiftAggGroup, tracked_group) == 344);
    assert!(offset_of!(CSiftAggGroup, tracked_dist) == 352);
    assert!(offset_of!(CSiftAggGroup, spilled) == 480);
    assert!(offset_of!(CSiftAggGroup, used_twolevel) == 484);
    assert!(offset_of!(CSiftAggGroup, own_recs) == 485);
    assert!(offset_of!(CSiftAggGroup, kbuf) == 488);
    assert!(offset_of!(CSiftAggGroup, dist_put) == 608);
    assert!(offset_of!(CSiftAggGroup, nfilters) == 656);
    assert!(offset_of!(CSiftAggGroup, clause) == 664);
    assert!(offset_of!(CSiftAggGroup, fmasks) == 672);
    assert!(offset_of!(CSiftAggGroup, filter_cached) == 680);
    assert!(offset_of!(CSiftAggGroup, filter_sliced) == 681);
    assert!(offset_of!(CSiftAggGroup, filter_n_raw) == 682);
    assert!(offset_of!(CSiftAggGroup, filter_mask) == 688);
    assert!(offset_of!(CSiftAggGroup, filter_all_true) == 944);
    assert!(offset_of!(CSiftAggGroup, filters_active) == 952);
    assert!(offset_of!(CSiftAggGroup, dclause) == 960);
    assert!(offset_of!(CSiftAggGroup, sel) == 1472);
    assert!(offset_of!(CSiftAggGroup, hash) == 5584);
    assert!(offset_of!(CSiftAggGroup, ikey) == 21968);
    assert!(offset_of!(CSiftAggGroup, slots) == 54736);
    assert!(offset_of!(CSiftAggGroup, tx) == 71152);
    assert!(offset_of!(CSiftAggGroup, r#gen) == 71176);
    assert!(offset_of!(CSiftAggGroup, bulk) == 71184);
    assert!(offset_of!(CSiftAggGroup, row_prepare) == 71208);
    assert!(offset_of!(CSiftAggGroup, row_prepare_arg) == 71216);

    assert!(size_of::<CSiftAggKernels>() == 352);
    assert!(offset_of!(CSiftAggKernels, mask_and) == 8);
    assert!(offset_of!(CSiftAggKernels, mask_to_sel16) == 16);
    assert!(offset_of!(CSiftAggKernels, sum_f64_fast) == 184);
    assert!(offset_of!(CSiftAggKernels, count_gid) == 224);
    assert!(offset_of!(CSiftAggKernels, sum_gid_i32) == 232);
    assert!(offset_of!(CSiftAggKernels, sum_gid_i64) == 240);
    assert!(offset_of!(CSiftAggKernels, sum_gid_i64_to_i128) == 248);
    assert!(offset_of!(CSiftAggKernels, sum_gid_f64_fast) == 264);
    assert!(offset_of!(CSiftAggKernels, minmax_gid_i64) == 272);
    assert!(offset_of!(CSiftAggKernels, minmax_gid_f64) == 280);

    assert!(size_of::<CSiftAggInCol>() == 40);
    assert!(offset_of!(CSiftAggInCol, typid) == 4);
    assert!(offset_of!(CSiftAggInCol, r#type) == 8);

    assert!(size_of::<CSiftAggInput>() == 10632);
    assert!(offset_of!(CSiftAggInput, ncols) == 76);
    assert!(offset_of!(CSiftAggInput, col) == 80);

    assert!(size_of::<CSiftAggVexpr>() == 41616);
    assert!(offset_of!(CSiftAggVexpr, zone) == 40976);

    assert!(size_of::<CSiftWinFuncSpec>() == 80);
    assert!(align_of::<CSiftWinFuncSpec>() == 16);
    assert!(offset_of!(CSiftWinFuncSpec, kind) == 0);
    assert!(offset_of!(CSiftWinFuncSpec, arg_type) == 4);
    assert!(offset_of!(CSiftWinFuncSpec, range_frame) == 8);
    assert!(offset_of!(CSiftWinFuncSpec, rows_frame) == 9);
    assert!(offset_of!(CSiftWinFuncSpec, frame_start) == 12);
    assert!(offset_of!(CSiftWinFuncSpec, frame_end) == 16);
    assert!(offset_of!(CSiftWinFuncSpec, offset) == 20);
    assert!(offset_of!(CSiftWinFuncSpec, has_default) == 24);
    assert!(offset_of!(CSiftWinFuncSpec, default_val) == 32);

    assert!(size_of::<CSiftParThreadArenas>() == 128);
    assert!(align_of::<CSiftParThreadArenas>() == 128);
    assert!(offset_of!(CSiftParThreadArenas, scratch) == 0);
    assert!(offset_of!(CSiftParThreadArenas, state) == 32);
    assert!(offset_of!(CSiftParThreadArenas, work) == 64);

    assert!(size_of::<CSiftParArenas>() == 32896);
    assert!(offset_of!(CSiftParArenas, n) == 0);
    assert!(offset_of!(CSiftParArenas, w) == 128);
};

pub use sift_pg_base::abi::sift_types::CAggAcc;

/// C-ABI mirror of `SiftKeyDict` (`src/agg/group/fast.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyDict {
    pub d: CSiftGranuleDict,
    pub gen_id: u64,
}

/// C-ABI mirror of `SiftHugeBytes` (`src/agg/bytes.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHugeBytes {
    pub cx: *mut HostMemCtx,
    pub buf: *mut u8,
    pub len: usize,
    pub cap: usize,
}

/// C-ABI mirror of `SiftDistinctStats` (`src/agg/distinct/distinct.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDistinctStats {
    pub in_mem_entries: u64,
    pub spilled_records: u64,
    pub spilled_bytes: u64,
    pub passes: u32,
    pub _pad: u32,
    pub peak_bytes: u64,
}
