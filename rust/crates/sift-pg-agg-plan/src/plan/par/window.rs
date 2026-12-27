//! Live C-ABI exports for `src/agg/par/{winrun,winspill}.c` pure math, cell packing, and budget sizing.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_vec::VEC_WORDS;

use sift_abi::agg::{SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64};
use sift_pg_agg_abi::vector::CSiftVec;

use sift_pg_agg_exec::win::partsort::SIFT_CELL_STATE_NAN;
use sift_pg_agg_exec::win::partsort::SIFT_CELL_STATE_NULL;
use sift_pg_agg_exec::win::partsort::SIFT_CELL_STATE_VALUE;
const ITEM_ROWS_MAX: u64 = 16_384;
const ITEM_ROWS_MIN: u64 = 128;

/// Element byte size for window spill column types (`sift_rs_par_win_elem_size`).
pub fn sift_rs_par_win_elem_size(t: u32) -> usize {
    match t {
        SVEC_I32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 => 8,
        _ => 16,
    }
}

/// Normalizes spill column type (`sift_rs_par_win_col_type`).
pub fn sift_rs_par_win_col_type(t: u32) -> u32 {
    if t == SVEC_I32 || t == SVEC_F64 {
        t
    } else {
        SVEC_I64
    }
}

/// Packs one cell from `(type, v, is_null)` into `*cell_out` and returns cell state.
///
/// # Safety
/// `cell_out` must be writable.
pub unsafe fn sift_rs_par_win_cell_of(
    col_type: u32,
    v: i64,
    is_null: bool,
    cell_out: *mut i64,
) -> u8 {
    // SAFETY: `cell_out` is valid.
    unsafe { *cell_out = 0 };
    if is_null {
        return SIFT_CELL_STATE_NULL;
    }
    if col_type == SVEC_I32 {
        let narrow = v as i32;
        // SAFETY: `cell_out` is 8 bytes, `narrow` is 4 bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                (&narrow as *const i32).cast::<u8>(),
                cell_out.cast::<u8>(),
                4,
            )
        };
    } else {
        // SAFETY: `cell_out` is valid.
        unsafe { *cell_out = v };
    }
    SIFT_CELL_STATE_VALUE
}

/// Seals validity/NaN bitmaps from cell states `state[0..m]` (`sift_rs_par_win_seal_col`).
/// Returns `true` if any cell is NaN.
///
/// # Safety
/// `state` has `m` entries; `valid` and `nan` each have `VEC_WORDS` entries.
pub unsafe fn sift_rs_par_win_seal_col(
    state: *const u8,
    m: u16,
    valid: *mut u64,
    nan: *mut u64,
) -> bool {
    // SAFETY: `valid` and `nan` cover `VEC_WORDS` u64s.
    unsafe {
        ptr::write_bytes(valid, 0, VEC_WORDS);
        ptr::write_bytes(nan, 0, VEC_WORDS);
    }
    let mut has_nan = false;
    for (i, &st) in unsafe { sift_pg_base::guard::opt_slice(state, m as usize) }
        .iter()
        .enumerate()
    {
        let bit = 1u64 << (i & 63);
        let w = i >> 6;
        if st == SIFT_CELL_STATE_VALUE {
            // SAFETY: `w < VEC_WORDS`.
            unsafe { *valid.add(w) |= bit };
        } else if st == SIFT_CELL_STATE_NAN {
            // SAFETY: `w < VEC_WORDS`.
            unsafe { *nan.add(w) |= bit };
            has_nan = true;
        }
    }
    has_nan
}

/// Reads an integer/float-bits cell at row `r` from `SiftVec` (`sift_rs_par_win_vec_cell`).
///
/// # Safety
/// `v` and `null_out` must be valid for row `r`.
pub unsafe fn sift_rs_par_win_vec_cell(v: *const CSiftVec, r: u32, null_out: *mut u8) -> i64 {
    // SAFETY: `v` is valid.
    let vec = unsafe { &*v };
    // SAFETY: `vec` covers row `r`.
    let is_null = unsafe { !vec.valid_at(r as usize) };
    // SAFETY: `null_out` is valid.
    unsafe { *null_out = u8::from(is_null) };
    if is_null {
        return 0;
    }
    if vec.r#type == SVEC_I32 {
        // SAFETY: `vec.data` holds `i32` lanes.
        i64::from(unsafe { *vec.data.cast::<i32>().add(r as usize) })
    } else {
        // SAFETY: `vec.data` holds `i64`/`f64` 8-byte lanes.
        unsafe { *vec.data.cast::<i64>().add(r as usize) }
    }
}

/// Computes `ParWin` budget, row-byte estimates, and target item row count (`sift_rs_par_win_budget`).
///
/// # Safety
/// All output pointers must be writable.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_par_win_budget(
    work_mem_kb: u64,
    max_alloc_size: u64,
    nslots: u32,
    n_ord: c_int,
    nfuncs: c_int,
    nargs: c_int,
    win_val_size: usize,
    serial_col_bytes: u64,
    serial_row_out: *mut u64,
    max_part_out: *mut u64,
    row_bytes_out: *mut u64,
    budget_out: *mut u64,
    target_out: *mut u32,
) {
    let serial_row =
        serial_col_bytes + size_of::<u64>() as u64 + size_of::<u32>() as u64 + 8 * n_ord as u64;
    let max_part = (work_mem_kb * 1024 / 4).min(max_alloc_size / 2);
    let row_bytes =
        16 + 9 * (n_ord + nargs) as u64 + 8 + 1 + (1 + win_val_size as u64) * nfuncs as u64;
    let budget = work_mem_kb * 1024 / 2;
    let target =
        (budget / (u64::from(nslots) * row_bytes)).clamp(ITEM_ROWS_MIN, ITEM_ROWS_MAX) as u32;
    // SAFETY: output pointers are valid.
    unsafe {
        *serial_row_out = serial_row;
        *max_part_out = max_part;
        *row_bytes_out = row_bytes;
        *budget_out = budget;
        *target_out = target;
    }
}

/// Unused-import guard for `c_void`.
pub const _PAR_WIN_READY: usize = size_of::<*mut c_void>();
