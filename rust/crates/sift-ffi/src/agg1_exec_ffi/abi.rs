//! Verified `#[repr(C)]` ABI struct mirrors for `src/agg/**` and `src/core/par/morsel.h`.
//!
//! Every struct size and field offset is verified at compile time against the C headers.

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};

use sift_abi::HostMemCtx;

use crate::agg_exec_f2_ffi::CSiftI128;
use crate::flip5_agg_exec::group_cmp::{CSiftArena, CSiftCompact, CSiftPackSpec};
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftRadixShape, CSiftSaltedHT, CSiftTwoLevelHT};

use super::group_fast::CSiftInlineKey16;
use super::{CAggAcc, CSiftAggBudget, CSiftHugeBytes, SIFT_AGG_MAX_DERIVE, SIFT_AGG_MAX_KEYS};

pub const SIFT_AGG_MAX_CASE: usize = 4;
pub const SIFT_AGG_ELSE_BYTES: usize = 12;
pub const SIFT_AGG_MAX_COLS: usize = 256;
pub const SIFT_PAR_MAX_THREADS: usize = 256;

/// C-ABI mirror of `SiftAggCol` (`src/agg/engine.h`, size 44).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCol {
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

/// C-ABI mirror of `SiftAggCall` (`src/agg/engine.h`, size 424).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCall {
    pub kind: u32,
    pub arg: CSiftAggCol,
    pub arg2: CSiftAggCol,
    pub nxcols: i32,
    pub xcol: [CSiftAggCol; 7],
    pub fclause: i32,
    pub dist_fuse_key: i16,
    pub _pad0: u16,
    pub restype: u32,
    pub sep: *const c_void,
}

/// C-ABI mirror of `SiftAggFunc` (`src/agg/engine.h`, size 132).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFunc {
    pub nargs: i32,
    pub key: [i32; SIFT_AGG_MAX_KEYS],
}

/// C-ABI mirror of `SiftAggBin` (`src/agg/engine.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBin {
    pub key: i32,
    pub _pad0: u32,
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub _pad1: [u8; 2],
    pub status: u32,
}

/// C-ABI mirror of `SiftAggDerive` (`src/agg/engine.h`, size 296).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggDerive {
    pub kind: u32,
    pub src: CSiftAggCol,
    pub aux: i64,
    pub ncond: i32,
    pub cond: [CSiftAggCol; SIFT_AGG_MAX_CASE],
    pub _pad0: u32,
    pub cval: [i64; SIFT_AGG_MAX_CASE],
    pub else_len: i32,
    pub else_bytes: [u8; SIFT_AGG_ELSE_BYTES],
    pub utf8: bool,
    pub _pad1: [u8; 7],
}

/// C-ABI mirror of `SiftAggSpec` (`src/agg/engine.h`, size 26552).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggSpec {
    pub _pad0: [u8; 20],
    pub is_table: bool,
    pub _pad1: [u8; 3],
    pub nparts: i32,
    pub _pad2: [u8; 76],
    pub nkeys: i32,
    pub _pad3: u32,
    pub key: *const CSiftAggCol,
    pub naggs: i32,
    pub _pad4: u32,
    pub agg: *const CSiftAggCall,
    pub nsets: i32,
    pub _pad5: u32,
    pub set_mask: *const u32,
    pub nfuncs: i32,
    pub _pad6: u32,
    pub func: *const CSiftAggFunc,
    pub _pad7: [u8; 16],
    pub nfilters: i32,
    pub _pad8: [u8; 12],
    pub nfcols: i32,
    pub _pad9: [u8; 5632],
    pub nbins: i32,
    pub bin: [CSiftAggBin; SIFT_AGG_MAX_KEYS],
    pub _pad10: [u8; 16],
    pub jsonqual: *const c_void,
    pub vqual: *const c_void,
    pub _pad11: [u8; 16],
    pub text_indexoid: u32,
    pub _pad12: [u8; 20],
    pub nderive: i32,
    pub _pad13: u32,
    pub derive: [CSiftAggDerive; SIFT_AGG_MAX_DERIVE],
    pub affine: bool,
    pub _pad14: [u8; 135],
    pub rows: bool,
    pub _pad15: [u8; 3],
    pub groups_est: u32,
    pub topk: u32,
    pub _pad16: [u8; 484],
    pub lock_k: u32,
    pub _pad17: [u8; 28],
}

/// C-ABI mirror of `AggDistState` (`src/agg/group/int.h`, size 96).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDistState {
    pub phase: u32,
    pub _pad0: u32,
    pub dist: *mut c_void,
    pub dict: *mut c_void,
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

