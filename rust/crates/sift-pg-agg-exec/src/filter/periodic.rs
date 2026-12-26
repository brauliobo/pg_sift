//! Periodic calendar step range extraction replacing `src/agg/periodic.c`.

use core::ffi::{CStr, c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::inset::{periodic_field_window, periodic_to_char_window};

const PERIODIC_MAX_WINDOWS: i64 = 256;
const PERIODIC_SHARE: f64 = 8.0;

use sift_pg_base::abi::consts::USECS_PER_MINUTE;
const USECS_PER_HOUR: i64 = 3_600_000_000;
use sift_abi::pg::USECS_PER_DAY;
use sift_pg_base::abi::consts::END_TIMESTAMP;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::MIN_TIMESTAMP;

/// C-ABI mirror of `SiftAggBound` in `src/agg/vexpr.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggBound {
    pub slot: c_int,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub isnull: bool,
}

/// C-ABI mirror of `SiftAggRange` in `src/agg/vexpr.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRange {
    pub nbounds: c_int,
    pub bound: [CSiftAggBound; 8],
}

/// C-ABI mirror of `SiftAggRangeSet` in `src/agg/vexpr.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRangeSet {
    pub nranges: c_int,
    pub range: *mut CSiftAggRange,
    pub periodic: bool,
}

const _: () = {
    assert!(core::mem::size_of::<CSiftAggBound>() == 32);
    assert!(core::mem::size_of::<CSiftAggRange>() == 264);
    assert!(core::mem::size_of::<CSiftAggRangeSet>() == 24);
};

/// Host callbacks wrapped in `SIFT_HOST_TRY`/`SIFT_HOST_CATCH` for PostgreSQL datetime calls.
#[repr(C)]
#[derive(Debug)]
pub struct PeriodicHostOps {
    pub ctx: *mut c_void,
    pub step_cmp: unsafe extern "C" fn(*mut c_void, i64, *mut c_int, *mut SiftErrBuf) -> SiftStatus,
    pub window_start:
        unsafe extern "C" fn(*mut c_void, c_int, i64, *mut i64, *mut SiftErrBuf) -> SiftStatus,
    pub window_next:
        unsafe extern "C" fn(*mut c_void, c_int, i64, *mut i64, *mut SiftErrBuf) -> SiftStatus,
    pub reset_calls: unsafe extern "C" fn(*mut c_void),
}

/// Parses `to_char` format string into periodic window kind (`0` for YYYY, `1..=5` for periodic, `-1` unsupported).
///
/// # Safety
/// `fmt` must be a valid NUL-terminated C string; `year4` must be writable.
pub unsafe extern "C" fn sift_rs_periodic_to_char_window(
    fmt: *const c_char,
    year4: *mut bool,
) -> c_int {
    // SAFETY: caller passes valid NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(fmt) }.to_bytes();
    let (win, is_y4) = periodic_to_char_window(bytes);
    if win >= 0 {
        // SAFETY: caller guarantees `year4` is writable.
        unsafe { *year4 = is_y4 };
    }
    win
}

/// Maps `extract`/`date_part` field name (ASCII case-insensitive) to periodic window kind (`0` if unsupported).
///
/// # Safety
/// `name` must be a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_periodic_field_window(name: *const c_char) -> c_int {
    // SAFETY: caller passes valid NUL-terminated string.
    let s = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    periodic_field_window(s)
}

/// Validates index column timestamp span for periodic enumeration.
pub extern "C" fn sift_rs_periodic_span_ok(win: c_int, min: i64, max: i64) -> bool {
    const SHORTEST: [i64; 6] = [
        0,
        365 * USECS_PER_DAY,
        28 * USECS_PER_DAY,
        23 * USECS_PER_HOUR,
        USECS_PER_HOUR / 2,
        USECS_PER_MINUTE,
    ];
    if min < MIN_TIMESTAMP + 400 * USECS_PER_DAY || max > END_TIMESTAMP - 400 * USECS_PER_DAY {
        return false;
    }
    let nwin = if win == 0 {
        1
    } else if (1..=5).contains(&win) {
        (max - min) / SHORTEST[win as usize] + 1
    } else {
        return false;
    };
    nwin <= PERIODIC_MAX_WINDOWS
}

unsafe fn add_range(
    out: &mut CSiftAggRangeSet,
    slot: c_int,
    has_lo: bool,
    lo: i64,
    has_hi: bool,
    hi: i64,
) {
    let idx = out.nranges as usize;
    out.nranges += 1;
    // SAFETY: caller allocated `PERIODIC_MAX_WINDOWS + 2` slots in `out.range`.
    let r = unsafe { &mut *out.range.add(idx) };
    r.nbounds = 1;
    r.bound[0] = CSiftAggBound {
        slot,
        has_lo,
        has_hi,
        lo,
        hi,
        isnull: false,
    };
}

unsafe fn call_cmp(
    ops: &PeriodicHostOps,
    x: i64,
    out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: host callback is wrapped in `SIFT_HOST_TRY`/`SIFT_HOST_CATCH`.
    unsafe { (ops.step_cmp)(ops.ctx, x, out, err) }
}

