//! Shared C-ABI struct mirrors, constants, and PG leaf declarations for
//! `r3_f2_gp_ffi::scan_ffi`.

use core::ffi::CStr;
use core::ffi::{c_int, c_void};
use core::mem::{size_of, zeroed};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2_storage::col_delta::CPlanSnapshotPrefix;
use crate::f2d_storage_ffi::abi::{CColPred, CGranuleDesc, CVariantExcSummary};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPart, CSiftPartDesc, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::r3_f2_fm_ffi::col_delta_idx::CColView;
use crate::r3_f2_gp_ffi::proj_scan_ffi::CF2Bound;

pub(crate) use crate::f2::storage::abi::consts::SIFT_POINT_ROWS_MAX;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SEL_SLACK;
pub(crate) use sift_abi::col::{
    SIFT_COLOP_EQ as ABI_COLOP_EQ, SIFT_COLOP_IN as ABI_COLOP_IN,
    SIFT_COLOP_KEY_EXISTS as ABI_COLOP_KEY_EXISTS, SIFT_COLOP_NOTNULL as ABI_COLOP_NOTNULL,
    SIFT_COLOP_PREFIX as ABI_COLOP_PREFIX, SIFT_COLS_INT, SIFT_COLS_STR,
};
pub(crate) use sift_abi::format::SIFT_DV_MASK_WORDS;
pub(crate) const SIFT_NULL_SPARSE_MAX_DIV: u16 = 16;
pub(crate) use crate::f2::storage::abi::consts::SIFT_CFILT_WORDS;
pub(crate) use crate::f2::storage::abi::consts::SIFT_COL_TID_IDX;
pub(crate) const SIFT_PF_FIRST_GRANULES: u32 = 4;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PF_WINDOW_GRANULES;
pub(crate) const SIFT_PF_MAX_GAP_PAGES: u64 = 2;
pub(crate) const SIFT_PF_MIN_PAGES: usize = 2;
pub(crate) const COLOP_EQ: c_int = ABI_COLOP_EQ as c_int;
pub(crate) const COLOP_IN: c_int = ABI_COLOP_IN as c_int;
pub(crate) const COLOP_NOTNULL: c_int = ABI_COLOP_NOTNULL as c_int;
pub(crate) const COLOP_PREFIX: c_int = ABI_COLOP_PREFIX as c_int;
pub(crate) const COLOP_KEY_EXISTS: c_int = ABI_COLOP_KEY_EXISTS as c_int;
pub(crate) const SIFT_COLOP_EXT_BASE: c_int = 19;
pub(crate) const V_NO: c_int = 0;
pub(crate) const V_YES: c_int = 1;
pub(crate) const V_MAYBE: c_int = 2;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SKIP_ALL_MATCH;
pub(crate) use crate::f2::storage::abi::consts::SIFT_SKIP_PRUNE;
pub(crate) const SIFT_STORE_PRUNE_ZONE: c_int = 2;
pub(crate) const SIFT_STORE_PRUNE_SKIP: c_int = 3;

pub(crate) const STAT_EXACT: c_int = 0;
pub(crate) const STAT_RECHECK: c_int = 1;
pub(crate) const STAT_ZONE_SKIPPED: c_int = 2;
pub(crate) const STAT_READ: c_int = 3;
pub(crate) const STAT_SPARSE: c_int = 4;
pub(crate) const STAT_PARTS_READ: c_int = 5;
pub(crate) const STAT_PARTS_TIME_SKIPPED: c_int = 6;
pub(crate) const STAT_PARTITIONS_TIME_SKIPPED: c_int = 7;
pub(crate) const STAT_SKIP_PROBED: c_int = 8;
pub(crate) const STAT_SKIP_PRUNED: c_int = 9;
pub(crate) const STAT_PART_PRUNED: c_int = 10;
pub(crate) const STAT_LATE_SKIPPED: c_int = 11;
pub(crate) const STAT_PREFETCHED: c_int = 12;
pub(crate) const STAT_STRIDES_PRUNED: c_int = 13;

