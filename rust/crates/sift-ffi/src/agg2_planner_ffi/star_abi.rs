//! C-ABI types, hashing/layout helpers, and flat serialization (`src/agg/star/flat.c`, 107 LOC)
//! for the star-join dimension engine (`src/agg/star/star.h`, `dense.h`, `int.h`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::pg::USECS_PER_DAY;

use crate::agg_exec_f2_ffi::CSiftVec;

pub const SIFT_STAR_MAX_DIMS: usize = 16;
pub const SIFT_STAR_MAX_KEYS: usize = 8;
pub const SIFT_STAR_MAX_PAY: usize = 16;
pub const SIFT_STAR_COLS: usize = SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_PAY;
pub const SIFT_STAR_EXACT_MAX: u32 = 1024;
pub const SIFT_STAR_EXACT_KEY_BYTES: u64 = 16;
pub const SIFT_STAR_RANGE_LIST_MAX: i32 = 16;
pub const SIFT_STAR_NULL_KEY_HASH: u64 = 0x517c_c1b7_2722_0a95;

pub const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
pub const MAXIMUM_ALIGNOF: u64 = 8;

pub const SAGG_J_INNER_EQUI: u32 = 1;
pub const SAGG_J_LEFT_EQUI: u32 = 2;
pub const SAGG_J_SEMI_EQUI: u32 = 3;
pub const SAGG_J_ANTI_EQUI: u32 = 4;
pub const SAGG_J_RANGE_SMALL: u32 = 5;
pub const SAGG_J_RIGHT_EQUI: u32 = 6;
pub const SAGG_J_FULL_EQUI: u32 = 7;
pub const SAGG_J_RANGE_SEMI: u32 = 8;
pub const SAGG_J_RANGE_ANTI: u32 = 9;
pub const SAGG_J_RANGE_RIGHT: u32 = 10;
pub const SAGG_J_RIGHT_ANTI: u32 = 11;
pub const SAGG_J_RANGE_LEFT: u32 = 12;

pub const SSC_INT: u32 = 0;
pub const SSC_F64: u32 = 1;
pub const SSC_STR: u32 = 2;

pub const SSP_NONE: u32 = 0;
pub const SSP_EXACT: u32 = 1;
pub const SSP_RANGE: u32 = 2;
pub const SSP_RANGE_LIST: u32 = 3;

const DATEVAL_NOBEGIN: i32 = i32::MIN;
const DATEVAL_NOEND: i32 = i32::MAX;
const DT_NOBEGIN: i64 = i64::MIN;
const DT_NOEND: i64 = i64::MAX;
const DATETIME_MIN_JULIAN: i32 = 0;
const POSTGRES_EPOCH_JDATE: i32 = 2_451_545;
const TIMESTAMP_END_JULIAN: i32 = 109_203_528;
const END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;

/// C-ABI mirror of `SiftStarRow` (`src/agg/star/star.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarRow {
    pub key_i: [i64; SIFT_STAR_MAX_KEYS],
    pub key_p: [*const c_char; SIFT_STAR_MAX_KEYS],
    pub key_len: [u32; SIFT_STAR_MAX_KEYS],
    pub key_null: [bool; SIFT_STAR_MAX_KEYS],
    pub pay_i: [i64; SIFT_STAR_MAX_PAY],
    pub pay_p: [*const c_char; SIFT_STAR_MAX_PAY],
    pub pay_len: [u32; SIFT_STAR_MAX_PAY],
    pub pay_null: [bool; SIFT_STAR_MAX_PAY],
    pub lo: i64,
    pub hi: i64,
    pub lo_null: bool,
    pub hi_null: bool,
}

/// C-ABI mirror of `SiftStarShape` (`src/agg/star/star.h`).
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

/// C-ABI mirror of `SiftStarDim` (`src/agg/star/star.h`).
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
    pub dpay: [*mut c_void; SIFT_STAR_MAX_PAY],
    pub dnull: [*mut u64; SIFT_STAR_MAX_PAY],
    pub dlen: [*mut u32; SIFT_STAR_MAX_PAY],
    pub lazy: *mut c_void,
}

/// C-ABI mirror of `SiftStarProbe` (`src/agg/star/star.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarProbe {
    pub key: [*const CSiftVec; SIFT_STAR_MAX_KEYS],
    pub n: u16,
    pub active: *const u64,
}

