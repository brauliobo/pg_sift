//! Shared C-ABI types, varint/zigzag codecs, calendar cell helpers (`preagg/calendar.c`),
//! and monthly ID sets (`preagg/dsets.c`) for Format 1 pre-aggregates.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::slice;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::col::SIFT_COLT_INT2;
use sift_abi::col::SIFT_COLT_INT4;
use sift_abi::col::SIFT_COLT_TIMESTAMP;
use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;
use sift_abi::varint::put_varint;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_runs::SiftCPaggColC;
use crate::am_table_ffi::host_helpers::{si_append, si_reset};
use crate::f1::core::bit_test;
use crate::f1::core::wide::SiftW128C;

pub(crate) use crate::abi::consts::SIFT_COL_MAX_COLS;
pub(crate) use crate::f1::consts::SIFT_PAGG_MAX_DIMS;
pub(crate) const SIFT_PAGG_SPEC_DIMS: usize = 32;
pub(crate) use crate::f1::consts::SIFT_PAGG_MAX_RDIMS;
pub(crate) use crate::f1::consts::SIFT_PAGG_MAX_ROLLUPS;
pub(crate) const SIFT_PAGG_ROLLUP_TUPLES: u32 = 4096;
pub(crate) const SIFT_PAGG_ROLLUP_MIN: u32 = 64;
pub(crate) const SIFT_PAGG_ROWS_CELLS: u32 = 4096;
pub(crate) const SIFT_PAGG_ROWS_RATIO: u32 = 10;
pub(crate) use crate::f1::consts::SIFT_PAGG_MAX_MEAS;
pub(crate) const SIFT_KTAB_MEAS: usize = 2;
pub(crate) use crate::f1::consts::SIFT_CAL_DAY;
pub(crate) use crate::f1::consts::SIFT_CAL_MONTH;
pub(crate) use crate::f1::consts::SIFT_PAGG_CAL;
pub(crate) const SIFT_CAL_YEAR: i32 = 3;
pub(crate) const SIFT_PAGG_DEF_MEAS: usize = 8;
pub(crate) const SIFT_PAGG_DEF_GROUPS: u32 = 256;
pub(crate) const SIFT_PAGG_CAL_GROUPS: u32 = 1024;
pub(crate) const SIFT_PAGG_KEYGROUP_CAL_GROUPS: u32 = 8192;
pub(crate) const SIFT_PAGG_CAL_ROWS: u64 = 8;
pub(crate) const SIFT_PAGG_CUBE_GROUPS: u32 = 4096;
pub(crate) const SIFT_PAGG_DEF_PERMILLE: u32 = 400;
pub(crate) const SIFT_PAGG_ROLLUP_PERMILLE: usize = 20;
pub(crate) const SIFT_PAGG_EXC_DIV: u32 = 100;
pub(crate) const SIFT_PAGG_EXC_SHARE: usize = 2;
pub(crate) const SIFT_PAGG_EXC_ROWS: usize = 32;
pub(crate) const SIFT_PAGG_MIN_BUDGET: usize = 2048;
pub(crate) const SIFT_PAGG_CUBE_MIN_BUDGET: usize = 8192;
pub(crate) const SIFT_PAGG_CAL_PERMILLE: usize = 100;
pub(crate) use crate::f1::consts::SIFT_CAGG_SUMSQ_OVF;
pub(crate) const SIFT_SUPER_LEAF_OK: u32 = 0x2;
pub(crate) const PAGG_NULLGROUP: u8 = 0x01;
pub(crate) const PAGG_MINMAX: u8 = 0x02;
pub(crate) const PAGG_MEASLEN: u8 = 0x80;
pub(crate) const PAGG_MAX_TUPLES: u32 = 4096;
pub(crate) const SIFT_CDSETS_LEAVES: c_int = 7;

const PAGG_USECS_DAY: i64 = 86_400_000_000;
const PAGG_EPOCH_DAYS: i64 = 10_957;
const PAGG_TS_DAYS: i64 = 106_751_991;
const PAGG_DATE_DAYS: i64 = 2_147_483_000;
const DSETS_SPAN: i64 = 1i64 << 22;

