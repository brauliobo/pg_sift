use crate::abi::vec::CSiftBatchSel;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::views::VecView;
pub use sift_agg_exec::win_tseries_wire_types::{CSiftDateBin, CSiftU256, CSiftWinVarF64};
use sift_agg_exec::{DateBinStatus, datebin_row};
use sift_agg_vexpr::datebin::{
    DATEBIN_MONTH, DATEBIN_QUARTER, DATEBIN_WEEK, DATEBIN_YEAR, datebin_batch_calendar, datebin_batch_fixed,
};
use sift_f2_preagg::spec::calendar_trunc;
use sift_vec::winvar::{winvar_f64_add, winvar_f64_final, winvar_int_add, winvar_int_final};
pub fn sift_datebin_row(ts: i64, origin: i64, stride: i64, dst: &mut i64) -> u32 {
    if stride < 0 {
        return match calendar_trunc(ts, stride) {
            Some(v) => {
                *dst = v;
                DateBinStatus::Ok as u32
            }
            None => DateBinStatus::TsRange as u32,
        };
    }
    match datebin_row(ts, origin, stride, 0) {
        Ok(v) => {
            *dst = v;
            DateBinStatus::Ok as u32
        }
        Err(st) => st as u32,
    }
}
pub fn sift_datebin_batch_run(
    b_ref: &CSiftDateBin,
    bs_ref: &CSiftBatchSel,
    iv: &CSiftVec,
    dst: &mut [i64],
    err_row: Option<&mut u32>,
) -> u32 {
    let n = dst.len().min(usize::from(iv.len()));
    let input = unsafe { VecView::with_len(iv, n) };
    let (xs, valid) = (input.i64s(), input.valid());
    let stride = b_ref.stride_us;
    let res = if matches!(stride, DATEBIN_MONTH | DATEBIN_WEEK | DATEBIN_QUARTER | DATEBIN_YEAR) {
        datebin_batch_calendar(
            stride,
            bs_ref.n_raw,
            bs_ref.n_active,
            bs_ref.has_sel,
            bs_ref.all_active,
            &bs_ref.sel,
            &bs_ref.mask,
            xs,
            valid,
            dst,
            calendar_trunc,
        )
    } else {
        datebin_batch_fixed(
            stride,
            b_ref.origin,
            bs_ref.n_raw,
            bs_ref.n_active,
            bs_ref.has_sel,
            bs_ref.all_active,
            &bs_ref.sel,
            &bs_ref.mask,
            xs,
            valid,
            dst,
        )
    };
    match res {
        Ok(()) => DateBinStatus::Ok as u32,
        Err((st, row)) => {
            if let Some(er) = err_row {
                *er = row;
            }
            st
        }
    }
}
/// 8-byte aligned 128-bit integer (`SiftWinI128` / `SiftWinU128` in `x_var.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CAlign8U128 {
    pub lo: u64,
    pub hi: u64,
}
impl CAlign8U128 {
    #[inline]
    const fn to_i128(self) -> i128 {
        ((self.lo as u128) | ((self.hi as u128) << 64)) as i128
    }
    #[inline]
    const fn from_u128(v: u128) -> Self {
        Self { lo: v as u64, hi: (v >> 64) as u64 }
    }
    #[inline]
    const fn from_i128(v: i128) -> Self {
        Self::from_u128(v as u128)
    }
}
/// C-ABI mirror of `SiftWinVarInt` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarInt {
    pub n: u64,
    pub sx: CAlign8U128,
    pub sxx: CSiftU256,
}
/// C-ABI mirror of `SiftWinVarExact` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarExact {
    pub null: bool,
    pub num: CSiftU256,
    pub den: CAlign8U128,
}
pub fn sift_winvar_f64_add(st: &mut CSiftWinVarF64, x: f64) -> bool {
    winvar_f64_add(&mut st.n, &mut st.sx, &mut st.sxx, x)
}
pub fn sift_winvar_f64_final(st: &CSiftWinVarF64, kind: u32, dst: &mut f64) -> bool {
    let Some(val) = winvar_f64_final(st.n, st.sxx, kind) else {
        return false;
    };
    *dst = val;
    true
}
pub fn sift_winvar_int_add(st: &mut CSiftWinVarInt, x: i64) -> bool {
    let mut sx = st.sx.to_i128();
    let ok = winvar_int_add(&mut st.n, &mut sx, &mut st.sxx.w, x);
    st.sx = CAlign8U128::from_i128(sx);
    ok
}
pub fn sift_winvar_int_final(st: &CSiftWinVarInt, kind: u32, dst: &mut CSiftWinVarExact) -> bool {
    let Some((is_null, num, den)) = winvar_int_final(st.n, st.sx.to_i128(), &st.sxx.w, kind) else {
        return false;
    };
    *dst = CSiftWinVarExact { null: is_null, num: CSiftU256 { w: num }, den: CAlign8U128::from_u128(den) };
    true
}
