//! Live C-ABI exports for `src/agg/win/window.h` (`sift_agg_window_whole_fits`,
//! `sift_agg_window_whole_cost`), replacing `src/agg/win/whole.c` (40 LOC).

use crate::r3_aex_ffi::win_partsort::sift_win_ps_elem_size;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::agg1_exec_ffi::abi::{CSiftAggInput, CSiftWinFuncSpec};

const SWIN_ROW_NUMBER: u32 = 0;

unsafe extern "C" {
    static work_mem: c_int;
    static cpu_operator_cost: f64;
}

/// C-ABI mirror of `SiftWinTopK` (`src/agg/window.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftWinTopK {
    active: bool,
    _pad0: [u8; 3],
    func: c_int,
    k: i64,
}

/// C-ABI mirror of `SiftWindowSpec` (`src/agg/window.h`, size 96).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftWindowSpec {
    mode: u32,
    n_part: c_int,
    n_ord: c_int,
    n_funcs: c_int,
    funcs: *const CSiftWinFuncSpec,
    topk: CSiftWinTopK,
    _pad0: [u8; 56],
}

/// C-ABI mirror of `SiftAggWindowSpec` (`src/agg/win/window.h`, size 3824).
#[repr(C)]
struct CSiftAggWindowSpec {
    indexoid: u32,
    rti: u32,
    win: CSiftWindowSpec,
    _pad0: [u8; 3720],
}

unsafe fn rows_held(spec: &CSiftAggWindowSpec, rows: f64) -> f64 {
    if !spec.win.topk.active {
        return rows;
    }
    let func_idx = spec.win.topk.func as usize;
    // SAFETY: `spec.win.funcs` covers `spec.win.topk.func`.
    let kind = unsafe { (*spec.win.funcs.add(func_idx)).kind };
    if kind == SWIN_ROW_NUMBER {
        rows.min(2.0 * (spec.win.topk.k as f64) + 2.0)
    } else {
        rows
    }
}

/// Checks whether a whole-input unpartitioned window sort fits `work_mem / 4` (`sift_agg_window_whole_fits`).
///
/// # Safety
/// `spec_raw` and `in_raw` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_whole_fits(
    spec_raw: *const c_void,
    in_raw: *const c_void,
    rows: f64,
) -> bool {
    // SAFETY: caller guarantees `spec_raw` and `in_raw` point to valid structs.
    let (spec, inp) = unsafe {
        (
            &*spec_raw.cast::<CSiftAggWindowSpec>(),
            &*in_raw.cast::<CSiftAggInput>(),
        )
    };
    let mut row_bytes = size_of::<u64>() as f64;
    for c in 0..inp.ncols.max(0) as usize {
        let ty = inp.col[c].r#type;
        row_bytes += (sift_win_ps_elem_size(ty) + 1) as f64;
    }
    // SAFETY: `spec` is valid.
    let held = unsafe { rows_held(spec, rows) };
    // SAFETY: reads PG GUC `work_mem`.
    let wm = unsafe { work_mem };
    held * row_bytes <= f64::from(wm) * 1024.0 / 4.0
}

/// Estimates sort cost for a whole-input unpartitioned window (`sift_agg_window_whole_cost`).
///
/// # Safety
/// `spec_raw` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_whole_cost(spec_raw: *const c_void, rows: f64) -> f64 {
    // SAFETY: caller guarantees `spec_raw` points to a valid `SiftAggWindowSpec`.
    let spec = unsafe { &*spec_raw.cast::<CSiftAggWindowSpec>() };
    // SAFETY: `spec` is valid.
    let held = unsafe { rows_held(spec, rows) }.max(2.0);
    let n_ord = spec.win.n_ord.max(1);
    // SAFETY: reads PG GUC `cpu_operator_cost`.
    let op_cost = unsafe { cpu_operator_cost };
    2.0 * op_cost * rows * held.log2() * f64::from(n_ord)
}

const _: () = {
    assert!(size_of::<CSiftWinTopK>() == 16);
    assert!(offset_of!(CSiftWinTopK, active) == 0);
    assert!(offset_of!(CSiftWinTopK, func) == 4);
    assert!(offset_of!(CSiftWinTopK, k) == 8);

    assert!(size_of::<CSiftWindowSpec>() == 96);
    assert!(offset_of!(CSiftWindowSpec, n_ord) == 8);
    assert!(offset_of!(CSiftWindowSpec, funcs) == 16);
    assert!(offset_of!(CSiftWindowSpec, topk) == 24);

    assert!(size_of::<CSiftAggWindowSpec>() == 3824);
    assert!(offset_of!(CSiftAggWindowSpec, win) == 8);
};