pub(crate) const GSTAT_SCANNED: c_int = 0;
pub(crate) const GSTAT_PRUNED_ZONE: c_int = 1;
pub(crate) const GSTAT_PRUNED_BLOOM: c_int = 2;
pub(crate) const GSTAT_PRUNED_SKIP: c_int = 3;
pub(crate) const GSTAT_PRUNED_DICT: c_int = 4;
pub(crate) const GSTAT_PRUNED_SEARCH: c_int = 5;
pub(crate) const GSTAT_PRUNED_TID: c_int = 6;
pub(crate) const GSTAT_PRUNED_ROUTER: c_int = 7;
pub(crate) const GSTAT_L0_SLABS: c_int = 8;
pub(crate) const GSTAT_BYTES_COMP: c_int = 9;
pub(crate) const GSTAT_BYTES_DEC: c_int = 10;
pub(crate) const GSTAT_DIRTY: c_int = 11;
pub(crate) const GSTAT_SURVEY: c_int = 12;
pub(crate) const GSTAT_POINT_ROWS: c_int = 13;
pub(crate) const GSTAT_AIO_BATCHES: c_int = 14;
pub(crate) const GSTAT_AIO_BLOCKS: c_int = 15;

pub(crate) const FLG_HAS_SINK: u32 = 1 << 0;
pub(crate) const FLG_HAS_PART_SINK: u32 = 1 << 1;
pub(crate) const FLG_HAS_PART_DICT_SINK: u32 = 1 << 2;
pub(crate) const FLG_HAS_ZONE_SINK: u32 = 1 << 3;
pub(crate) const FLG_HAS_GRAN_SINK: u32 = 1 << 4;
pub(crate) const FLG_HAS_PINWIN: u32 = 1 << 8;
pub(crate) const FLG_HAS_ROW_MASK: u32 = 1 << 9;
pub(crate) const FLG_HAS_CD: u32 = 1 << 10;
pub(crate) const FLG_SINK_MAYBE: u32 = 1 << 11;
pub(crate) const FLG_SINK_DEFERRED: u32 = 1 << 12;
pub(crate) const FLG_HEAP_DECIDE: u32 = 1 << 13;
pub(crate) const FLG_TIDS_UNNEEDED: u32 = 1 << 14;
pub(crate) const FLG_RECHECK_ALL: u32 = 1 << 15;
pub(crate) const FLG_SURVEY: u32 = 1 << 16;
pub(crate) const FLG_POSSIBLE: u32 = 1 << 17;
pub(crate) const FLG_COMPILED: u32 = 1 << 18;
pub(crate) const FLG_TID_RANGE: u32 = 1 << 19;
pub(crate) const FLG_WHOLE_PARTS: u32 = 1 << 20;
pub(crate) const FLG_KEYS_IN_OR_MULTI: u32 = 1 << 21;
pub(crate) const FLG_BOUND_ACTIVE: u32 = 1 << 22;
pub(crate) const FLG_AF_SEEN_ANY: u32 = 1 << 23;
pub(crate) const FLG_FRONTIER_READY: u32 = 1 << 24;

/// C-ABI mirror of `SiftScanPgInfo` in `src/host_pg/f2_scan_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanPgInfo {
    pub cx: *mut c_void,
    pub part_cx: *mut c_void,
    pub caller_cx: *mut c_void,
    pub preds: *const CColPred,
    pub psets: *mut c_void,
    pub cf: *mut CSiftCfiltPred,
    pub cf_ok: *const bool,
    pub ret_leaf: *const c_int,
    pub sink_leaves: *const c_int,
    pub sink_dict: *const bool,
    pub skip_gens: *const u64,
    pub part: *const CSiftPartDesc,
    pub pinned_plan: *const CPlanSnapshotPrefix,
    pub router: *const c_void,
    pub bridge: *const c_void,
    pub cands: *const CSiftPointCands,
    pub bound: *const CF2Bound,
    pub preloaded: *const CPinReplayGranule,
    pub zones: *const c_void,
    pub dyn_preds: *const c_void,
    pub grans: *mut c_void,
    pub bscores: *mut f32,
    pub bridge_seen: *mut u64,
    pub bridge_skipped: *mut u64,
    pub keys_lo: *const u8,
    pub keys_hi: *const u8,
    pub keys_ptr: *const c_void,
    pub time_ptr: *const c_void,
    pub keyplan_ptr: *const c_void,
    pub lf_ptr: *mut c_void,
    pub gran_sink: *const c_void,
    pub gran_arg: *mut c_void,
    pub npreds: c_int,
    pub nret: c_int,
    pub nsink_leaves: c_int,
    pub nskip_gens: c_int,
    pub nzones: c_int,
    pub ndyn_preds: c_int,
    pub bound_sink_leaf: c_int,
    pub tid_lo: u64,
    pub tid_hi: u64,
    pub rowwin_hi: u16,
    pub rowwin_fwd: bool,
    pub _pad0: u8,
    pub flags: u32,
}

