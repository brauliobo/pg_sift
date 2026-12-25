//! Live C-ABI exports for `src/agg/win/datebin.h`, replacing `src/agg/win/datebin.c` (994 LOC).
//!
//! Covers `sift_datebin_*`, `sift_numavg_exact`, and the control-flow-inverted `SiftWinx`
//! streaming window executor backed by `sift-agg-exec` and `sift_host_buffile_*` (zero
//! PG callbacks or `siglongjmp` unwinds across Rust frames).

use crate::agg1_exec_ffi::sweep::SDB_OK;
use core::ffi::{c_char, c_int};
use sift_agg_exec::numavg_exact_pg;
use sift_agg_vexpr::{END_TS_US, MIN_TS_US, USECS_PER_DAY};

use crate::agg_exec_f2_ffi::tseries_win::{CSiftDateBin, sift_datebin_batch_run, sift_datebin_row};
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftI128, CSiftInterval16, CSiftVec};

const SDB_ORIGIN_RANGE: u32 = 1;
const SDB_STRIDE_MONTHS: u32 = 2;
const SDB_INTERVAL_RANGE: u32 = 3;
const SDB_STRIDE_NOT_POSITIVE: u32 = 4;
const SDB_TS_RANGE: u32 = 5;

pub(crate) const SWX_ROW_NUMBER: u32 = 0;
pub(crate) const SWX_RANK: u32 = 1;
pub(crate) const SWX_COUNT_STAR: u32 = 3;
pub(crate) const SWX_COUNT: u32 = 4;
pub(crate) const SWX_SUM: u32 = 5;
pub(crate) const SWX_AVG: u32 = 6;
pub(crate) const SWX_MIN: u32 = 7;
pub(crate) const SWX_LAG: u32 = 9;
pub(crate) const SWX_LEAD: u32 = 10;
pub(crate) const SWX_FIRST_VALUE: u32 = 11;
pub(crate) const SWX_VAR_POP: u32 = 12;

/// C-ABI mirror of `SiftNumAvg` (`src/agg/win/datebin.h`, size 32, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftNumAvg {
    pub ok: bool,
    pub neg: bool,
    pub _pad0: [u8; 6],
    pub mag: [u64; 2],
    pub scale: i32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftWinVarF64` (`src/agg/win/x_var.h`, size 24, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarF64 {
    pub n: u64,
    pub sx: f64,
    pub sxx: f64,
}

/// C-ABI mirror of `SiftWinVarInt` (`src/agg/win/x_var.h`, size 56, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarInt {
    pub n: u64,
    pub sx: [u64; 2],
    pub sxx: [u64; 4],
}

/// C-ABI mirror of `SiftWinVarExact` (`src/agg/win/x_var.h`, size 56, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarExact {
    pub null: bool,
    pub _pad: [u8; 7],
    pub num: [u64; 4],
    pub den: [u64; 2],
}

/// C-ABI mirror of `SiftWinxVal` (`src/agg/win/datebin.h`, size 144, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinxVal {
    pub null: bool,
    pub nan: bool,
    pub _pad0: [u8; 6],
    pub n: u64,
    pub i: i64,
    pub f: f64,
    pub w: CSiftI128,
    pub avg: CSiftNumAvg,
    pub var: CSiftWinVarExact,
}

/// C-ABI mirror of `SiftWinxFunc` (`src/agg/win/datebin.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinxFunc {
    pub kind: u32,
    pub arg_type: u32,
    pub scale: c_int,
    pub filter: c_int,
    pub offset: u32,
    pub has_default: bool,
    pub _pad: [u8; 3],
    pub def_i: i64,
    pub def_f: f64,
}

/// C-ABI mirror of `SiftWinxSpec` (`src/agg/win/datebin.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinxSpec {
    pub n_part: c_int,
    pub n_ord: c_int,
    pub nfuncs: c_int,
    pub nfilters: c_int,
    pub range_frame: bool,
    pub _pad: [u8; 7],
    pub func: *const CSiftWinxFunc,
    pub max_pending: u64,
}

/// C-ABI mirror of `SiftWinxBatch` (`src/agg/win/datebin.h`, size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinxBatch {
    pub n: u32,
    pub part: *mut *const CSiftVec,
    pub ord: *mut *const CSiftVec,
    pub arg: *mut *const CSiftVec,
    pub filter: *mut *const u64,
    pub tag: *const u64,
    pub mask: *const u64,
}

/// C-ABI mirror of `SiftWinxStats` (`src/agg/win/datebin.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinxStats {
    pub rows: u64,
    pub rows_in: u64,
    pub max_pending: u64,
    pub partitions: u64,
}

#[inline]
const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

#[inline]
fn calendar_date_timestamp(day: i64) -> Option<i64> {
    if day == i64::from(i32::MIN) {
        Some(i64::MIN)
    } else if day == i64::from(i32::MAX) {
        Some(i64::MAX)
    } else if !(MIN_TS_US / USECS_PER_DAY..END_TS_US / USECS_PER_DAY).contains(&day) {
        None
    } else {
        Some(day * USECS_PER_DAY)
    }
}

/// Initializes `SiftDateBin` (`sift_datebin_init`).
///
/// # Safety
/// `b` and `stride` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_datebin_init(
    b: *mut CSiftDateBin,
    stride: *const CSiftInterval16,
    origin: i64,
) {
    // SAFETY: `b` and `stride` are valid.
    let db = unsafe { &mut *b };
    // SAFETY: `stride` is valid.
    let iv = unsafe { &*stride };
    db.origin = origin;
    db.date_source = false;
    db.out_date = false;
    db.stride_us = 0;
    if !ts_finite(origin) {
        db.stride_status = SDB_ORIGIN_RANGE;
    } else if iv.month != 0 {
        db.stride_status = SDB_STRIDE_MONTHS;
    } else {
        match i64::from(iv.day)
            .checked_mul(USECS_PER_DAY)
            .and_then(|d| d.checked_add(iv.time))
        {
            None => db.stride_status = SDB_INTERVAL_RANGE,
            Some(us) if us <= 0 => db.stride_status = SDB_STRIDE_NOT_POSITIVE,
            Some(us) => {
                db.stride_status = SDB_OK;
                db.stride_us = us;
            }
        }
    }
}

