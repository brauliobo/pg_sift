use crate::shared::plan::consts::SSC_INT;
use core::ffi::{c_char, c_int, c_void};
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
    pub unsafe fn rows(&self) -> StarRows<'_> {
        StarRows(self)
    }
}
/// The rows of a star dimension. Only `CSiftStarDim::rows` makes one.
#[derive(Copy, Clone, Debug)]
pub struct StarRows<'a>(&'a CSiftStarDim);
impl<'a> StarRows<'a> {
    #[inline]
    const fn rows(self) -> usize {
        if self.0.dense { self.0.dcap as usize } else { self.0.nrows as usize }
    }
    /// Column of payload `pay`: the dense form has only payload, the hash form has the keys first.
    #[inline]
    const fn pay_col(self, pay: usize) -> usize {
        if self.0.dense { pay } else { self.0.shape.nkeys as usize + pay }
    }
    #[inline]
    fn nulls(self, col: usize) -> &'a [u8] {
        unsafe { opt_slice(self.0.null[col], self.rows()) }
    }
    #[inline]
    fn dense_nulls(self, pay: usize) -> &'a [u64] {
        unsafe { opt_slice(self.0.dnull[pay], self.rows().div_ceil(64)) }
    }
    #[inline]
    fn lens(self, col: usize) -> &'a [u32] {
        unsafe { opt_slice(if self.0.dense { self.0.dlen[col] } else { self.0.len[col] }, self.rows()) }
    }
    #[inline]
    fn values<const N: usize>(self, col: usize) -> &'a [[u8; N]] {
        let bytes =
            unsafe { opt_slice(if self.0.dense { self.0.dpay[col] } else { self.0.col[col].cast() }, self.rows() * N) };
        bytes.as_chunks().0
    }
    #[inline]
    fn string(self, at: u64, len: u32) -> &'a [u8] {
        let arena = unsafe { opt_slice(self.0.arena.cast::<u8>(), self.0.arena_used as usize) };
        &arena[at as usize..][..len as usize]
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