/// C-ABI mirror of `SiftStarCursor` (`src/agg/star/star.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarCursor {
    pub row: u32,
    pub chain: u32,
    pub in_row: bool,
    pub matched: bool,
    pub nhit: u32,
    pub hit_at: u32,
    pub hit_cap: u32,
    pub hit: *mut u32,
}

/// C-ABI mirror of `SiftStarRange` (`src/agg/star/star.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarRange {
    pub lo: i64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftStarPush` (`src/agg/star/star.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarPush {
    pub kind: u32,
    pub keys: *const i64,
    pub rows: *const u32,
    pub nkeys: u32,
    pub lo: i64,
    pub hi: i64,
    pub nranges: c_int,
    pub ranges: *mut CSiftStarRange,
    pub empty: bool,
}

impl Default for CSiftStarPush {
    fn default() -> Self {
        Self {
            kind: SSP_NONE,
            keys: ptr::null(),
            rows: ptr::null(),
            nkeys: 0,
            lo: 0,
            hi: 0,
            nranges: 0,
            ranges: ptr::null_mut(),
            empty: false,
        }
    }
}

/// Slot predicate callback for `sift_star_push_hash_col`.
pub type SiftStarSlotPred = Option<unsafe extern "C" fn(u32, u32, *mut c_void) -> bool>;

#[inline]
pub const fn maxalign(len: u64) -> u64 {
    (len + (MAXIMUM_ALIGNOF - 1)) & !(MAXIMUM_ALIGNOF - 1)
}

#[inline]
pub const fn star_period(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_RANGE_SMALL
            | SAGG_J_RANGE_SEMI
            | SAGG_J_RANGE_ANTI
            | SAGG_J_RANGE_RIGHT
            | SAGG_J_RANGE_LEFT
    )
}

#[inline]
pub const fn star_anti(mode: u32) -> bool {
    mode == SAGG_J_ANTI_EQUI || mode == SAGG_J_RANGE_ANTI
}

#[inline]
pub const fn star_preserves_dim(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI
    )
}

#[inline]
pub const fn star_keeps_fact(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_LEFT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_LEFT
    )
}

#[inline]
pub const fn star_is_left(sh: &CSiftStarShape) -> bool {
    !sh.on && star_keeps_fact(sh.mode)
}

#[inline]
pub const fn star_dense_shape(sh: &CSiftStarShape) -> bool {
    !sh.sparse
        && !star_period(sh.mode)
        && !star_preserves_dim(sh.mode)
        && sh.nkeys == 1
        && sh.kcls[0] == SSC_INT
        && sh.null_safe == 0
        && sh.date_to_ts_mask == 0
        && sh.dim_date_to_ts_mask == 0
}

#[inline]
pub const fn star_pay_width(sh: &CSiftStarShape, pay: usize) -> u32 {
    if sh.pcls[pay] == SSC_INT && sh.pwidth[pay] != 0 {
        sh.pwidth[pay] as u32
    } else {
        8
    }
}

#[inline]
pub const fn star_bitmap_bytes(bits: u64) -> u64 {
    bits.div_ceil(64) * 8
}

#[inline]
pub const fn star_exact_max(budget: u64) -> u32 {
    if budget == 0 {
        SIFT_STAR_EXACT_MAX
    } else {
        let v = budget / 2048;
        let clamped = if v < 64 {
            64
        } else if v > 65_536 {
            65_536
        } else {
            v
        };
        clamped as u32
    }
}

#[inline]
pub const fn star_range_list_max(budget: u64) -> i32 {
    if budget == 0 {
        SIFT_STAR_RANGE_LIST_MAX
    } else {
        let v = budget / 1024;
        let clamped = if v < 64 {
            64
        } else if v > 4096 {
            4096
        } else {
            v
        };
        clamped as i32
    }
}

#[inline]
pub const fn star_date_to_ts_key(d: i32) -> i64 {
    if d == DATEVAL_NOBEGIN {
        return DT_NOBEGIN;
    }
    if d == DATEVAL_NOEND {
        return DT_NOEND;
    }
    if d < DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE
        || d >= TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE
    {
        return END_TIMESTAMP;
    }
    (d as i64) * USECS_PER_DAY
}