/// C-ABI mirror of `SiftCLeafAgg` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCLeafAggC {
    pub sum: SiftW128C,
    pub sumsq: SiftW128C,
    pub flags: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftCAgg` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCAggC {
    pub nvals: u32,
    pub nnull: u32,
    pub min: i64,
    pub max: i64,
    pub sum_f: f64,
    pub sum: SiftW128C,
    pub sumsq: SiftW128C,
    pub zflags: u32,
    pub flags: u32,
    pub has_sums: bool,
}

/// C-ABI mirror of `SiftCPaggDim` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPaggDimC {
    pub leaf: i16,
    pub nmeas: u8,
    pub cal: bool,
    pub grain: u8,
    pub no_minmax: bool,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
}

/// C-ABI mirror of `SiftCPaggRollup` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPaggRollupC {
    pub list: i16,
    pub ndims: u8,
    pub dim: [i16; SIFT_PAGG_MAX_RDIMS],
    pub nmeas: u8,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
}

/// C-ABI mirror of `SiftCPaggSpec` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCPaggSpecC {
    pub lean: bool,
    pub unordered: bool,
    pub off: bool,
    pub fixed: bool,
    pub rfixed: bool,
    pub skipped: *mut c_char,
    pub measlen: bool,
    pub cal_all: bool,
    pub table: bool,
    pub key_table: bool,
    pub minmax: bool,
    pub set: [bool; SIFT_COL_MAX_COLS],
    pub ktn: [u8; SIFT_COL_MAX_COLS],
    pub ktm: [[i16; SIFT_KTAB_MEAS]; SIFT_COL_MAX_COLS],
    pub keyauto: bool,
    pub super_fan: u16,
    pub cal_groups: u32,
    pub dsets: [bool; SIFT_COL_MAX_COLS],
    pub lookup: [bool; SIFT_COL_MAX_COLS],
    pub dict_hash: bool,
    pub lookup_pct: u8,
    pub pres: [bool; SIFT_COL_MAX_COLS],
    pub run: [bool; SIFT_COL_MAX_COLS],
    pub hll: [bool; SIFT_COL_MAX_COLS],
    pub gorder: [bool; SIFT_COL_MAX_COLS],
    pub gorder_coll: [u32; SIFT_COL_MAX_COLS],
    pub glayout: [u8; SIFT_COL_MAX_COLS],
    pub gorderauto: bool,
    pub gorder_group: c_int,
    pub gorder_group_auto: bool,
    pub gorder_only: [bool; SIFT_COL_MAX_COLS],
    pub gorder_listed: bool,
    pub gorder_with: [bool; SIFT_COL_MAX_COLS],
    pub absent: [bool; SIFT_COL_MAX_COLS],
    pub count: [bool; SIFT_COL_MAX_COLS],
    pub point_tid: [bool; SIFT_COL_MAX_COLS],
    pub ndims: c_int,
    pub dim: [SiftCPaggDimC; SIFT_PAGG_MAX_DIMS],
    pub nrollups: c_int,
    pub rollup: [SiftCPaggRollupC; SIFT_PAGG_MAX_ROLLUPS],
    pub max_groups: u32,
    pub permille: u32,
    pub minmax_groups: u32,
    pub dim_rows: u8,
}

/// C-ABI mirror of `SiftCSuperLeaf` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCSuperLeafC {
    pub min: i64,
    pub max: i64,
    pub nnull: u32,
    pub nvals: u32,
    pub sum_lo: u64,
    pub sum_hi: u64,
    pub sumsq_lo: u64,
    pub sumsq_hi: u64,
    pub flags: u32,
    pub zflags: u32,
}

const _: () = assert!(size_of::<SiftCSuperLeafC>() == 64);

/// C-ABI mirror of `SiftCHistDim` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCHistDimC {
    pub leaf: c_int,
    pub ngroups: u32,
    pub has_null: bool,
    pub minmax: bool,
    pub nmeas: c_int,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
    pub key: *mut i64,
    pub count: *mut u32,
    pub nn: [*mut u32; SIFT_PAGG_MAX_MEAS],
    pub sum: [*mut SiftW128C; SIFT_PAGG_MAX_MEAS],
    pub sumf: [*mut f64; SIFT_PAGG_MAX_MEAS],
    pub min: [*mut i64; SIFT_PAGG_MAX_MEAS],
    pub max: [*mut i64; SIFT_PAGG_MAX_MEAS],
}

/// C-ABI mirror of `SiftCHist` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCHistC {
    pub ndims: c_int,
    pub dim: [SiftCHistDimC; SIFT_PAGG_MAX_DIMS],
}

/// C-ABI mirror of `SiftCRollup` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCRollupC {
    pub list: c_int,
    pub ntuples: u32,
    pub ndims: c_int,
    pub dim: [i16; SIFT_PAGG_MAX_RDIMS],
    pub key: [*mut i64; SIFT_PAGG_MAX_RDIMS],
    pub isnull: [*mut u8; SIFT_PAGG_MAX_RDIMS],
    pub count: *mut u32,
    pub nmeas: c_int,
    pub measlen: bool,
    pub meas: [i16; SIFT_PAGG_MAX_MEAS],
    pub nn: [*mut u32; SIFT_PAGG_MAX_MEAS],
    pub sum: [*mut SiftW128C; SIFT_PAGG_MAX_MEAS],
    pub sumf: [*mut f64; SIFT_PAGG_MAX_MEAS],
    pub min: [*mut i64; SIFT_PAGG_MAX_MEAS],
    pub max: [*mut i64; SIFT_PAGG_MAX_MEAS],
    pub minf: [*mut f64; SIFT_PAGG_MAX_MEAS],
    pub maxf: [*mut f64; SIFT_PAGG_MAX_MEAS],
}

/// C-ABI mirror of `SiftCRollupNeed` measure slot.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCRollupNeedMeasC {
    pub leaf: i16,
    pub sums: bool,
    pub minmax: bool,
}

/// C-ABI mirror of `SiftCRollupNeed` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCRollupNeedC {
    pub ndims: c_int,
    pub dim: [i16; SIFT_PAGG_MAX_RDIMS + SIFT_PAGG_MAX_MEAS],
    pub nmeas: c_int,
    pub meas: [SiftCRollupNeedMeasC; SIFT_PAGG_MAX_MEAS],
}

/// C-ABI mirror of `SiftCPaggCensus` in `src/col/f1/preagg/preagg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPaggCensusC {
    pub units: u32,
    pub odd: u32,
    pub dim: [u32; SIFT_PAGG_MAX_DIMS],
    pub mm: [u32; SIFT_PAGG_MAX_DIMS],
    pub roll: [u32; SIFT_PAGG_MAX_ROLLUPS],
}