unsafe fn bisect(
    ops: &PeriodicHostOps,
    mut a: i64,
    mut b: i64,
    above: bool,
    out: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let thresh = if above { 0 } else { -1 };
    while b - a > 1 {
        let m = a + (b - a) / 2;
        let mut c = 0;
        // SAFETY: invokes `SIFT_HOST_TRY`-wrapped comparator.
        crate::try_status!(unsafe { call_cmp(ops, m, &mut c, err) });
        if c > thresh {
            b = m;
        } else {
            a = m;
        }
    }
    *out = b;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn window_range(
    ops: &PeriodicHostOps,
    slot: c_int,
    ws: i64,
    we: i64,
    min: i64,
    max: i64,
    out: &mut CSiftAggRangeSet,
    covered: &mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut lo = ws;
    let mut hi = we;
    let mut c_ws = 0;
    let mut c_we = 0;
    // SAFETY: invokes `SIFT_HOST_TRY`-wrapped comparator.
    crate::try_status!(unsafe { call_cmp(ops, ws, &mut c_ws, err) });
    // SAFETY: invokes `SIFT_HOST_TRY`-wrapped comparator.
    crate::try_status!(unsafe { call_cmp(ops, we, &mut c_we, err) });
    if c_ws > 0 || c_we < 0 {
        return SiftStatus::Ok;
    }
    if c_ws < 0 {
        // SAFETY: bisects monotonically non-decreasing window.
        crate::try_status!(unsafe { bisect(ops, ws, we, false, &mut lo, err) });
    }
    let mut c_lo = 0;
    // SAFETY: checks exact match at `lo`.
    crate::try_status!(unsafe { call_cmp(ops, lo, &mut c_lo, err) });
    if c_lo != 0 {
        return SiftStatus::Ok;
    }
    if c_we > 0 {
        let mut up = we;
        // SAFETY: bisects upper bound.
        crate::try_status!(unsafe { bisect(ops, lo, we, true, &mut up, err) });
        hi = up - 1;
    }
    lo = lo.max(min);
    hi = hi.min(max);
    if lo > hi {
        return SiftStatus::Ok;
    }
    // SAFETY: `out.nranges < PERIODIC_MAX_WINDOWS` checked by caller.
    unsafe { add_range(out, slot, true, lo, true, hi) };
    *covered += (hi as f64) - (lo as f64) + 1.0;
    SiftStatus::Ok
}

/// Enumerates periodic calendar ranges across `[min, max]` with DST clock cuts.
///
/// # Safety
/// `ops`, `cuts` (when `ncut > 0`), `out`, `ok_out`, and `err` must be valid.
pub unsafe extern "C" fn sift_rs_periodic_windows_ranges(
    ops: *const PeriodicHostOps,
    win: c_int,
    slot: c_int,
    min: i64,
    max: i64,
    cuts: *const i64,
    ncut: c_int,
    out: *mut CSiftAggRangeSet,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees valid pointers.
    let (h, rs) = unsafe { (&*ops, &mut *out) };
    if ncut < 0 {
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let cut_slice = if ncut > 0 && !cuts.is_null() {
        // SAFETY: `cuts` holds `ncut` timestamps.
        unsafe { core::slice::from_raw_parts(cuts, ncut as usize) }
    } else {
        &[]
    };
    let mut ws = min;
    if win != 0 {
        // SAFETY: host callback wrapped in `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { (h.window_start)(h.ctx, win, min, &mut ws, err) });
    }
    let mut ci = 0usize;
    let mut nwin = 0i64;
    let mut covered = 0.0f64;
    let mut ok = true;
    while ok && ws <= max {
        let mut next = max + 1;
        if win != 0 {
            // SAFETY: host callback wrapped in `SIFT_HOST_TRY`.
            crate::try_status!(unsafe { (h.window_next)(h.ctx, win, ws, &mut next, err) });
        }
        while ci < cut_slice.len() && cut_slice[ci] <= ws {
            ci += 1;
        }
        if ci < cut_slice.len() && cut_slice[ci] < next {
            next = cut_slice[ci];
        }
        nwin += 1;
        ok = nwin <= PERIODIC_MAX_WINDOWS && i64::from(rs.nranges) < PERIODIC_MAX_WINDOWS;
        if ok {
            // SAFETY: `rs.range` has room for `PERIODIC_MAX_WINDOWS + 2` entries.
            crate::try_status!(unsafe {
                window_range(h, slot, ws, next - 1, min, max, rs, &mut covered, err)
            });
        }
        ws = next;
        // SAFETY: resets temporary per-window call memory context.
        unsafe { (h.reset_calls)(h.ctx) };
    }
    let kept = ok && covered * PERIODIC_SHARE <= (max as f64) - (min as f64) + 1.0;
    if kept {
        // SAFETY: appends two open-ended boundary ranges outside stats span.
        unsafe {
            add_range(rs, slot, false, 0, true, min - 1);
            add_range(rs, slot, true, max + 1, false, 0);
        }
    }
    // SAFETY: `ok_out` is writable.
    unsafe { *ok_out = kept };
    SiftStatus::Ok
}
