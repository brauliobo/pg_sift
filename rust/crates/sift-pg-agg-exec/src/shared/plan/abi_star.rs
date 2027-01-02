use crate::shared::plan::consts::SSC_INT;
use crate::unnest::leaf::CPgInterval;
use core::ffi::{c_char, c_int, c_void};
use sift_f2_agg::map_preagg::fold_cover::{star_mix64, star_probe};
use sift_pg_base::abi::consts::{SIFT_STAR_MAX_KEYS, SIFT_STAR_MAX_PAY};
use sift_pg_base::abi::consts_shared::SSC_STR;
use sift_pg_base::guard::opt_slice;
pub const SIFT_STAR_COLS: usize = SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_PAY;
/// C-ABI mirror of `SiftStarShape` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarShape {
    pub mode: u32,
    pub nkeys: c_int,
    pub null_safe: u32,
    pub date_to_ts_mask: u32,
    pub dim_date_to_ts_mask: u32,
    pub kcls: [u32; SIFT_STAR_MAX_KEYS],
    pub npay: c_int,
    pub pcls: [u32; SIFT_STAR_MAX_PAY],
    pub pwidth: [u8; SIFT_STAR_MAX_PAY],
    pub on: bool,
    pub lo_inc: bool,
    pub hi_inc: bool,
    pub sparse: bool,
    pub dense_span: u32,
    pub est_rows: u32,
    pub budget: u64,
}
sift_pg_base::from_zeros!(CSiftStarShape);
impl CSiftStarShape {
    /// Bytes of payload column `pay` in the dense form.
    #[inline]
    pub const fn pay_width(&self, pay: usize) -> u32 {
        if self.pcls[pay] == SSC_INT && self.pwidth[pay] != 0 { self.pwidth[pay] as u32 } else { 8 }
    }
}
/// C-ABI mirror of `SiftStarDim` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarDim {
    pub shape: CSiftStarShape,
    pub nrows: u32,
    pub cap: u32,
    pub bytes: u64,
    pub peak_bytes: u64,
    pub finished: bool,
    pub unique_keys: bool,
    pub col: [*mut u64; SIFT_STAR_COLS],
    pub len: [*mut u32; SIFT_STAR_COLS],
    pub null: [*mut u8; SIFT_STAR_COLS],
    pub arena: *mut c_char,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub lo: *mut i64,
    pub hi: *mut i64,
    pub period_ok: *mut u8,
    pub rng_ord: *mut u32,
    pub rng_lo: *mut i64,
    pub rng_hi: *mut i64,
    pub rng_max: *mut i64,
    pub nrng: u32,
    pub rng_size: u32,
    pub rng_disjoint: bool,
    pub hull_min: i64,
    pub hull_max: i64,
    pub ht_cap: u32,
    pub head: *mut u32,
    pub next: *mut u32,
    pub ndistinct: u32,
    pub nnull: u32,
    pub shared_matches: bool,
    pub matched: *mut u64,
    pub exact: *mut i64,
    pub nexact: u32,
    pub dense: bool,
    pub dbase: i64,
    pub dcap: u32,
    pub dhas: *mut u64,
    pub dpay: [*mut u8; SIFT_STAR_MAX_PAY],
    pub dnull: [*mut u64; SIFT_STAR_MAX_PAY],
    pub dlen: [*mut u32; SIFT_STAR_MAX_PAY],
    pub lazy: *mut c_void,
}
sift_pg_base::from_zeros!(CSiftStarDim);
impl CSiftStarDim {
    /// # Safety
    /// Every column of the form in use holds `nrows` rows (`dcap` in the dense form), and `arena` holds `arena_used` bytes.
    #[inline]
    pub fn rows(&self) -> StarRows<'_> {
        StarRows(self)
    }
}
/// The rows of a star dimension. Only `CSiftStarDim::rows` makes one.
#[derive(Copy, Clone, Debug)]
pub struct StarRows<'a>(&'a CSiftStarDim);
#[inline]
unsafe fn star_slice<'a, T>(p: *const T, n: usize) -> &'a [T] {
    unsafe { opt_slice(p, n) }
}
impl<'a> StarRows<'a> {
    #[inline]
    const fn rows(self) -> usize {
        if self.0.dense { self.0.dcap as usize } else { self.0.nrows as usize }
    }
    crate::pg_safe_fns! {
    /// The first row of each key, by hash. Rows are 1-based and 0 is none. The dense form and a period have no heads.
    #[inline]
        pub heads(self) -> &'a [u32] => { star_slice(self.0.head, self.0.ht_cap as usize) };
    /// The next row of the same key, by row.
    #[inline]
        pub links(self) -> &'a [u32] => { star_slice(self.0.next, if self.0.dense { 0 } else { self.0.nrows as usize }) };
    }
    /// The row after `row` with the same key. Rows are 1-based and 0 is none.
    #[inline]
    pub fn next_row(self, row: u32) -> u32 {
        row.checked_sub(1).and_then(|at| self.links().get(at as usize)).copied().unwrap_or(0)
    }
    crate::pg_safe_fns! {
    /// The first row whose integer keys are all `key`, 1-based, or 0.
        pub find_int(self, key: i64) -> u32 => {
        let dim = self.0;
        if dim.dense {
            let slot = (key as u64).wrapping_sub(dim.dbase as u64);
            let held = { star_slice(dim.dhas, self.rows().div_ceil(64)) };
            let holds = slot < u64::from(dim.dcap)
                && held.get(slot as usize >> 6).is_some_and(|word| word >> (slot & 63) & 1 != 0);
            return if holds { slot as u32 + 1 } else { 0 };
        }
        let keys = 0..dim.shape.nkeys as usize;
        star_probe(self.heads(), keys.clone().map(|_| star_mix64(key as u64)), |row| {
            keys.clone().all(|k| self.key_is_int(k, row, key))
        })
    };
    }
    /// Whether no two rows match the same key.
    pub fn keys_unique(self) -> bool {
        if self.0.shape.nkeys == 0 {
            return self.0.nrows <= 1;
        }
        self.0.dense || self.0.unique_keys || self.heads().iter().all(|&head| self.next_row(head) == 0)
    }
    /// `row` and the rows after it with the same key, all 1-based.
    pub fn chain(self, row: u32) -> impl Iterator<Item = u32> + use<'a> {
        core::iter::successors(Some(row), move |&row| Some(self.next_row(row))).take_while(|&row| row != 0)
    }
    crate::pg_safe_fns! {
    #[inline]
        pub range_bounds(self) -> (&'a [i64], &'a [i64]) => {
        let ranges = self.0.nrng as usize;
        { (star_slice(self.0.rng_lo, ranges), star_slice(self.0.rng_hi, ranges)) }
    };
    }
    /// Whether key `key` of `row` is `want`. The dense form keeps no keys.
    #[inline]
    pub fn key_is_int(self, key: usize, row: usize, want: i64) -> bool {
        self.nulls(key)[row] == 0 && i64::from_ne_bytes(self.values(key)[row]) == want
    }
    #[inline]
    pub fn key_is_str(self, key: usize, row: usize, want: &[u8]) -> bool {
        self.nulls(key)[row] == 0
            && self.lens(key)[row] as usize == want.len()
            && self.string(u64::from_ne_bytes(self.values(key)[row]), want.len() as u32) == want
    }
    /// Column of payload `pay`: the dense form has only payload, the hash form has the keys first.
    #[inline]
    const fn pay_col(self, pay: usize) -> usize {
        if self.0.dense { pay } else { self.0.shape.nkeys as usize + pay }
    }
    crate::pg_safe_fns! {
    #[inline]
        nulls(self, col: usize) -> &'a [u8] => { opt_slice(self.0.null[col], self.rows()) };
    #[inline]
        dense_nulls(self, pay: usize) -> &'a [u64] => { opt_slice(self.0.dnull[pay], self.rows().div_ceil(64)) };
    #[inline]
        lens(self, col: usize) -> &'a [u32] => { opt_slice(if self.0.dense { self.0.dlen[col] } else { self.0.len[col] }, self.rows()) };
    }
    #[inline]
    fn values<const N: usize>(self, col: usize) -> &'a [[u8; N]] {
        let bytes =
            unsafe { opt_slice(if self.0.dense { self.0.dpay[col] } else { self.0.col[col].cast() }, self.rows() * N) };
        bytes.as_chunks().0
    }
    crate::pg_safe_fns! {
    #[inline]
        arena(self) -> &'a [u8] => { opt_slice(self.0.arena.cast::<u8>(), self.0.arena_used as usize) };
    }
    #[inline]
    fn string(self, at: u64, len: u32) -> &'a [u8] {
        &self.arena()[at as usize..][..len as usize]
    }
    #[inline]
    pub fn dense_bits(self, pay: usize, row: usize) -> u64 {
        match self.0.shape.pay_width(pay) {
            1 => i64::from(i8::from_ne_bytes(self.values(pay)[row])) as u64,
            2 => i64::from(i16::from_ne_bytes(self.values(pay)[row])) as u64,
            4 => i64::from(i32::from_ne_bytes(self.values(pay)[row])) as u64,
            _ => u64::from_ne_bytes(self.values(pay)[row]),
        }
    }
    #[inline]
    pub fn pay_null(self, pay: usize, row: usize) -> bool {
        if self.0.dense {
            (self.dense_nulls(pay)[row >> 6] >> (row & 63)) & 1 != 0
        } else {
            self.nulls(self.pay_col(pay))[row] != 0
        }
    }
    #[inline]
    pub fn pay_bits(self, pay: usize, row: usize) -> u64 {
        if self.0.dense { self.dense_bits(pay, row) } else { u64::from_ne_bytes(self.values(self.pay_col(pay))[row]) }
    }
    #[inline]
    pub fn pay_len(self, pay: usize, row: usize) -> u32 {
        self.lens(self.pay_col(pay))[row]
    }
    /// Reads payload `pay` at `row` as raw 64-bit bits in one null+layout check.
    #[inline]
    pub fn pay_bits_opt(self, pay: usize, row: usize) -> Option<u64> {
        if self.0.dense {
            ((self.dense_nulls(pay)[row >> 6] >> (row & 63)) & 1 == 0).then(|| self.dense_bits(pay, row))
        } else {
            let col = self.0.shape.nkeys as usize + pay;
            (self.nulls(col)[row] == 0).then(|| u64::from_ne_bytes(self.values(col)[row]))
        }
    }
    /// Reads string payload `pay` at `row` as a borrowed byte slice in one null+layout check.
    #[inline]
    pub fn pay_str(self, pay: usize, row: usize) -> Option<&'a [u8]> {
        let off = self.pay_bits_opt(pay, row)?;
        Some(self.string(off, self.lens(self.pay_col(pay))[row]))
    }
    /// Pre-resolves payload column `pay` once before a row loop.
    #[inline]
    pub fn pay_col_view(self, pay: usize, is_str: bool) -> StarPayCol<'a> {
        if self.0.dense {
            let n = self.dense_nulls(pay);
            if is_str {
                StarPayCol::DenseStr(n, self.values(pay), self.lens(pay), self.arena())
            } else {
                match self.0.shape.pay_width(pay) {
                    1 => StarPayCol::DenseI8(n, self.values(pay)),
                    2 => StarPayCol::DenseI16(n, self.values(pay)),
                    4 => StarPayCol::DenseI32(n, self.values(pay)),
                    _ => StarPayCol::DenseU64(n, self.values(pay)),
                }
            }
        } else {
            let col = self.0.shape.nkeys as usize + pay;
            let (n, v) = (self.nulls(col), self.values(col));
            if is_str { StarPayCol::HashStr(n, v, self.lens(col), self.arena()) } else { StarPayCol::HashU64(n, v) }
        }
    }
    /// The payload as an interval. An integer is a number of days.
    pub fn pay_interval(self, pay: usize, row: usize) -> Option<CPgInterval> {
        if self.pay_null(pay, row) {
            return None;
        }
        let bits = self.pay_bits(pay, row);
        if self.0.shape.pcls[pay] == SSC_INT {
            return Some(CPgInterval { time: 0, day: bits as i32, month: 0 });
        }
        let (time, rest) = self.string(bits, size_of::<CPgInterval>() as u32).split_first_chunk()?;
        let (day, month) = rest.split_first_chunk()?;
        Some(CPgInterval {
            time: i64::from_ne_bytes(*time),
            day: i32::from_ne_bytes(*day),
            month: i32::from_ne_bytes(*month.first_chunk()?),
        })
    }
    /// Whether two rows hold the same value in each payload of `pay_mask`.
    pub fn same_payload(self, a: usize, b: usize, pay_mask: u32) -> bool {
        (0..SIFT_STAR_MAX_PAY).filter(|&pay| pay_mask >> pay & 1 != 0).all(|pay| {
            match (self.pay_null(pay, a), self.pay_null(pay, b)) {
                (false, false) if self.0.shape.pcls[pay] == SSC_STR => self.pay_str(pay, a) == self.pay_str(pay, b),
                (false, false) => self.pay_bits(pay, a) == self.pay_bits(pay, b),
                (null_a, null_b) => null_a == null_b,
            }
        })
    }
    /// Whether a NULL key keeps `row` from every match.
    #[inline]
    pub fn has_null_key(self, row: usize) -> bool {
        !self.0.dense
            && (0..self.0.shape.nkeys as usize)
                .any(|key| (self.0.shape.null_safe >> key) & 1 == 0 && self.nulls(key)[row] != 0)
    }
    pub fn same_keys(self, a: usize, b: usize) -> bool {
        (0..self.0.shape.nkeys as usize).all(|key| {
            let (nulls, values) = (self.nulls(key), self.values::<8>(key));
            match (nulls[a] != 0, nulls[b] != 0) {
                (false, false) if self.0.shape.kcls[key] == SSC_STR => {
                    let (lens, at) = (self.lens(key), |row: usize| u64::from_ne_bytes(values[row]));
                    lens[a] == lens[b] && self.string(at(a), lens[a]) == self.string(at(b), lens[b])
                }
                (false, false) => values[a] == values[b],
                (null_a, null_b) => null_a == null_b,
            }
        })
    }
}
/// Borrowed payload column of a star dimension resolved once per batch or granule.
#[derive(Copy, Clone, Debug)]
pub enum StarPayCol<'a> {
    DenseI8(&'a [u64], &'a [[u8; 1]]),
    DenseI16(&'a [u64], &'a [[u8; 2]]),
    DenseI32(&'a [u64], &'a [[u8; 4]]),
    DenseU64(&'a [u64], &'a [[u8; 8]]),
    DenseStr(&'a [u64], &'a [[u8; 8]], &'a [u32], &'a [u8]),
    HashU64(&'a [u8], &'a [[u8; 8]]),
    HashStr(&'a [u8], &'a [[u8; 8]], &'a [u32], &'a [u8]),
}
