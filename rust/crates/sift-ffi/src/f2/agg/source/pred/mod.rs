//! C-ABI FFI cutover for `src/col/f2/pred/pred.c` (`col/f2/pred/pred.h`):
//! stored-value predicate evaluation (`sift_f2_pred_row`, `sift_f2_pred_refuse`,
//! `sift_f2_pred_int_refuse`, `sift_f2_in_{i64,f8,str}`, `sift_f2_str_pred*`,
//! `sift_f2_undecided`, `sift_f2_net_lane_preds`, etc.).

pub(crate) mod eval;
pub(crate) mod set;

pub use eval::*;
pub(crate) use set::set_meets_i64;
pub use set::*;

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;

use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2e_f2agg_ffi::pred_ext::SiftIinSet;
use crate::f2e_f2agg_ffi::{fmix64, fnv1a_64};
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::flip7_core_root::col_shape::sift_colw_alts;
use crate::shred::{sift_like_find, sift_like_has_high};
use crate::shred::{sift_like_needle_borrow, sift_like_test};
use sift_abi::SiftErrBuf;
use sift_abi::agg::{SIFT_CELL_INT, SIFT_CELL_STR};
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLD_NOIMAGE, SIFT_COLD_SHAPE, SIFT_COLOP_ARR_CONTAINS,
    SIFT_COLOP_ARR_OVERLAP, SIFT_COLOP_CONTAINS, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT,
    SIFT_COLOP_ICONTAINS, SIFT_COLOP_IEQ, SIFT_COLOP_IIN, SIFT_COLOP_IN, SIFT_COLOP_IPREFIX,
    SIFT_COLOP_ISNULL, SIFT_COLOP_JSON_TYPE, SIFT_COLOP_KEY_EXISTS, SIFT_COLOP_LE, SIFT_COLOP_LT,
    SIFT_COLOP_NE, SIFT_COLOP_NOTCONTAINS, SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLOP_PREFIX,
    SIFT_COLOP_SHAPE, SIFT_COLOP_SUFFIX, SIFT_COLS_STR, SIFT_COLT_BOOL, SIFT_COLT_NUMERIC,
    SIFT_COLT_OTHER, SIFT_COLT_TIMETZ, SIFT_COLT_VARLENA, SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN,
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING, SIFT_COLTAG_UNSURE,
    SIFT_COLTAG_WIDE_BLOB,
};

// Verdict (`src/col/f2/pred/pred.h`)
pub const V_NO: u32 = 0;
pub const V_YES: u32 = 1;
pub const V_MAYBE: u32 = 2;

const SIFT_PRED_SET_MIN_VALS: i32 = 9;

// SiftCellKind (`src/core/scan_types.h`)

// SiftColStore (`src/col/api/leaf.h`)

// SiftColDef.flags (`src/col/api/leaf.h`)

// SiftColType (`src/col/api/leaf.h`)

// SiftColTag (`src/col/api/leaf.h`)

// SiftColShape (`src/col/api/leaf.h`)
#[allow(unused_imports)]
use crate::abi::consts::SIFT_COL_SHAPE_INET;

// SiftColWVerdict (`src/col/api/source.h`)
const SIFT_COLW_NONE: u32 = 0;

// SiftColOp (`src/col/api/source.h`)

/// C-ABI mirror of `SiftLikeNeedle` (`src/col/like/simd.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLikeNeedle {
    pub bytes: *mut u8,
    pub len: u32,
    pub fold: bool,
    pub has_ik: bool,
    pub first: u8,
    pub last: u8,
    pub first_or: u8,
    pub last_or: u8,
    pub tw_periodic: bool,
    pub tw_ell: i32,
    pub tw_per: u32,
}

impl CSiftLikeNeedle {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            bytes: ptr::null_mut(),
            len: 0,
            fold: false,
            has_ik: false,
            first: 0,
            last: 0,
            first_or: 0,
            last_or: 0,
            tw_periodic: false,
            tw_ell: 0,
            tw_per: 0,
        }
    }
}

/// C-ABI mirror of `SiftPredSet` (`src/col/f2/pred/pred.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPredSet {
    pub cx: *mut HostMemCtx,
    pub remaining: *mut usize,
    pub sorted: bool,
    pub built: bool,
    pub has_nan: bool,
    pub needle_built: bool,
    pub mask: u32,
    pub ivals: *mut i64,
    pub nivals: u32,
    pub slots: *mut u32,
    pub iin: *mut SiftIinSet,
    pub needle: CSiftLikeNeedle,
}

/// C-ABI mirror of `ColView` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColView {
    pub kind: u32,
    pub i: *const i64,
    pub f: *const f64,
    pub s: *const *const c_char,
    pub slen: *const u32,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub keyp: *const bool,
    pub xpay: *const *const c_char,
    pub xplen: *const u32,
    pub dcode: *const u32,
    pub dict: *const CSiftGranuleDict,
}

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
#[allow(unused_imports)]
use crate::pg::externs::sift_f2e_pg_collation_ascii_lower;
#[allow(unused_imports)]
use crate::pg::externs::sift_f2e_pg_varlena_bytes;

#[inline]
unsafe fn sift_f2e_pg_collation_deterministic(collid: u32, err: *mut SiftErrBuf) -> bool {
    unsafe { crate::f2::agg::proj::ctx_key::sift_f2e_pg_collation_deterministic(collid, err) }
}

#[inline]
unsafe fn sift_f2e_pg_collate_is_c(collid: u32) -> bool {
    unsafe { crate::f2::agg::proj::ctx_key::sift_f2e_pg_collate_is_c(collid) }
}

/// Bytewise string comparison (`sift_f2_str_cmp`).
///
/// # Safety
/// `a` must be readable for `alen` bytes when `alen > 0`; `b` for `blen` bytes when `blen > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_str_cmp(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
) -> c_int {
    let sa = if alen == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `a` is valid for `alen` bytes.
        unsafe { slice::from_raw_parts(a.cast::<u8>(), alen as usize) }
    };
    let sb = if blen == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `b` is valid for `blen` bytes.
        unsafe { slice::from_raw_parts(b.cast::<u8>(), blen as usize) }
    };
    match sa.cmp(sb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[inline]
const fn cmp_op(op: u32, c: i32) -> bool {
    match op {
        SIFT_COLOP_EQ => c == 0,
        SIFT_COLOP_NE => c != 0,
        SIFT_COLOP_LT => c < 0,
        SIFT_COLOP_LE => c <= 0,
        SIFT_COLOP_GT => c > 0,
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
