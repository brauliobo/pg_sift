use core::ffi::c_int;
use core::mem::size_of;
use sift_abi::agg::{SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64};
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_agg_exec::win::partsort::{
    SIFT_CELL_STATE_NAN, SIFT_CELL_STATE_NULL, SIFT_CELL_STATE_VALUE,
};
use sift_vec::VEC_WORDS;
const ITEM_ROWS_MAX: u64 = 16_384;
const ITEM_ROWS_MIN: u64 = 128;
pub fn sift_rs_par_win_elem_size(t: u32) -> usize {
    match t {
        SVEC_I32 => 4,
        SVEC_I64 | SVEC_F64 | SVEC_NUM64 => 8,
        _ => 16,
    }
}
pub fn sift_rs_par_win_col_type(t: u32) -> u32 {
    if t == SVEC_I32 || t == SVEC_F64 {
        t
    } else {
        SVEC_I64
    }
}
pub unsafe fn sift_rs_par_win_cell_of(
    col_type: u32,
    v: i64,
    is_null: bool,
    cell_out: *mut i64,
) -> u8 {
    unsafe {
        *cell_out = 0;
        if is_null {
            return SIFT_CELL_STATE_NULL;
        }
        if col_type == SVEC_I32 {
            let narrow = v as i32;
            sift_pg_base::guard::copy_opt(
                (&raw const narrow).cast::<u8>(),
                cell_out.cast::<u8>(),
                4,
            );
        } else {
            *cell_out = v;
        }
        SIFT_CELL_STATE_VALUE
    }
}
pub unsafe fn sift_rs_par_win_seal_col(
    state: *const u8,
    m: u16,
    valid: *mut u64,
    nan: *mut u64,
) -> bool {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(valid, VEC_WORDS).fill(0);
        sift_pg_base::guard::opt_slice_mut(nan, VEC_WORDS).fill(0);
        let mut has_nan = false;
        for (i, &st) in sift_pg_base::guard::opt_slice(state, m as usize)
            .iter()
            .enumerate()
        {
            let bit = 1u64 << (i & 63);
            let w = i >> 6;
            if st == SIFT_CELL_STATE_VALUE {
                *valid.add(w) |= bit;
            } else if st == SIFT_CELL_STATE_NAN {
                *nan.add(w) |= bit;
                has_nan = true;
            }
        }
        has_nan
    }
}
pub unsafe fn sift_rs_par_win_vec_cell(v: *const CSiftVec, r: u32, null_out: *mut u8) -> i64 {
    unsafe {
        let vec = &*v;
        let is_null = !vec.valid_at(r as usize);
        *null_out = u8::from(is_null);
        if is_null {
            return 0;
        }
        if vec.r#type == SVEC_I32 {
            i64::from(core::ptr::read_unaligned(
                vec.data.cast::<i32>().add(r as usize),
            ))
        } else {
            core::ptr::read_unaligned(vec.data.cast::<i64>().add(r as usize))
        }
    }
}
#[derive(Debug)]
pub struct SiftRsParWinBudgetArgs {
    pub work_mem_kb: u64,
    pub max_alloc_size: u64,
    pub nslots: u32,
    pub n_ord: c_int,
    pub nfuncs: c_int,
    pub nargs: c_int,
    pub win_val_size: usize,
    pub serial_col_bytes: u64,
    pub serial_row_out: *mut u64,
    pub max_part_out: *mut u64,
    pub row_bytes_out: *mut u64,
    pub budget_out: *mut u64,
    pub target_out: *mut u32,
}
pub unsafe fn sift_rs_par_win_budget(
    SiftRsParWinBudgetArgs {
        work_mem_kb,
        max_alloc_size,
        nslots,
        n_ord,
        nfuncs,
        nargs,
        win_val_size,
        serial_col_bytes,
        serial_row_out,
        max_part_out,
        row_bytes_out,
        budget_out,
        target_out,
    }: SiftRsParWinBudgetArgs,
) {
    let serial_row =
        serial_col_bytes + size_of::<u64>() as u64 + size_of::<u32>() as u64 + 8 * n_ord as u64;
    let max_part = (work_mem_kb * 1024 / 4).min(max_alloc_size / 2);
    let row_bytes =
        16 + 9 * (n_ord + nargs) as u64 + 8 + 1 + (1 + win_val_size as u64) * nfuncs as u64;
    let budget = work_mem_kb * 1024 / 2;
    let target =
        (budget / (u64::from(nslots) * row_bytes)).clamp(ITEM_ROWS_MIN, ITEM_ROWS_MAX) as u32;
    unsafe {
        *serial_row_out = serial_row;
        *max_part_out = max_part;
        *row_bytes_out = row_bytes;
        *budget_out = budget;
        *target_out = target;
    }
}