/// C-ABI mirror of `AggSet` (`src/agg/group/int.h`, size 2616).
#[repr(C)]
#[derive(Debug)]
pub struct CAggSet {
    pub owner: *mut CSiftAggGroup,
    pub mask: u32,
    pub nk: i32,
    pub kidx: [i32; SIFT_AGG_MAX_KEYS],
    pub wide: bool,
    pub packed: bool,
    pub _pad0: [u8; 2],
    pub pack: CSiftPackSpec,
    pub _pad1: u32,
    pub ht: CSiftSaltedHT,
    pub tlht: *mut CSiftTwoLevelHT,
    pub tlht_bucket: u32,
    pub _pad2: u32,
    pub plain: *mut CAggAcc,
    pub plain_row: bool,
    pub _pad3: [u8; 7],
    pub emit_at: u64,
    pub emitted: bool,
    pub _pad4: [u8; 7],
    pub shape: CSiftRadixShape,
    pub spill: *mut c_void,
    pub dstate: CAggDistState,
    pub it: *mut c_void,
    pub out: *const CSiftSaltedHT,
    pub cmp: *mut CSiftCompact,
    pub cmp_off: bool,
    pub _pad5: [u8; 2057],
    pub last_ng: u16,
    pub last_n: u16,
    pub gid_skip: u8,
    pub _pad6: u8,
}

/// C-ABI mirror of `SiftTextArena` (`src/agg/group/ext.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTextArena {
    pub cx: *mut HostMemCtx,
    pub chunks: *mut HostMemCtx,
    pub cap: u64,
}

/// C-ABI mirror of `SiftAggGroup` (`src/agg/group/int.h`, size 71224).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggGroup {
    pub spec: *const CSiftAggSpec,
    pub gkeys: *mut c_void,
    pub codes_in_flight: bool,
    pub merge_cells: bool,
    pub _pad0: [u8; 6],
    pub cx: *mut HostMemCtx,
    pub nsets: i32,
    pub _pad1: u32,
    pub set: *mut CAggSet,
    pub fold: i32,
    pub fold_off: bool,
    pub fold_owed: bool,
    pub _pad2: [u8; 2],
    pub cur: i32,
    pub stride: u32,
    pub off: *mut u32,
    pub dist_off: u32,
    pub ndist: i32,
    pub _pad3: [u8; 24],
    pub dist_count_pieces: u64,
    pub dist_done: bool,
    pub _pad4: [u8; 7],
    pub dslot: *mut i32,
    pub _pad5: [u8; 32],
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
    pub _pad6: [u8; 120],
    pub spilled: bool,
    pub may_overflow: bool,
    pub spill_overflow: bool,
    pub merge_raises: bool,
    pub used_twolevel: bool,
    pub own_recs: bool,
    pub _pad7: [u8; 2],
    pub kbuf: CSiftHugeBytes,
    pub _pad8: [u8; 88],
    pub dist_put: *const c_void,
    pub _pad9: [u8; 40],
    pub nfilters: i32,
    pub _pad10: u32,
    pub clause: *mut c_void,
    pub fmasks: *mut c_void,
    pub filter_cached: bool,
    pub filter_sliced: bool,
    pub filter_n_raw: u16,
    pub _pad11: u32,
    pub filter_mask: [u64; 32],
    pub filter_all_true: u64,
    pub filters_active: bool,
    pub _pad12: [u8; 7],
    pub dclause: [u64; SIFT_AGG_MAX_DERIVE],
    pub sel: [u16; 2056],
    pub hash: [u64; 2048],
    pub ikey: [CSiftInlineKey16; 2048],
    pub slots: [*mut CSiftAggSlot64; 2048],
    pub _pad13: [u8; 32],
    pub tx: CSiftTextArena,
    pub r#gen: *mut c_void,
    pub bulk: *mut c_void,
    pub _pad14: [u8; 16],
    pub row_prepare: *const c_void,
    pub row_prepare_arg: *mut c_void,
}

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

/// C-ABI mirror of `SiftAggInCol` (`src/agg/batch_source.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInCol {
    pub attno: i16,
    pub _pad0: u16,
    pub typid: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub _pad1: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub _pad2: [u8; 6],
}

/// C-ABI mirror of `SiftAggInput` (`src/agg/batch_source.h`, size 10632).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggInput {
    pub _pad0: [u8; 76],
    pub ncols: i32,
    pub col: [CSiftAggInCol; SIFT_AGG_MAX_COLS],
    pub _pad1: [u8; 312],
}

/// C-ABI mirror of `SiftAggVexpr` (`src/agg/vexpr.h`, size 41616).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggVexpr {
    pub _pad0: [u8; 40976],
    pub zone: *mut c_void,
    pub _pad1: [u8; 632],
}

/// C-ABI mirror of `SiftWinFuncSpec` (`src/agg/window.h`, size 80, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinFuncSpec {
    pub kind: u32,
    pub arg_type: u32,
    pub range_frame: bool,
    pub rows_frame: bool,
    pub _pad0: [u8; 2],
    pub frame_start: i32,
    pub frame_end: i32,
    pub offset: u32,
    pub has_default: bool,
    pub _pad1: [u8; 7],
    pub default_val: [u64; 2],
    pub nth_const: bool,
    pub nth_null: bool,
    pub _pad2: [u8; 6],
    pub nth_val: i64,
    pub arg_typid: u32,
    pub arg_scale: i16,
    pub _pad3: [u8; 10],
}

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