// ============================================================================
// LEB128 varint / zigzag / 128-bit helpers
// ============================================================================

#[inline]
pub(crate) fn put_zz(out: &mut Vec<u8>, v: i64) {
    let u = ((v as u64) << 1) ^ ((v >> 63) as u64);
    put_varint(out, u);
}

#[inline]
pub(crate) fn put_zz128(out: &mut Vec<u8>, v: i128) {
    let mut u = ((v as u128) << 1) ^ ((v >> 127) as u128);
    while u >= 0x80 {
        out.push((u as u8) | 0x80);
        u >>= 7;
    }
    out.push(u as u8);
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct Rd<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) pos: usize,
    pub(crate) bad: bool,
    pub(crate) measlen: bool,
}

impl<'a> Rd<'a> {
    #[inline]
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bad: false,
            measlen: false,
        }
    }

    #[inline]
    pub(crate) fn rem(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    #[inline]
    pub(crate) fn get_byte(&mut self) -> Option<u8> {
        if self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            Some(b)
        } else {
            self.bad = true;
            None
        }
    }

    #[inline]
    fn get_varint(&mut self, max_sh: u32) -> u128 {
        let mut u = 0u128;
        let mut sh = 0u32;
        while sh < max_sh {
            if self.pos >= self.data.len() {
                self.bad = true;
                return 0;
            }
            let b = self.data[self.pos];
            self.pos += 1;
            u |= u128::from(b & 0x7F) << sh;
            if (b & 0x80) == 0 {
                return u;
            }
            sh += 7;
        }
        self.bad = true;
        0
    }

    #[inline]
    pub(crate) fn get_u(&mut self) -> u64 {
        self.get_varint(70) as u64
    }

    #[inline]
    pub(crate) fn get_zz(&mut self) -> i64 {
        let u = self.get_u();
        ((u >> 1) as i64) ^ -((u & 1) as i64)
    }

    #[inline]
    pub(crate) fn get_zz128(&mut self) -> i128 {
        let u = self.get_varint(133);
        ((u >> 1) as i128) ^ -((u & 1) as i128)
    }

    pub(crate) unsafe fn read_nn_array(
        &mut self,
        mcxt: *mut sift_abi::HostMemCtx,
        n: usize,
    ) -> Option<(*mut u32, u32)> {
        // SAFETY: allocates `n` u32s in `mcxt`.
        let ptr = unsafe {
            crate::am_table_ffi::host_helpers::host_alloc(
                mcxt,
                n * core::mem::size_of::<u32>(),
                4,
                false,
            )
        }
        .cast::<u32>();
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` has `n` writable u32s.
        let nns = unsafe { core::slice::from_raw_parts_mut(ptr, n) };
        let mut nnz = 0u32;
        for slot in nns.iter_mut() {
            let v = self.get_u() as u32;
            *slot = v;
            if v != 0 {
                nnz += 1;
            }
        }
        Some((ptr, nnz))
    }

    #[inline]
    pub(crate) fn skip_u(&mut self, mut n: u32) {
        while n > 0 {
            n -= 1;
            while self.pos < self.data.len() && (self.data[self.pos] & 0x80) != 0 {
                self.pos += 1;
            }
            if self.pos >= self.data.len() {
                self.bad = true;
                return;
            }
            self.pos += 1;
        }
    }

    #[inline]
    pub(crate) fn skip_f8(&mut self, n: usize) -> bool {
        let need = n.saturating_mul(8);
        if self.rem() < need {
            return false;
        }
        self.pos += need;
        true
    }
}

pub(crate) fn has_ovf(c: &SiftCPaggColC) -> bool {
    if c.ovf.is_null() || c.n == 0 {
        return false;
    }
    let nw = (c.n as usize).div_ceil(64);
    // SAFETY: `c.ovf` covers `c.n` bits when non-null.
    let words = unsafe { slice::from_raw_parts(c.ovf, nw) };
    words.iter().any(|&w| w != 0)
}

#[inline]
pub(crate) fn col_usable(c: &SiftCPaggColC, nrows: u32) -> bool {
    c.ready && c.n == nrows && !has_ovf(c)
}

// ============================================================================
// Calendar cell math (`src/col/f1/preagg/calendar.c`)
// ============================================================================

#[inline]
fn civil_days(mut y: i64, m: u32) -> i64 {
    if m <= 2 {
        y -= 1;
    }
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5;
    era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + u64::from(doy)) as i64 - 719_468
}

#[inline]
fn civil_month(mut z: i64) -> (i64, u32) {
    z += 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = (yoe as i64) + era * 400 + i64::from(m <= 2);
    (y, m)
}

#[inline]
fn day_of(us: i64) -> i64 {
    let d = us / PAGG_USECS_DAY;
    if us % PAGG_USECS_DAY < 0 { d - 1 } else { d }
}

#[inline]
fn cal_min() -> i64 {
    civil_days(-4712, 1) - PAGG_EPOCH_DAYS
}

#[inline]
pub(crate) fn cal_cell(grain: i32, day: i64) -> i64 {
    if grain == SIFT_CAL_DAY {
        return day;
    }
    let (y, m) = civil_month(day + PAGG_EPOCH_DAYS);
    civil_days(y, if grain == SIFT_CAL_MONTH { m } else { 1 }) - PAGG_EPOCH_DAYS
}

/// First day (days since 2000-01-01) of the calendar cell holding `day` (`sift_cpagg_cal_cell`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_cpagg_cal_cell(grain: c_int, day: i64) -> i64 {
    cal_cell(grain, day)
}

/// Validates whether `key` is a valid calendar cell key for `(type, grain)` (`sift_cpagg_cal_key_ok`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_cpagg_cal_key_ok(col_type: c_int, grain: c_int, key: i64) -> bool {
    let lim = if col_type == i32::from(SIFT_COLT_DATE) {
        PAGG_DATE_DAYS
    } else {
        PAGG_TS_DAYS
    };
    (SIFT_CAL_DAY..=SIFT_CAL_YEAR).contains(&grain)
        && key >= cal_min()
        && key <= lim
        && cal_cell(grain, key) == key
}

pub(crate) fn cal_type_inner(s: &SiftColSchema, c: usize) -> bool {
    if c >= (s.ncols.max(0) as usize) || s.cols.is_null() {
        return false;
    }
    // SAFETY: `c < s.ncols`.
    let d = unsafe { &*s.cols.add(c) };
    (d.col_type == SIFT_COLT_DATE
        || d.col_type == SIFT_COLT_TIMESTAMP
        || d.col_type == SIFT_COLT_TIMESTAMPTZ)
        && d.store == SIFT_COLS_INT
        && d.parent < 0
}

pub(crate) fn cal_days_inner(c: &SiftCPaggColC, date: bool, nrows: u32, out: &mut [i64]) -> bool {
    let lo = cal_min();
    let hi = if date { PAGG_DATE_DAYS } else { PAGG_TS_DAYS };
    for (i, slot) in out.iter_mut().take(nrows as usize).enumerate() {
        // SAFETY: `c.nulls` covers `nrows` bits when non-null.
        if unsafe { bit_test(c.nulls, i as u32) } {
            *slot = 0;
            continue;
        }
        // SAFETY: `c.key` holds `nrows` entries.
        let k = unsafe { *c.key.add(i) };
        let is_inf = if date {
            k == i64::from(i32::MIN) || k == i64::from(i32::MAX)
        } else {
            k == i64::MAX || k == i64::MIN
        };
        if is_inf {
            return false;
        }
        let d = if date { k } else { day_of(k) };
        if d < lo || d > hi {
            return false;
        }
        *slot = d;
    }
    true
}

pub(crate) fn cal_cells_inner(
    c: &SiftCPaggColC,
    nrows: u32,
    grain: i32,
    days: &[i64],
    out: &mut [i64],
) {
    let mut last_day = 0i64;
    let mut last_cell = 0i64;
    let mut have = false;
    for i in 0..(nrows as usize) {
        // SAFETY: `c.nulls` covers `nrows` bits when non-null.
        if unsafe { bit_test(c.nulls, i as u32) } {
            out[i] = 0;
            continue;
        }
        if !have || days[i] != last_day {
            last_cell = cal_cell(grain, days[i]);
            last_day = days[i];
            have = true;
        }
        out[i] = last_cell;
    }
}

/// Computes calendar cells for every row of `c` at `grain` (`sift_cpagg_cal_rows`).
///
/// # Safety
/// `s`, `c`, and `cells[0..c.n]` must be valid.
pub unsafe extern "C" fn sift_cpagg_cal_rows(
    s: *const SiftColSchema,
    leaf: c_int,
    grain: c_int,
    c: *const SiftCPaggColC,
    cells: *mut i64,
) -> bool {
    if s.is_null() || c.is_null() || cells.is_null() || leaf < 0 {
        return false;
    }
    // SAFETY: caller guarantees valid `s` and `c`.
    let (sr, cr) = unsafe { (&*s, &*c) };
    // SAFETY: `leaf < sr.ncols`.
    let date = unsafe { (*sr.cols.add(leaf as usize)).col_type } == SIFT_COLT_DATE;
    let n = cr.n as usize;
    let mut days = vec![0i64; n.max(1)];
    if !cal_days_inner(cr, date, cr.n, &mut days) {
        return false;
    }
    // SAFETY: caller guarantees `cells` holds `n` writable `i64`s.
    let dst = unsafe { slice::from_raw_parts_mut(cells, n) };
    cal_cells_inner(cr, cr.n, grain, &days, dst);
    true
}

// ============================================================================
// Monthly ID sets (`src/col/f1/preagg/dsets.c`)
// ============================================================================

#[inline]
fn dsets_type_ok(d: &SiftColDef) -> bool {
    d.store == SIFT_COLS_INT
        && d.parent < 0
        && (d.col_type == SIFT_COLT_INT2 || d.col_type == SIFT_COLT_INT4)
}

/// Ordinal of `leaf` among monthly ID-set eligible columns, or `-1` (`sift_cdsets_ordinal`).
///
/// # Safety
/// `s` must be valid and `0 <= leaf < s.ncols`.
pub unsafe extern "C" fn sift_cdsets_ordinal(s: *const SiftColSchema, leaf: c_int) -> c_int {
    if s.is_null() || leaf < 0 {
        return -1;
    }
    // SAFETY: caller guarantees valid `s`.
    let sr = unsafe { &*s };
    let ncols = sr.ncols.max(0) as usize;
    if (leaf as usize) >= ncols || sr.cols.is_null() {
        return -1;
    }
    // SAFETY: `sr.cols` holds `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    let mut n: c_int = 0;
    for col in cols.iter().take(leaf as usize) {
        if dsets_type_ok(col) {
            n += 1;
        }
    }
    if dsets_type_ok(&cols[leaf as usize]) && n < SIFT_CDSETS_LEAVES {
        n
    } else {
        -1
    }
}