impl CScanPgInfo {
    #[inline]
    pub(crate) unsafe fn load(s: *const c_void) -> Self {
        // SAFETY: `CScanPgInfo` is POD.
        let mut out: Self = unsafe { zeroed() };
        // SAFETY: fills `out` from `F2Scan`.
        unsafe { sift_scan_pg_info(s.cast_mut(), &mut out) };
        out
    }

    #[inline]
    pub(crate) const fn flag(&self, bit: u32) -> bool {
        (self.flags & bit) != 0
    }
}

/// C-ABI mirror of `SiftScanOp` in `src/host_pg/f2_scan_pg.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScanOp {
    pub rel: *mut c_void,
    pub s: *mut c_void,
    pub schema: *const CSiftColSchema,
    pub f: *const c_void,
    pub pin: *mut CSiftF2PartPin,
    pub part: *const CSiftPart,
    pub desc: *const CSiftPartDesc,
    pub e: *const CSiftPartitionEntry,
    pub tv: *const CSiftPartTailView,
    pub pp: *mut CPartPreds,
    pub lg: *mut CSiftLazyGranule,
    pub gv: *mut CGranuleView,
    pub dg: *const c_void,
    pub px: *const c_void,
    pub snap: *mut c_void,
    pub cx: *mut c_void,
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub p5: *mut c_void,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub g: u32,
    pub g0: u32,
    pub k: c_int,
    pub n: c_int,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub _pad0: u8,
}

impl Default for CScanOp {
    fn default() -> Self {
        // SAFETY: all-zero `CScanOp` is valid POD.
        unsafe { zeroed() }
    }
}

/// C-ABI mirror of `PartPreds` (`src/col/f2/scan/int.h`, 160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartPreds {
    pub skip: *mut c_void,
    pub sq: *mut *mut c_void,
    pub cf: *mut CSiftCfiltPred,
    pub cd_map: *const c_void,
    pub exc: *const CVariantExcSummary,
    pub nexc: c_int,
    pub _pad0: u32,
    pub patch: *const CVariantExcSummary,
    pub npatch: c_int,
    pub stride_leaf: c_int,
    pub stride_lo: i64,
    pub stride_hi: i64,
    pub stride_zones: *const SiftZone,
    pub daymask: *const c_void,
    pub dm_use: bool,
    pub _pad1: [u8; 7],
    pub dm_lo: i64,
    pub dm_hi: i64,
    pub _tail: [u8; 40],
}

/// C-ABI mirror of `SiftPointCands` (`src/col/f2/point_dir.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPointCands {
    pub _head: [u8; 16],
    pub pred: *const CColPred,
    pub _mid: [u8; 12],
    pub pred_idx: c_int,
    pub _tail: [u8; 8],
}

/// C-ABI mirror of `PartCx` (`src/col/f2/scan/par_int.h`, 216 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartCx {
    pub pin: *mut CSiftF2PartPin,
    pub pp: CPartPreds,
    pub pc: CSiftPointCands,
}

/// C-ABI mirror of `SiftCfiltPred` (`src/col/granule/cfilt/cfilt.h`, 192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCfiltPred {
    pub _head: [u8; 8],
    pub pred: *const CColPred,
    pub _mid: [u8; 152],
    pub str_flag: bool,
    pub _pad0: [u8; 7],
    pub part: *mut c_void,
    pub fsst_part: *mut c_void,
}

