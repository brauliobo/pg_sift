//! C-ABI mirrors of `SiftAggElemRte`, `SiftAggJoinDim`, `SiftAggJoinShape`,
//! `SiftAggLateralDim`, `SiftAggExistsTestDim`, and `SiftAggExistsSplit`,
//! automatically layout-verified against `src/agg/{unnest/jsonb,join/shape,lateral_plan,exists_plan}.h`
//! by `scripts/check/rust-abi.py`.

use core::ffi::{c_char, c_int, c_void};

use sift_host::SiftError;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

pub const SIFT_STAR_MAX_DIMS: usize = 16;
pub const SIFT_STAR_MAX_KEYS: usize = 8;

/// Collects `n` items produced by a fallible indexed callback into a `Vec`.
pub(crate) fn collect_n<T>(
    n: usize,
    mut f: impl FnMut(usize) -> Result<T, SiftError>,
) -> Result<Vec<T>, SiftError> {
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        out.push(f(k)?);
    }
    Ok(out)
}

/// Visits every base `CSiftAggCol` owned by `s` (keys, agg arg/arg2/xcols, fcols).
///
/// # Safety
/// `s` must be a valid `CSiftAggSpec` whose `key` and `agg` pointers match `nkeys` and `naggs`.
pub(crate) unsafe fn visit_spec_base_cols(s: &CSiftAggSpec, mut f: impl FnMut(&CSiftAggCol)) {
    // SAFETY: caller guarantees `s.key` holds `s.nkeys` elements when `s.nkeys > 0`.
    for c in unsafe { opt_slice(s.key, s.nkeys.max(0) as usize) } {
        f(c);
    }
    // SAFETY: caller guarantees `s.agg` holds `s.naggs` elements when `s.naggs > 0`.
    for a in unsafe { opt_slice(s.agg, s.naggs.max(0) as usize) } {
        f(&a.arg);
        f(&a.arg2);
        for c in 0..a.nxcols.clamp(0, 7) as usize {
            f(&a.xcol[c]);
        }
    }
    for i in 0..s.nfcols.clamp(0, 128) as usize {
        f(&s.fcol[i]);
    }
}

/// C-ABI mirror of `SiftAggElemRte` (`src/agg/unnest/jsonb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggElemRte {
    pub r#fn: u32,
    pub array: *const c_void,
    pub base: *const c_void,
    pub key: *const c_char,
    pub elem: u32,
    pub ord_attno: c_int,
    pub names: *mut c_void,
    pub types: *mut c_void,
    pub kinds: *mut c_void,
}

/// C-ABI mirror of `SiftAggJoinDim` (`src/agg/join/shape.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggJoinDim {
    pub rels: *mut c_void,
    pub rel: *mut c_void,
    pub path: *mut c_void,
    pub on: *mut c_void,
    pub closing: bool,
    pub ojrelid: u32,
    pub under: *mut c_void,
    pub mode: u32,
    pub nkeys: c_int,
    pub probe: [*const c_void; SIFT_STAR_MAX_KEYS],
    pub key: [*const c_void; SIFT_STAR_MAX_KEYS],
    pub kpos: [c_int; SIFT_STAR_MAX_KEYS],
    pub kcoll: [u32; SIFT_STAR_MAX_KEYS],
    pub kopno: [u32; SIFT_STAR_MAX_KEYS],
    pub null_safe: [bool; SIFT_STAR_MAX_KEYS],
    pub kexpr: [*const c_void; SIFT_STAR_MAX_KEYS],
    pub lateral: bool,
    pub probed: bool,
    pub ranked: bool,
    pub key_relid: u32,
    pub bound: [*mut c_void; 2],
    pub range: *mut c_void,
}

/// C-ABI mirror of `SiftAggJoinShape` (`src/agg/join/shape.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggJoinShape {
    pub fact: *mut c_void,
    pub elem: *mut c_void,
    pub rte: CSiftAggElemRte,
    pub series: *const c_void,
    pub elem_left: bool,
    pub elem_nest: *mut c_void,
    pub semi: bool,
    pub outer_covered: bool,
    pub split_semi: bool,
    pub td_split: bool,
    pub td_bad: bool,
    pub td_after: c_int,
    pub td_empty_none: u32,
    pub td_empty_any_row: u32,
    pub nd: c_int,
    pub nmain: c_int,
    pub dim: [CSiftAggJoinDim; SIFT_STAR_MAX_DIMS],
    pub resid: *mut c_void,
    pub elem_resid: *mut c_void,
    pub sub_qual: *const c_void,
    pub splits: *mut c_void,
    pub test_dims: *mut c_void,
}

/// C-ABI mirror of `SiftAggLateralDim` (`src/agg/lateral_plan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggLateralDim {
    pub rel: *mut c_void,
    pub nkeys: c_int,
    pub probe: [*const c_void; SIFT_STAR_MAX_KEYS],
    pub key: [*const c_void; SIFT_STAR_MAX_KEYS],
    pub coll: [u32; SIFT_STAR_MAX_KEYS],
    pub op: [u32; SIFT_STAR_MAX_KEYS],
    pub null_safe: [bool; SIFT_STAR_MAX_KEYS],
    pub gates: *mut c_void,
    pub ranked: bool,
}

/// C-ABI mirror of `SiftAggExistsTestDim` (`src/agg/exists_plan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggExistsTestDim {
    pub ri: *const c_void,
    pub sp: *const c_void,
    pub sub: *const c_void,
    pub elem_rel: *mut c_void,
    pub rte: CSiftAggElemRte,
    pub mode: u32,
    pub dim: c_int,
    pub ndims: c_int,
    pub stage: c_int,
    pub outer_covered: bool,
    pub elem_quals: *mut c_void,
    pub resid: *mut c_void,
}
