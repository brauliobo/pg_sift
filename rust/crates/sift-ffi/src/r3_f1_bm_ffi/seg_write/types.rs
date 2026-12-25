//! Core types for the Format 1 column segment writer (`ColSegWriter`, `PointAcc`,
//! `SetAcc`, `CountAcc`, `OrdBlock`, `MirrorPiece`).

use core::ffi::{c_int, c_void};

use sift_abi::HostMemCtx;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftCDictC;
use crate::am_table_ffi::f1_dict_ser::SiftCcPolicyC;
use crate::am_table_ffi::f1_gorder::{SiftBlobC, StringInfoDataC};
use crate::am_table_ffi::f1_ktab::SiftCKtab;
use crate::am_table_ffi::f1_point::SiftCPackParC;
use crate::flip2_f1::SiftCZoneC;
use crate::flip2_f1::batch_dead::SiftColFoundViewC;
use crate::flip2_f1::pagg_types::{SiftCLeafAggC, SiftCPaggSpecC};
use crate::flip2_f1::spool::SiftEntSetC;
use crate::r3_f1_bm_ffi::abi::{
    SIFT_COL_CUT_MAX, SiftColFillC, SiftColFirstUnitFn, SiftColSBRefC, SiftMemTrackerC, VersUnitC,
};
use crate::r3_f1_bm_ffi::seg_write::groups::KeyGroups;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum MirrorPrio {
    Order = 1,
    Points = 2,
    Zones = 3,
    Pagg = 4,
    Sets = 5,
    Head = 6,
    ZoneArr = 7,
}

#[derive(Copy, Clone)]
pub(crate) struct MirrorPiece {
    pub off: u64,
    pub len: u32,
    pub at: u32,
    pub prio: MirrorPrio,
}

pub(crate) struct OrdBlock {
    pub nch: u32,
    pub nent: u32,
    pub nvals: u32,
    pub tab: SiftBlobC,
}

pub(crate) struct PointAcc {
    pub key: *mut i64,
    pub row: *mut u32,
    pub tid: *mut u64,
    pub n: u32,
    pub cap: u32,
    pub bad: bool,
    pub want: bool,
    pub tids: bool,
    pub ends: bool,
    pub tperm: bool,
    pub spool: bool,
    pub unordered: bool,
    pub last_key: i64,
    pub last_tid: u64,
    pub vals: SiftEntSetC,
    pub nulls: SiftEntSetC,
    pub ord: bool,
    pub gk: *mut i64,
    pub gok: *mut u8,
    pub ngk: *mut i64,
    pub ngok: *mut u8,
    pub ntid: *mut u64,
    pub nn: u32,
    pub ncap: u32,
    pub gcap: u32,
    pub ob: [OrdBlock; 2],
    pub nslots: u32,
    pub exact: bool,
    pub par: SiftCPackParC,
    pub nkeys: u32,
    pub words: u32,
    pub tab: StringInfoDataC,
}

pub(crate) struct CountAcc {
    pub rows: *mut u32,
    pub cap: u32,
    pub bad: bool,
}

pub(crate) struct SetAcc {
    pub blobs: StringInfoDataC,
    pub off: *mut u64,
    pub any: bool,
    pub kinds: u32,
}

/// Rust-owned state behind the opaque C handle `SiftColSegWriter *`.
#[allow(missing_debug_implementations)]
pub struct ColSegWriter {
    pub tracker: SiftMemTrackerC,
    pub(crate) kg: Option<Box<KeyGroups>>,
    pub(crate) kg_known: bool,
    pub(crate) wt: *mut c_void,
    pub(crate) fill: *mut SiftColFillC,
    pub(crate) found: *mut SiftColFoundViewC,
    pub(crate) index_rows: u64,
    pub(crate) seg_gen: u64,
    pub(crate) schema: *const SiftColSchema,
    pub(crate) pol: *const SiftCcPolicyC,
    pub(crate) mcxt: *mut HostMemCtx,
    pub(crate) scxt: *mut HostMemCtx,
    pub(crate) dcxt: *mut HostMemCtx,
    pub(crate) pcxt: *mut HostMemCtx,
    pub(crate) sw: *mut c_void,
    pub(crate) dict: *mut *mut SiftCDictC,
    pub(crate) dictmap: *mut *mut u32,
    pub(crate) inl: *mut bool,
    pub(crate) zones: *mut SiftCZoneC,
    pub(crate) mirror: Vec<MirrorPiece>,
    pub(crate) mirror_bytes: Vec<u8>,
    pub(crate) lst: *mut u8,
    pub(crate) lstlen: usize,
    pub(crate) pagg: SiftCPaggSpecC,
    pub(crate) lagg: *mut SiftCLeafAggC,
    pub(crate) cubeoff: *mut u64,
    pub(crate) cube: StringInfoDataC,
    pub(crate) ecubeoff: *mut u64,
    pub(crate) ecube: StringInfoDataC,
    pub(crate) xcubeoff: *mut u64,
    pub(crate) xcube: StringInfoDataC,
    pub(crate) xecubeoff: *mut u64,
    pub(crate) xecube: StringInfoDataC,
    pub(crate) excepts: bool,
    pub(crate) anyexc: bool,
    pub(crate) anymeaslen: bool,
    pub(crate) pmask: *mut u64,
    pub(crate) sbdir: *mut SiftColSBRefC,
    pub(crate) nsb: u32,
    pub(crate) capsb: u32,
    pub(crate) rows: u64,
    pub(crate) sb_lo: u32,
    pub(crate) sb_hi: u32,
    pub(crate) keycol: c_int,
    pub(crate) arrival: bool,
    pub(crate) ncut: usize,
    pub(crate) cut: [c_int; SIFT_COL_CUT_MAX],
    pub(crate) aim_rows: u32,
    pub(crate) keyed: bool,
    pub(crate) first_fn: SiftColFirstUnitFn,
    pub(crate) first_arg: *mut c_void,
    pub(crate) format: u8,
    pub(crate) setting: u8,
    pub(crate) set: *mut SetAcc,
    pub(crate) anysets: bool,
    pub(crate) anypres: bool,
    pub(crate) anyrunl: bool,
    pub(crate) run: *mut SetAcc,
    pub(crate) anyruns: bool,
    pub(crate) anyheads: bool,
    pub(crate) hll: *mut SetAcc,
    pub(crate) anyhll: bool,
    pub(crate) kt: *mut SiftCKtab,
    pub(crate) ktab: StringInfoDataC,
    pub(crate) cnt: *mut CountAcc,
    pub(crate) pt: *mut PointAcc,
    pub(crate) anypoints: bool,
    pub(crate) anyord: bool,
    pub(crate) anydual: bool,
    pub(crate) anydense: bool,
    pub(crate) anytextord: bool,
    pub(crate) anytextperm: bool,
    pub(crate) wantord: bool,
    pub(crate) wantends: bool,
    pub(crate) anyends: bool,
    pub(crate) anycompact: bool,
    pub(crate) anyseek: bool,
    pub(crate) anypacked: bool,
    pub(crate) anytids: bool,
    pub(crate) inexact: bool,
    pub(crate) dform: *mut u8,
    pub(crate) buf: StringInfoDataC,
    pub(crate) vunit: *mut VersUnitC,
    pub(crate) vblob: StringInfoDataC,
    pub(crate) anyver: bool,
    pub(crate) vmin: u32,
    pub(crate) vmax: u32,
}