#[inline]
pub const fn star_mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
pub fn star_hash_bytes64(bytes: &[u8]) -> u64 {
    let mut h = 1_469_598_103_934_665_603u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(1_099_511_628_211);
    }
    star_mix64(h)
}

/// Checks if dense slot `s` is occupied (`sift_star_dense_has`).
///
/// # Safety
/// `d.dhas` must be valid for slot `s < d.dcap`.
#[inline]
pub unsafe fn star_dense_has(d: &CSiftStarDim, s: u64) -> bool {
    // SAFETY: caller guarantees `s < d.dcap`.
    let w = unsafe { *d.dhas.add((s >> 6) as usize) };
    ((w >> (s & 63)) & 1) != 0
}

/// Returns 1-based dense row for integer key `k`, or 0 if absent (`sift_star_dense_row`).
///
/// # Safety
/// `d.dhas` must be valid when `d.dcap > 0`.
#[inline]
pub unsafe fn star_dense_row(d: &CSiftStarDim, k: i64) -> u32 {
    let s = (k as u64).wrapping_sub(d.dbase as u64);
    // SAFETY: `s < d.dcap` checked before indexing `dhas`.
    if s < u64::from(d.dcap) && unsafe { star_dense_has(d, s) } {
        (s as u32) + 1
    } else {
        0
    }
}

/// Reads payload column `pay` at 0-based slot `i` from a dense table (`sift_star_dense_bits`).
///
/// # Safety
/// `d.dpay[pay]` must be valid for slot `i < d.dcap`.
#[inline]
pub unsafe fn star_dense_bits(d: &CSiftStarDim, pay: usize, i: u32) -> u64 {
    let idx = i as usize;
    match star_pay_width(&d.shape, pay) {
        // SAFETY: `dpay[pay]` has `dcap` elements of the declared width.
        1 => i64::from(unsafe { *d.dpay[pay].cast::<i8>().add(idx) }) as u64,
        // SAFETY: `dpay[pay]` has `dcap` elements of the declared width.
        2 => i64::from(unsafe { *d.dpay[pay].cast::<i16>().add(idx) }) as u64,
        // SAFETY: `dpay[pay]` has `dcap` elements of the declared width.
        4 => i64::from(unsafe { *d.dpay[pay].cast::<i32>().add(idx) }) as u64,
        // SAFETY: `dpay[pay]` has `dcap` elements of 8 bytes.
        _ => unsafe { *d.dpay[pay].cast::<u64>().add(idx) },
    }
}

/// Checks if payload column `pay` of 0-based row `i` is NULL (`sift_star_pay_null`).
///
/// # Safety
/// `d` payload arrays must be valid for row `i`.
#[inline]
pub unsafe fn star_pay_null(d: &CSiftStarDim, pay: usize, i: u32) -> bool {
    if d.dense {
        // SAFETY: `dnull[pay]` covers `i < dcap`.
        let w = unsafe { *d.dnull[pay].add((i >> 6) as usize) };
        ((w >> (i & 63)) & 1) != 0
    } else {
        let col = d.shape.nkeys as usize + pay;
        // SAFETY: `null[col]` covers `i < nrows`.
        unsafe { *d.null[col].add(i as usize) != 0 }
    }
}

/// Reads payload bits of column `pay` at 0-based row `i` (`sift_star_pay_bits`).
///
/// # Safety
/// `d` payload arrays must be valid for row `i`.
#[inline]
pub unsafe fn star_pay_bits(d: &CSiftStarDim, pay: usize, i: u32) -> u64 {
    if d.dense {
        // SAFETY: caller guarantees `i < d.dcap`.
        unsafe { star_dense_bits(d, pay, i) }
    } else {
        let col = d.shape.nkeys as usize + pay;
        // SAFETY: `col[col]` covers `i < nrows`.
        unsafe { *d.col[col].add(i as usize) }
    }
}

/// Reads payload string length of column `pay` at 0-based row `i` (`sift_star_pay_len`).
///
/// # Safety
/// `d` payload length arrays must be valid for row `i`.
#[inline]
pub unsafe fn star_pay_len(d: &CSiftStarDim, pay: usize, i: u32) -> u32 {
    if d.dense {
        // SAFETY: `dlen[pay]` covers `i < dcap`.
        unsafe { *d.dlen[pay].add(i as usize) }
    } else {
        let col = d.shape.nkeys as usize + pay;
        // SAFETY: `len[col]` covers `i < nrows`.
        unsafe { *d.len[col].add(i as usize) }
    }
}

