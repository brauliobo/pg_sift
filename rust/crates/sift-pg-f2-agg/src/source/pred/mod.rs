//! C-ABI FFI cutover for `src/col/f2/pred/pred.c` (`col/f2/pred/ffi.h`):
//! stored-value predicate evaluation (`sift_f2_pred_row`, `sift_f2_pred_refuse`,
//! `sift_f2_pred_int_refuse`, `sift_f2_in_{i64,f8,str}`, `sift_f2_str_pred*`,
//! `sift_f2_undecided`, `sift_f2_net_lane_preds`, etc.).

pub mod eval;
pub mod set;

pub use eval::*;
pub(crate) use set::set_meets_i64;
pub use set::*;

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::slice;

use crate::common::{fmix64, fnv1a_64};
use sift_abi::SiftErrBuf;
use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COL_CMP_ARR_CONTAINS, SIFT_COL_CMP_ARR_OVERLAP, SIFT_COL_CMP_CONTAINS, SIFT_COL_CMP_EQ,
    SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_ICONTAINS, SIFT_COL_CMP_IEQ, SIFT_COL_CMP_IIN,
    SIFT_COL_CMP_IN, SIFT_COL_CMP_IPREFIX, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_JSON_TYPE,
    SIFT_COL_CMP_KEY_EXISTS, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE,
    SIFT_COL_CMP_NOTCONTAINS, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COL_CMP_PREFIX,
    SIFT_COL_CMP_SHAPE, SIFT_COL_CMP_SUFFIX, SIFT_COLD_LOSSY, SIFT_COLD_NOIMAGE, SIFT_COLD_SHAPE,
    SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_NUMERIC, SIFT_COLT_OTHER, SIFT_COLT_TIMETZ,
    SIFT_COLT_VARLENA, SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL,
    SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING, SIFT_COLTAG_UNSURE, SIFT_COLTAG_WIDE_BLOB,
};
use sift_pg_core::shred::{
    sift_like_find, sift_like_has_high, sift_like_needle_borrow, sift_like_test,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;

// Verdict (`src/col/f2/pred/ffi.h`)

pub use sift_pg_f2_storage::consts::V_NO;

pub use sift_pg_f2_storage::consts::V_YES;

pub use sift_pg_f2_storage::consts::V_MAYBE;

const SIFT_PRED_SET_MIN_VALS: i32 = 9;

// SiftCellKind (`src/core/scan_types.h`)

// SiftColStore (`src/col/api/leaf.h`)

// SiftColDef.flags (`src/col/api/leaf.h`)

// SiftColType (`src/col/api/leaf.h`)

// SiftColTag (`src/col/api/leaf.h`)

// SiftColShape (`src/col/api/leaf.h`)
use sift_pg_base::abi::consts::SIFT_COL_SHAPE_INET;

// SiftColWVerdict (`src/col/api/source.h`)
use sift_pg_core::sys::root::col::abi::SIFT_COLW_NONE;

// SiftColOp (`src/col/api/source.h`)

pub use sift_pg_col::host::types::CSiftLikeNeedle;

pub use sift_pg_table::types::CSiftPredSet;

pub use sift_pg_f2_storage::storage::abi::structs::CColView;

/// C-ABI mirror of `SiftColWTest` (`src/col/api/source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColWTest {
    pub verdict: u32,
    pub pred: SiftColPred,
    pub nan_passes: bool,
    pub shape: *mut c_void,
}

const _: () = {
    assert!(size_of::<CSiftLikeNeedle>() == 32);
    assert!(size_of::<CSiftPredSet>() == 88);
    assert!(size_of::<CColView>() == 96);
    assert!(size_of::<CSiftColWTest>() == 56);
};

unsafe extern "C" {
    // PG_TRY-guarded C runtime hooks in `src/col/f2/agg/f2e_pg_hooks.c`.
    fn sift_f2e_pg_pred_budget_default() -> usize;
    fn sift_f2e_pg_icontains_utf8(
        collid: u32,
        needle: *const u8,
        nlen: u32,
        s: *const c_char,
        len: u32,
        err: *mut SiftErrBuf,
    ) -> bool;

    fn sift_f2e_pg_ctype_is_c(collid: u32, err: *mut SiftErrBuf) -> bool;
}
use sift_pg_base::pg::externs::{sift_f2e_pg_collation_ascii_lower, sift_f2e_pg_varlena_bytes};

#[inline]
unsafe fn sift_f2e_pg_collation_deterministic(collid: u32, err: *mut SiftErrBuf) -> bool {
    unsafe { crate::proj::ctx_key::sift_f2e_pg_collation_deterministic(collid, err) }
}

use crate::scan::fill::pg_scan_host::sift_f2e_pg_collate_is_c;

pub use sift_pg_f2_storage::storage::common::sift_f2_str_cmp;

#[inline]
const fn cmp_op(op: u32, c: i32) -> bool {
    match op {
        SIFT_COL_CMP_EQ => c == 0,
        SIFT_COL_CMP_NE => c != 0,
        SIFT_COL_CMP_LT => c < 0,
        SIFT_COL_CMP_LE => c <= 0,
        SIFT_COL_CMP_GT => c > 0,
        _ => c >= 0,
    }
}

#[inline]
fn str_hash(s: *const c_char, len: u32) -> u64 {
    let bs = if len == 0 {
        &[][..]
    } else {
        // SAFETY: callers only pass valid `(s, len)` pairs from `SiftColValue` / `ColView`.
        unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) }
    };
    fmix64(fnv1a_64(bs))
}

#[inline]
fn f8_hash(v: f64) -> u64 {
    let norm = if v == 0.0 { 0.0 } else { v };
    fmix64(norm.to_bits())
}