/// C-ABI mirror of `SiftLazyGranule` (`src/col/f2/lazy.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLazyGranule {
    pub _head: [u8; 8],
    pub gd: CGranuleDesc,
    pub rec: *mut u8,
    pub loaded: *mut bool,
    pub _mid: [u8; 8],
    pub prefix_len: u32,
    pub nchunks: c_int,
}

/// C-ABI mirror of `SiftGranuleView` (64 bytes opaque).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleView {
    pub _raw: [u64; 8],
}

/// C-ABI mirror of `SiftPinReplayGranule` (`src/col/f2/scan/int.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPinReplayGranule {
    pub granule: *const CSiftLazyGranule,
    pub decided: *const bool,
}

/// C-ABI mirror of `GranuleWindow` (`src/col/f2/scan/int.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleWindow {
    pub skipped: [bool; SIFT_PF_WINDOW_GRANULES],
    pub decided: *mut bool,
    pub exceptions: *mut bool,
    pub base: u32,
    pub end: u32,
}

/// C-ABI mirror of `SiftF2Spans` (`src/col/f2/f2.h`, 136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Spans {
    pub items: *mut [u32; 2],
    pub local: [[u32; 2]; 16],
}

/// C-ABI mirror of `SiftF2Batch` (`src/col/f2/sink/sink.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2Batch {
    pub views: *mut CColView,
    pub tid: *const u64,
    pub live: *const u64,
    pub scores: *const f32,
    pub maybe: *const u64,
    pub part: *const CSiftPartDesc,
    pub n: c_int,
    pub _pad0: u32,
    pub _tail: [u64; 4],
}

/// C-ABI mirror of `SiftF2GranOffer` (`src/col/f2/sink/sink.h`, 168 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2GranOffer {
    pub rel: *mut c_void,
    pub part: *const CSiftPart,
    pub desc: *const CSiftPartDesc,
    pub schema: *const CSiftColSchema,
    pub g: u32,
    pub _pad0: u32,
    pub gd: *const CGranuleDesc,
    pub dead: *const c_void,
    pub snap: *mut c_void,
    pub preds: *const CColPred,
    pub psets: *const c_void,
    pub npreds: c_int,
    pub _pad1: u32,
    pub decided: *const bool,
    pub zones: *const *const SiftZone,
    pub exceptions: *const bool,
    pub pend_hit: bool,
    pub _pad2: [u8; 7],
    pub patch: *const c_void,
    pub patch_attno: *const i16,
    pub px: *const c_void,
    pub vis: c_int,
    pub _pad3: u32,
    pub phys: *const i16,
    pub _pad4: u64,
}

/// C-ABI mirror of `SiftConjunctInit` (`src/agg/filter_adapt.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CConjunctInit {
    pub col: c_int,
    pub barrier_group: u8,
    pub _pad0: [u8; 3],
    pub pass_prior: f64,
    pub cpu_ns_row: f64,
    pub io_bytes_row: f64,
}

/// C-ABI mirror of `F2Unit` (`src/col/f2/scan/par_int.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Unit {
    pub e: *const CSiftPartitionEntry,
    pub d: *const CSiftPartDesc,
    pub px: *const c_void,
    pub tv: *const CSiftPartTailView,
    pub manifest_ver: u64,
}

/// C-ABI mirror of `SiftUniqHit` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUniqHit {
    pub _head: u32,
    pub tid: [u8; 6],
    pub _pad: [u8; 2],
}

/// C-ABI mirror of `SiftUniqHits` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUniqHits {
    pub n: c_int,
    pub _pad: u32,
    pub hit: *const CSiftUniqHit,
}

/// C-ABI mirror of `SiftUniqLookup` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUniqLookup {
    pub plan: *const CPlanSnapshotPrefix,
    pub hits: CSiftUniqHits,
}