/// Checks if 0-based row `i` has any non-null-safe NULL key (`sift_star_row_null_key`).
///
/// # Safety
/// `d.null[k]` must be valid for `i < d.nrows` when `!d.dense`.
#[inline]
pub unsafe fn star_row_null_key(d: &CSiftStarDim, i: u32) -> bool {
    if d.dense {
        return false;
    }
    for k in 0..(d.shape.nkeys as usize) {
        // SAFETY: `null[k]` covers `i < nrows`.
        if ((d.shape.null_safe >> k) & 1) == 0 && unsafe { *d.null[k].add(i as usize) != 0 } {
            return true;
        }
    }
    false
}

/// Checks whether rows `a` and `b` have equal keys (`sift_star_rows_equal`).
///
/// # Safety
/// `d` key arrays and `arena` must be valid for rows `a` and `b`.
#[inline]
pub unsafe fn star_rows_equal(d: &CSiftStarDim, a: u32, b: u32) -> bool {
    let ai = a as usize;
    let bi = b as usize;
    for k in 0..(d.shape.nkeys as usize) {
        // SAFETY: `null[k]` covers `a` and `b`.
        let na = unsafe { *d.null[k].add(ai) != 0 };
        // SAFETY: `null[k]` covers `a` and `b`.
        let nb = unsafe { *d.null[k].add(bi) != 0 };
        if na || nb {
            if na != nb {
                return false;
            }
            continue;
        }
        if d.shape.kcls[k] == SSC_STR {
            // SAFETY: `len[k]` and `col[k]` cover `a` and `b`.
            let la = unsafe { *d.len[k].add(ai) } as usize;
            // SAFETY: `len[k]` covers `b`.
            let lb = unsafe { *d.len[k].add(bi) } as usize;
            if la != lb {
                return false;
            }
            if la > 0 {
                // SAFETY: `arena + col[k][ai]` and `arena + col[k][bi]` hold `la` readable bytes.
                let sa = unsafe {
                    slice::from_raw_parts(d.arena.cast::<u8>().add(*d.col[k].add(ai) as usize), la)
                };
                // SAFETY: `arena + col[k][bi]` holds `la` readable bytes.
                let sb = unsafe {
                    slice::from_raw_parts(d.arena.cast::<u8>().add(*d.col[k].add(bi) as usize), la)
                };
                if sa != sb {
                    return false;
                }
            }
        } else {
            // SAFETY: `col[k]` covers `a` and `b`.
            if unsafe { *d.col[k].add(ai) != *d.col[k].add(bi) } {
                return false;
            }
        }
    }
    true
}

/// Struct-size verification hook for C `Assert` checks.
///
/// # Safety
/// Every non-null out pointer must be writable for `usize`.
pub(crate) unsafe fn sift_rs_star_abi_sizes(
    shape_sz: *mut usize,
    row_sz: *mut usize,
    dim_sz: *mut usize,
    probe_sz: *mut usize,
    cursor_sz: *mut usize,
    push_sz: *mut usize,
) {
    // SAFETY: caller passes valid writable pointers.
    unsafe {
        if !shape_sz.is_null() {
            *shape_sz = size_of::<CSiftStarShape>();
        }
        if !row_sz.is_null() {
            *row_sz = size_of::<CSiftStarRow>();
        }
        if !dim_sz.is_null() {
            *dim_sz = size_of::<CSiftStarDim>();
        }
        if !probe_sz.is_null() {
            *probe_sz = size_of::<CSiftStarProbe>();
        }
        if !cursor_sz.is_null() {
            *cursor_sz = size_of::<CSiftStarCursor>();
        }
        if !push_sz.is_null() {
            *push_sz = size_of::<CSiftStarPush>();
        }
    }
}

/* ---- Flat serialization (replaces src/agg/star/flat.c, 107 LOC) ---- */

