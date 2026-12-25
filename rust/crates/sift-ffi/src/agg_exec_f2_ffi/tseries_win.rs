//! Thin C-ABI shim for time-series `date_bin` kernels (`src/agg/tseries_fast.h`)
//! and window variance/stddev states (`src/agg/win/x_var.h`), backed by safe
//! `sift_agg_vexpr::datebin` and `sift_vec::winvar`.

use sift_agg_exec::{DateBinStatus, datebin_row};
use sift_agg_vexpr::datebin::{
    DATEBIN_MONTH, DATEBIN_QUARTER, DATEBIN_WEEK, DATEBIN_YEAR, datebin_batch_calendar,
    datebin_batch_fixed,
};
use sift_vec::VEC_LEN;
use sift_vec::winvar::{winvar_f64_add, winvar_f64_final, winvar_int_add, winvar_int_final};

use crate::guard::{opt_slice, opt_slice_mut};

use super::{CSiftBatchSel, CSiftVec};

/// C-ABI mirror of `SiftDateBin` in `src/agg/win/datebin.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDateBin {
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub stride_status: u32,
}

#[inline]
fn calendar_trunc(ts: i64, stride: i64) -> Option<i64> {
    sift_f2_preagg::spec::calendar_trunc(ts, stride)
}

/// Bins a single timestamp (`sift_datebin_row` in `src/agg/tseries_fast.h`).
///
/// # Safety
/// `out` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_datebin_row(ts: i64, origin: i64, stride: i64, out: *mut i64) -> u32 {
    // SAFETY: `out` is null-checked before writing.
    let Some(dst) = (unsafe { out.as_mut() }) else {
        return DateBinStatus::TsRange as u32;
    };
    if stride < 0 {
        return match calendar_trunc(ts, stride) {
            Some(v) => {
                *dst = v;
                DateBinStatus::Ok as u32
            }
            None => DateBinStatus::TsRange as u32,
        };
    }
    match datebin_row(ts, origin, stride, 0) {
        Ok(v) => {
            *dst = v;
            DateBinStatus::Ok as u32
        }
        Err(st) => st as u32,
    }
}

/// Runs `date_bin` / `date_trunc` across all active non-null rows of `bs` (`sift_datebin_batch_run`).
///
/// # Safety
/// `b`, `bs`, `in_vec`, `out`, and `err_row` must be valid pointers; `in_vec.data` and `out`
/// must cover `bs.n_raw` `i64` elements.
pub unsafe extern "C" fn sift_datebin_batch_run(
    b: *const CSiftDateBin,
    bs: *const CSiftBatchSel,
    in_vec: *const CSiftVec,
    out: *mut i64,
    err_row: *mut u32,
) -> u32 {
    // SAFETY: null-checked pointers supplied by caller.
    let (Some(b_ref), Some(bs_ref), Some(iv)) =
        (unsafe { b.as_ref() }, unsafe { bs.as_ref() }, unsafe {
            in_vec.as_ref()
        })
    else {
        return DateBinStatus::Ok as u32;
    };
    if out.is_null() {
        return DateBinStatus::Ok as u32;
    }
    let n_raw = usize::from(bs_ref.n_raw).min(VEC_LEN);
    let nw = n_raw.div_ceil(64);
    // SAFETY: `iv.data`, `iv.valid` (when non-null), and `out` cover `n_raw` rows / `nw` words.
    let (xs, valid, dst) = unsafe {
        let xs = opt_slice(iv.data.cast::<i64>(), n_raw);
        let valid = (!iv.all_valid && !iv.valid.is_null()).then(|| opt_slice(iv.valid, nw));
        let dst = opt_slice_mut(out, n_raw);
        (xs, valid, dst)
    };

    let stride = b_ref.stride_us;
    let res = if matches!(
        stride,
        DATEBIN_MONTH | DATEBIN_WEEK | DATEBIN_QUARTER | DATEBIN_YEAR
    ) {
        datebin_batch_calendar(
            stride,
            bs_ref.n_raw,
            bs_ref.n_active,
            bs_ref.has_sel,
            bs_ref.all_active,
            &bs_ref.sel,
            &bs_ref.mask,
            xs,
            valid,
            dst,
            calendar_trunc,
        )
    } else {
        datebin_batch_fixed(
            stride,
            b_ref.origin,
            bs_ref.n_raw,
            bs_ref.n_active,
            bs_ref.has_sel,
            bs_ref.all_active,
            &bs_ref.sel,
            &bs_ref.mask,
            xs,
            valid,
            dst,
        )
    };

    match res {
        Ok(()) => DateBinStatus::Ok as u32,
        Err((st, row)) => {
            // SAFETY: `err_row` is null-checked before writing.
            if let Some(er) = unsafe { err_row.as_mut() } {
                *er = row;
            }
            st
        }
    }
}