/// Direct pure C-ABI export for `sift_colw_rows`.
///
/// # Safety
/// `w` must be a valid `ColSegWriter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_rows(w: *const ColSegWriter) -> u64 {
    // SAFETY: caller guarantees valid `w`.
    unsafe { (*w).rows }
}

/// Direct pure C-ABI export for `sift_colw_set_index_rows`.
///
/// # Safety
/// `w` must be a valid `ColSegWriter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_set_index_rows(w: *mut ColSegWriter, rows: u64) {
    // SAFETY: caller guarantees valid `w`.
    unsafe { (*w).index_rows = rows };
}

/// Direct pure C-ABI export for `sift_colw_bytes`.
///
/// # Safety
/// `w` must be a valid `ColSegWriter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_bytes(w: *const ColSegWriter) -> u64 {
    // SAFETY: caller guarantees valid `w` and `w.sw`.
    unsafe { crate::r3_f1_bm_ffi::abi::sift_sw_tell((*w).sw) }
}

/// Direct pure C-ABI export for `sift_colw_held`.
///
/// # Safety
/// `w` must be a valid `ColSegWriter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_held(w: *mut ColSegWriter) -> usize {
    // SAFETY: caller guarantees valid `w`.
    unsafe { crate::r3_f1_bm_ffi::abi::sift_mem_used(&mut (*w).tracker) }
}

/// Direct pure C-ABI export for `sift_colw_full`.
///
/// # Safety
/// `w` must be a valid `ColSegWriter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_full(w: *mut ColSegWriter) -> bool {
    // SAFETY: caller guarantees valid `w`.
    let w = unsafe { &mut *w };
    // SAFETY: `w.tracker` is initialized.
    let pressure = unsafe { crate::r3_f1_bm_ffi::abi::sift_r3_mem_pressure(&mut w.tracker, true) };
    pressure >= crate::r3_f1_bm_ffi::abi::SIFT_MEM_SOFT
        || w.rows >= crate::r3_f1_bm_ffi::abi::SIFT_CPOINT_BUILD_ROWS
}

/// Direct pure C-ABI export for `sift_colw_on_first_unit`.
///
/// # Safety
/// `w` must be a valid `ColSegWriter` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_on_first_unit(
    w: *mut ColSegWriter,
    fn_ptr: SiftColFirstUnitFn,
    arg: *mut c_void,
) {
    // SAFETY: caller guarantees valid `w`.
    let w = unsafe { &mut *w };
    w.first_fn = fn_ptr;
    w.first_arg = arg;
}

/// Direct pure C-ABI export for `sift_colw_entry_leaves`.
///
/// # Safety
/// `spec` and `ords` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colw_entry_leaves(
    spec: *const SiftCPaggSpecC,
    ncols: c_int,
    ords: *mut c_int,
) -> c_int {
    // SAFETY: caller guarantees valid `spec` and `ords`.
    let spec = unsafe { &*spec };
    let mut leaves = 0i32;
    let mut nords = 0i32;
    for c in 0..(ncols.max(0) as usize) {
        if spec.point_tid[c] || spec.gorder[c] {
            leaves += 1;
        }
        if spec.gorder[c] {
            nords += 1;
        }
    }
    // SAFETY: `ords` is valid.
    unsafe { *ords = nords };
    leaves
}