fn each_array<F>(d: &mut CSiftStarDim, mut f: F)
where
    F: FnMut(&mut *mut c_void, u64),
{
    let sh = d.shape;
    let ncols = (sh.nkeys + sh.npay) as usize;
    let nrows = u64::from(d.nrows);
    let dcap = u64::from(d.dcap);

    macro_rules! visit_ptr {
        ($field:expr, $len:expr) => {{
            let mut p = $field.cast::<c_void>();
            f(&mut p, $len);
            $field = p.cast();
        }};
    }

    for c in 0..ncols {
        visit_ptr!(d.col[c], nrows * 8);
        visit_ptr!(d.len[c], nrows * 4);
        visit_ptr!(d.null[c], nrows);
    }
    visit_ptr!(d.arena, d.arena_used);
    visit_ptr!(d.lo, nrows * 8);
    visit_ptr!(d.hi, nrows * 8);
    visit_ptr!(d.period_ok, nrows);
    visit_ptr!(d.rng_ord, u64::from(d.nrng) * 4);
    visit_ptr!(d.rng_lo, u64::from(d.nrng) * 8);
    visit_ptr!(d.rng_hi, u64::from(d.nrng) * 8);
    visit_ptr!(d.rng_max, 2 * u64::from(d.rng_size) * 8);
    visit_ptr!(d.head, u64::from(d.ht_cap) * 4);
    visit_ptr!(d.next, nrows * 4);
    visit_ptr!(d.matched, star_bitmap_bytes(nrows));
    visit_ptr!(d.exact, u64::from(d.nexact) * 8);
    visit_ptr!(d.dhas, star_bitmap_bytes(dcap));
    for c in 0..(sh.npay as usize) {
        visit_ptr!(d.dpay[c], dcap * u64::from(star_pay_width(&sh, c)));
        visit_ptr!(d.dnull[c], star_bitmap_bytes(dcap));
        visit_ptr!(d.dlen[c], dcap * 4);
    }
}

/// Computes serialized flat byte size for `d` (`sift_star_dim_flat_bytes`).
///
/// # Safety
/// `d` must be a valid `CSiftStarDim` pointer.
pub unsafe extern "C" fn sift_star_dim_flat_bytes(d: *const CSiftStarDim) -> u64 {
    // SAFETY: `d` is valid.
    let mut copy = unsafe { *d };
    let mut at = maxalign(size_of::<CSiftStarDim>() as u64);
    each_array(&mut copy, |field, len| {
        if !field.is_null() && len > 0 {
            at += maxalign(len);
        }
    });
    at
}

/// Serializes `d` into `dst` with pointer fields converted to offsets (`sift_star_dim_flat_write`).
///
/// # Safety
/// `d` must be valid (`d.lazy` must be null) and `dst` must have at least `sift_star_dim_flat_bytes(d)`
/// writable MAXALIGN-aligned bytes.
pub unsafe extern "C" fn sift_star_dim_flat_write(d: *const CSiftStarDim, dst: *mut c_char) {
    // SAFETY: `d` is valid and `dst` is writable for `sizeof(CSiftStarDim)`.
    let head = unsafe { &mut *dst.cast::<CSiftStarDim>() };
    // SAFETY: `d` is valid.
    *head = unsafe { *d };
    head.lazy = ptr::null_mut();
    let mut at = maxalign(size_of::<CSiftStarDim>() as u64);
    each_array(head, |field, len| {
        if field.is_null() || len == 0 {
            *field = ptr::null_mut();
            return;
        }
        // SAFETY: `*field` has `len` readable bytes and `dst + at` has `len` writable bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                (*field).cast::<u8>(),
                dst.cast::<u8>().add(at as usize),
                len as usize,
            );
        }
        *field = (at as usize) as *mut c_void;
        at += maxalign(len);
    });
}

/// Maps a serialized flat block `src` in place into `d` (`sift_star_dim_flat_map`).
///
/// # Safety
/// `d` must be writable and `src` must point to a valid block produced by `sift_star_dim_flat_write`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_flat_map(d: *mut CSiftStarDim, src: *const c_char) {
    // SAFETY: `d` is writable and `src` holds a serialized `CSiftStarDim`.
    let out = unsafe { &mut *d };
    // SAFETY: `src` is valid.
    *out = unsafe { *src.cast::<CSiftStarDim>() };
    out.lazy = ptr::null_mut();
    let base = src.cast::<u8>();
    each_array(out, |field, _len| {
        if !field.is_null() {
            let off = (*field) as usize;
            // SAFETY: `off` is a valid offset within the flat block rooted at `base`.
            *field = unsafe { base.add(off) }.cast::<c_void>().cast_mut();
        }
    });
    out.shared_matches = !out.matched.is_null();
}