const _: () = assert!(size_of::<CPartPreds>() == 160);
const _: () = assert!(size_of::<CPartCx>() == 216);
const _: () = assert!(size_of::<CSiftLazyGranule>() == 104);
const _: () = assert!(size_of::<CSiftPointCands>() == 48);
const _: () = assert!(size_of::<CSiftCfiltPred>() == 192);
const _: () = assert!(size_of::<CSiftF2Spans>() == 136);
const _: () = assert!(size_of::<CGranuleView>() == 64);
const _: () = assert!(size_of::<CSiftF2Batch>() == 88);
const _: () = assert!(size_of::<CSiftF2GranOffer>() == 168);
const _: () = assert!(size_of::<CGranuleWindow>() == 32);
const _: () = assert!(size_of::<CConjunctInit>() == 32);
const _: () = assert!(size_of::<CSiftUniqLookup>() == 24);
const _: () = assert!(size_of::<CSiftUniqHit>() == 12);

unsafe extern "C" {
    pub(crate) fn sift_scan_pg_info(s: *mut c_void, out: *mut CScanPgInfo);
    pub(crate) fn sift_scan_pg_set(s: *mut c_void, field: c_int, val: usize);
    #[link_name = "sift_scan_pg_misc_cb"]
    pub(crate) fn sift_scan_pg_misc_cb_c(op: c_int, a: *mut CScanOp);
    pub(crate) fn sift_scan_pg_op_try(
        op: c_int,
        a: *mut CScanOp,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub(crate) unsafe fn sift_scan_pg_gran_stat(s: *mut c_void, field: c_int, add: u64) {
    unsafe { super::op_dispatch::scan_pg_gran_stat(s, field, add) };
}

#[inline]
pub(crate) unsafe fn sift_scan_pg_stat(field: c_int, add: u64) {
    // SAFETY: updates test counter array.
    unsafe { super::op_dispatch::scan_pg_stat(field, add) };
}

#[inline]
pub(crate) unsafe fn sift_scan_pg_pdel_has(px: *const c_void, tid: u64) -> bool {
    // SAFETY: forwards to pure-Rust `pdel_has`.
    unsafe { super::op_dispatch::scan_pdel_has(px, tid) }
}

#[inline]
pub(crate) unsafe fn sift_scan_pg_misc_cb(op: c_int, a: *mut CScanOp) {
    // SAFETY: forwards to Rust/C misc dispatcher.
    unsafe { super::op_dispatch::dispatch_scan_misc(op, a) }
}

pub(crate) fn pg_op_c(op: c_int, a: &mut CScanOp) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_scan_pg_op_try` runs inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_scan_pg_op_try(op, a, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

pub(crate) fn pg_op(op: c_int, a: &mut CScanOp) -> Result<(), SiftError> {
    super::op_dispatch::dispatch_scan_pg_op(op, a)
}

pub(crate) struct ExactCxGuard(pub(crate) *mut c_void);
impl ExactCxGuard {
    pub(crate) fn new(parent: *mut c_void, name: &'static CStr) -> Result<Self, SiftError> {
        let mut cx = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            crate::f2_storage::col_delta::sift_r3_host_alloc_exact_cx(
                parent,
                name.as_ptr(),
                &mut cx,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(Self(cx))
    }
}
impl Drop for ExactCxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { crate::r3_f2_pc_ffi::pg_mcxt_delete(self.0) };
        }
    }
}

pub(crate) struct PartCxResetGuard(pub(crate) *mut c_void);
impl Drop for PartCxResetGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { crate::r3_f2_pc_ffi::pg_mcxt_reset(self.0) };
        }
    }
}

pub(crate) unsafe fn ensure_part_cx_guard(
    s: *mut c_void,
    info: &CScanPgInfo,
) -> Result<(PartCxResetGuard, *mut c_void), SiftError> {
    let mut part_cx = info.part_cx;
    let use_part_cx = !info.flag(FLG_HAS_PINWIN);
    if use_part_cx && part_cx.is_null() {
        let g = ExactCxGuard::new(info.cx, c"sift f2 scan part")?;
        part_cx = g.0;
        core::mem::forget(g);
        unsafe { sift_scan_pg_set(s, 6, part_cx as usize) };
    }
    Ok((
        PartCxResetGuard(if use_part_cx {
            part_cx
        } else {
            ptr::null_mut()
        }),
        part_cx,
    ))
}

pub(crate) unsafe fn rel_key_sig(rel: *mut c_void) -> u32 {
    let mut f_ptr: *const crate::f2d_storage_ffi::abi_structs::CSiftF2Rel = ptr::null();
    unsafe {
        crate::f2_storage::col_delta::sift_cd_pg_col_info(
            rel,
            ptr::null(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut f_ptr,
            ptr::null_mut(),
        );
        crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig(
            (&(*f_ptr).spec as *const crate::f2d_storage_ffi::abi_structs::CSiftPartSpec).cast(),
        )
    }
}

pub(crate) unsafe fn load_chunks_and_stat(
    rel: *mut c_void,
    s: *const c_void,
    lg: *mut CSiftLazyGranule,
    chunks: &[c_int],
) -> Result<(), SiftError> {
    if !chunks.is_empty() {
        let mut op = CScanOp {
            rel,
            lg,
            p0: chunks.as_ptr().cast_mut().cast(),
            n: chunks.len() as c_int,
            b0: false,
            ..Default::default()
        };
        pg_op(9, &mut op)?;
        unsafe { sift_scan_pg_gran_stat(s.cast_mut(), GSTAT_BYTES_COMP, op.u0) };
    }
    Ok(())
}

pub(crate) unsafe fn skip_probe_one(
    rel: *mut c_void,
    s: *mut c_void,
    part: *const CSiftPart,
    skip: *mut c_void,
    sqk: *mut c_void,
    g: u32,
    no_nulls: bool,
) -> Result<c_int, SiftError> {
    let mut op = CScanOp {
        rel,
        part,
        p0: skip,
        p1: sqk,
        g,
        b0: no_nulls,
        ..Default::default()
    };
    pg_op(8, &mut op)?;
    if op.n == SIFT_SKIP_PRUNE {
        let mut mop = CScanOp {
            k: op.k,
            ..Default::default()
        };
        unsafe {
            sift_scan_pg_stat(STAT_SKIP_PRUNED, 1);
            sift_scan_pg_misc_cb(7, &mut mop);
            sift_scan_pg_gran_stat(
                s,
                if mop.b0 {
                    GSTAT_PRUNED_BLOOM
                } else {
                    GSTAT_PRUNED_SKIP
                },
                1,
            );
        }
    }
    Ok(op.n)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn exc_blocks_pred_op(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    part: *const CSiftPart,
    schema: *const CSiftColSchema,
    p: &CColPred,
    exc: *const CVariantExcSummary,
    nexc: c_int,
    g: u32,
) -> Result<bool, SiftError> {
    let mut eop = CScanOp {
        rel,
        pin,
        part,
        schema,
        k: p.col,
        p0: (p as *const CColPred).cast_mut().cast(),
        p1: exc.cast_mut().cast(),
        n: nexc,
        g,
        b1: false,
        ..Default::default()
    };
    pg_op(5, &mut eop)?;
    Ok(eop.b0)
}

pub(crate) unsafe fn row_mask_for_granule(
    info: &CScanPgInfo,
    s: *mut c_void,
    g: u32,
) -> *const u64 {
    if !info.flag(FLG_HAS_ROW_MASK) {
        return ptr::null();
    }
    let mut mop = CScanOp {
        s,
        g,
        ..Default::default()
    };
    unsafe { sift_scan_pg_misc_cb(10, &mut mop) };
    mop.p0.cast::<u64>()
}

pub(crate) unsafe fn load_dead_mask(
    dg: *const c_void,
    snap: *mut c_void,
    dead: &mut [u64],
) -> Result<bool, SiftError> {
    if dg.is_null() {
        return Ok(false);
    }
    let mut op = CScanOp {
        dg,
        snap,
        p0: dead.as_mut_ptr().cast(),
        ..Default::default()
    };
    pg_op(19, &mut op)?;
    Ok(op.n > 0)
}