/// Checks whether `leaf` is eligible for monthly ID sets (`sift_cdsets_leaf_ok`).
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_cdsets_leaf_ok(s: *const SiftColSchema, leaf: c_int) -> bool {
    // SAFETY: forwards caller contract to `sift_cdsets_ordinal`.
    unsafe { sift_cdsets_ordinal(s, leaf) >= 0 }
}

/// Builds monthly ID-set bitmaps for `leaf[0..nleaf]` over `cols` (`sift_cdsets_build`).
///
/// # Safety
/// `s`, `cols`, `leaf[0..nleaf]`, and `out` (`StringInfo`) must be valid.
pub unsafe extern "C" fn sift_cdsets_build(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    nrows: u32,
    cal: c_int,
    leaf: *const c_int,
    nleaf: c_int,
    out: *mut c_void,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: `out` is a valid `StringInfo`.
    unsafe { si_reset(out) };
    if s.is_null() || cols.is_null() || leaf.is_null() || cal < 0 || nleaf <= 0 {
        return;
    }
    // SAFETY: `cal < s.ncols`.
    let date = unsafe { &*cols.add(cal as usize) };
    if !date.ready || date.key.is_null() {
        return;
    }
    let nr = nrows as usize;
    let mut cell = vec![0i64; nr.max(1)];
    // SAFETY: `s` and `date` are valid.
    if !unsafe { sift_cpagg_cal_rows(s, cal, SIFT_CAL_MONTH, date, cell.as_mut_ptr()) } {
        return;
    }
    let mut months: Vec<i64> = Vec::with_capacity(nr);
    for (i, &cval) in cell.iter().take(nr).enumerate() {
        // SAFETY: `date.nulls` covers `nrows` bits when non-null.
        if !unsafe { bit_test(date.nulls, i as u32) } {
            months.push(cval);
        }
    }
    months.sort_unstable();
    months.dedup();
    if months.is_empty() {
        return;
    }
    let nmonths = months.len() as u32;
    let mut buf = Vec::new();
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&nmonths.to_le_bytes());
    buf.extend_from_slice(&(cal as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    for &m in &months {
        buf.extend_from_slice(&m.to_le_bytes());
    }
    let mut built_leaves = 0u32;
    // SAFETY: `leaf` holds `nleaf` entries.
    let leaves = unsafe { slice::from_raw_parts(leaf, nleaf as usize) };
    for &lf in leaves {
        // SAFETY: `lf < s.ncols`.
        let c = unsafe { &*cols.add(lf as usize) };
        if !c.ready || c.key.is_null() || has_ovf(c) {
            continue;
        }
        let mut lo = i64::MAX;
        let mut hi = i64::MIN;
        for i in 0..nr {
            // SAFETY: `c.nulls` and `date.nulls` cover `nrows` bits when non-null.
            let is_n = unsafe { bit_test(c.nulls, i as u32) || bit_test(date.nulls, i as u32) };
            if !is_n {
                // SAFETY: `c.key` holds `nrows` entries.
                let v = unsafe { *c.key.add(i) };
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        if lo < 0 || hi < lo || hi - lo >= DSETS_SPAN {
            continue;
        }
        let wbase = lo >> 6;
        let nwords = ((hi >> 6) - wbase + 1) as u32;
        if u64::from(nmonths) * u64::from(nwords) * 8 > u64::from(nrows) {
            continue;
        }
        let mut words = vec![0u64; (nmonths as usize) * (nwords as usize)];
        let mut m = 0usize;
        for (i, &cval) in cell.iter().take(nr).enumerate() {
            // SAFETY: `c.nulls` and `date.nulls` cover `nrows` bits when non-null.
            let is_n = unsafe { bit_test(c.nulls, i as u32) || bit_test(date.nulls, i as u32) };
            if is_n {
                continue;
            }
            // SAFETY: `c.key` holds `nrows` entries.
            let v = (unsafe { *c.key.add(i) } - wbase * 64) as usize;
            if cval != months[m]
                && let Ok(pos) = months.binary_search(&cval)
            {
                m = pos;
            }
            words[m * (nwords as usize) + v / 64] |= 1u64 << (v % 64);
        }
        buf.extend_from_slice(&(lf as u32).to_le_bytes());
        buf.extend_from_slice(&nwords.to_le_bytes());
        buf.extend_from_slice(&wbase.to_le_bytes());
        for &w in &words {
            buf.extend_from_slice(&w.to_le_bytes());
        }
        built_leaves += 1;
    }
    if built_leaves > 0 {
        buf[0..4].copy_from_slice(&built_leaves.to_le_bytes());
        // SAFETY: `out` is a valid `StringInfo`.
        let _ = unsafe { si_append(out, &buf) };
    }
}

/// Parses and validates monthly ID-set blob header and leaf list (`sift_cdsets_leaves`).
///
/// # Safety
/// `s`, `b[0..len]`, `cal`, and `leaf[0..s.ncols]` must be valid.
pub unsafe extern "C" fn sift_cdsets_leaves(
    s: *const SiftColSchema,
    b: *const u8,
    len: u32,
    cal: *mut c_int,
    leaf: *mut c_int,
) -> c_int {
    if s.is_null() || b.is_null() || cal.is_null() || leaf.is_null() || len < 16 {
        return -1;
    }
    // SAFETY: caller guarantees valid `s` and `b[0..len]`.
    let sr = unsafe { &*s };
    // SAFETY: `b` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(b, len as usize) };
    let nleaf = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let nmonths = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let cal_id = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    let mbytes = u64::from(nmonths) * 8;
    if nleaf == 0 || nmonths == 0 || mbytes > u64::from(len) - 16 || cal_id >= (sr.ncols as u32) {
        return -1;
    }
    // SAFETY: `cal` is writable.
    unsafe { *cal = cal_id as c_int };
    let mut at = 16u64 + mbytes;
    let mut prev = -1i32;
    for i in 0..nleaf {
        if at + 16 > u64::from(len) {
            return -1;
        }
        let o = at as usize;
        let lf = u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
        let nwords = u32::from_le_bytes([raw[o + 4], raw[o + 5], raw[o + 6], raw[o + 7]]);
        let bytes = u64::from(nmonths) * u64::from(nwords) * 8;
        if nwords == 0
            || bytes > u64::from(len) - at - 16
            || lf >= (sr.ncols as u32)
            // SAFETY: `s` is valid.
            || !unsafe { sift_cdsets_leaf_ok(s, lf as c_int) }
            || (i > 0 && (lf as i32) <= prev)
        {
            return -1;
        }
        at += 16 + bytes;
        prev = lf as i32;
        // SAFETY: `leaf` has room for `s.ncols` entries and `i < nleaf <= s.ncols`.
        unsafe { *leaf.add(i as usize) = lf as c_int };
    }
    if at == u64::from(len) {
        nleaf as c_int
    } else {
        -1
    }
}