/// Evaluates `date_bin` on one timestamp (`sift_datebin_one`).
///
/// # Safety
/// `b` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_datebin_one(
    b: *const CSiftDateBin,
    mut ts: i64,
    out: *mut i64,
) -> u32 {
    // SAFETY: `b` is valid.
    let db = unsafe { &*b };
    if db.date_source {
        match calendar_date_timestamp(ts) {
            Some(t) => ts = t,
            None => return SDB_TS_RANGE,
        }
    }
    if !ts_finite(ts) {
        let res = if db.out_date {
            if ts > 0 {
                i64::from(i32::MAX)
            } else {
                i64::from(i32::MIN)
            }
        } else {
            ts
        };
        // SAFETY: `out` is writable.
        unsafe { *out = res };
        return SDB_OK;
    }
    if db.stride_status != SDB_OK {
        return db.stride_status;
    }
    let mut res = 0i64;
    // SAFETY: delegates to Rust `sift_datebin_row`.
    let st = unsafe { sift_datebin_row(ts, db.origin, db.stride_us, &mut res) };
    if st == SDB_OK && db.out_date {
        res = if ts_finite(res) {
            let q = res / USECS_PER_DAY;
            i64::from((if res % USECS_PER_DAY < 0 { q - 1 } else { q }) as i32)
        } else if res == i64::MIN {
            i64::from(i32::MIN)
        } else {
            i64::from(i32::MAX)
        };
    }
    // SAFETY: `out` is writable.
    unsafe { *out = res };
    st
}

/// Evaluates `date_bin` over a batch (`sift_datebin_batch`).
///
/// # Safety
/// `b`, `bs`, `in_v`, `out`, and `err_row` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_datebin_batch(
    b: *const CSiftDateBin,
    bs: *const CSiftBatchSel,
    in_v: *const CSiftVec,
    out: *mut i64,
    err_row: *mut u32,
) -> u32 {
    // SAFETY: `b`, `bs`, `in_v` are valid.
    let db = unsafe { &*b };
    if db.stride_status == SDB_OK && !db.date_source && !db.out_date {
        // SAFETY: fast path in `agg_exec_f2_ffi::tseries_win`.
        return unsafe { sift_datebin_batch_run(b, bs, in_v, out, err_row) };
    }
    // SAFETY: `bs` and `in_v` are valid.
    let sel = unsafe { &*bs };
    // SAFETY: `in_v` is valid.
    let v = unsafe { &*in_v };
    let x = v.data.cast::<i64>();
    let n_words = usize::from(sel.n_raw).div_ceil(64);
    for w in 0..n_words {
        let mut bits = sel.mask[w];
        if w + 1 == n_words && (sel.n_raw & 63) != 0 {
            bits &= (1u64 << (sel.n_raw & 63)) - 1;
        }
        while bits != 0 {
            let r = (w << 6) + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            // SAFETY: `v` covers row `r`.
            if unsafe { super::vec_is_valid(v, r) } {
                // SAFETY: `x[r]` and `out[r]` are valid.
                let st = unsafe { sift_datebin_one(b, *x.add(r), out.add(r)) };
                if st != SDB_OK {
                    // SAFETY: `err_row` is writable.
                    unsafe { *err_row = r as u32 };
                    return st;
                }
            }
        }
    }
    SDB_OK
}

/// Returns the PostgreSQL error message for `SiftDateBinStatus` (`sift_datebin_message`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_datebin_message(s: u32) -> *const c_char {
    match s {
        SDB_ORIGIN_RANGE => c"origin out of range".as_ptr(),
        SDB_STRIDE_MONTHS => {
            c"timestamps cannot be binned into intervals containing months or years".as_ptr()
        }
        SDB_INTERVAL_RANGE => c"interval out of range".as_ptr(),
        SDB_STRIDE_NOT_POSITIVE => c"stride must be greater than zero".as_ptr(),
        SDB_TS_RANGE => c"timestamp out of range".as_ptr(),
        _ => c"".as_ptr(),
    }
}

/// Exact 128-bit numeric average matching PG's `select_div_scale` (`sift_numavg_exact`).
///
/// # Safety
/// `out` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_numavg_exact(
    sum: CSiftI128,
    count: u64,
    sum_scale: c_int,
    out: *mut CSiftNumAvg,
) -> bool {
    let s = (((sum.hi as u64 as u128) << 64) | u128::from(sum.lo)) as i128;
    let (rscale, res) = numavg_exact_pg(s, count, sum_scale);
    match res {
        Some(avg) => {
            // SAFETY: `out` is writable.
            unsafe {
                *out = CSiftNumAvg {
                    ok: true,
                    neg: avg.neg,
                    _pad0: [0; 6],
                    mag: [avg.mag as u64, (avg.mag >> 64) as u64],
                    scale: avg.scale,
                    _pad1: 0,
                };
            }
            true
        }
        None => {
            // SAFETY: `out` is writable.
            unsafe {
                *out = CSiftNumAvg {
                    ok: false,
                    neg: false,
                    _pad0: [0; 6],
                    mag: [0, 0],
                    scale: rscale,
                    _pad1: 0,
                };
            }
            false
        }
    }
}
