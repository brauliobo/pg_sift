pub(crate) use crate::abi::consts::SIFT_COL_MAX_COLS;
pub(crate) use crate::consts::SIFT_CAGG_SUMSQ_OVF;
pub(crate) use crate::consts::SIFT_PAGG_MAX_DIMS;
pub(crate) use crate::consts::{SIFT_CAL_DAY, SIFT_CAL_MONTH, SIFT_PAGG_CAL, SIFT_PAGG_MAX_MEAS};
pub(crate) use crate::consts::{SIFT_PAGG_MAX_RDIMS, SIFT_PAGG_MAX_ROLLUPS};
use crate::core::wide::SiftW128C;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::runs::SiftCPaggColC;
use crate::table::host_helpers::{si_append, si_reset};
use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::col::{
    SIFT_COLS_INT, SIFT_COLT_DATE, SIFT_COLT_INT2, SIFT_COLT_INT4, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::varint::{get_varint_upto, put_varint, unzigzag, zigzag};
use sift_f1_store::pagg_records::{DSETS_SPAN, PAGG_DATE_DAYS, PAGG_EPOCH_DAYS, PAGG_TS_DAYS, PAGG_USECS_DAY};
pub(crate) use sift_f1_store::pagg_records::{
    PAGG_MAX_TUPLES, PAGG_MEASLEN, PAGG_MINMAX, PAGG_NULLGROUP, SIFT_CAL_YEAR, SIFT_CDSETS_LEAVES,
    SIFT_PAGG_CAL_PERMILLE, SIFT_PAGG_CAL_ROWS, SIFT_PAGG_CUBE_GROUPS, SIFT_PAGG_CUBE_MIN_BUDGET, SIFT_PAGG_DEF_GROUPS,
    SIFT_PAGG_DEF_MEAS, SIFT_PAGG_DEF_PERMILLE, SIFT_PAGG_EXC_DIV, SIFT_PAGG_EXC_ROWS, SIFT_PAGG_EXC_SHARE,
    SIFT_PAGG_KEYGROUP_CAL_GROUPS, SIFT_PAGG_MIN_BUDGET, SIFT_PAGG_ROLLUP_MIN, SIFT_PAGG_ROLLUP_PERMILLE,
    SIFT_PAGG_ROLLUP_TUPLES, SIFT_PAGG_ROWS_CELLS, SIFT_PAGG_ROWS_RATIO, SIFT_PAGG_SPEC_DIMS,
};
pub use sift_f1_store::pagg_records::{SIFT_PAGG_CAL_GROUPS, SiftCRollupNeedMeasC};
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
pub(crate) const SIFT_SUPER_LEAF_OK: u32 = sift_f1_store::super_leaf::SUPER_LEAF_OK;
/// C-ABI mirror of `SiftCLeafAgg` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCLeafAggC {
    pub sum: SiftW128C,
    pub sumsq: SiftW128C,
    pub flags: u32,
    pub _pad: u32,
}
/// C-ABI mirror of `SiftCAgg` in `src/col/f1/portable.h`.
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
pub use sift_pg_col::host::types::{SiftCPaggDimC, SiftCPaggRollupC, SiftCPaggSpecC, SiftCSuperLeafC};
const _: () = assert!(size_of::<SiftCSuperLeafC>() == 64);
pub use crate::table::col::ktab::SiftCHistDimC;
/// C-ABI mirror of `SiftCHist` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCHistC {
    pub ndims: c_int,
    pub dim: [SiftCHistDimC; SIFT_PAGG_MAX_DIMS],
}
sift_pg_base::from_zeros!(SiftCHistC);
/// C-ABI mirror of `SiftCRollup` in `src/col/f1/portable.h`.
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
sift_pg_base::from_zeros!(SiftCRollupC);
/// C-ABI mirror of `SiftCRollupNeed` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCRollupNeedC {
    pub ndims: c_int,
    pub dim: [i16; SIFT_PAGG_MAX_RDIMS + SIFT_PAGG_MAX_MEAS],
    pub nmeas: c_int,
    pub meas: [SiftCRollupNeedMeasC; SIFT_PAGG_MAX_MEAS],
}
/// C-ABI mirror of `SiftCPaggCensus` in `src/col/f1/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCPaggCensusC {
    pub units: u32,
    pub odd: u32,
    pub dim: [u32; SIFT_PAGG_MAX_DIMS],
    pub mm: [u32; SIFT_PAGG_MAX_DIMS],
    pub roll: [u32; SIFT_PAGG_MAX_ROLLUPS],
}
#[inline]
pub(crate) fn put_zz(out: &mut Vec<u8>, v: i64) {
    put_varint(out, zigzag(v));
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
        Self { data, pos: 0, bad: false, measlen: false }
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
    pub(crate) fn get_u(&mut self) -> u64 {
        let Some((u, n)) = get_varint_upto(self.data.get(self.pos..).unwrap_or_default(), u64::BITS) else {
            self.bad = true;
            return 0;
        };
        self.pos += n;
        u
    }
    #[inline]
    pub(crate) fn get_zz(&mut self) -> i64 {
        unzigzag(self.get_u())
    }
    #[inline]
    fn get_u128(&mut self) -> u128 {
        let mut u = 0u128;
        for shift in (0..u128::BITS).step_by(7) {
            let Some(b) = self.get_byte() else { return 0 };
            u |= u128::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                self.bad |= shift == 126 && b > 3;
                return u;
            }
        }
        self.bad = true;
        0
    }
    #[inline]
    pub(crate) fn get_zz128(&mut self) -> i128 {
        let u = self.get_u128();
        ((u >> 1) as i128) ^ -((u & 1) as i128)
    }
    pub(crate) unsafe fn read_nn_array(
        &mut self,
        mcxt: *mut sift_abi::HostMemCtx,
        n: usize,
    ) -> Option<(*mut u32, u32)> {
        let ptr = unsafe { crate::table::host_helpers::host_alloc(mcxt, n * core::mem::size_of::<u32>(), 4, false) }
            .cast::<u32>();
        if ptr.is_null() {
            return None;
        }
        let nns = unsafe { crate::guard::opt_slice_mut(ptr, n) };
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
/// Borrowed slice view of a `SiftCPaggColC`'s keys and optional null/overflow bitmaps.
#[derive(Copy, Clone)]
pub(crate) struct ColSlice<'a> {
    pub(crate) keys: &'a [i64],
    pub(crate) nulls: Option<&'a [u64]>,
    pub(crate) ovf: Option<&'a [u64]>,
}
#[inline]
fn bitmap_test(words: &[u64], i: usize) -> bool {
    let w = i >> 6;
    w < words.len() && ((words[w] >> (i & 63)) & 1) != 0
}
impl<'a> ColSlice<'a> {
    /// # Safety
    /// When `c.n > 0`, `c.key` (when non-null) must hold `c.n` readable `i64`s, and non-null `c.nulls`/`c.ovf`
    /// must hold `c.n.div_ceil(64)` readable `u64` words for `'a`.
    pub(crate) unsafe fn from_col(c: &SiftCPaggColC) -> Self {
        let n = c.n as usize;
        let nw = n.div_ceil(64);
        // SAFETY: caller guarantees `c.key`, `c.nulls`, and `c.ovf` cover `n` rows for `'a`.
        unsafe {
            let keys = if c.key.is_null() || n == 0 { &[] } else { crate::guard::opt_slice(c.key, n) };
            let nulls = (!c.nulls.is_null() && nw > 0).then(|| crate::guard::opt_slice(c.nulls, nw));
            let ovf = (!c.ovf.is_null() && nw > 0).then(|| crate::guard::opt_slice(c.ovf, nw));
            Self { keys, nulls, ovf }
        }
    }
    #[inline]
    pub(crate) fn is_null(&self, i: usize) -> bool {
        self.nulls.is_some_and(|w| bitmap_test(w, i))
    }
    #[inline]
    pub(crate) fn has_nulls(&self) -> bool {
        self.nulls.is_some_and(|w| w.iter().any(|&x| x != 0))
    }
    #[inline]
    pub(crate) fn is_ovf(&self, i: usize) -> bool {
        self.ovf.is_some_and(|w| bitmap_test(w, i))
    }
    #[inline]
    pub(crate) fn has_ovf(&self) -> bool {
        self.ovf.is_some_and(|w| w.iter().any(|&x| x != 0))
    }
}
pub(crate) fn has_ovf(c: &SiftCPaggColC) -> bool {
    // SAFETY: `c` is a valid column descriptor from the current batch.
    unsafe { ColSlice::from_col(c) }.has_ovf()
}
#[inline]
pub(crate) fn col_usable(c: &SiftCPaggColC, nrows: u32) -> bool {
    c.ready && c.n == nrows && !has_ovf(c)
}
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
pub fn cal_cell(grain: i32, day: i64) -> i64 {
    if grain == SIFT_CAL_DAY {
        return day;
    }
    let (y, m) = civil_month(day + PAGG_EPOCH_DAYS);
    civil_days(y, if grain == SIFT_CAL_MONTH { m } else { 1 }) - PAGG_EPOCH_DAYS
}
pub use self::cal_cell as sift_cpagg_cal_cell;
pub fn sift_cpagg_cal_key_ok(col_type: c_int, grain: c_int, key: i64) -> bool {
    let lim = if col_type == i32::from(SIFT_COLT_DATE) { PAGG_DATE_DAYS } else { PAGG_TS_DAYS };
    (SIFT_CAL_DAY..=SIFT_CAL_YEAR).contains(&grain) && key >= cal_min() && key <= lim && cal_cell(grain, key) == key
}
pub(crate) fn cal_type_inner(s: crate::abi::F1SchemaView<'_>, c: usize) -> bool {
    let Some(d) = s.col(c) else {
        return false;
    };
    (d.col_type == SIFT_COLT_DATE || d.col_type == SIFT_COLT_TIMESTAMP || d.col_type == SIFT_COLT_TIMESTAMPTZ)
        && d.store == SIFT_COLS_INT
        && d.parent < 0
}
pub(crate) fn cal_days_inner(c: ColSlice<'_>, date: bool, nrows: u32, out: &mut [i64]) -> bool {
    let lo = cal_min();
    let hi = if date { PAGG_DATE_DAYS } else { PAGG_TS_DAYS };
    for (i, slot) in out.iter_mut().take(nrows as usize).enumerate() {
        if c.is_null(i) {
            *slot = 0;
            continue;
        }
        let k = c.keys[i];
        let is_inf =
            if date { k == i64::from(i32::MIN) || k == i64::from(i32::MAX) } else { k == i64::MAX || k == i64::MIN };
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
pub(crate) fn cal_cells_inner(c: ColSlice<'_>, nrows: u32, grain: i32, days: &[i64], out: &mut [i64]) {
    let (mut last_day, mut last_cell, mut have) = (0i64, 0i64, false);
    for i in 0..(nrows as usize) {
        if c.is_null(i) {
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
pub unsafe fn sift_cpagg_cal_rows(
    s: *const SiftColSchema,
    leaf: c_int,
    grain: c_int,
    c: *const SiftCPaggColC,
    cells: *mut i64,
) -> bool {
    // SAFETY: caller passes live schema, `SiftCPaggColC`, and `c.n`-element `cells` buffer.
    unsafe {
        if s.is_null() || c.is_null() || cells.is_null() || leaf < 0 {
            return false;
        }
        let (Some(sv), cr) = (crate::abi::F1SchemaView::from_ptr(s), &*c) else {
            return false;
        };
        let col = ColSlice::from_col(cr);
        let date = sv.col(leaf as usize).is_some_and(|d| d.col_type == SIFT_COLT_DATE);
        let n = cr.n as usize;
        let mut days = vec![0i64; n.max(1)];
        if !cal_days_inner(col, date, cr.n, &mut days) {
            return false;
        }
        let dst = crate::guard::opt_slice_mut(cells, n);
        cal_cells_inner(col, cr.n, grain, &days, dst);
        true
    }
}
#[inline]
fn dsets_type_ok(d: &SiftColDef) -> bool {
    d.store == SIFT_COLS_INT && d.parent < 0 && (d.col_type == SIFT_COLT_INT2 || d.col_type == SIFT_COLT_INT4)
}
pub unsafe fn sift_cdsets_ordinal(s: *const SiftColSchema, leaf: c_int) -> c_int {
    unsafe {
        if s.is_null() || leaf < 0 {
            return -1;
        }
        let Some(sv) = crate::abi::F1SchemaView::from_ptr(s) else {
            return -1;
        };
        let cols = sv.cols();
        let Some(leaf_def) = sv.col(leaf as usize) else {
            return -1;
        };
        let mut n: c_int = 0;
        for col in cols.iter().take(leaf as usize) {
            if dsets_type_ok(col) {
                n += 1;
            }
        }
        if dsets_type_ok(leaf_def) && n < SIFT_CDSETS_LEAVES { n } else { -1 }
    }
}
pub unsafe fn sift_cdsets_leaf_ok(s: *const SiftColSchema, leaf: c_int) -> bool {
    unsafe { sift_cdsets_ordinal(s, leaf) >= 0 }
}
pub unsafe fn sift_cdsets_build(
    s: *const SiftColSchema,
    cols: *const SiftCPaggColC,
    nrows: u32,
    cal: c_int,
    leaf: *const c_int,
    nleaf: c_int,
    out: *mut sift_pg_sys::pg::StringInfoData,
) -> Result<(), SiftError> {
    unsafe {
        if out.is_null() {
            return Ok(());
        }
        si_reset(out.cast());
        if s.is_null() || cols.is_null() || leaf.is_null() || cal < 0 || nleaf <= 0 {
            return Ok(());
        }
        let Some(sv) = crate::abi::F1SchemaView::from_ptr(s) else {
            return Ok(());
        };
        let cslice = crate::guard::opt_slice(cols, sv.ncols());
        let date = &cslice[cal as usize];
        if !date.ready || date.key.is_null() {
            return Ok(());
        }
        let date_col = ColSlice::from_col(date);
        let nr = nrows as usize;
        let mut cell = vec![0i64; nr.max(1)];
        if !sift_cpagg_cal_rows(s, cal, SIFT_CAL_MONTH, date, cell.as_mut_ptr()) {
            return Ok(());
        }
        let mut months: Vec<i64> = Vec::with_capacity(nr);
        for (i, &cval) in cell.iter().take(nr).enumerate() {
            if !date_col.is_null(i) {
                months.push(cval);
            }
        }
        months.sort_unstable();
        months.dedup();
        if months.is_empty() {
            return Ok(());
        }
        let (nmonths, mut buf) = (months.len() as u32, Vec::new());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&nmonths.to_le_bytes());
        buf.extend_from_slice(&(cal as u32).to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        for &m in &months {
            buf.extend_from_slice(&m.to_le_bytes());
        }
        let mut built_leaves = 0u32;
        let leaves = crate::guard::opt_slice(leaf, nleaf.max(0) as usize);
        for &lf in leaves {
            let c = &cslice[lf as usize];
            if !c.ready || c.key.is_null() {
                continue;
            }
            let col = ColSlice::from_col(c);
            if col.has_ovf() {
                continue;
            }
            let (mut lo, mut hi) = (i64::MAX, i64::MIN);
            for i in 0..nr {
                if !col.is_null(i) && !date_col.is_null(i) {
                    let v = col.keys[i];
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
                if col.is_null(i) || date_col.is_null(i) {
                    continue;
                }
                let v = (col.keys[i] - wbase * 64) as usize;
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
            si_append(out, &buf)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_cdsets_leaves(
    s: *const SiftColSchema,
    b: *const u8,
    len: u32,
    cal: &mut c_int,
    leaf: *mut c_int,
) -> c_int {
    unsafe {
        if s.is_null() || b.is_null() || leaf.is_null() || len < 16 {
            return -1;
        }
        let (sr, raw) = (&*s, crate::guard::opt_slice(b, len as usize));
        let nleaf = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let nmonths = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let cal_id = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let mbytes = u64::from(nmonths) * 8;
        if nleaf == 0 || nmonths == 0 || mbytes > u64::from(len) - 16 || cal_id >= (sr.ncols_raw() as u32) {
            return -1;
        }
        *cal = cal_id as i32;
        let leaf_sl = crate::guard::opt_slice_mut(leaf, nleaf as usize);
        let (mut at, mut prev) = (16u64 + mbytes, -1i32);
        for (i, dst) in leaf_sl.iter_mut().enumerate() {
            if at + 16 > u64::from(len) {
                return -1;
            }
            let o = at as usize;
            let lf = u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
            let nwords = u32::from_le_bytes([raw[o + 4], raw[o + 5], raw[o + 6], raw[o + 7]]);
            let bytes = u64::from(nmonths) * u64::from(nwords) * 8;
            if nwords == 0
                || bytes > u64::from(len) - at - 16
                || lf >= (sr.ncols_raw() as u32)
                || !sift_cdsets_leaf_ok(s, lf as i32)
                || (i > 0 && (lf as i32) <= prev)
            {
                return -1;
            }
            at += 16 + bytes;
            prev = lf as i32;
            *dst = lf as i32;
        }
        if at == u64::from(len) { nleaf as i32 } else { -1 }
    }
}
