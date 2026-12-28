use crate::abi::pg_sys::cpu_operator_cost;
use crate::consts::SWIN_ROW_NUMBER;
use crate::pg::externs::work_mem;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::win::partsort::sift_win_ps_elem_size;
use crate::win::stream_abi::{CSiftWinTopK, CSiftWindowSpec};
use core::mem::{offset_of, size_of};
fn rows_held(spec: &CSiftAggWindowSpec, rows: f64) -> f64 {
    if !spec.win.topk.active {
        return rows;
    }
    let func_idx = spec.win.topk.func as usize;
    let kind = unsafe { (*spec.win.funcs.add(func_idx)).kind };
    if kind == SWIN_ROW_NUMBER {
        rows.min(2.0 * (spec.win.topk.k as f64) + 2.0)
    } else {
        rows
    }
}
pub unsafe fn sift_agg_window_whole_fits(
    spec_raw: *const CSiftAggWindowSpec,
    in_raw: *const CSiftAggInput,
    rows: f64,
) -> bool {
    unsafe {
        let (spec, inp) = (
            &*spec_raw.cast::<CSiftAggWindowSpec>(),
            &*in_raw.cast::<CSiftAggInput>(),
        );
        let mut row_bytes = size_of::<u64>() as f64;
        for c in 0..inp.ncols.max(0) as usize {
            let ty = inp.col[c].r#type;
            row_bytes += (sift_win_ps_elem_size(ty) + 1) as f64;
        }
        let held = rows_held(spec, rows);
        let wm = work_mem;
        held * row_bytes <= f64::from(wm) * 1024.0 / 4.0
    }
}
pub unsafe fn sift_agg_window_whole_cost(spec_raw: *const CSiftAggWindowSpec, rows: f64) -> f64 {
    unsafe {
        let spec = &*spec_raw.cast::<CSiftAggWindowSpec>();
        let held = rows_held(spec, rows).max(2.0);
        let n_ord = spec.win.n_ord.max(1);
        let op_cost = cpu_operator_cost;
        2.0 * op_cost * rows * held.log2() * f64::from(n_ord)
    }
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