// ============================================================================
// Window Variance / Stddev (`src/agg/win/x_var.h`)
// ============================================================================

/// C-ABI mirror of `SiftU256` (`src/agg/win/x_var.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftU256 {
    pub w: [u64; 4],
}

/// 8-byte aligned 128-bit integer (`SiftWinI128` / `SiftWinU128` in `x_var.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CAlign8U128 {
    pub lo: u64,
    pub hi: u64,
}

impl CAlign8U128 {
    #[inline]
    const fn to_i128(self) -> i128 {
        ((self.lo as u128) | ((self.hi as u128) << 64)) as i128
    }

    #[inline]
    const fn from_u128(v: u128) -> Self {
        Self {
            lo: v as u64,
            hi: (v >> 64) as u64,
        }
    }

    #[inline]
    const fn from_i128(v: i128) -> Self {
        Self::from_u128(v as u128)
    }
}

/// C-ABI mirror of `SiftWinVarF64` (`src/agg/win/x_var.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarF64 {
    pub n: u64,
    pub sx: f64,
    pub sxx: f64,
}

/// C-ABI mirror of `SiftWinVarInt` (`src/agg/win/x_var.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarInt {
    pub n: u64,
    pub sx: CAlign8U128,
    pub sxx: CSiftU256,
}

/// C-ABI mirror of `SiftWinVarExact` (`src/agg/win/x_var.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarExact {
    pub null: bool,
    pub num: CSiftU256,
    pub den: CAlign8U128,
}

/// Adds one `f64` value to `SiftWinVarF64` (`sift_winvar_f64_add`).
///
/// # Safety
/// `s` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winvar_f64_add(s: *mut CSiftWinVarF64, x: f64) -> bool {
    // SAFETY: `s` is null-checked before dereferencing.
    let Some(st) = (unsafe { s.as_mut() }) else {
        return false;
    };
    winvar_f64_add(&mut st.n, &mut st.sx, &mut st.sxx, x)
}

/// Finalizes `SiftWinVarF64` (`sift_winvar_f64_final`).
///
/// # Safety
/// `s` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winvar_f64_final(
    s: *const CSiftWinVarF64,
    kind: u32,
    out: *mut f64,
) -> bool {
    // SAFETY: `s` and `out` are null-checked before dereferencing.
    let (Some(st), Some(dst)) = (unsafe { s.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    let Some(val) = winvar_f64_final(st.n, st.sxx, kind) else {
        return false;
    };
    *dst = val;
    true
}

/// Adds one `i64` value to `SiftWinVarInt` (`sift_winvar_int_add`).
///
/// # Safety
/// `s` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winvar_int_add(s: *mut CSiftWinVarInt, x: i64) -> bool {
    // SAFETY: `s` is null-checked before dereferencing.
    let Some(st) = (unsafe { s.as_mut() }) else {
        return false;
    };
    let mut sx = st.sx.to_i128();
    let ok = winvar_int_add(&mut st.n, &mut sx, &mut st.sxx.w, x);
    st.sx = CAlign8U128::from_i128(sx);
    ok
}

/// Finalizes exact 256-bit numerator / 128-bit denominator of `SiftWinVarInt` (`sift_winvar_int_final`).
///
/// # Safety
/// `s` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winvar_int_final(
    s: *const CSiftWinVarInt,
    kind: u32,
    out: *mut CSiftWinVarExact,
) -> bool {
    // SAFETY: `s` and `out` are null-checked before dereferencing.
    let (Some(st), Some(dst)) = (unsafe { s.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    let Some((is_null, num, den)) = winvar_int_final(st.n, st.sx.to_i128(), &st.sxx.w, kind) else {
        return false;
    };
    *dst = CSiftWinVarExact {
        null: is_null,
        num: CSiftU256 { w: num },
        den: CAlign8U128::from_u128(den),
    };
    true
}
